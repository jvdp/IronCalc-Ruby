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
            Some(tag) => write_row(&mut edit, &sheet, row, tag, values)?,
            None => {
                let cells = values.into_iter();
                let cells = cells.map(|(column, value)| sheet.new_cell((row, column), value, None));
                let cells: String = cells.collect();
                let xml = format!("<{p}row r=\"{row}\">{cells}</{p}row>");
                edit.insert(sheet.place_for_row(row), &xml);
            }
        }
    }
    if is_empty {
        edit.insert(sheet.end_of_rows, &format!("</{p}sheetData>"));
    }
    Ok(edit.finish())
}

/// Writes values into a row that is there.
fn write_row(
    edit: &mut Edit,
    sheet: &Sheet,
    row: i32,
    tag: &Range<usize>,
    values: BTreeMap<i32, &Value>,
) -> Result<()> {
    let old = first_tag(&edit.xml[tag.clone()])?;
    let style = old.attribute("s").filter(|_| old.is_true("customFormat"));
    let is_empty = edit.open(tag, &old.without(&["spans"]));
    for (column, value) in values {
        let position = (row, column);
        match sheet.cells.get(&position) {
            Some(cell) => {
                let old = &edit.xml[cell.clone()];
                if Tags::new(old).flatten().any(|tag| tag.name() == "f") {
                    return Err(format!("{} holds a formula", name(position)).into());
                }
                let tag = first_tag(old)?.without(&["t", "vm"]);
                edit.replace(cell, &cell_xml(&tag, value, &sheet.prefix));
            }
            None => {
                let xml = sheet.new_cell(position, value, style.as_ref());
                edit.insert(sheet.place_for_cell(position, tag), &xml);
            }
        }
    }
    if is_empty {
        edit.insert(tag.end, &format!("</{}row>", sheet.prefix));
    }
    Ok(())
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
    /// The start tag of each row.
    rows: BTreeMap<i32, Range<usize>>,
    /// The cells of the rows that get values.
    cells: BTreeMap<Position, Range<usize>>,
    dimension: Range<usize>,
    start_of_rows: Range<usize>,
    end_of_rows: usize,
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
                at = (row_number(&tag, at)?, 0);
                sheet.rows.insert(at.0, start..end);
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
    fn place_for_row(&self, row: i32) -> usize {
        let next = self.rows.range(row..).next();
        next.map_or(self.end_of_rows, |(_, tag)| tag.start)
    }

    /// Right after the cell before it, or at the start of the row.
    fn place_for_cell(&self, (row, column): Position, row_tag: &Range<usize>) -> usize {
        let before = self.cells.range((row, 0)..(row, column)).next_back();
        before.map_or(row_tag.end, |(_, cell)| cell.end)
    }

    fn column_style(&self, column: i32) -> Option<&String> {
        let mut columns = self.column_styles.iter();
        let found = columns.find(|(first, last, _)| (*first..=*last).contains(&column));
        found.map(|(_, _, style)| style)
    }

    fn new_cell(&self, cell: Position, value: &Value, row_style: Option<&String>) -> String {
        let style = row_style.or(self.column_style(cell.1));
        let style = style.map_or(String::new(), |s| format!(" s=\"{s}\""));
        let tag = format!("{}c r=\"{}\"{style}", self.prefix, name(cell));
        cell_xml(&tag, value, &self.prefix)
    }
}

fn cell_xml(tag: &str, value: &Value, p: &str) -> String {
    match value {
        Value::Blank => format!("<{tag}/>"),
        Value::Bool(value) => format!("<{tag} t=\"b\"><{p}v>{}</{p}v></{p}c>", u8::from(*value)),
        Value::Number(value) => {
            let number = format!("{value:?}");
            let number = number.trim_end_matches(".0");
            format!("<{tag}><{p}v>{number}</{p}v></{p}c>")
        }
        Value::Text(text) => {
            let encoded = encode(text);
            // A literal CR would be read back as LF.
            let xml = partial_escape(&encoded).replace('\r', "&#13;");
            // The engine doesn't decode `_xHHHH_` in inline strings.
            match encoded == *text {
                true => format!(
                    "<{tag} t=\"inlineStr\"><{p}is><{p}t xml:space=\"preserve\">{xml}</{p}t></{p}is></{p}c>"
                ),
                false => format!("<{tag} t=\"str\"><{p}v>{xml}</{p}v></{p}c>"),
            }
        }
    }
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
