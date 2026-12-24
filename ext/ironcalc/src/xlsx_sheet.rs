use std::collections::BTreeMap;
use std::mem::take;
use std::ops::RangeInclusive;

use quick_xml::escape::partial_escape;
use serde::Deserialize;
use xlsx::base::expressions::utils::{number_to_column, parse_reference_a1};

use crate::xlsx_refusals::Refusals;
use crate::xml::{elements, replace_children, replace_elements, Element, Result};

#[derive(Deserialize)]
#[serde(
    untagged,
    expecting = "a value must be a number, a String, true, false or nil"
)]
pub(crate) enum Value {
    Blank,
    Bool(bool),
    Number(f64),
    Text(String),
}

/// The values by row and column.
pub(crate) type Values<'a> = BTreeMap<i32, RowValues<'a>>;
type RowValues<'a> = BTreeMap<i32, &'a Value>;
/// A row and a column.
pub(crate) type Position = (i32, i32);

/// The XML of a sheet with these values in it, and why some can't be written.
/// A sheet looks like this:
///
/// ```xml
/// <worksheet>
///   <dimension ref="A1:B1"/>
///   <cols><col min="2" max="3" style="4"/></cols>
///   <sheetData>
///     <row r="1" spans="1:2">
///       <c r="A1" s="4"><v>250</v></c>
///       <c r="B1" t="b"><v>1</v></c>
///     </row>
///   </sheetData>
/// </worksheet>
/// ```
///
/// `r` is the place of a row or cell, `s` the number of its style and `t` the
/// type of the value.
pub(crate) fn write_values(
    xml: &str,
    mut values: Values,
    refusals: Refusals,
) -> Result<(String, Vec<String>)> {
    let mut sheet = Sheet {
        column_styles: Vec::new(),
        refusals,
        problems: Vec::new(),
    };
    let xml = replace_children(xml, |element| match element.name() {
        // It is optional, and new cells can be outside it.
        "dimension" => Ok(Some(String::new())),
        "cols" => {
            sheet.column_styles = column_styles(element)?;
            Ok(None)
        }
        "sheetData" => Ok(Some(sheet.rows(element, take(&mut values))?)),
        _ => Ok(None),
    })?;
    match values.is_empty() {
        true => Ok((xml, sheet.problems)),
        false => Err("it has no place for cells".into()),
    }
}

/// The columns that each `<col>` is about, and their style.
type ColumnStyles = Vec<(RangeInclusive<i32>, String)>;

fn column_styles(cols: &Element) -> Result<ColumnStyles> {
    let cols = elements(cols.content)?;
    Ok(cols.iter().filter_map(column_style).collect())
}

fn column_style(col: &Element) -> Option<(RangeInclusive<i32>, String)> {
    let number = |name| col.attribute(name)?.parse().ok();
    Some((number("min")?..=number("max")?, col.attribute("style")?))
}

/// Writes rows into a sheet, or cells into a row. `number` gives the number of
/// an element from the one before it, and `write` the XML for a value, from the
/// element that is there or for a new one.
fn write_into<T>(
    parent: &Element,
    name: &str,
    values: BTreeMap<i32, T>,
    number: impl Fn(&Element, i32) -> Result<i32>,
    mut write: impl FnMut(Option<&Element>, i32, T) -> Result<String>,
) -> Result<String> {
    let mut values = values.into_iter().peekable();
    let mut xml = replace_numbered(parent.content, name, number, |element, at| {
        let mut xml = String::new();
        while let Some((number, value)) = values.next_if(|(number, _)| *number < at) {
            xml += &write(None, number, value)?;
        }
        match values.next_if(|(number, _)| *number == at) {
            Some((_, value)) => xml += &write(Some(element), at, value)?,
            None => xml += element.xml,
        }
        Ok(Some(xml))
    })?;
    for (number, value) in values {
        xml += &write(None, number, value)?;
    }
    Ok(xml)
}

/// As `replace_elements`, for the rows of a sheet or the cells of a row, with
/// the number of each. `number` gives it from the one before.
fn replace_numbered(
    xml: &str,
    name: &str,
    number: impl Fn(&Element, i32) -> Result<i32>,
    mut change: impl FnMut(&Element, i32) -> Result<Option<String>>,
) -> Result<String> {
    let mut at = 0;
    replace_elements(xml, |element| {
        if element.name() != name {
            return Ok(None);
        }
        at = number(element, at)?;
        change(element, at)
    })
}

/// As `replace_elements`, for the cells of a sheet, with the place of each.
pub(crate) fn replace_cells(
    xml: &str,
    mut change: impl FnMut(&Element, Position) -> Result<Option<String>>,
) -> Result<String> {
    replace_children(xml, |element| match element.name() {
        "sheetData" if !element.content.is_empty() => {
            let rows = replace_numbered(element.content, "row", row_number, |row, number| {
                if row.content.is_empty() {
                    return Ok(None);
                }
                let column = |cell: &Element, before| column_number(cell, number, before);
                let cells = replace_numbered(row.content, "c", column, |cell, column| {
                    change(cell, (number, column))
                })?;
                Ok(Some(row.with_content(&cells)))
            })?;
            Ok(Some(element.with_content(&rows)))
        }
        _ => Ok(None),
    })
}

/// A row without a number comes right after the one before it.
fn row_number(row: &Element, before: i32) -> Result<i32> {
    let number = match row.attribute("r") {
        Some(number) => number.parse()?,
        None => before + 1,
    };
    match number > before {
        true => Ok(number),
        false => Err("its rows aren't numbered in order".into()),
    }
}

/// A cell without a name comes right after the one before it.
fn column_number(cell: &Element, row: i32, before: i32) -> Result<i32> {
    let (cell_row, column) = match cell.attribute("r") {
        Some(name) => parse_reference_a1(&name).map_or((0, 0), |r| (r.row, r.column)),
        None => (row, before + 1),
    };
    match cell_row == row && column > before {
        true => Ok(column),
        false => Err("its cells aren't numbered in order".into()),
    }
}

struct Sheet {
    column_styles: ColumnStyles,
    refusals: Refusals,
    problems: Vec<String>,
}

impl Sheet {
    fn rows(&mut self, sheet_data: &Element, values: Values) -> Result<String> {
        let p = sheet_data.prefix();
        let new_row = |number| Element::new(format!(r#"{p}row r="{number}""#));
        let write = |row: Option<&Element>, number: i32, values| match row {
            Some(row) => self.row(row, number, values),
            None => self.row(&new_row(number), number, values),
        };
        let rows = write_into(sheet_data, "row", values, row_number, write)?;
        Ok(sheet_data.with_content(&rows))
    }

    fn row(&mut self, row: &Element, number: i32, values: RowValues) -> Result<String> {
        let column = |cell: &Element, before| column_number(cell, number, before);
        let write = |cell: Option<&Element>, column, value: &Value| {
            let at = (number, column);
            match cell {
                Some(cell) => self.fill_in_cell(cell, at, value),
                None => self.fill_in_cell(&self.new_cell(row, at), at, value),
            }
        };
        let cells = write_into(row, "c", values, column, write)?;
        // `spans` is optional too, and new cells can be outside it.
        let tag = row.without(&["spans"]);
        Ok(format!("<{tag}>{cells}</{}row>", row.prefix()))
    }

    fn new_cell(&self, row: &Element, at: Position) -> Element<'static> {
        // The style of a row only applies with `customFormat`.
        let row_style = row.is_true("customFormat").then(|| row.attribute("s"));
        let row_style = row_style.map(|style| style.unwrap_or("0".to_string()));
        let mut columns = self.column_styles.iter();
        let column_style = columns.find(|(columns, _)| columns.contains(&at.1));
        let style = row_style.or(column_style.map(|(_, style)| style.clone()));
        let style = style.map_or(String::new(), |style| format!(r#" s="{style}""#));
        Element::new(format!(r#"{}c r="{}"{style}"#, row.prefix(), cell_name(at)))
    }

    fn fill_in_cell(&mut self, cell: &Element, at: Position, value: &Value) -> Result<String> {
        let problem = self.refusals.problem(cell, at, value)?;
        let problem = problem.map(|problem| format!("{} {problem}", cell_name(at)));
        self.problems.extend(problem);
        Ok(with_value(cell, value))
    }
}

/// The XML of a cell with this value in it.
fn with_value(cell: &Element, value: &Value) -> String {
    let p = cell.prefix();
    // `t` and `vm` are the type and the metadata of the old value.
    let tag = cell.without(&["t", "vm"]);
    let plain = |value: &str| format!("<{p}v>{value}</{p}v>");
    let (kind, content) = match value {
        Value::Blank => return format!("<{tag}/>"),
        Value::Bool(value) => (r#" t="b""#, plain(if *value { "1" } else { "0" })),
        // `{value}` would write all the zeros of 1e300.
        Value::Number(value) => ("", plain(format!("{value:?}").trim_end_matches(".0"))),
        // The engine doesn't decode text of the type `inlineStr`.
        Value::Text(text) if encode(text) != *text => {
            (r#" t="str""#, plain(&partial_escape(encode(text))))
        }
        Value::Text(text) => {
            let text = partial_escape(text);
            let text = format!(r#"<{p}t xml:space="preserve">{text}</{p}t>"#);
            (r#" t="inlineStr""#, format!("<{p}is>{text}</{p}is>"))
        }
    };
    format!("<{tag}{kind}>{content}</{p}c>")
}

/// Writes characters that XML can't hold the way Excel does: a bell becomes
/// `_x0007_`. Text that already looks like that gets its underscore encoded, so
/// `_x0041_` becomes `_x005F_x0041_`.
fn encode(text: &str) -> String {
    let encoded = |(at, c): (usize, char)| match c {
        '_' if looks_encoded(&text[at..]) => "_x005F_".to_string(),
        '\t' | '\n' | '\r' | ' '..='\u{FFFD}' | '\u{10000}'.. => c.to_string(),
        _ => format!("_x{:04X}_", c as u32),
    };
    text.char_indices().map(encoded).collect()
}

fn looks_encoded(text: &str) -> bool {
    let text = text.as_bytes();
    text.starts_with(b"_x")
        && text.get(6) == Some(&b'_')
        && text[2..6].iter().all(u8::is_ascii_hexdigit)
}

fn cell_name((row, column): Position) -> String {
    format!("{}{row}", number_to_column(column).unwrap_or_default())
}
