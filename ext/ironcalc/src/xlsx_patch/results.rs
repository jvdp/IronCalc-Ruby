use std::collections::{BTreeMap, BTreeSet, HashMap};

use xlsx::base::expressions::parser::{new_parser_english, Node, Parser};
use xlsx::base::expressions::types::CellReferenceRC;
use xlsx::base::types::{Cell, FormulaValue, SpillValue};
use xlsx::base::Model as CoreModel;

use super::sheet::{contains, Area, Position, SheetXml, Value};
use super::xml;

/// Functions whose result changes without a change to the workbook.
const VOLATILE: [&str; 5] = ["TODAY", "NOW", "RAND", "RANDBETWEEN", "_xlfn.RANDARRAY"];

/// Functions that read cells their arguments don't name.
const DYNAMIC: [&str; 2] = ["OFFSET", "INDIRECT"];

/// The errors a `<c t="e">` can hold.
const FILE_ERRORS: [&str; 8] = [
    "#NULL!",
    "#DIV/0!",
    "#VALUE!",
    "#REF!",
    "#NAME?",
    "#NUM!",
    "#N/A",
    "#GETTING_DATA",
];

/// The engine's relative tolerance when it compares its results with Excel's.
const EPSILON: f64 = 5e-8;

/// Why a result isn't written. Each covers the cells it starts from and every
/// cell that depends on one.
/// A cell is listed under the first one that covers it.
const REASONS: [&str; 4] = [
    "a result IronCalc and the file disagree on",
    "an implicit intersection inside SUMPRODUCT",
    "a volatile function (TODAY, NOW, RAND, ...)",
    "an array formula whose range changes, or an error xlsx can't hold",
];

/// One end of a reference on one axis: absolute, or relative to the cell.
#[derive(Clone, Copy)]
struct Coordinate {
    absolute: bool,
    value: i32,
}

impl Coordinate {
    fn at(self, origin: i32) -> i32 {
        self.value + if self.absolute { 0 } else { origin }
    }
}

struct Reference {
    sheet: usize,
    rows: [Coordinate; 2],
    columns: [Coordinate; 2],
}

impl Reference {
    fn from_node(node: &Node) -> Option<Reference> {
        let at = |absolute: &bool, value: &i32| Coordinate {
            absolute: *absolute,
            value: *value,
        };
        match node {
            Node::ReferenceKind {
                sheet_index,
                absolute_row,
                absolute_column,
                row,
                column,
                ..
            } => Some(Reference {
                sheet: *sheet_index as usize,
                rows: [at(absolute_row, row); 2],
                columns: [at(absolute_column, column); 2],
            }),
            Node::RangeKind {
                sheet_index,
                absolute_row1,
                absolute_column1,
                row1,
                column1,
                absolute_row2,
                absolute_column2,
                row2,
                column2,
                ..
            } => Some(Reference {
                sheet: *sheet_index as usize,
                rows: [at(absolute_row1, row1), at(absolute_row2, row2)],
                columns: [at(absolute_column1, column1), at(absolute_column2, column2)],
            }),
            _ => None,
        }
    }

    fn area(&self, (row, column): Position) -> Area {
        let [r1, r2] = self.rows.map(|r| r.at(row));
        let [c1, c2] = self.columns.map(|c| c.at(column));
        (r1.min(r2), c1.min(c2), r1.max(r2), c1.max(c2))
    }

    /// Equal shapes cover areas of equal size from any one cell.
    fn shape(&self) -> [(i32, i32); 2] {
        [self.rows, self.columns].map(|[from, to]| {
            (
                to.value - from.value,
                i32::from(to.absolute) - i32::from(from.absolute),
            )
        })
    }
}

/// What a formula reads, and what can make its result unfit to write.
#[derive(Default)]
struct Formula {
    references: Vec<Reference>,
    /// Which cells it reads isn't known, so it counts as reading all of them.
    reads_anything: bool,
    volatile: bool,
    /// The parse tree has an implicit intersection inside SUMPRODUCT, where
    /// Excel evaluates arrays. The importer inserts one wherever a function
    /// takes a scalar and gets a range, also inside SUMPRODUCT, and the tree
    /// doesn't say which were inserted.
    intersects_in_sumproduct: bool,
}

impl Formula {
    fn read(&mut self, node: &Node, in_sumproduct: bool, names: &mut Parser) {
        match node {
            Node::ReferenceKind { .. } | Node::RangeKind { .. } => {
                self.references.extend(Reference::from_node(node));
            }
            Node::DefinedNameKind((_, _, formula)) => {
                let origin = CellReferenceRC {
                    sheet: String::new(),
                    row: 1,
                    column: 1,
                };
                let formula = formula.strip_prefix('=').unwrap_or(formula);
                match Reference::from_node(&names.parse(formula, &origin)) {
                    // The engine reads a relative name as if from A1.
                    Some(Reference {
                        sheet,
                        rows,
                        columns,
                    }) => {
                        let fixed = |c: Coordinate| Coordinate {
                            absolute: true,
                            value: c.at(1),
                        };
                        self.references.push(Reference {
                            sheet,
                            rows: rows.map(fixed),
                            columns: columns.map(fixed),
                        });
                    }
                    None => self.reads_anything = true,
                }
            }
            Node::FunctionKind { kind, args } => {
                let name = kind.to_xlsx_string();
                self.volatile |= VOLATILE.contains(&name.as_str());
                self.reads_anything |= DYNAMIC.contains(&name.as_str());
                if let ("SUMIF" | "AVERAGEIF", [range, _, values]) = (name.as_str(), &args[..]) {
                    // Ranges of different sizes are read past their ends.
                    let shape = |node| Reference::from_node(node).map(|r| r.shape());
                    self.reads_anything |= shape(range).is_none() || shape(range) != shape(values);
                }
                let in_sumproduct = in_sumproduct || name == "SUMPRODUCT";
                for arg in args {
                    self.read(arg, in_sumproduct, names);
                }
            }
            Node::ImplicitIntersection { child, .. } => {
                self.intersects_in_sumproduct |= in_sumproduct;
                self.read(child, in_sumproduct, names);
            }
            Node::OpRangeKind { left, right } => {
                self.reads_anything = true;
                self.read(left, in_sumproduct, names);
                self.read(right, in_sumproduct, names);
            }
            Node::OpConcatenateKind { left, right }
            | Node::OpSumKind { left, right, .. }
            | Node::OpProductKind { left, right, .. }
            | Node::OpPowerKind { left, right }
            | Node::CompareKind { left, right, .. } => {
                self.read(left, in_sumproduct, names);
                self.read(right, in_sumproduct, names);
            }
            Node::SpillRangeOperator { child }
            | Node::UnaryKind { right: child, .. }
            | Node::LambdaDefKind { body: child, .. } => self.read(child, in_sumproduct, names),
            Node::LambdaCallKind { lambda, args } => {
                self.read(lambda, in_sumproduct, names);
                for arg in args {
                    self.read(arg, in_sumproduct, names);
                }
            }
            Node::NamedFunctionKind { id, args, .. } => {
                // Without an id it is a defined name's LAMBDA.
                self.reads_anything |= id.is_none();
                for arg in args {
                    self.read(arg, in_sumproduct, names);
                }
            }
            _ => {}
        }
    }
}

/// A set of cells that can tell whether it touches an area.
#[derive(Default)]
struct Cells(BTreeMap<(usize, i32), BTreeSet<i32>>);

impl Cells {
    fn insert(&mut self, sheet: usize, (row, column): Position) {
        self.0.entry((sheet, column)).or_default().insert(row);
    }

    fn contains(&self, sheet: usize, (row, column): Position) -> bool {
        self.0
            .get(&(sheet, column))
            .is_some_and(|rows| rows.contains(&row))
    }

    fn touches(&self, sheet: usize, (r1, c1, r2, c2): Area) -> bool {
        self.0
            .range((sheet, c1)..=(sheet, c2))
            .any(|(_, rows)| rows.range(r1..=r2).next().is_some())
    }

    /// Adds a cell, and with a cell of an array formula its whole range.
    fn insert_result(&mut self, index: usize, sheet: &SheetXml, position: Position) {
        self.insert(index, position);
        for area in sheet.arrays.values().filter(|a| contains(a, position)) {
            let rows = sheet.results.range((area.0, area.1)..=(area.2, area.3));
            for (&cell, _) in rows.filter(|(&cell, _)| contains(area, cell)) {
                self.insert(index, cell);
            }
        }
    }
}

/// The engine's result in a formula or spill cell.
fn result(cell: &Cell) -> Option<Value> {
    let formula_value = |v: &FormulaValue| match v {
        FormulaValue::Unevaluated => None,
        FormulaValue::Boolean(b) => Some(Value::Bool(*b)),
        FormulaValue::Number(n) => Some(Value::Number(*n)),
        FormulaValue::Text(t) => Some(Value::Text(t.clone())),
        FormulaValue::Error { ei, .. } => Some(Value::Error(ei.to_string())),
    };
    match cell {
        Cell::CellFormula { v, .. } | Cell::ArrayFormula { v, .. } => formula_value(v),
        Cell::SpillCell { v, .. } => Some(match v {
            SpillValue::Boolean(b) => Value::Bool(*b),
            SpillValue::Number(n) => Value::Number(*n),
            SpillValue::Text(t) => Value::Text(t.clone()),
            SpillValue::Error(e) => Value::Error(e.to_string()),
        }),
        _ => None,
    }
}

fn same(cached: Option<&Value>, engine: Option<&Value>) -> bool {
    match (cached, engine) {
        (Some(Value::Number(x)), Some(Value::Number(y))) => {
            let norm = (x * x + y * y).sqrt();
            let difference = (x - y).abs();
            norm == 0.0 || difference < EPSILON || difference / norm < EPSILON
        }
        (Some(a), Some(b)) => a == b,
        // An empty `t="str"` result is how a file stores "" and a blank alike.
        (Some(Value::Text(text)), None) => text.is_empty(),
        _ => false,
    }
}

fn reference(name: &str, (row, column): Position) -> String {
    format!(
        "{}!{}",
        xlsx::base::expressions::utils::quote_name(name),
        xml::cell_name(row, column)
    )
}

/// The formula cells of the file and which of their results can't be trusted,
/// found by comparing the engine's results with the cached ones before any
/// change.
pub(crate) struct Trust {
    formulas: HashMap<(usize, i32), Formula>,
    /// Sheet, position and formula of each formula cell, in order.
    cells: Vec<(usize, Position, i32)>,
    /// The cells each of the first three `REASONS` covers.
    untrusted: [Cells; 3],
}

impl Trust {
    /// `model` is evaluated and has no changes yet.
    pub(crate) fn new(model: &CoreModel, sheets: &[SheetXml]) -> Trust {
        let names = sheets.iter().map(|sheet| sheet.name.clone()).collect();
        let mut names = new_parser_english(names, Vec::new(), HashMap::new());
        let mut trust = Trust {
            formulas: HashMap::new(),
            cells: Vec::new(),
            untrusted: Default::default(),
        };
        let [mut volatile, mut disagrees, mut intersects] = <[Cells; 3]>::default();
        for (index, sheet) in sheets.iter().enumerate() {
            let worksheet = &model.workbook.worksheets[index];
            for &position in sheet.results.keys() {
                let cell = worksheet.cell(position.0, position.1);
                let Some(id) = cell.as_deref().and_then(Cell::get_formula) else {
                    continue;
                };
                let formula = trust.formulas.entry((index, id)).or_insert_with(|| {
                    let mut formula = Formula::default();
                    let parsed = model.parsed_formulas.get(index);
                    match parsed.and_then(|formulas| formulas.get(id as usize)) {
                        Some((node, _)) => formula.read(node, false, &mut names),
                        None => formula.reads_anything = true,
                    }
                    formula
                });
                if formula.volatile {
                    volatile.insert_result(index, sheet, position);
                }
                if formula.intersects_in_sumproduct {
                    intersects.insert_result(index, sheet, position);
                }
                trust.cells.push((index, position, id));
            }
        }
        trust.spread(&mut volatile, sheets);
        for (index, sheet) in sheets.iter().enumerate() {
            let worksheet = &model.workbook.worksheets[index];
            for (&position, cached) in &sheet.results {
                let cell = worksheet.cell(position.0, position.1);
                // A cell that depends on a volatile one can differ because of it.
                if !same(cached.as_ref(), cell.as_deref().and_then(result).as_ref())
                    && !volatile.contains(index, position)
                {
                    disagrees.insert_result(index, sheet, position);
                }
            }
        }
        trust.spread(&mut disagrees, sheets);
        trust.spread(&mut intersects, sheets);
        trust.untrusted = [disagrees, intersects, volatile];
        trust
    }

    /// Adds every cell that depends on one in `cells`. Sweeps alternate in
    /// direction, so a long chain of cells down or up a sheet takes one.
    fn spread(&self, cells: &mut Cells, sheets: &[SheetXml]) {
        if cells.0.is_empty() {
            return;
        }
        let mut visit = |&(sheet, position, id): &(usize, Position, i32)| {
            let formula = &self.formulas[&(sheet, id)];
            let reached = !cells.contains(sheet, position)
                && (formula.reads_anything
                    || formula
                        .references
                        .iter()
                        .any(|r| cells.touches(r.sheet, r.area(position))));
            if reached {
                cells.insert_result(sheet, &sheets[sheet], position);
            }
            reached
        };
        loop {
            let down = self.cells.iter().filter(|cell| visit(cell)).count();
            let up = self.cells.iter().rev().filter(|cell| visit(cell)).count();
            if down + up == 0 {
                return;
            }
        }
    }

    /// The results that differ from the cached ones and can be written, by
    /// sheet, and a warning for each reason that others can't be.
    pub(crate) fn changed(
        &self,
        model: &CoreModel,
        sheets: &[SheetXml],
    ) -> (Vec<Vec<(Position, Value)>>, Vec<String>) {
        let mut differing = Vec::new();
        let mut unwritable = Cells::default();
        for (index, sheet) in sheets.iter().enumerate() {
            let worksheet = &model.workbook.worksheets[index];
            for (&anchor, area) in &sheet.arrays {
                let size = (area.3 - area.1 + 1, area.2 - area.0 + 1);
                let cell = worksheet.cell(anchor.0, anchor.1);
                if matches!(cell.as_deref(), Some(Cell::ArrayFormula { r, .. }) if *r != size) {
                    unwritable.insert_result(index, sheet, anchor);
                }
            }
            for (&position, cached) in &sheet.results {
                let cell = worksheet.cell(position.0, position.1);
                let value = cell.as_deref().and_then(result);
                // The engine can miss that an intersecting cell's result changes.
                let intersects = self.untrusted[1].contains(index, position);
                if same(cached.as_ref(), value.as_ref()) && !intersects {
                    continue;
                }
                if matches!(&value, Some(Value::Error(e)) if !FILE_ERRORS.contains(&e.as_str())) {
                    unwritable.insert_result(index, sheet, position);
                }
                differing.push((index, position, value));
            }
        }
        self.spread(&mut unwritable, sheets);

        let [disagrees, intersects, volatile] = &self.untrusted;
        let reasons = [disagrees, intersects, volatile, &unwritable];
        let mut changed: Vec<Vec<_>> = sheets.iter().map(|_| Vec::new()).collect();
        let mut kept: BTreeMap<usize, Vec<String>> = BTreeMap::new();
        for (index, position, value) in differing {
            match reasons
                .iter()
                .position(|cells| cells.contains(index, position))
            {
                Some(reason) => {
                    let at = reference(&sheets[index].name, position);
                    kept.entry(reason).or_default().push(at);
                }
                // No value: a constant was written over the formula, which is refused.
                None => changed[index].extend(value.map(|value| (position, value))),
            }
        }
        let warnings = kept.into_iter().map(|(reason, cells)| {
            let more = match cells.len() {
                1 => String::new(),
                n => format!(" ({n} cells in all)"),
            };
            format!(
                "formula results not written: {}{more} is or depends on {}",
                cells[0], REASONS[reason]
            )
        });
        (changed, warnings.collect())
    }
}
