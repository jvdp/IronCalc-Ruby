use crate::xlsx_refusals::Area;
use crate::xlsx_sheet::{column_number, row_number};
use crate::xml::{elements, replace_elements, Element, Result};

/// The XML of a sheet without the stored results of its formulas, so that a
/// program calculates them when it opens the file. Those of a data table stay,
/// as few programs can calculate one.
pub(crate) fn without_results(xml: &str) -> Result<String> {
    replace_elements(xml, |worksheet| {
        let content = replace_elements(worksheet.content, |element| match element.name() {
            "sheetData" if !element.content.is_empty() => {
                Ok(Some(element.with_content(&rows(element.content)?)))
            }
            _ => Ok(None),
        })?;
        Ok(Some(worksheet.with_content(&content)))
    })
}

fn rows(sheet_data: &str) -> Result<String> {
    let mut arrays: Vec<Area> = Vec::new();
    let mut number = 0;
    replace_elements(sheet_data, |row| {
        if row.name() != "row" || row.content.is_empty() {
            return Ok(None);
        }
        number = row_number(row, number)?;
        // Comparing every cell with thousands of them takes long.
        arrays.retain(|area| area.last_row() >= number);
        let mut column = 0;
        let cells = replace_elements(row.content, |cell| {
            if cell.name() != "c" {
                return Ok(None);
            }
            column = column_number(cell, number, column)?;
            let is_filled = arrays.iter().any(|area| area.contains((number, column)));
            let content = elements(cell.content)?;
            let formula = content.iter().find(|element| element.name() == "f");
            arrays.extend(formula.and_then(array_area));
            let is_value = |element: &Element| element.name() == "v" || element.name() == "is";
            match new_value(formula, is_filled) {
                Some(value) if content.iter().any(is_value) => {
                    let content = replace_elements(cell.content, |element| {
                        Ok(is_value(element).then(|| value.clone()))
                    })?;
                    // With `t="str"`, Euro-Office and ONLYOFFICE keep an empty text.
                    let tag = cell.without(&["t", "vm"]);
                    Ok(Some(format!("<{tag}>{content}</{}c>", cell.prefix())))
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
