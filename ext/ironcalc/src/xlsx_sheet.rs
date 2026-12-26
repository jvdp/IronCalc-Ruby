use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use quick_xml::escape::partial_escape;
use serde::Deserialize;
use xlsx::base::expressions::utils::{number_to_column, parse_reference_a1};

use crate::xml::{Piece, Pieces, Result, Tag};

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

/// A row and a column, which put everything in a sheet in one order:
/// `<row r="5">` is at (5, 0), its cells at (5, 1) and on, and its `</row>` at
/// (5, `ROW_END`).
type Position = (i32, i32);
const ROW_START: i32 = 0;
const ROW_END: i32 = i32::MAX;
/// The place of everything before `<sheetData>`, the tag around all rows.
const TOP: Position = (0, 0);
const SHEET_DATA_START: Position = (0, 1);
const SHEET_DATA_END: Position = (i32::MAX, ROW_END);

/// The values to write, by row and column.
pub(crate) type Values<'a> = BTreeMap<(i32, i32), &'a Value>;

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
///
/// This merges two streams in the order of the sheet: the pieces there are, and
/// the values. A value at the place of a piece changes that piece; a value
/// between two pieces gets a new one.
pub(crate) fn write_values(xml: &str, values: Values) -> Result<String> {
    let mut sheet = Sheet::new(xml);
    let mut values = with_rows(values).into_iter().peekable();
    let mut out = String::with_capacity(xml.len());
    while let Some(piece) = sheet.read()? {
        while let Some((at, value)) = values.next_if(|(at, _)| *at < sheet.at) {
            out += &sheet.write(Piece::default(), at, value)?;
        }
        match values.next_if(|(at, _)| *at == sheet.at) {
            Some((at, value)) => out += &sheet.write(piece, at, value)?,
            None => out += piece.xml,
        }
    }
    match values.next() {
        Some(_) => Err("it has no place for cells".into()),
        None => Ok(out),
    }
}

/// The values, and the start and end tags around them, of their rows and of
/// `<sheetData>`. A tag has `None` as its value.
fn with_rows(values: Values<'_>) -> BTreeMap<Position, Option<&Value>> {
    let mut all = BTreeMap::new();
    for ((row, column), value) in values {
        let around = [
            SHEET_DATA_START,
            (row, ROW_START),
            (row, ROW_END),
            SHEET_DATA_END,
        ];
        all.extend(around.map(|at| (at, None)));
        all.insert((row, column), Some(value));
    }
    all
}

struct Sheet<'a> {
    pieces: Pieces<'a>,
    /// The place of the last piece that has one.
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
            pieces: Pieces::new(xml),
            at: TOP,
            prefix: String::new(),
            column_styles: Vec::new(),
            row_style: None,
        }
    }

    /// The next piece. A cell is one piece, with everything in it.
    fn read(&mut self) -> Result<Option<Piece<'a>>> {
        let Some(piece) = self.pieces.next().transpose()? else {
            return Ok(None);
        };
        let piece = match self.at {
            TOP => self.before_rows(piece),
            // Not every `row` there is a row of the sheet: `<xdr:row>` is the place
            // of a button.
            SHEET_DATA_END => piece,
            _ => self.in_rows(piece)?,
        };
        Ok(Some(piece))
    }

    fn before_rows(&mut self, mut piece: Piece<'a>) -> Piece<'a> {
        let Some(tag) = &piece.tag else { return piece };
        match (tag.local_name(), tag.is_end) {
            // The range that has cells. It is optional, and new cells can be
            // outside it.
            ("dimension", _) => piece.xml = "",
            ("col", false) => self.column_styles.extend(column_style(tag)),
            ("sheetData", false) => {
                self.at = SHEET_DATA_START;
                self.prefix = tag.prefix().to_string();
            }
            _ => {}
        }
        piece
    }

    fn in_rows(&mut self, mut piece: Piece<'a>) -> Result<Piece<'a>> {
        let Some(tag) = &piece.tag else {
            return Ok(piece);
        };
        let (row, column) = self.at;
        match (tag.local_name(), tag.is_end) {
            ("row", false) => self.at = (row_number(tag, row)?, ROW_START),
            ("row", true) => self.at = (row, ROW_END),
            ("c", false) => {
                self.at = (row, column_number(tag, row, column)?);
                piece = self.pieces.whole(piece)?;
            }
            ("sheetData", true) => self.at = SHEET_DATA_END,
            _ => {}
        }
        Ok(piece)
    }

    /// The XML of a cell with this value or, without a value, of a start or end
    /// tag. An empty piece stands for one that isn't in the sheet yet.
    fn write(&mut self, piece: Piece, at: Position, value: Option<&Value>) -> Result<String> {
        let tag = piece.tag.unwrap_or_else(|| self.new_tag(at));
        match value {
            Some(_) if has_formula(piece.xml)? => {
                Err(format!("{} holds a formula", cell_name(at)).into())
            }
            Some(value) => Ok(with_value(&tag, value)),
            None if tag.is_end => Ok(format!("</{}>", tag.full_name())),
            None => Ok(self.open(&tag)),
        }
    }

    /// The start tag of a row or of `<sheetData>`. `<row/>` becomes `<row>`, as
    /// cells and a `</row>` follow.
    fn open(&mut self, tag: &Tag) -> String {
        // The style of a row only applies with `customFormat`.
        let style = tag.attribute("s").filter(|_| tag.is_true("customFormat"));
        self.row_style = style;
        // `spans` says which columns have cells. It is optional, and new cells
        // can be outside it.
        format!("<{}>", tag.without(&["spans"]))
    }

    /// Never for `<sheetData>`: no value is written to a sheet without one.
    fn new_tag(&self, at: Position) -> Tag<'static> {
        let p = &self.prefix;
        match at {
            (row, ROW_START) => Tag::start(format!(r#"{p}row r="{row}""#)),
            (_, ROW_END) => Tag::end(format!("{p}row")),
            _ => self.new_cell(at),
        }
    }

    fn new_cell(&self, at: Position) -> Tag<'static> {
        let mut styles = self.column_styles.iter();
        let column_style =
            styles.find_map(|(columns, style)| columns.contains(&at.1).then_some(style));
        let style = self.row_style.as_ref().or(column_style);
        let style = style.map_or(String::new(), |style| format!(r#" s="{style}""#));
        Tag::start(format!(r#"{}c r="{}"{style}"#, self.prefix, cell_name(at)))
    }
}

fn has_formula(cell: &str) -> Result<bool> {
    for piece in Pieces::new(cell) {
        if piece?.tag.is_some_and(|tag| tag.local_name() == "f") {
            return Ok(true);
        }
    }
    Ok(false)
}

fn column_style(col: &Tag) -> Option<(RangeInclusive<i32>, String)> {
    let number = |name| col.attribute(name)?.parse().ok();
    Some((number("min")?..=number("max")?, col.attribute("style")?))
}

/// A row without a number comes right after the one before it.
fn row_number(row: &Tag, before: i32) -> Result<i32> {
    let number = match row.attribute("r") {
        Some(number) => number.parse().unwrap_or(0),
        None => before + 1,
    };
    match number > before {
        true => Ok(number),
        false => Err("its rows aren't numbered in order".into()),
    }
}

/// A cell without a name comes right after the one before it.
fn column_number(cell: &Tag, row: i32, before: i32) -> Result<i32> {
    let (cell_row, column) = match cell.attribute("r") {
        Some(name) => parse_reference_a1(&name).map_or((0, 0), |r| (r.row, r.column)),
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
    // `t` and `vm` are the type and the metadata of the old value.
    let tag = cell.without(&["t", "vm"]);
    let plain = |value: &str| format!("<{p}v>{value}</{p}v>");
    let (kind, content) = match value {
        Value::Blank => return format!("<{tag}/>"),
        Value::Bool(value) => (r#" t="b""#, plain(if *value { "1" } else { "0" })),
        // `{value}` would write all the zeros of 1e300. `{value:?}` doesn't,
        // but writes 250 as `250.0`.
        Value::Number(value) => ("", plain(format!("{value:?}").trim_end_matches(".0"))),
        // The engine decodes `_x0007_` in a `str`, but not in an `inlineStr`.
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
