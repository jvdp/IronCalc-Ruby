use std::ops::Range;

use crate::xlsx_sheet::{area, cell_position, row_number, Area, Result};
use crate::xml::{Edit, Tags};

/// The XML of a sheet without the stored results of its formulas, so that a
/// program calculates them when it opens the file. Those of a data table stay,
/// as few programs can calculate one.
pub(crate) fn without_results(xml: &str) -> Result<String> {
    let mut edit = Edit::new(xml);
    let mut arrays: Vec<Area> = Vec::new();
    let mut at = (0, 0);
    let mut cell = None;
    let mut is_result = false;
    let mut empty = String::new();
    let mut value = 0..0;
    for tag in Tags::new(xml) {
        let tag = tag?;
        let Range { start, end } = tag.range;
        match (tag.name(), tag.is_end) {
            ("row", false) => {
                at = (
                    row_number(&tag, at.0).ok_or("its rows aren't numbered in order")?,
                    0,
                );
            }
            ("c", false) => {
                at = cell_position(&tag, at).ok_or("its cells aren't numbered in order")?;
                is_result = arrays.iter().any(|area| area.contains(at));
                value = 0..0;
                empty.clear();
                cell = Some(tag);
            }
            ("f", false) => {
                let kind = tag.attribute("t").unwrap_or_default();
                is_result = kind != "dataTable";
                // Some programs keep an empty text as the result.
                empty = format!("<{0}v></{0}v>", tag.prefix);
                arrays.extend(area(&tag).filter(|_| kind == "array"));
            }
            ("v", false) => value = start..end,
            ("v", true) => value.end = end,
            ("c", true) if is_result && !value.is_empty() => {
                if let Some(cell) = &cell {
                    edit.replace(&cell.range, &format!("<{}>", cell.without(&["t", "vm"])));
                    edit.replace(&value, &empty);
                }
            }
            _ => {}
        }
    }
    Ok(edit.finish()?)
}
