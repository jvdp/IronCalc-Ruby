use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use quick_xml::escape::partial_escape;
use serde::Deserialize;
use xlsx::base::expressions::utils::{number_to_column, parse_reference_a1};

use crate::xlsx_refusals::Refusals;
use crate::xml::{elements, replace_elements, Element, Result};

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
    values: Values,
    refusals: Refusals,
) -> Result<(String, Vec<String>)> {
    let mut values = Some(values);
    let mut sheet = Sheet {
        prefix: String::new(),
        column_styles: Vec::new(),
        refusals,
        problems: Vec::new(),
    };
    let xml = replace_elements(xml, |worksheet| {
        let content = replace_elements(worksheet.content, |element| match element.name() {
            // It is optional, and new cells can be outside it.
            "dimension" => Ok(Some(String::new())),
            "cols" => {
                sheet.column_styles = column_styles(element)?;
                Ok(None)
            }
            "sheetData" => {
                sheet.prefix = element.prefix().to_string();
                let rows = values.take().map(|values| sheet.rows(element, values));
                rows.transpose()
            }
            _ => Ok(None),
        })?;
        Ok(Some(worksheet.with_content(&content)))
    })?;
    match values {
        Some(_) => Err("it has no place for cells".into()),
        None => Ok((xml, sheet.problems)),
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
    let mut at = 0;
    let mut xml = replace_elements(parent.content, |element| {
        if element.name() != name {
            return Ok(None);
        }
        at = number(element, at)?;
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

/// A row without a number comes right after the one before it.
pub(crate) fn row_number(row: &Element, before: i32) -> Result<i32> {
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
pub(crate) fn column_number(cell: &Element, row: i32, before: i32) -> Result<i32> {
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
    prefix: String,
    column_styles: ColumnStyles,
    refusals: Refusals,
    problems: Vec<String>,
}

impl Sheet {
    fn rows(&mut self, sheet_data: &Element, values: Values) -> Result<String> {
        let write = |row: Option<&Element>, number, values| self.row(row, number, values);
        let rows = write_into(sheet_data, "row", values, row_number, write)?;
        Ok(sheet_data.with_content(&rows))
    }

    fn row(&mut self, row: Option<&Element>, number: i32, values: RowValues) -> Result<String> {
        let p = self.prefix.clone();
        let Some(row) = row else {
            let cells = values.into_iter();
            let cells = cells.map(|(column, value)| self.new_cell((number, column), value, None));
            let cells: String = cells.collect::<Result<_>>()?;
            return Ok(format!(r#"<{p}row r="{number}">{cells}</{p}row>"#));
        };
        // The style of a row only applies with `customFormat`.
        let style = row.is_true("customFormat").then(|| row.attribute("s"));
        let style = style.map(|style| style.unwrap_or("0".to_string()));
        let column = |cell: &Element, before| column_number(cell, number, before);
        let write = |cell: Option<&Element>, column, value: &Value| match cell {
            Some(cell) => self.changed_cell(cell, (number, column), value),
            None => self.new_cell((number, column), value, style.as_ref()),
        };
        let cells = write_into(row, "c", values, column, write)?;
        // `spans` is optional too, and new cells can be outside it.
        Ok(format!("<{}>{cells}</{p}row>", row.without(&["spans"])))
    }

    fn new_cell(
        &mut self,
        at: Position,
        value: &Value,
        row_style: Option<&String>,
    ) -> Result<String> {
        let mut columns = self.column_styles.iter();
        let column_style = columns.find(|(columns, _)| columns.contains(&at.1));
        let style = row_style.or(column_style.map(|(_, style)| style)).cloned();
        self.check(at, None, style.as_ref(), value)?;
        let style = style.map_or(String::new(), |s| format!(r#" s="{s}""#));
        let tag = format!(r#"{}c r="{}"{style}"#, self.prefix, cell_name(at));
        Ok(self.cell(&tag, value))
    }

    fn changed_cell(&mut self, cell: &Element, at: Position, value: &Value) -> Result<String> {
        self.check(at, Some(cell), cell.attribute("s").as_ref(), value)?;
        // `t` and `vm` are the type and the metadata of the old value.
        Ok(self.cell(&cell.without(&["t", "vm"]), value))
    }

    fn check(
        &mut self,
        at: Position,
        cell: Option<&Element>,
        style: Option<&String>,
        value: &Value,
    ) -> Result<()> {
        let style = style.map(String::as_str);
        let problem = self.refusals.problem(at, cell, style, value)?;
        let problem = problem.map(|problem| format!("{} {problem}", cell_name(at)));
        self.problems.extend(problem);
        Ok(())
    }

    fn cell(&self, tag: &str, value: &Value) -> String {
        let p = &self.prefix;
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
