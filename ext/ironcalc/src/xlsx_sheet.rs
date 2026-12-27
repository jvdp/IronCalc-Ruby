use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use quick_xml::escape::partial_escape;
use serde::de::Error;
use serde::{Deserialize, Deserializer};
use xlsx::base::expressions::utils::{number_to_column, parse_reference_a1};

use crate::xml::{Result, Tag, Token, Tokens};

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

fn read_value<'de, D: Deserializer<'de>>(value: D) -> Result<Value, D::Error> {
    let message = "a value must be a number, a String, true, false or nil";
    Value::deserialize(value).map_err(|_| D::Error::custom(message))
}

/// The places in a sheet that matter for writing, in the order of its XML.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Position {
    BeforeRows,
    /// `<sheetData>`, the tag around all rows.
    RowsStart,
    Row(i32, InRow),
    RowsEnd,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum InRow {
    Start,
    Cell(i32),
    End,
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
/// This merges two streams, both in the order of the sheet: the tokens of its
/// XML, and what to write. If both have the same position, the token is changed.
/// What to write between two tokens is added there.
pub(crate) fn write_values(xml: &str, cells: &[&Cell]) -> Result<String> {
    let mut sheet = Sheet::new(xml);
    let mut to_write = by_position(cells).into_iter().peekable();
    let mut out = String::with_capacity(xml.len());
    while let Some(token) = sheet.read()? {
        while let Some((at, cell)) = to_write.next_if(|(at, _)| *at < sheet.at) {
            out += &sheet.write(None, at, cell)?;
        }
        match to_write.next_if(|(at, _)| *at == sheet.at) {
            Some((at, cell)) => out += &sheet.write(Some(token), at, cell)?,
            None => out += token.xml(),
        }
    }
    match to_write.next() {
        Some(_) => Err("it has no place for cells".into()),
        None => Ok(out),
    }
}

/// The cells to fill in, with placeholders for the start and end tags they need
/// around them: those of their rows and of `<sheetData>`. Of two for the same
/// cell, the last one counts.
fn by_position<'a>(cells: &[&'a Cell]) -> BTreeMap<Position, Option<&'a Cell>> {
    let mut all = BTreeMap::new();
    for cell in cells {
        let start = Position::Row(cell.row, InRow::Start);
        let end = Position::Row(cell.row, InRow::End);
        let tags = [Position::RowsStart, start, end, Position::RowsEnd];
        all.extend(tags.map(|at| (at, None)));
        let at = Position::Row(cell.row, InRow::Cell(cell.column));
        all.insert(at, Some(*cell));
    }
    all
}

/// The sheet while it is read from top to bottom, with what has been seen so far
/// that is needed to write cells.
struct Sheet<'a> {
    tokens: Tokens<'a>,
    /// The position of the token that was read last. Text between two tags has
    /// that of the tag before it.
    at: Position,
    prefix: String,
    /// The columns that each `<col>` is about, and their style.
    column_styles: Vec<(RangeInclusive<i32>, String)>,
    /// The style for new cells in the row that is being written.
    row_style: Option<String>,
}

impl<'a> Sheet<'a> {
    fn new(xml: &'a str) -> Self {
        Sheet {
            tokens: Tokens::new(xml),
            at: Position::BeforeRows,
            prefix: String::new(),
            column_styles: Vec::new(),
            row_style: None,
        }
    }

    /// Gives the next token to write or copy, and moves `at` along. The same tag
    /// can mean something else in another part of the sheet, so there are three:
    /// `before_rows`, `in_rows`, and the rest, which is only copied.
    fn read(&mut self) -> Result<Option<Token<'a>>> {
        let Some(token) = self.tokens.next().transpose()? else {
            return Ok(None);
        };
        let token = match self.at {
            Position::BeforeRows => self.before_rows(token)?,
            // This can have an `<xdr:row>`, for example: the place of a button.
            Position::RowsEnd => token,
            _ => self.in_rows(token)?,
        };
        Ok(Some(token))
    }

    /// Takes the column styles from the part up to and including `<sheetData>`,
    /// and leaves out the `<dimension>`.
    fn before_rows(&mut self, token: Token<'a>) -> Result<Token<'a>> {
        if let Token::Start(tag, _) = &token {
            match tag.local_name() {
                // The range that has cells. It is optional, and new cells can be
                // outside it.
                "dimension" => {
                    self.tokens.whole_element(token)?;
                    return Ok(Token::Other(""));
                }
                "col" => self.column_styles.extend(column_style(tag)),
                "sheetData" => {
                    self.at = Position::RowsStart;
                    self.prefix = tag.prefix().to_string();
                }
                _ => {}
            }
        }
        Ok(token)
    }

    /// Works out the position of each row and cell, up to and including
    /// `</sheetData>`. A cell is read as a whole, so that it can be replaced.
    fn in_rows(&mut self, token: Token<'a>) -> Result<Token<'a>> {
        let (row, column) = match self.at {
            Position::Row(row, InRow::Cell(column)) => (row, column),
            Position::Row(row, _) => (row, 0),
            _ => (0, 0),
        };
        match &token {
            Token::Start(tag, _) => match tag.local_name() {
                "row" => self.at = Position::Row(row_number(tag, row)?, InRow::Start),
                "c" => {
                    let column = column_number(tag, row, column)?;
                    self.at = Position::Row(row, InRow::Cell(column));
                    return self.tokens.whole_element(token);
                }
                _ => {}
            },
            Token::End(tag, _) => match tag.local_name() {
                "row" => self.at = Position::Row(row, InRow::End),
                "sheetData" => self.at = Position::RowsEnd,
                _ => {}
            },
            Token::Other(_) => {}
        }
        Ok(token)
    }

    /// The XML for a filled in cell or, without a cell, for a start or end tag.
    /// `old` is the token at that position, if there is one.
    fn write(&mut self, old: Option<Token>, at: Position, cell: Option<&Cell>) -> Result<String> {
        match (old.unwrap_or_else(|| self.new_token(at)), cell) {
            (Token::Start(_, xml), Some(cell)) if has_formula(xml)? => {
                let name = cell_name(cell.row, cell.column);
                Err(format!("{name} holds a formula").into())
            }
            (Token::Start(tag, _), Some(cell)) => Ok(with_value(&tag, &cell.value)),
            (Token::Start(tag, _), None) => {
                self.row_style = tag.attribute("s");
                Ok(format!("<{tag}>"))
            }
            (Token::End(tag, _), _) => Ok(format!("</{tag}>")),
            (Token::Other(xml), _) => Ok(xml.to_string()),
        }
    }

    fn new_token(&self, at: Position) -> Token<'static> {
        let tag = |name| Tag::new(format!("{}{name}", self.prefix));
        match at {
            Position::BeforeRows | Position::RowsStart => Token::Start(tag("sheetData"), ""),
            Position::Row(row, InRow::Start) => {
                Token::Start(tag("row").with("r", &row.to_string()), "")
            }
            Position::Row(row, InRow::Cell(column)) => {
                let cell = tag("c").with("r", &cell_name(row, column));
                match self.row_style.as_ref().or(self.column_style(column)) {
                    Some(style) => Token::Start(cell.with("s", style), ""),
                    None => Token::Start(cell, ""),
                }
            }
            Position::Row(_, InRow::End) => Token::End(tag("row"), ""),
            Position::RowsEnd => Token::End(tag("sheetData"), ""),
        }
    }

    fn column_style(&self, column: i32) -> Option<&String> {
        let mut styles = self.column_styles.iter();
        styles.find_map(|(columns, style)| columns.contains(&column).then_some(style))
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

fn column_style(col: &Tag) -> Option<(RangeInclusive<i32>, String)> {
    let number = |name| col.attribute(name)?.parse().ok();
    Some((number("min")?..=number("max")?, col.attribute("style")?))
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

fn cell_name(row: i32, column: i32) -> String {
    format!("{}{row}", number_to_column(column).unwrap_or_default())
}
