use std::collections::BTreeMap;
use std::error::Error;
use std::ops::{Range, RangeInclusive};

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
pub(crate) type Values<'a> = BTreeMap<i32, RowValues<'a>>;
type RowValues<'a> = BTreeMap<i32, &'a Value>;
type Position = (i32, i32);
pub(crate) type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// The XML of a sheet with these values in it.
pub(crate) fn write_values(xml: &str, values: Values) -> Result<String> {
    let sheet = read_sheet(xml, &values)?;
    let Some(start_of_rows) = &sheet.start_of_rows else {
        return Err("it has no place for cells".into());
    };
    let p = sheet.prefix;
    let mut edit = Edit::new(xml);
    edit.replace(&sheet.dimension, "");
    // An empty sheet has a `<sheetData/>`, which has to be opened for the rows.
    edit.replace(
        &start_of_rows.range,
        &format!("<{}>", start_of_rows.without(&[])),
    );
    for (row, values) in values {
        match sheet.rows.get(&row) {
            Some(tag) => sheet.change_row(&mut edit, row, tag, values)?,
            None => edit.insert(sheet.place_for_row(row), &sheet.new_row(row, values)),
        }
    }
    if start_of_rows.is_empty {
        edit.insert(sheet.end_of_rows, &format!("</{p}sheetData>"));
    }
    Ok(edit.finish()?)
}

/// Where things are in the XML of a sheet, which looks like this:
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
#[derive(Default)]
struct Sheet<'a> {
    prefix: &'a str,
    /// The columns that each `<col>` is about, and their style.
    column_styles: Vec<(RangeInclusive<i32>, String)>,
    row_starts: BTreeMap<i32, usize>,
    /// The start tags of the rows that get values.
    rows: BTreeMap<i32, Tag<'a>>,
    /// Where the cells of those rows are.
    cells: BTreeMap<Position, Range<usize>>,
    /// Left out when writing: it is optional, and new cells can be outside it.
    dimension: Range<usize>,
    start_of_rows: Option<Tag<'a>>,
    end_of_rows: usize,
}

fn read_sheet<'a>(xml: &'a str, values: &Values) -> Result<Sheet<'a>> {
    let mut sheet = Sheet::default();
    let mut at = (0, 0);
    let mut start_of_cell = 0;
    for tag in Tags::new(xml) {
        let tag = tag?;
        let Range { start, end } = tag.range;
        // `Edit` goes from front to back, so a dimension after the rows stays.
        let has_rows = sheet.start_of_rows.is_some();
        match (tag.name(), tag.is_end) {
            ("worksheet", false) => sheet.prefix = tag.prefix,
            ("dimension", false) if !has_rows => sheet.dimension = start..end,
            ("dimension", true) if !has_rows => sheet.dimension.end = end,
            ("col", false) => sheet.column_styles.extend(column_style(&tag)),
            ("sheetData", false) => sheet.start_of_rows = Some(tag),
            ("sheetData", true) => sheet.end_of_rows = start,
            ("row", false) => {
                let row = row_number(&tag, at.0).ok_or("its rows aren't numbered in order")?;
                at = (row, 0);
                sheet.row_starts.insert(row, start);
                if values.contains_key(&row) {
                    sheet.rows.insert(row, tag);
                }
            }
            ("c", false) => {
                at = cell_position(&tag, at).ok_or("its cells aren't numbered in order")?;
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
fn row_number(row: &Tag, before: i32) -> Option<i32> {
    let number = match row.attribute("r") {
        Some(number) => number.parse().ok()?,
        None => before + 1,
    };
    Some(number).filter(|number| *number > before)
}

/// A cell without a position comes right after the one before it.
fn cell_position(cell: &Tag, before: Position) -> Option<Position> {
    let position = match cell.attribute("r") {
        Some(name) => parse_reference_a1(&name).map(|r| (r.row, r.column))?,
        None => (before.0, before.1 + 1),
    };
    Some(position).filter(|position| position.0 == before.0 && *position > before)
}

fn column_style(col: &Tag) -> Option<(RangeInclusive<i32>, String)> {
    let number = |name| col.attribute(name)?.parse().ok();
    Some((number("min")?..=number("max")?, col.attribute("style")?))
}

impl Sheet<'_> {
    fn new_row(&self, row: i32, values: RowValues) -> String {
        let p = self.prefix;
        let cells = values.into_iter();
        let cells = cells.map(|(column, value)| self.new_cell((row, column), value, None));
        let cells: String = cells.collect();
        format!(r#"<{p}row r="{row}">{cells}</{p}row>"#)
    }

    fn change_row(&self, edit: &mut Edit, row: i32, tag: &Tag, values: RowValues) -> Result<()> {
        // `spans` is optional too, and new cells can be outside it.
        edit.replace(&tag.range, &format!("<{}>", tag.without(&["spans"])));
        // The style of a row only applies with `customFormat`.
        let style = tag.attribute("s").filter(|_| tag.is_true("customFormat"));
        for (column, value) in values {
            let cell = (row, column);
            match self.cells.get(&cell) {
                Some(place) => {
                    let new = self.changed_cell(cell, &edit.xml[place.clone()], value)?;
                    edit.replace(place, &new);
                }
                None => {
                    let new = self.new_cell(cell, value, style.as_ref());
                    edit.insert(self.place_for_cell(cell, tag), &new);
                }
            }
        }
        if tag.is_empty {
            edit.insert(tag.range.end, &format!("</{}row>", self.prefix));
        }
        Ok(())
    }

    fn place_for_row(&self, row: i32) -> usize {
        let next = self.row_starts.range(row..).next();
        next.map_or(self.end_of_rows, |(_, start)| *start)
    }

    /// Right after the cell before it, or at the start of the row.
    fn place_for_cell(&self, cell: Position, row_tag: &Tag) -> usize {
        let before = self.cells.range((cell.0, 0)..cell).next_back();
        before.map_or(row_tag.range.end, |(_, place)| place.end)
    }

    fn column_style(&self, column: i32) -> Option<&String> {
        let mut columns = self.column_styles.iter();
        let found = columns.find(|(columns, _)| columns.contains(&column));
        found.map(|(_, style)| style)
    }

    fn new_cell(&self, cell: Position, value: &Value, row_style: Option<&String>) -> String {
        let style = row_style.or(self.column_style(cell.1));
        let style = style.map_or(String::new(), |s| format!(r#" s="{s}""#));
        let tag = format!(r#"{}c r="{}"{style}"#, self.prefix, cell_name(cell));
        self.cell(&tag, value)
    }

    fn changed_cell(&self, cell: Position, old: &str, value: &Value) -> Result<String> {
        let mut tags = Tags::new(old);
        let tag = tags.next().ok_or("it has a tag missing")??;
        if tags.flatten().any(|tag| tag.name() == "f") {
            return Err(format!("{} holds a formula", cell_name(cell)).into());
        }
        // `t` and `vm` are the type and the metadata of the old value.
        Ok(self.cell(&tag.without(&["t", "vm"]), value))
    }

    fn cell(&self, tag: &str, value: &Value) -> String {
        let p = self.prefix;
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
