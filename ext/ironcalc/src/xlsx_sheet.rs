use std::collections::BTreeMap;
use std::mem::take;
use std::ops::RangeInclusive;

use quick_xml::escape::partial_escape;
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use serde::Deserialize;
use xlsx::base::expressions::utils::{number_to_column, parse_reference_a1};

use crate::xml::{elements, replace_children, Element, Result};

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

/// A row and a column. The start and the end of a row count as its first and
/// last column, so that everything in a sheet has a place in one order.
pub(crate) type Position = (i32, i32);
pub(crate) const ROW_START: i32 = 0;
pub(crate) const ROW_END: i32 = i32::MAX;

/// What to write, in the order of a sheet. The start and the end of a row have
/// no value.
pub(crate) type Values<'a> = BTreeMap<Position, Option<&'a Value>>;

/// The XML of a sheet with these values in it. A sheet looks like this:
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
pub(crate) fn write_values(xml: &str, mut values: Values) -> Result<String> {
    let mut sheet = Sheet::default();
    let xml = replace_children(xml, |element| match element.name() {
        // It is optional, and new cells can be outside it.
        "dimension" => Ok(Some(String::new())),
        "cols" => {
            sheet.column_styles = column_styles(element)?;
            Ok(None)
        }
        "sheetData" => {
            sheet.prefix = element.prefix().to_string();
            let rows = sheet.merge(element.content, take(&mut values))?;
            Ok(Some(element.with_content(&rows)))
        }
        _ => Ok(None),
    })?;
    match values.is_empty() {
        true => Ok(xml),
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

/// A piece of the rows of a sheet: the start or the end of a row, a cell, or
/// what is between them, which has the place of the piece before it.
struct Piece<'a> {
    at: Position,
    xml: &'a str,
    element: Option<Element<'a>>,
}

struct Pieces<'a> {
    xml: &'a str,
    reader: Reader<&'a [u8]>,
    at: Position,
}

impl<'a> Pieces<'a> {
    fn new(xml: &'a str) -> Self {
        let mut reader = Reader::from_str(xml);
        reader.config_mut().expand_empty_elements = true;
        let at = (0, ROW_START);
        Pieces { xml, reader, at }
    }

    fn read(&mut self) -> Result<Option<Piece<'a>>> {
        let start = self.reader.buffer_position() as usize;
        let element = match self.reader.read_event()? {
            Event::Eof => return Ok(None),
            Event::Start(tag) => self.read_element(tag)?,
            Event::End(_) => {
                self.at.1 = ROW_END;
                None
            }
            _ => None,
        };
        let xml = &self.xml[start..self.reader.buffer_position() as usize];
        let at = self.at;
        Ok(Some(Piece { at, xml, element }))
    }

    /// The start of a row, or a whole cell.
    fn read_element(&mut self, tag: BytesStart<'a>) -> Result<Option<Element<'a>>> {
        if tag.local_name().into_inner() == "row" {
            let row = Element::from_tag(tag, "");
            self.at = (row_number(&row, self.at.0)?, ROW_START);
            return Ok(Some(row));
        }
        let content = self.reader.read_to_end(tag.name())?;
        let content = &self.xml[content.start as usize..content.end as usize];
        let cell = Element::from_tag(tag, content);
        if cell.name() != "c" {
            return Ok(None);
        }
        self.at.1 = column_number(&cell, self.at.0, self.at.1)?;
        Ok(Some(cell))
    }
}

impl<'a> Iterator for Pieces<'a> {
    type Item = Result<Piece<'a>>;

    fn next(&mut self) -> Option<Self::Item> {
        self.read().transpose()
    }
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

#[derive(Default)]
struct Sheet {
    prefix: String,
    column_styles: ColumnStyles,
    /// The style of the row that is being written, if it has one.
    row_style: Option<String>,
}

impl Sheet {
    /// Merges the pieces there are with what to write, both in the order of the
    /// sheet. A piece with the same place as something to write is changed.
    fn merge(&mut self, rows: &str, values: Values) -> Result<String> {
        let mut values = values.into_iter().peekable();
        let mut out = String::with_capacity(rows.len());
        for piece in Pieces::new(rows) {
            let piece = piece?;
            while let Some((at, value)) = values.next_if(|(at, _)| *at < piece.at) {
                out += &self.write(None, at, value)?;
            }
            match values.next_if(|(at, _)| *at == piece.at) {
                Some((at, value)) => out += &self.write(piece.element, at, value)?,
                None => out += piece.xml,
            }
        }
        for (at, value) in values {
            out += &self.write(None, at, value)?;
        }
        Ok(out)
    }

    /// The XML for a row start, a row end or a cell, from the one there is.
    fn write(
        &mut self,
        old: Option<Element>,
        at: Position,
        value: Option<&Value>,
    ) -> Result<String> {
        let p = &self.prefix;
        match (at, value) {
            (_, Some(value)) => {
                let cell = old.unwrap_or_else(|| self.new_cell(at));
                fill_in_cell(&cell, at, value)
            }
            ((_, ROW_END), None) => Ok(format!("</{p}row>")),
            ((number, _), None) => {
                let row = old.unwrap_or_else(|| Element::new(format!(r#"{p}row r="{number}""#)));
                // The style of a row only applies with `customFormat`.
                let style = row.attribute("s").filter(|_| row.is_true("customFormat"));
                self.row_style = style;
                // `spans` is optional too, and new cells can be outside it.
                Ok(format!("<{}>", row.without(&["spans"])))
            }
        }
    }

    fn new_cell(&self, at: Position) -> Element<'static> {
        let mut columns = self.column_styles.iter();
        let column_style = columns.find(|(columns, _)| columns.contains(&at.1));
        let column_style = column_style.map(|(_, style)| style);
        let style = self.row_style.as_ref().or(column_style);
        let style = style.map_or(String::new(), |style| format!(r#" s="{style}""#));
        Element::new(format!(r#"{}c r="{}"{style}"#, self.prefix, cell_name(at)))
    }
}

fn fill_in_cell(cell: &Element, at: Position, value: &Value) -> Result<String> {
    let content = elements(cell.content)?;
    match content.iter().any(|element| element.name() == "f") {
        true => Err(format!("{} holds a formula", cell_name(at)).into()),
        false => Ok(with_value(cell, value)),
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
