use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use itertools::EitherOrBoth::{Both, Left, Right};
use itertools::Itertools;
use quick_xml::escape::partial_escape;
use serde::de::Error;
use serde::{Deserialize, Deserializer};
use xlsx::base::expressions::utils::{number_to_column, parse_reference_a1};

use crate::xml::{elements, Element, Result, Tag, Token, Tokens};

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum Value {
    Blank,
    Bool(bool),
    Number(f64),
    Text(String),
}

#[derive(Deserialize)]
pub(crate) struct Cell {
    pub(crate) sheet: usize,
    pub(crate) row: i32,
    pub(crate) column: i32,
    #[serde(deserialize_with = "read_value")]
    pub(crate) value: Value,
}

impl Cell {
    fn name(&self) -> String {
        let column = number_to_column(self.column).unwrap_or_default();
        format!("{column}{}", self.row)
    }
}

fn read_value<'de, D: Deserializer<'de>>(value: D) -> Result<Value, D::Error> {
    let message = "a value must be a number, a String, true, false or nil";
    Value::deserialize(value).map_err(|_| D::Error::custom(message))
}

/// The XML of a sheet with these cells filled in. A sheet looks like this:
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
///
/// This pairs up the rows there are with the rows to write, and then does the
/// same with the cells in a row. What has nothing to write is copied as it is.
pub(crate) fn write_values(xml: &str, cells: &[&Cell]) -> Result<String> {
    let sheet = split_sheet(xml)?;
    let (rows, after_rows) = rows(sheet.rows)?;
    let mut to_write: BTreeMap<i32, Vec<&Cell>> = BTreeMap::new();
    for cell in cells {
        to_write.entry(cell.row).or_default().push(cell);
    }
    let rows = outer_join(rows, to_write).map(|(number, row, cells)| {
        let row = row.unwrap_or_else(|| sheet.new_row(number));
        match cells {
            Some(cells) => fill(&row, number, &cells, &sheet).map(Cow::from),
            None => Ok(row.xml.into()),
        }
    });
    let rows = rows.collect::<Result<String>>()?;
    Ok([&sheet.before, &rows, after_rows, &sheet.after].concat())
}

/// The XML of a row with these cells filled in.
fn fill(row: &Element, number: i32, to_write: &[&Cell], sheet: &Sheet) -> Result<String> {
    let (cells, after_cells) = cells(row, number)?;
    // Of two for the same cell, the last one counts.
    let to_write = to_write.iter().map(|cell| (cell.column, *cell)).collect();
    let cells = outer_join(cells, to_write).map(|(_, old, new)| match (old, new) {
        (Some(old), Some(new)) if has_formula(old.content)? => {
            Err(format!("{} holds a formula", new.name()).into())
        }
        (Some(old), Some(new)) => Ok(with_value(&old.tag, &new.value).into()),
        (None, Some(new)) => Ok(with_value(&sheet.new_cell(row, new), &new.value).into()),
        (old, None) => Ok(Cow::from(old.map_or("", |old| old.xml))),
    });
    let cells = cells.collect::<Result<String>>()?;
    let (tag, name) = (&row.tag, row.tag.full_name());
    Ok(format!("<{tag}>{cells}{after_cells}</{name}>"))
}

/// Pairs up what is there with what to write, by row or column number. Both are
/// in order.
fn outer_join<A, B>(
    there: Vec<(i32, A)>,
    to_write: BTreeMap<i32, B>,
) -> impl Iterator<Item = (i32, Option<A>, Option<B>)> {
    let pairs = there
        .into_iter()
        .merge_join_by(to_write, |a, b| a.0.cmp(&b.0));
    pairs.map(|pair| match pair {
        Left((number, a)) => (number, Some(a), None),
        Right((number, b)) => (number, None, Some(b)),
        Both((number, a), (_, b)) => (number, Some(a), Some(b)),
    })
}

struct Sheet<'a> {
    /// Up to and including `<sheetData>`, the tag around all rows.
    before: String,
    rows: &'a str,
    /// From `</sheetData>` on.
    after: String,
    prefix: String,
    /// The columns that each `<col>` is about, and their style.
    column_styles: Vec<(RangeInclusive<i32>, String)>,
}

fn split_sheet(xml: &str) -> Result<Sheet<'_>> {
    let mut before = String::new();
    let mut column_styles = Vec::new();
    let mut tokens = Tokens::new(xml);
    while let Some(token) = tokens.next().transpose()? {
        match token {
            Token::Start(tag, _) if tag.local_name() == "sheetData" => {
                return Ok(Sheet {
                    before: format!("{before}<{tag}>"),
                    rows: tokens.content(&tag)?,
                    after: format!("</{}>{}", tag.full_name(), tokens.rest()),
                    prefix: tag.prefix().to_string(),
                    column_styles,
                });
            }
            // The range that has cells. It is optional, and new cells can be
            // outside it.
            Token::Start(tag, _) if tag.local_name() == "dimension" => {
                tokens.content(&tag)?;
            }
            Token::Start(tag, xml) => {
                column_styles.extend(column_style(&tag));
                before += xml;
            }
            Token::End(_, xml) | Token::Other(xml) => before += xml,
        }
    }
    Err("it has no place for cells".into())
}

fn rows(xml: &str) -> Result<(Vec<(i32, Element<'_>)>, &str)> {
    let (rows, rest) = elements(xml, "row")?;
    let mut number = 0;
    let rows = rows.into_iter().map(|row| {
        number = row_number(&row.tag, number)?;
        Ok((number, row))
    });
    Ok((rows.collect::<Result<_>>()?, rest))
}

fn cells<'a>(row: &Element<'a>, number: i32) -> Result<(Vec<(i32, Element<'a>)>, &'a str)> {
    let (cells, rest) = elements(row.content, "c")?;
    let mut column = 0;
    let cells = cells.into_iter().map(|cell| {
        column = column_number(&cell.tag, number, column)?;
        Ok((column, cell))
    });
    Ok((cells.collect::<Result<_>>()?, rest))
}

impl Sheet<'_> {
    fn new_row(&self, number: i32) -> Element<'static> {
        let tag = Tag::new(format!("{}row", self.prefix));
        let tag = tag.with("r", &number.to_string());
        let (content, xml) = ("", "");
        Element { tag, content, xml }
    }

    fn new_cell(&self, row: &Element, cell: &Cell) -> Tag<'static> {
        let mut styles = self.column_styles.iter();
        let column_style = styles.find(|(columns, _)| columns.contains(&cell.column));
        let column_style = column_style.map(|(_, style)| style.clone());
        let tag = Tag::new(format!("{}c", self.prefix)).with("r", &cell.name());
        match row.tag.attribute("s").or(column_style) {
            Some(style) => tag.with("s", &style),
            None => tag,
        }
    }
}

fn has_formula(cell: &str) -> Result<bool> {
    for token in Tokens::new(cell) {
        match token? {
            Token::Start(tag, _) if tag.local_name() == "f" => return Ok(true),
            _ => {}
        }
    }
    Ok(false)
}

/// Only a `<col>` has all three.
fn column_style(tag: &Tag) -> Option<(RangeInclusive<i32>, String)> {
    let number = |name| tag.attribute(name)?.parse().ok();
    Some((number("min")?..=number("max")?, tag.attribute("style")?))
}

fn row_number(row: &Tag, before: i32) -> Result<i32> {
    let number = match row.attribute("r") {
        Some(number) => number.parse().unwrap_or(0),
        // Some programs leave out `r`.
        None => before + 1,
    };
    match number > before {
        true => Ok(number),
        false => Err("its rows aren't numbered in order".into()),
    }
}

fn column_number(cell: &Tag, row: i32, before: i32) -> Result<i32> {
    let (cell_row, column) = match cell.attribute("r") {
        Some(name) => parse_reference_a1(&name).map_or((0, 0), |r| (r.row, r.column)),
        // Some programs leave out `r`.
        None => (row, before + 1),
    };
    match cell_row == row && column > before {
        true => Ok(column),
        false => Err("its cells aren't numbered in order".into()),
    }
}

/// The XML of a cell with this value in it.
fn with_value(cell: &Tag, value: &Value) -> String {
    let p = cell.prefix();
    // The type and the metadata of the old value.
    let cell = cell.without(&["t", "vm"]);
    let (cell, content) = match value {
        Value::Blank => return format!("<{cell}/>"),
        Value::Bool(value) => (
            cell.with("t", "b"),
            format!("<{p}v>{}</{p}v>", *value as u8),
        ),
        Value::Number(value) => {
            // `{value}` would write 1e300 with all its zeros, and Excel doesn't
            // accept that. `{value:?}` doesn't, but writes 250 as `250.0`.
            let number = format!("{value:?}");
            (
                cell,
                format!("<{p}v>{}</{p}v>", number.trim_end_matches(".0")),
            )
        }
        Value::Text(text) => {
            let text = partial_escape(encode(text));
            let text = format!(r#"<{p}is><{p}t xml:space="preserve">{text}</{p}t></{p}is>"#);
            (cell.with("t", "inlineStr"), text)
        }
    };
    format!("<{cell}>{content}</{p}c>")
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
