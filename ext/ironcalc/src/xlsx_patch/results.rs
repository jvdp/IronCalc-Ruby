use xlsx::base::expressions::token::Error;
use xlsx::base::types::{Cell, FormulaValue, SpillValue, Workbook};

/// The most text a cell can hold, in UTF-16 code units.
const MAX_TEXT: usize = 32_767;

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

pub(crate) fn is_too_long(value: &Value) -> bool {
    matches!(value, Value::Text(text) if text.encode_utf16().count() > MAX_TEXT)
}
