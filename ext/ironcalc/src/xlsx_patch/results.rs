use std::collections::{HashMap, HashSet};

use xlsx::base::expressions::parser::Node;
use xlsx::base::types::{Cell, FormulaValue, SpillValue};
use xlsx::base::Model as CoreModel;

use super::sheet::{Area, Position, Value};
use super::xml;

pub(crate) const NOT_WRITTEN: &str = "formula results not written: ";

const VOLATILE: [&str; 6] = ["TODAY", "NOW", "RAND", "RANDBETWEEN", "OFFSET", "INDIRECT"];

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

/// A worksheet's formula results as the file caches them.
pub(crate) struct Cache {
    pub(crate) name: String,
    /// Formula cells and the cells of array formula ranges; None where the
    /// file has no result.
    pub(crate) values: HashMap<Position, Option<Value>>,
    /// Array formula anchors and their ranges.
    pub(crate) arrays: HashMap<Position, Area>,
    /// Cells the file has no value for, though the engine reads 0.
    pub(crate) valueless: HashSet<Position>,
}

#[derive(Default)]
struct Traits {
    volatile: bool,
    /// The parse tree has an implicit intersection inside SUMPRODUCT, where
    /// Excel evaluates arrays. The importer inserts one wherever a function
    /// takes a scalar and gets a range, also inside SUMPRODUCT, and the tree
    /// doesn't say which were inserted.
    intersects_in_sumproduct: bool,
}

fn traits(node: &Node, in_sumproduct: bool, traits: &mut Traits) {
    match node {
        Node::FunctionKind { kind, args } => {
            let name = kind.to_xlsx_string();
            traits.volatile |= VOLATILE.contains(&name.as_str());
            let in_sumproduct = in_sumproduct || name == "SUMPRODUCT";
            args.iter()
                .for_each(|arg| self::traits(arg, in_sumproduct, traits));
        }
        Node::ImplicitIntersection { child, .. } => {
            traits.intersects_in_sumproduct |= in_sumproduct;
            self::traits(child, in_sumproduct, traits);
        }
        Node::SpillRangeOperator { child } => self::traits(child, in_sumproduct, traits),
        Node::OpRangeKind { left, right }
        | Node::OpConcatenateKind { left, right }
        | Node::OpSumKind { left, right, .. }
        | Node::OpProductKind { left, right, .. }
        | Node::OpPowerKind { left, right }
        | Node::CompareKind { left, right, .. } => {
            self::traits(left, in_sumproduct, traits);
            self::traits(right, in_sumproduct, traits);
        }
        Node::UnaryKind { right, .. } => self::traits(right, in_sumproduct, traits),
        Node::LambdaDefKind { body, .. } => self::traits(body, in_sumproduct, traits),
        Node::LambdaCallKind { lambda, args } => {
            self::traits(lambda, in_sumproduct, traits);
            args.iter()
                .for_each(|arg| self::traits(arg, in_sumproduct, traits));
        }
        Node::NamedFunctionKind { args, .. } => {
            args.iter()
                .for_each(|arg| self::traits(arg, in_sumproduct, traits));
        }
        _ => {}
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

/// Why no results can be written for this file, if the engine disagrees with
/// it before any change: a result that differs from the cached one, a cell
/// with no cached result, or an implicit intersection inside SUMPRODUCT.
/// Volatile cells are left out. Run on the evaluated, untouched model.
pub(crate) fn precheck(model: &CoreModel, caches: &[Cache]) -> Option<String> {
    let mut memo: HashMap<(usize, i32), Traits> = HashMap::new();
    let mut problems: Vec<String> = Vec::new();
    for (index, cache) in caches.iter().enumerate() {
        let worksheet = &model.workbook.worksheets[index];
        let mut positions: Vec<&Position> = cache.values.keys().collect();
        positions.sort_unstable();
        for &position in positions {
            let cell = worksheet.cell(position.0, position.1);
            let cell = cell.as_deref();
            let traits = cell.and_then(Cell::get_formula).map(|formula| {
                memo.entry((index, formula)).or_insert_with(|| {
                    let mut found = Traits::default();
                    if let Some((node, _)) = model
                        .parsed_formulas
                        .get(index)
                        .and_then(|formulas| formulas.get(formula as usize))
                    {
                        self::traits(node, false, &mut found);
                    }
                    found
                })
            });
            let at = reference(&cache.name, position);
            if traits.as_ref().is_some_and(|t| t.intersects_in_sumproduct) {
                problems.push(format!(
                    "{at} has an implicit intersection inside SUMPRODUCT"
                ));
                continue;
            }
            if traits.as_ref().is_some_and(|t| t.volatile) {
                continue;
            }
            let cached = &cache.values[&position];
            if cached.is_none() {
                problems.push(format!("{at} has no cached result"));
            } else if !same(cached.as_ref(), cell.and_then(result).as_ref()) {
                problems.push(format!("{at} differs from the file"));
            }
        }
    }
    let first = problems.first()?;
    Some(match problems.len() {
        1 => format!("{NOT_WRITTEN}{first}"),
        n => format!("{NOT_WRITTEN}{first} ({n} cells in all)"),
    })
}

/// The formula cells whose result differs from the cached one, with the new
/// result, by sheet; or why they can't be written.
pub(crate) fn changed(
    model: &CoreModel,
    caches: &[Cache],
) -> Result<Vec<Vec<(Position, Value)>>, String> {
    let mut changed = Vec::with_capacity(caches.len());
    for (index, cache) in caches.iter().enumerate() {
        let worksheet = &model.workbook.worksheets[index];
        for (&anchor, area) in &cache.arrays {
            let size = (area.3 - area.1 + 1, area.2 - area.0 + 1);
            let spill = worksheet.cell(anchor.0, anchor.1);
            if let Some(Cell::ArrayFormula { r, .. }) = spill.as_deref() {
                if *r != size {
                    let at = reference(&cache.name, anchor);
                    return Err(format!("{NOT_WRITTEN}the spill range of {at} changes"));
                }
            }
        }
        let mut sheet = Vec::new();
        for (&position, cached) in &cache.values {
            let cell = worksheet.cell(position.0, position.1);
            let engine = cell.as_deref().and_then(result);
            if same(cached.as_ref(), engine.as_ref()) {
                continue;
            }
            let at = reference(&cache.name, position);
            match (cell.as_deref(), engine) {
                (Some(Cell::CellFormula { .. } | Cell::ArrayFormula { .. }), Some(value)) => {
                    if let Value::Error(error) = &value {
                        if !FILE_ERRORS.contains(&error.as_str()) {
                            return Err(format!(
                                "{NOT_WRITTEN}{at} evaluates to {error}, which xlsx can't hold"
                            ));
                        }
                    }
                    sheet.push((position, value));
                }
                // A value written over a formula: refused.
                (
                    Some(
                        Cell::NumberCell { .. }
                        | Cell::BooleanCell { .. }
                        | Cell::SharedString { .. }
                        | Cell::EmptyCell { .. },
                    ),
                    _,
                ) if !cache.arrays.values().any(|area| {
                    (area.0..=area.2).contains(&position.0)
                        && (area.1..=area.3).contains(&position.1)
                }) => {}
                _ => {
                    return Err(format!(
                        "{NOT_WRITTEN}{at}, in an array formula's range, changes"
                    ))
                }
            }
        }
        sheet.sort_by_key(|(position, _)| *position);
        changed.push(sheet);
    }
    Ok(changed)
}
