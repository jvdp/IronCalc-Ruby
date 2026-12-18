use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use magnus::value::{Lazy, ReprValue};
use magnus::{prelude::*, Error, ExceptionClass, RArray, RString, Ruby, Value};

use xlsx::base::expressions::types::Area;
use xlsx::base::types::Cell;
use xlsx::base::Model as CoreModel;
use xlsx::import;

use crate::error::{workbook_error, IRONCALC_ERROR};
use crate::language;
use crate::model::{from_ruby, Model};

mod package;
mod results;
mod sheet;
mod xml;
mod zip;

use results::Cache;
use sheet::{CellWrite, SheetXml, Value as CellValue, Write};
use zip::Package;

/// `IronCalc::XlsxPatch::Refused`, raised by `to_xlsx_bytes` with the reasons
/// in `@reasons`.
pub static REFUSED: Lazy<ExceptionClass> = Lazy::new(|ruby| {
    let class = ruby
        .define_module("IronCalc")
        .and_then(|module| module.define_class("XlsxPatch", ruby.class_object()))
        .unwrap();
    class
        .define_error("Refused", ruby.get_inner(&IRONCALC_ERROR))
        .unwrap()
});

fn refused(reasons: Vec<String>) -> Error {
    let ruby = Ruby::get().expect("called outside of a Ruby thread");
    let message = format!("the changes can't be saved: {}", reasons.join("; "));
    let exception = match ruby.get_inner(&REFUSED).new_instance((message,)) {
        Ok(exception) => exception,
        Err(error) => return error,
    };
    if let Err(error) =
        exception.funcall::<_, _, Value>("instance_variable_set", ("@reasons", reasons))
    {
        return error;
    }
    Error::from(exception)
}

/// The most text a cell can hold, in UTF-16 code units.
const MAX_TEXT: usize = 32_767;

/// A cell's constant content, which is what the patch writes.
#[derive(PartialEq)]
enum Content {
    Empty,
    Number(f64),
    Bool(bool),
    Text(String),
    /// A formula, an error or a spilled value.
    Other,
}

fn content(model: &CoreModel, sheet: u32, row: i32, column: i32) -> Content {
    let Ok(worksheet) = model.workbook.worksheet(sheet) else {
        return Content::Empty;
    };
    match worksheet.cell(row, column).as_deref() {
        None | Some(Cell::EmptyCell { .. }) => Content::Empty,
        Some(Cell::NumberCell { v, .. }) => Content::Number(*v),
        Some(Cell::BooleanCell { v, .. }) => Content::Bool(*v),
        Some(Cell::SharedString { si, .. }) => model
            .workbook
            .shared_strings
            .get(*si as usize)
            .map_or(Content::Other, |text| Content::Text(text.clone())),
        Some(_) => Content::Other,
    }
}

/// A cell as it was when the patch first wrote to it.
struct Original {
    content: Content,
    /// The engine's style index for the cell, which is the file's `s`: the
    /// importer reads `cellXfs` one to one and in order.
    style: i32,
}

struct State {
    package: Package,
    /// The worksheet part of each sheet, by sheet index.
    parts: Vec<String>,
    caches: Vec<Cache>,
    touched: BTreeMap<(u32, i32, i32), Original>,
    /// Why formula results aren't written, found before any change.
    precheck: Option<String>,
    evaluated: bool,
}

struct SheetPlan {
    part: String,
    content: Vec<u8>,
    scan: SheetXml,
    writes: Vec<CellWrite>,
}

struct Plan {
    refusals: Vec<String>,
    warnings: Vec<String>,
    sheets: Vec<SheetPlan>,
}

#[magnus::wrap(class = "IronCalc::XlsxPatch", free_immediately, size)]
pub struct XlsxPatch {
    model: Model,
    state: RefCell<State>,
}

impl XlsxPatch {
    pub fn new(
        bytes: RString,
        locale: String,
        tz: String,
        language_id: String,
    ) -> Result<Self, Error> {
        let raw = unsafe { bytes.as_slice() }.to_vec();
        let package = Package::open(raw).map_err(workbook_error)?;
        let worksheets = package::worksheets(&package).map_err(workbook_error)?;
        let mut caches = Vec::with_capacity(worksheets.len());
        for (name, part) in &worksheets {
            let content = package.read(part).map_err(workbook_error)?;
            let loaded = sheet::load(&content).map_err(workbook_error)?;
            caches.push((name.clone(), loaded));
        }
        let workbook = import::load_from_xlsx_bytes(package.bytes(), "", &locale, &tz)
            .map_err(workbook_error)?;
        let mut model =
            CoreModel::from_workbook(workbook, language(&language_id)?).map_err(workbook_error)?;
        let loaded_names: Vec<&str> = model
            .workbook
            .worksheets
            .iter()
            .map(|w| w.name.as_str())
            .collect();
        if !loaded_names
            .iter()
            .copied()
            .eq(worksheets.iter().map(|(name, _)| name.as_str()))
        {
            return Err(workbook_error(
                "the worksheets in the package don't match the ones the engine loaded",
            ));
        }

        let shared_strings = &model.workbook.shared_strings;
        let caches: Vec<Cache> = caches
            .into_iter()
            .map(|(name, loaded)| Cache {
                name,
                values: loaded
                    .cached
                    .into_iter()
                    .map(|(position, cached)| {
                        let value = match cached {
                            sheet::Cached::Value(value) => Some(value),
                            sheet::Cached::SharedString(si) => {
                                shared_strings.get(si).cloned().map(CellValue::Text)
                            }
                            sheet::Cached::Missing => None,
                        };
                        (position, value)
                    })
                    .collect(),
                arrays: loaded.arrays,
                valueless: loaded.valueless,
            })
            .collect();
        model.evaluate();
        let precheck = results::precheck(&model, &caches);
        Ok(XlsxPatch {
            model: Model::new(model),
            state: RefCell::new(State {
                package,
                parts: worksheets.into_iter().map(|(_, part)| part).collect(),
                caches,
                touched: BTreeMap::new(),
                precheck,
                evaluated: true,
            }),
        })
    }

    /// Makes an engine write, recording the cells it touches as they were
    /// before the first write to them that succeeds.
    fn record(
        &self,
        cells: Vec<(u32, i32, i32)>,
        write: impl FnOnce() -> Result<(), Error>,
    ) -> Result<(), Error> {
        let originals: Vec<_> = {
            let model = self.model.model.borrow();
            let state = self.state.borrow();
            cells
                .into_iter()
                .filter(|cell| !state.touched.contains_key(cell))
                .filter_map(|(sheet, row, column)| {
                    let style = model.get_cell_style_index(sheet, row, column).ok()?;
                    let valueless = &state.caches[sheet as usize].valueless;
                    let content = match valueless.contains(&(row, column)) {
                        true => Content::Empty,
                        false => content(&model, sheet, row, column),
                    };
                    Some(((sheet, row, column), Original { content, style }))
                })
                .collect()
        };
        write()?;
        let mut state = self.state.borrow_mut();
        state.evaluated = false;
        state.touched.extend(originals);
        Ok(())
    }

    // Writes ----------------------------------------------------------------

    pub fn update_cell_with_number(
        &self,
        sheet: u32,
        row: i32,
        column: i32,
        value: f64,
    ) -> Result<(), Error> {
        self.record(vec![(sheet, row, column)], || {
            self.model
                .update_cell_with_number(sheet, row, column, value)
        })
    }

    pub fn update_cell_with_text(
        &self,
        sheet: u32,
        row: i32,
        column: i32,
        value: String,
    ) -> Result<(), Error> {
        self.record(vec![(sheet, row, column)], || {
            self.model.update_cell_with_text(sheet, row, column, value)
        })
    }

    pub fn update_cell_with_bool(
        &self,
        sheet: u32,
        row: i32,
        column: i32,
        value: bool,
    ) -> Result<(), Error> {
        self.record(vec![(sheet, row, column)], || {
            self.model.update_cell_with_bool(sheet, row, column, value)
        })
    }

    pub fn range_clear_contents(&self, range: Value) -> Result<(), Error> {
        let area: Area = from_ruby(range)?;
        let filled: Vec<(u32, i32, i32)> = {
            let model = self.model.model.borrow();
            match model.workbook.worksheet(area.sheet) {
                Ok(worksheet) => (area.row..area.row + area.height)
                    .flat_map(|row| {
                        let last = area.column + area.width - 1;
                        worksheet
                            .sheet_data
                            .cells_in_row_between(row, area.column, last)
                            .filter(|(_, cell)| !matches!(**cell, Cell::EmptyCell { .. }))
                            .map(move |(column, _)| (area.sheet, row, column))
                    })
                    .collect(),
                Err(_) => Vec::new(),
            }
        };
        self.record(filled, || self.model.range_clear_contents(range))
    }

    pub fn evaluate(&self) {
        self.model.evaluate();
        self.state.borrow_mut().evaluated = true;
    }

    // Reads -----------------------------------------------------------------

    pub fn get_worksheets_properties(ruby: &Ruby, rb_self: &Self) -> RArray {
        Model::get_worksheets_properties(ruby, &rb_self.model)
    }

    pub fn get_sheet_dimensions(&self, sheet: u32) -> Result<(i32, i32, i32, i32), Error> {
        self.model.get_sheet_dimensions(sheet)
    }

    pub fn get_all_cells(ruby: &Ruby, rb_self: &Self) -> RArray {
        Model::get_all_cells(ruby, &rb_self.model)
    }

    pub fn get_cell_value_by_index(
        ruby: &Ruby,
        rb_self: &Self,
        sheet: u32,
        row: i32,
        column: i32,
    ) -> Result<Value, Error> {
        Model::get_cell_value_by_index(ruby, &rb_self.model, sheet, row, column)
    }

    pub fn get_cell_type(
        ruby: &Ruby,
        rb_self: &Self,
        sheet: u32,
        row: i32,
        column: i32,
    ) -> Result<magnus::value::StaticSymbol, Error> {
        Model::get_cell_type(ruby, &rb_self.model, sheet, row, column)
    }

    pub fn get_cell_formula(
        &self,
        sheet: u32,
        row: i32,
        column: i32,
    ) -> Result<Option<String>, Error> {
        self.model.get_cell_formula(sheet, row, column)
    }

    pub fn get_formatted_cell_value(
        &self,
        sheet: u32,
        row: i32,
        column: i32,
    ) -> Result<String, Error> {
        self.model.get_formatted_cell_value(sheet, row, column)
    }

    pub fn get_style_for_cell(&self, sheet: u32, row: i32, column: i32) -> Result<Value, Error> {
        self.model.get_style_for_cell(sheet, row, column)
    }

    pub fn get_defined_name_list(ruby: &Ruby, rb_self: &Self) -> RArray {
        Model::get_defined_name_list(ruby, &rb_self.model)
    }

    pub fn get_frozen_rows_count(&self, sheet: u32) -> Result<i32, Error> {
        self.model.get_frozen_rows_count(sheet)
    }

    pub fn get_frozen_columns_count(&self, sheet: u32) -> Result<i32, Error> {
        self.model.get_frozen_columns_count(sheet)
    }

    // Saving ----------------------------------------------------------------

    pub fn check(&self) -> Result<Vec<String>, Error> {
        let plan = self.plan().map_err(workbook_error)?;
        Ok(plan.refusals.into_iter().chain(plan.warnings).collect())
    }

    pub fn to_xlsx_bytes(ruby: &Ruby, rb_self: &Self) -> Result<RString, Error> {
        let plan = rb_self.plan().map_err(workbook_error)?;
        if !plan.refusals.is_empty() {
            return Err(refused(plan.refusals));
        }
        let state = rb_self.state.borrow();
        if plan.sheets.is_empty() {
            return Ok(ruby.str_from_slice(state.package.bytes()));
        }
        let mut replaced = HashMap::new();
        for sheet in &plan.sheets {
            let patched =
                sheet::patch(&sheet.content, &sheet.scan, &sheet.writes).map_err(workbook_error)?;
            replaced.insert(sheet.part.clone(), patched);
        }
        let workbook = state
            .package
            .read("xl/workbook.xml")
            .map_err(workbook_error)?;
        if let Some(workbook) = package::full_calc_on_load(&workbook).map_err(workbook_error)? {
            replaced.insert("xl/workbook.xml".to_string(), workbook);
        }
        let out = state.package.rebuild(&replaced).map_err(workbook_error)?;
        self_check(&state.package, &out, &replaced, &plan.sheets)
            .map_err(|e| workbook_error(format!("XlsxPatch self-check failed: {e}")))?;
        Ok(ruby.str_from_slice(&out))
    }

    /// The writes the changes make, and the reasons they can't be saved.
    fn plan(&self) -> Result<Plan, String> {
        if !self.state.borrow().evaluated {
            self.evaluate();
        }
        let model = self.model.model.borrow();
        let state = self.state.borrow();
        let mut plan = Plan {
            refusals: Vec::new(),
            warnings: Vec::new(),
            sheets: Vec::new(),
        };

        let mut writes: BTreeMap<usize, Vec<CellWrite>> = BTreeMap::new();
        for (&(sheet, row, column), original) in &state.touched {
            // Evaluating spills the array formula over the cell again, so the
            // write leaves no change behind to find.
            let cache = &state.caches[sheet as usize];
            let array = cache.arrays.iter().find(|(&anchor, area)| {
                anchor != (row, column)
                    && (area.0..=area.2).contains(&row)
                    && (area.1..=area.3).contains(&column)
            });
            if let Some((_, area)) = array {
                let at = reference(&cache.name, row, column);
                plan.refusals.push(format!(
                    "{at} is inside the array formula range {}",
                    range_name(area)
                ));
                continue;
            }
            let content = content(&model, sheet, row, column);
            if content == original.content {
                continue;
            }
            let value = match content {
                Content::Empty => CellValue::Blank,
                Content::Number(n) => CellValue::Number(n),
                Content::Bool(b) => CellValue::Bool(b),
                Content::Text(t) => CellValue::Text(t),
                Content::Other => {
                    let at = reference(&state.caches[sheet as usize].name, row, column);
                    plan.refusals.push(format!("{at} holds no value"));
                    continue;
                }
            };
            writes.entry(sheet as usize).or_default().push(CellWrite {
                row,
                column,
                style: original.style,
                write: Write::Value(value),
            });
        }
        if writes.is_empty() {
            return Ok(plan);
        }

        match &state.precheck {
            Some(reason) => plan.warnings.push(reason.clone()),
            None => match results::changed(&model, &state.caches) {
                Ok(changed) => {
                    for (sheet, cells) in changed.into_iter().enumerate() {
                        if cells.is_empty() {
                            continue;
                        }
                        let sheet_writes = writes.entry(sheet).or_default();
                        sheet_writes.extend(cells.into_iter().map(|((row, column), value)| {
                            CellWrite {
                                row,
                                column,
                                style: 0,
                                write: Write::Result(value),
                            }
                        }));
                        sheet_writes.sort_by_key(|w| (w.row, w.column));
                    }
                }
                Err(reason) => plan.warnings.push(reason),
            },
        }

        let mut locked: Option<Vec<bool>> = None;
        for (sheet, sheet_writes) in writes {
            let name = &state.caches[sheet].name;
            let part = state.parts[sheet].clone();
            let content = state.package.read(&part)?;
            let targets: BTreeSet<(i32, i32)> =
                sheet_writes.iter().map(|w| (w.row, w.column)).collect();
            let scan = sheet::scan(&content, &targets)?;
            for problem in &scan.problems {
                plan.refusals
                    .push(format!("{} can't be patched: {problem}", quote(name)));
            }
            if scan.protected && locked.is_none() {
                locked = Some(match state.package.contains("xl/styles.xml") {
                    true => package::locked_styles(&state.package.read("xl/styles.xml")?)?,
                    false => Vec::new(),
                });
            }
            for write in &sheet_writes {
                let Write::Value(value) = &write.write else {
                    continue;
                };
                let position = (write.row, write.column);
                let at = reference(name, write.row, write.column);
                let cell = scan.cells.get(&position);
                if cell.is_some_and(|c| c.formula.is_some()) {
                    plan.refusals.push(format!("{at} holds a formula"));
                }
                if cell.is_some_and(|c| c.attributes.iter().any(|a| a.key == "cm" || a.key == "vm"))
                {
                    plan.refusals
                        .push(format!("{at} carries cell metadata (cm/vm)"));
                }
                let style_locked = || {
                    locked
                        .as_ref()
                        .and_then(|l| l.get(write.style as usize).copied())
                        .unwrap_or(true)
                };
                if scan.protected && style_locked() {
                    plan.refusals
                        .push(format!("{at} is locked on a protected sheet"));
                }
                let inside = |area: &&sheet::Area| {
                    (area.0..=area.2).contains(&write.row)
                        && (area.1..=area.3).contains(&write.column)
                        && (area.0, area.1) != position
                };
                if let Some(area) = scan.merges.iter().find(inside) {
                    plan.refusals.push(format!(
                        "{at} is inside the merged range {}",
                        range_name(area)
                    ));
                }
                if let Some(area) = scan.arrays.iter().find(inside) {
                    plan.refusals.push(format!(
                        "{at} is inside the array formula range {}",
                        range_name(area)
                    ));
                }
                if let CellValue::Text(text) = value {
                    if text.encode_utf16().count() > MAX_TEXT {
                        plan.refusals
                            .push(format!("{at}: text longer than 32,767 characters"));
                    }
                    if !xml::can_hold(text) {
                        plan.refusals
                            .push(format!("{at}: text with characters xlsx can't hold"));
                    }
                }
            }
            plan.sheets.push(SheetPlan {
                part,
                content,
                scan,
                writes: sheet_writes,
            });
        }
        Ok(plan)
    }
}

fn quote(name: &str) -> String {
    xlsx::base::expressions::utils::quote_name(name)
}

fn reference(name: &str, row: i32, column: i32) -> String {
    format!("{}!{}", quote(name), xml::cell_name(row, column))
}

fn range_name(area: &sheet::Area) -> String {
    format!(
        "{}:{}",
        xml::cell_name(area.0, area.1),
        xml::cell_name(area.2, area.3)
    )
}

/// Untouched entries hold the same data, replaced parts read back as written,
/// and each patched sheet equals the original outside the written cells.
fn self_check(
    original: &Package,
    out: &[u8],
    replaced: &HashMap<String, Vec<u8>>,
    sheets: &[SheetPlan],
) -> Result<(), String> {
    let written = Package::open(out.to_vec())?;
    let (before, after) = (original.raw_entries()?, written.raw_entries()?);
    if before.len() != after.len() {
        return Err("entries are missing".to_string());
    }
    for ((name, data), (written_name, written_data)) in before.iter().zip(&after) {
        let kept = match replaced.get(name) {
            Some(content) => &written.read(name)? == content,
            None => written_data == data,
        };
        if name != written_name || !kept {
            return Err(format!("{name} doesn't read back as written"));
        }
    }
    for sheet in sheets {
        let targets: HashSet<(i32, i32)> = sheet.writes.iter().map(|w| (w.row, w.column)).collect();
        let rows = sheet.scan.row_numbers();
        let before = sheet::masked(&sheet.content, &targets, &rows)?;
        let after = sheet::masked(&replaced[&sheet.part], &targets, &rows)?;
        if before != after {
            return Err(format!("{} changed outside the written cells", sheet.part));
        }
    }
    Ok(())
}
