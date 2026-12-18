use std::collections::BTreeMap;

use xlsx::base::expressions::token::Error;
use xlsx::base::types::{Cell, FormulaValue, SpillValue, Workbook};

use super::trust::Trust;

/// The engine's relative tolerance when it compares its results with Excel's.
const EPSILON: f64 = 5e-8;

/// Why a result isn't written. A cell is listed under the first that covers it.
const REASONS: [&str; 4] = [
    "a result IronCalc and the file disagree on",
    "a SUMPRODUCT that IronCalc can calculate differently from Excel",
    "a volatile function (TODAY, NOW, RAND, ...)",
    "an array formula whose range changes, or an error xlsx can't hold",
];

/// Sheet, row and column.
pub(crate) type At = (usize, i32, i32);

/// A cell's value, or the result of its formula.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Value {
    Blank,
    Number(f64),
    Bool(bool),
    Text(String),
    Error(Error),
}

pub(crate) fn value(workbook: &Workbook, (sheet, row, column): At) -> Value {
    let Some(cell) = workbook.worksheets[sheet].cell(row, column) else {
        return Value::Blank;
    };
    match cell.into_owned() {
        Cell::EmptyCell { .. } => Value::Blank,
        Cell::NumberCell { v, .. } => Value::Number(v),
        Cell::BooleanCell { v, .. } => Value::Bool(v),
        Cell::ErrorCell { ei, .. } => Value::Error(ei),
        Cell::SharedString { si, .. } => {
            let text = workbook.shared_strings.get(si as usize);
            Value::Text(text.cloned().unwrap_or_default())
        }
        Cell::CellFormula { v, .. } | Cell::ArrayFormula { v, .. } => match v {
            FormulaValue::Unevaluated => Value::Blank,
            FormulaValue::Boolean(b) => Value::Bool(b),
            FormulaValue::Number(n) => Value::Number(n),
            FormulaValue::Text(t) => Value::Text(t),
            FormulaValue::Error { ei, .. } => Value::Error(ei),
        },
        Cell::SpillCell { v, .. } => match v {
            SpillValue::Boolean(b) => Value::Bool(b),
            SpillValue::Number(n) => Value::Number(n),
            SpillValue::Text(t) => Value::Text(t),
            SpillValue::Error(e) => Value::Error(e),
        },
    }
}

/// Whether a result in the file agrees with the engine's.
pub(crate) fn same(file: &Value, engine: &Value) -> bool {
    match (file, engine) {
        (Value::Number(x), Value::Number(y)) => {
            let difference = (x - y).abs();
            difference < EPSILON || difference / x.hypot(*y) < EPSILON
        }
        // Euro-Office drops the spaces around a text result when it saves.
        (Value::Text(a), Value::Text(b)) => a.trim() == b.trim(),
        // An empty `t="str"` result is how a file stores "" and a blank alike.
        (Value::Text(text), Value::Blank) => text.is_empty(),
        _ => file == engine,
    }
}

/// Each formula and spill cell, with the cell that holds its formula.
pub(crate) fn result_cells(workbook: &Workbook) -> impl Iterator<Item = (At, At)> + '_ {
    let sheets = workbook.worksheets.iter().enumerate();
    sheets.flat_map(|(sheet, worksheet)| {
        let cells = worksheet.sheet_data.cells();
        cells.filter_map(move |(row, column, cell)| {
            let (r, c) = match &*cell {
                Cell::SpillCell { a, .. } => *a,
                cell => cell.get_formula().map(|_| (row, column))?,
            };
            Some(((sheet, row, column), (sheet, r, c)))
        })
    })
}

fn array_size(workbook: &Workbook, (sheet, row, column): At) -> Option<(i32, i32)> {
    match workbook.worksheets[sheet].cell(row, column).as_deref() {
        Some(Cell::ArrayFormula { r, .. }) => Some(*r),
        _ => None,
    }
}

/// The results that differ from the file's and can be written, and a warning
/// for each reason that others may be out of date in the file.
pub(crate) fn changed(
    file: &Workbook,
    now: &Workbook,
    trust: &Trust,
    name: impl Fn(At) -> String,
) -> (Vec<(At, Value)>, Vec<String>) {
    let (mut differing, mut unwritable) = (Vec::new(), Vec::new());
    for (at, anchor) in result_cells(file) {
        let result = value(now, at);
        let resized = array_size(file, anchor) != array_size(now, anchor);
        let differs = !same(&value(file, at), &result);
        use Error::{CALC, CIRC, ERROR, NIMPL, SPILL};
        let is_unstorable = matches!(result, Value::Error(NIMPL | SPILL | CALC | CIRC | ERROR));
        if resized || differs && is_unstorable {
            unwritable.push(anchor);
        }
        // The engine can miss that the result of a suspect cell changes.
        if differs || trust.suspect.contains(at) {
            differing.push((at, result));
        }
    }
    let unwritable = trust.dependents(unwritable);

    let reasons = [
        &trust.disagrees,
        &trust.suspect,
        &trust.volatile,
        &unwritable,
    ];
    let mut changed = Vec::new();
    let mut kept: BTreeMap<usize, Vec<At>> = BTreeMap::new();
    for (at, result) in differing {
        match reasons.iter().position(|cells| cells.contains(at)) {
            Some(reason) => kept.entry(reason).or_default().push(at),
            None => changed.push((at, result)),
        }
    }
    let warnings = kept.into_iter().map(|(reason, cells)| {
        let more = match cells.len() {
            1 => String::new(),
            n => format!(" ({n} cells in all)"),
        };
        format!(
            "formula results not written: {}{more} is or depends on {}",
            name(cells[0]),
            REASONS[reason]
        )
    });
    (changed, warnings.collect())
}
