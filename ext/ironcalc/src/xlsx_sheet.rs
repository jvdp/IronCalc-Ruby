use std::collections::BTreeMap;
use std::error::Error;
use std::ops::Range;

use quick_xml::escape::partial_escape;
use serde::Deserialize;
use xlsx::base::expressions::utils::{number_to_column, parse_reference_a1};

use crate::xml::{Edit, Tag, Tags};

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
pub(crate) type Values<'a> = BTreeMap<i32, BTreeMap<i32, &'a Value>>;
type Position = (i32, i32);
type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// The XML of a sheet with these values in it.
pub(crate) fn write_values(xml: &str, values: Values) -> Result<String> {
    let sheet = read_sheet(xml, &values)?;
    if sheet.start_of_rows.is_empty() {
        return Err("it has no place for cells".into());
    }
    let p = &sheet.prefix;
    let mut edit = Edit::new(xml);
    edit.replace(&sheet.dimension, "");
    let is_empty = edit.open(&sheet.start_of_rows, &format!("{p}sheetData"));
    for (row, values) in values {
        match sheet.rows.get(&row) {
            Some(row) => sheet.write_row(&mut edit, row, values)?,
            None => {
                let cells = values.into_iter();
                let cells = cells.map(|(column, value)| sheet.new_cell((row, column), value, None));
                let cells: String = cells.collect();
                let xml = format!(r#"<{p}row r="{row}">{cells}</{p}row>"#);
                edit.insert(sheet.place_for_row(row), &xml);
            }
        }
    }
    if is_empty {
        edit.insert(sheet.end_of_rows, &format!("</{p}sheetData>"));
    }
    Ok(edit.finish())
}

fn first_tag(xml: &str) -> Result<Tag<'_>> {
    Ok(Tags::new(xml).next().ok_or("it has a tag missing")??)
}

/// Where things are in the XML of a sheet.
#[derive(Default)]
struct Sheet {
    prefix: String,
    /// The first and last column, and the style, of the `<col>` tags.
    column_styles: Vec<(i32, i32, String)>,
    rows: BTreeMap<i32, Row>,
    /// The cells of the rows that get values.
    cells: BTreeMap<Position, Range<usize>>,
    dimension: Range<usize>,
    start_of_rows: Range<usize>,
    end_of_rows: usize,
}

struct Row {
    number: i32,
    start_tag: Range<usize>,
    /// The style that new cells get.
    style: Option<String>,
}

fn read_sheet(xml: &str, values: &Values) -> Result<Sheet> {
    let mut sheet = Sheet::default();
    let mut at = (0, 0);
    let mut start_of_cell = 0;
    for tag in Tags::new(xml) {
        let tag = tag?;
        let Range { start, end } = tag.range;
        let has_rows = !sheet.start_of_rows.is_empty();
        match (tag.name(), tag.is_end()) {
            ("worksheet", false) => sheet.prefix.clone_from(&tag.prefix),
            ("dimension", false) if !has_rows => sheet.dimension = start..end,
            ("dimension", true) if !has_rows => sheet.dimension.end = end,
            ("col", false) => sheet.column_styles.extend(column_style(&tag)),
            ("sheetData", false) => sheet.start_of_rows = start..end,
            ("sheetData", true) => sheet.end_of_rows = start,
            ("row", false) => {
                let row = Row {
                    number: row_number(&tag, at)?,
                    start_tag: start..end,
                    style: tag.attribute("s").filter(|_| tag.is_true("customFormat")),
                };
                at = (row.number, 0);
                sheet.rows.insert(row.number, row);
            }
            ("c", false) => {
                at = cell_position(&tag, at)?;
                start_of_cell = start;
            }
            ("c", true) if values.contains_key(&at.0) => {
                sheet.cells.insert(at, start_of_cell..end);
            }
            _ => {}
        }
    }
    Ok(sheet)
}

/// A row without a number comes right after the one before it.
fn row_number(row: &Tag, before: Position) -> Result<i32> {
    let number = row.attribute("r");
    let number = number.map_or(before.0 + 1, |r| r.parse().unwrap_or(0));
    match number > before.0 {
        true => Ok(number),
        false => Err("its rows aren't numbered in order".into()),
    }
}

/// A cell without a position comes right after the one before it.
fn cell_position(cell: &Tag, before: Position) -> Result<Position> {
    let position = match cell.attribute("r") {
        Some(name) => parse_reference_a1(&name).map_or((0, 0), |r| (r.row, r.column)),
        None => (before.0, before.1 + 1),
    };
    match position.0 == before.0 && position > before {
        true => Ok(position),
        false => Err("its cells aren't numbered in order".into()),
    }
}

fn column_style(col: &Tag) -> Option<(i32, i32, String)> {
    let number = |name| col.attribute(name)?.parse().ok();
    Some((number("min")?, number("max")?, col.attribute("style")?))
}

impl Sheet {
    /// Writes values into a row that is there.
    fn write_row(&self, edit: &mut Edit, row: &Row, values: BTreeMap<i32, &Value>) -> Result<()> {
        let old = first_tag(&edit.xml[row.start_tag.clone()])?;
        let is_empty = edit.open(&row.start_tag, &old.without(&["spans"]));
        for (column, value) in values {
            let cell = (row.number, column);
            match self.cells.get(&cell) {
                Some(place) => {
                    let new = self.changed_cell(cell, &edit.xml[place.clone()], value)?;
                    edit.replace(place, &new);
                }
                None => {
                    let new = self.new_cell(cell, value, row.style.as_ref());
                    edit.insert(self.place_for_cell(cell, row), &new);
                }
            }
        }
        if is_empty {
            edit.insert(row.start_tag.end, &format!("</{}row>", self.prefix));
        }
        Ok(())
    }

    fn place_for_row(&self, row: i32) -> usize {
        let next = self.rows.range(row..).next();
        next.map_or(self.end_of_rows, |(_, row)| row.start_tag.start)
    }

    /// Right after the cell before it, or at the start of the row.
    fn place_for_cell(&self, cell: Position, row: &Row) -> usize {
        let before = self.cells.range((row.number, 0)..cell).next_back();
        before.map_or(row.start_tag.end, |(_, cell)| cell.end)
    }

    fn column_style(&self, column: i32) -> Option<&String> {
        let mut columns = self.column_styles.iter();
        let found = columns.find(|(first, last, _)| (*first..=*last).contains(&column));
        found.map(|(_, _, style)| style)
    }

    fn new_cell(&self, cell: Position, value: &Value, row_style: Option<&String>) -> String {
        let style = row_style.or(self.column_style(cell.1));
        let style = style.map_or(String::new(), |s| format!(r#" s="{s}""#));
        let tag = format!(r#"{}c r="{}"{style}"#, self.prefix, name(cell));
        self.cell(&tag, value)
    }

    fn changed_cell(&self, cell: Position, old: &str, value: &Value) -> Result<String> {
        if Tags::new(old).flatten().any(|tag| tag.name() == "f") {
            return Err(format!("{} holds a formula", name(cell)).into());
        }
        let tag = first_tag(old)?.without(&["t", "vm"]);
        Ok(self.cell(&tag, value))
    }

    fn cell(&self, tag: &str, value: &Value) -> String {
        let p = &self.prefix;
        let plain = |value: &str| format!("<{p}v>{value}</{p}v>");
        let (kind, content) = match value {
            Value::Blank => return format!("<{tag}/>"),
            Value::Bool(value) => (r#" t="b""#, plain(if *value { "1" } else { "0" })),
            Value::Number(value) => ("", plain(format!("{value:?}").trim_end_matches(".0"))),
            // The engine doesn't decode `_xHHHH_` in inline text.
            Value::Text(text) if encode(text) != *text => {
                (r#" t="str""#, plain(&escape(&encode(text))))
            }
            Value::Text(text) => {
                let text = format!(r#"<{p}t xml:space="preserve">{}</{p}t>"#, escape(text));
                (r#" t="inlineStr""#, format!("<{p}is>{text}</{p}is>"))
            }
        };
        format!("<{tag}{kind}>{content}</{p}c>")
    }
}

fn escape(text: &str) -> String {
    // A literal CR would be read back as LF.
    partial_escape(text).replace('\r', "&#13;")
}

/// Writes the characters XML can't hold as Excel's `_xHHHH_`, and the first
/// underscore of text that looks like one as `_x005F_`.
fn encode(text: &str) -> String {
    let looks_encoded = |at: usize| {
        let rest = &text.as_bytes()[at..];
        rest.starts_with(b"_x")
            && rest.get(6) == Some(&b'_')
            && rest[2..6].iter().all(u8::is_ascii_hexdigit)
    };
    let encode = |(at, c): (usize, char)| match c {
        '_' if looks_encoded(at) => "_x005F_".to_string(),
        '\t' | '\n' | '\r' | ' '..='\u{FFFD}' | '\u{10000}'.. => c.to_string(),
        _ => format!("_x{:04X}_", c as u32),
    };
    text.char_indices().map(encode).collect()
}

fn name((row, column): Position) -> String {
    format!("{}{row}", number_to_column(column).unwrap_or_default())
}
