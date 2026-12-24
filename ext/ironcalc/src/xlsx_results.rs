use crate::xlsx_refusals::Area;
use crate::xlsx_sheet::{column_number, replace_numbered, row_number};
use crate::xml::{elements, replace_children, replace_elements, Element, Result};

/// The XML of a sheet without the stored results of its formulas, so that a
/// program calculates them when it opens the file. Those of a data table stay,
/// as few programs can calculate one.
pub(crate) fn without_results(xml: &str) -> Result<String> {
    replace_children(xml, |element| match element.name() {
        "sheetData" if !element.content.is_empty() => {
            Ok(Some(element.with_content(&rows(element.content)?)))
        }
        _ => Ok(None),
    })
}

fn rows(sheet_data: &str) -> Result<String> {
    let mut arrays: Vec<Area> = Vec::new();
    replace_numbered(sheet_data, "row", row_number, |row, number| {
        if row.content.is_empty() {
            return Ok(None);
        }
        // Comparing every cell with thousands of them takes long.
        arrays.retain(|area| area.last_row() >= number);
        let column = |cell: &Element, before| column_number(cell, number, before);
        let cells = replace_numbered(row.content, "c", column, |cell, column| {
            let is_filled = arrays.iter().any(|area| area.contains((number, column)));
            let content = elements(cell.content)?;
            let formula = content.iter().find(|element| element.name() == "f");
            arrays.extend(formula.and_then(array_area));
            match new_value(formula, is_filled) {
                Some(value) if content.iter().any(is_value) => {
                    with_new_value(cell, &value).map(Some)
                }
                _ => Ok(None),
            }
        })?;
        Ok(Some(row.with_content(&cells)))
    })
}

fn array_area(formula: &Element) -> Option<Area> {
    let is_array = formula.attribute("t").as_deref() == Some("array");
    Area::parse(&formula.attribute("ref")?).filter(|_| is_array)
}

fn is_value(element: &Element) -> bool {
    element.name() == "v" || element.name() == "is"
}

fn with_new_value(cell: &Element, value: &str) -> Result<String> {
    let content = replace_elements(cell.content, |element| {
        Ok(is_value(element).then(|| value.to_string()))
    })?;
    // With `t="str"`, Euro-Office and ONLYOFFICE keep an empty text.
    let tag = cell.without(&["t", "vm"]);
    Ok(format!("<{tag}>{content}</{}c>", cell.prefix()))
}

/// What the value of a cell becomes, unless it isn't a result. `is_filled` is
/// whether the array formula of another cell fills it.
fn new_value(formula: Option<&Element>, is_filled: bool) -> Option<String> {
    let kind = formula.and_then(|formula| formula.attribute("t"));
    match formula {
        Some(_) if kind.as_deref() == Some("dataTable") => None,
        // A shared formula can leave out its text, and so can a filled cell.
        Some(formula) if formula.content.is_empty() && kind.is_none() && !is_filled => None,
        // The engine prints a message for each formula without a `<v>`.
        Some(formula) => Some(format!("<{0}v></{0}v>", formula.prefix())),
        // Excel may not accept an empty `<v>` in a cell without a formula.
        None => is_filled.then(String::new),
    }
}
