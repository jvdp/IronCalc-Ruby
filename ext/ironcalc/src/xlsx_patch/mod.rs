use std::cell::{Cell as StdCell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use magnus::value::{Lazy, ReprValue};
use magnus::{prelude::*, Error, ExceptionClass, RArray, RString, Ruby, Value};

use xlsx::base::expressions::types::Area;
use xlsx::base::expressions::utils::{parse_reference_a1, quote_name};
use xlsx::base::types::{Cell, Workbook};
use xlsx::base::Model as CoreModel;
use xlsx::import;

use crate::error::{workbook_error, IRONCALC_ERROR};
use crate::language;
use crate::model::{from_ruby, Model};
use crate::package;

mod parts;
mod results;
mod sheet;
mod trust;

use results::{value, At, Value as CellValue};
use sheet::{cell_name, Write};
use trust::Trust;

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

fn is_spill(cell: &Cell) -> bool {
    matches!(cell, Cell::SpillCell { .. })
}

#[magnus::wrap(class = "IronCalc::XlsxPatch", free_immediately, size)]
pub struct XlsxPatch {
    model: Model,
    bytes: Vec<u8>,
    /// The part of each worksheet.
    parts: Vec<String>,
    /// The workbook as the file has it, with the cached results: loading it
    /// into a model already overwrites some.
    file: Workbook,
    trust: Trust,
    unsupported_settings: Vec<&'static str>,
    touched: RefCell<BTreeSet<At>>,
    evaluated: StdCell<bool>,
}

#[derive(Default)]
struct Plan {
    refusals: Vec<String>,
    warnings: Vec<String>,
    parts: HashMap<String, Vec<u8>>,
}

impl XlsxPatch {
    pub fn new(
        bytes: RString,
        locale: String,
        tz: String,
        language_id: String,
    ) -> Result<Self, Error> {
        let bytes = unsafe { bytes.as_slice() }.to_vec();
        let problems = package::problems(&bytes).map_err(workbook_error)?;
        if let Some(problem) = problems.into_iter().next() {
            return Err(workbook_error(problem));
        }
        let file =
            import::load_from_xlsx_bytes(&bytes, "", &locale, &tz).map_err(workbook_error)?;
        let worksheets = package::worksheets(&bytes).map_err(workbook_error)?;
        let names = worksheets.iter().map(|(name, _)| name);
        if !names.eq(file.worksheets.iter().map(|w| &w.name)) {
            return Err(workbook_error(
                "the worksheets in the package don't match the ones the engine loaded",
            ));
        }
        let mut lost = Vec::new();
        for (sheet, (worksheet, (_, part))) in file.worksheets.iter().zip(&worksheets).enumerate() {
            let merged = &worksheet.merged_cells;
            if !merged.is_empty() {
                let found = package::read(&bytes, part)
                    .and_then(|part| sheet::covered_formulas(&part, merged))
                    .map_err(workbook_error)?;
                lost.extend(found.into_iter().map(|(row, column)| (sheet, row, column)));
            }
        }
        let unsupported_settings = package::read(&bytes, "xl/workbook.xml")
            .and_then(|workbook| parts::unsupported_settings(&workbook))
            .map_err(workbook_error)?;
        let mut model = CoreModel::from_workbook(file.clone(), language(&language_id)?)
            .map_err(workbook_error)?;
        model.evaluate();
        Ok(XlsxPatch {
            trust: Trust::new(&file, &model, lost),
            unsupported_settings,
            model: Model::new(model),
            bytes,
            parts: worksheets.into_iter().map(|(_, part)| part).collect(),
            file,
            touched: Default::default(),
            evaluated: StdCell::new(true),
        })
    }

    // Writes ----------------------------------------------------------------

    fn touch(&self, sheet: u32, row: i32, column: i32) {
        let at = (sheet as usize, row, column);
        self.touched.borrow_mut().insert(at);
        self.evaluated.set(false);
    }

    pub fn update_cell_with_number(
        &self,
        sheet: u32,
        row: i32,
        column: i32,
        value: f64,
    ) -> Result<(), Error> {
        self.model
            .update_cell_with_number(sheet, row, column, value)?;
        self.touch(sheet, row, column);
        Ok(())
    }

    pub fn update_cell_with_text(
        &self,
        sheet: u32,
        row: i32,
        column: i32,
        value: String,
    ) -> Result<(), Error> {
        self.model
            .update_cell_with_text(sheet, row, column, value)?;
        self.touch(sheet, row, column);
        Ok(())
    }

    pub fn update_cell_with_bool(
        &self,
        sheet: u32,
        row: i32,
        column: i32,
        value: bool,
    ) -> Result<(), Error> {
        self.model
            .update_cell_with_bool(sheet, row, column, value)?;
        self.touch(sheet, row, column);
        Ok(())
    }

    pub fn range_clear_contents(&self, range: Value) -> Result<(), Error> {
        let area: Area = from_ruby(range)?;
        self.model.range_clear_contents(range)?;
        self.evaluated.set(false);
        // A cell the file doesn't have was touched when it was written.
        let cells = &self.file.worksheets[area.sheet as usize].sheet_data;
        for row in area.row..area.row + area.height {
            let last = area.column + area.width - 1;
            for (column, _) in cells.cells_in_row_between(row, area.column, last) {
                self.touch(area.sheet, row, column);
            }
        }
        Ok(())
    }

    pub fn evaluate(&self) {
        self.model.evaluate();
        self.evaluated.set(true);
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
        if plan.parts.is_empty() {
            return Ok(ruby.str_from_slice(&rb_self.bytes));
        }
        let out = parts::rebuild(&rb_self.bytes, &plan.parts).map_err(workbook_error)?;
        Ok(ruby.str_from_slice(&out))
    }

    fn name(&self, (sheet, row, column): At) -> String {
        let sheet = quote_name(&self.file.worksheets[sheet].name);
        format!("{sheet}!{}", cell_name((row, column)))
    }

    /// Why the new value of a cell can't be saved.
    fn refusals(&self, at: At, now: &CellValue, locked: Option<&Vec<bool>>) -> Vec<&'static str> {
        let (sheet, row, column) = at;
        let worksheet = &self.file.worksheets[sheet];
        let holds_formula = |cell: &Cell| cell.get_formula().is_some();
        let is_covered = worksheet
            .merged_cells
            .iter()
            .any(|m| m.contains(row, column) && (m.row, m.column) != (row, column));
        let style = worksheet.get_style(row, column) as usize;
        let is_header = self.file.tables.values().any(|table| {
            let corners = table.reference.split(':').map(parse_reference_a1);
            let corners: Option<Vec<_>> = corners.collect();
            corners.is_some_and(|c| {
                let (first, last) = (&c[0], &c[c.len() - 1]);
                table.sheet_name == worksheet.name
                    && (first.column..=last.column).contains(&column)
                    && (first.row..first.row + table.header_row_count as i32).contains(&row)
            })
        });
        let reasons = [
            (
                worksheet
                    .cell(row, column)
                    .is_some_and(|c| holds_formula(&c)),
                "holds a formula",
            ),
            (
                locked.is_some_and(|l| l.get(style).copied().unwrap_or(true)),
                "is locked on a protected sheet",
            ),
            (is_covered, "is inside a merged range"),
            (is_header, "is a table's column header"),
            (
                results::is_too_long(now),
                "would hold text longer than 32,767 characters",
            ),
        ];
        let applying = reasons.into_iter().filter(|(applies, _)| *applies);
        applying.map(|(_, reason)| reason).collect()
    }

    /// The parts the changes replace, and the reasons they can't be saved.
    fn plan(&self) -> Result<Plan, String> {
        if !self.evaluated.get() {
            self.evaluate();
        }
        let model = self.model.model.borrow();
        let now = &model.workbook;
        let mut plan = Plan::default();
        let mut writes: BTreeMap<usize, BTreeMap<_, Write>> = BTreeMap::new();
        for &at in self.touched.borrow().iter() {
            let (sheet, row, column) = at;
            // Evaluating spills an array formula over the cell again.
            let spills = |workbook: &Workbook| {
                let cell = workbook.worksheets[sheet].cell(row, column);
                cell.is_some_and(|cell| is_spill(&cell))
            };
            if spills(&self.file) || spills(now) {
                plan.refusals.push(format!(
                    "{} is inside an array formula's range",
                    self.name(at)
                ));
                continue;
            }
            let value = value(now, at);
            // The engine also reads 0 from a typed cell without a value, and
            // false from `true`.
            let ambiguous = [CellValue::Number(0.0), CellValue::Bool(false)].contains(&value);
            // Over a formula even the same value is a change.
            let replaces = self.file.worksheets[sheet]
                .cell(row, column)
                .is_some_and(|cell| cell.get_formula().is_some());
            if ambiguous || replaces || value != results::value(&self.file, at) {
                let style = Some(self.file.worksheets[sheet].get_style(row, column));
                let write = Write { value, style };
                writes
                    .entry(sheet)
                    .or_default()
                    .insert((row, column), write);
            }
        }
        if writes.is_empty() {
            return Ok(plan);
        }
        let edited: Vec<(At, CellValue)> = writes
            .iter()
            .flat_map(|(&sheet, writes)| {
                let cells = writes.iter();
                cells.map(move |(&(row, column), w)| ((sheet, row, column), w.value.clone()))
            })
            .collect();

        let (results, warnings) = match self.unsupported_settings[..] {
            [] => results::changed(&self.file, now, &self.trust, |at| self.name(at)),
            ref settings => {
                let settings = settings.join(" and ");
                let warning = format!("formula results not written: the workbook uses {settings}");
                (Vec::new(), vec![warning])
            }
        };
        plan.warnings = warnings;
        for ((sheet, row, column), value) in results {
            let sheet = writes.entry(sheet).or_default();
            let write = Write { value, style: None };
            sheet.entry((row, column)).or_insert(write);
        }

        let mut locked: HashMap<usize, Vec<bool>> = HashMap::new();
        for (sheet, writes) in writes {
            let part = &self.parts[sheet];
            let patched = sheet::patch(&package::read(&self.bytes, part)?, writes);
            match patched.and_then(|p| parts::check_xml(&p.0).map(|()| p)) {
                Ok((patched, protected)) => {
                    if protected {
                        let styles = package::read(&self.bytes, "xl/styles.xml")?;
                        locked.insert(sheet, parts::locked_styles(&styles)?);
                    }
                    plan.parts.insert(part.clone(), patched);
                }
                Err(problem) => {
                    let name = quote_name(&self.file.worksheets[sheet].name);
                    plan.refusals
                        .push(format!("{name} can't be patched: {problem}"));
                }
            }
        }
        for (at, value) in &edited {
            for reason in self.refusals(*at, value, locked.get(&at.0)) {
                plan.refusals.push(format!("{} {reason}", self.name(*at)));
            }
        }
        let workbook = package::read(&self.bytes, "xl/workbook.xml")?;
        if let Some(workbook) = parts::full_calc_on_load(&workbook)? {
            if let Err(problem) = parts::check_xml(&workbook) {
                let refusal = format!("the workbook part can't be patched: {problem}");
                plan.refusals.push(refusal);
            }
            plan.parts.insert("xl/workbook.xml".to_string(), workbook);
        }
        Ok(plan)
    }
}
