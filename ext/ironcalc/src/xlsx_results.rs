use std::ops::Range;

use crate::xlsx_sheet::{area, cell_position, row_number, Area, Result};
use crate::xml::{Edit, Tag, Tags};

/// The XML of a sheet without the stored results of its formulas, so that a
/// program calculates them when it opens the file. Those of a data table stay,
/// as few programs can calculate one.
pub(crate) fn without_results(xml: &str) -> Result<String> {
    let mut edit = Edit::new(xml);
    let mut arrays: Vec<Area> = Vec::new();
    let mut at = (0, 0);
    let mut cell = Cell::default();
    for tag in Tags::new(xml) {
        let tag = tag?;
        match (tag.name(), tag.is_end) {
            ("row", false) => {
                at = (row_number(&tag, at.0)?, 0);
                // Comparing every cell with thousands of them takes long.
                arrays.retain(|area| *area.rows.end() >= at.0);
            }
            ("c", false) => {
                at = cell_position(&tag, at)?;
                cell = Cell {
                    start: Some(tag),
                    is_filled: arrays.iter().any(|area| area.contains(at)),
                    ..Default::default()
                }
            }
            ("f", false) => {
                if is_kind(&tag, "array") {
                    arrays.extend(area(&tag));
                }
                cell.formula = Some(tag);
            }
            ("f", true) if cell.has_empty_formula(tag.range.start) => cell.formula = None,
            ("v" | "is", false) => cell.value = tag.range,
            ("v" | "is", true) => cell.value.end = tag.range.end,
            ("c", true) if !cell.value.is_empty() => cell.leave_out_result(&mut edit),
            _ => {}
        }
    }
    Ok(edit.finish()?)
}

fn is_kind(formula: &Tag, kind: &str) -> bool {
    formula.attribute("t").as_deref() == Some(kind)
}

#[derive(Default)]
struct Cell<'a> {
    start: Option<Tag<'a>>,
    /// Whether the array formula of another cell fills it.
    is_filled: bool,
    formula: Option<Tag<'a>>,
    /// Where its `<v>` or `<is>` is.
    value: Range<usize>,
}

impl Cell<'_> {
    /// Whether its `<f>` says nothing. A shared formula can leave out its text,
    /// and so can a cell that an array formula fills.
    fn has_empty_formula(&self, end: usize) -> bool {
        let formula = self.formula.as_ref();
        !self.is_filled && formula.is_some_and(|f| end <= f.range.end && f.attribute("t").is_none())
    }

    fn leave_out_result(&self, edit: &mut Edit) {
        if let (Some(start), Some(new_value)) = (&self.start, self.new_value()) {
            // With `t="str"`, Euro-Office and ONLYOFFICE keep an empty text.
            edit.replace(&start.range, &format!("<{}>", start.without(&["t", "vm"])));
            edit.replace(&self.value, &new_value);
        }
    }

    /// What its value becomes, unless that stays as it is.
    fn new_value(&self) -> Option<String> {
        match &self.formula {
            Some(formula) if is_kind(formula, "dataTable") => None,
            // The engine prints a message for each formula without a `<v>`.
            Some(formula) => Some(format!("<{0}v></{0}v>", formula.prefix)),
            // Excel may not accept an empty `<v>` in a cell without a formula.
            None if self.is_filled => Some(String::new()),
            None => None,
        }
    }
}
