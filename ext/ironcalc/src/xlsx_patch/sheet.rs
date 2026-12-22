use std::collections::BTreeMap;
use std::ops::Range;

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use xlsx::base::expressions::utils::{number_to_column, parse_reference_a1};
use xlsx::base::types::MergedCell;

use super::parts::{is_true, without};
use super::results::Value;
use crate::package::attribute;

pub(crate) type Position = (i32, i32);

pub(crate) struct Write {
    pub(crate) value: Value,
    /// The style a cell that isn't in the file yet gets; None for a result.
    pub(crate) style: Option<i32>,
}

pub(crate) fn cell_name((row, column): Position) -> String {
    format!("{}{row}", number_to_column(column).unwrap_or_default())
}

fn escape(text: &str) -> String {
    // A literal CR would be read back as LF.
    quick_xml::escape::partial_escape(text).replace('\r', "&#13;")
}

/// Writes the characters XML can't hold as Excel's `_xHHHH_`, and the first
/// underscore of text that looks like one as `_x005F_`.
fn encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for (at, c) in text.char_indices() {
        let looks_encoded = matches!(
            text.as_bytes()[at..],
            [b'_', b'x', ref hex @ .., ] if hex.len() > 4
                && hex[4] == b'_'
                && hex[..4].iter().all(u8::is_ascii_hexdigit)
        );
        match c {
            _ if looks_encoded => encoded += "_x005F_",
            '\t' | '\n' | '\r' | ' '..='\u{FFFD}' | '\u{10000}'.. => encoded.push(c),
            _ => encoded += &format!("_x{:04X}_", c as u32),
        }
    }
    encoded
}

/// The `<c>` element with its new value.
fn cell_xml(mut tag: BytesStart, formula: &str, write: &Write) -> String {
    let (cell_type, content) = match &write.value {
        Value::Blank => return format!("<{}/>", &*tag),
        // Adding 0 turns -0 into 0.
        Value::Number(n) => (None, format!("<v>{:?}</v>", n + 0.0).replace(".0<", "<")),
        Value::Bool(b) => (Some("b"), format!("<v>{}</v>", u8::from(*b))),
        Value::Error(e) => (Some("e"), format!("<v>{e}</v>")),
        Value::Text(t) => {
            let encoded = encode(t);
            let text = escape(&encoded);
            // The engine's importer doesn't decode `_xHHHH_` in inline strings.
            match write.style.is_some() && encoded == *t {
                true => (
                    Some("inlineStr"),
                    format!("<is><t xml:space=\"preserve\">{text}</t></is>"),
                ),
                false => (Some("str"), format!("<v>{text}</v>")),
            }
        }
    };
    tag.extend_attributes(cell_type.map(|t| ("t", t)));
    format!("<{}>{formula}{content}</c>", &*tag)
}

/// The writes left before `end`, as new cells and, outside `row`, new rows.
fn new_cells(writes: &mut BTreeMap<Position, Write>, end: Position, mut row: i32) -> String {
    let rest = writes.split_off(&end);
    let mut out = String::new();
    let open_row = row;
    for (position, write) in std::mem::replace(writes, rest) {
        if position.0 != row {
            let close = if row == open_row { "" } else { "</row>" };
            out += &format!("{close}<row r=\"{}\">", position.0);
            row = position.0;
        }
        let mut tag = BytesStart::new("c");
        tag.push_attribute(("r", cell_name(position).as_str()));
        if let Some(style) = write.style.filter(|s| *s != 0) {
            tag.push_attribute(("s", style.to_string().as_str()));
        }
        out += &cell_xml(tag, "", &write);
    }
    if row != open_row {
        out += "</row>";
    }
    out
}

fn position(cell: &BytesStart) -> Position {
    let reference = attribute(cell, "r").and_then(|r| parse_reference_a1(&r));
    reference.map_or((0, 0), |r| (r.row, r.column))
}

/// The formula cells inside merged ranges, which the engine loads as blank.
pub(crate) fn covered_formulas(
    part: &[u8],
    merged: &[MergedCell],
) -> Result<Vec<Position>, String> {
    let mut reader = Reader::from_reader(part);
    let (mut found, mut at) = (Vec::new(), (0, 0));
    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Eof => return Ok(found),
            Event::Start(e) if e.name().0 == "c" => at = position(&e),
            Event::Start(e) | Event::Empty(e) if e.name().0 == "f" => {
                let covers = |m: &MergedCell| m.contains(at.0, at.1) && (m.row, m.column) != at;
                if merged.iter().any(covers) {
                    found.push(at);
                }
            }
            _ => {}
        }
    }
}

/// A written cell while its children are read.
struct OpenCell {
    tag: BytesStart<'static>,
    formula: Range<usize>,
    write: Write,
}

/// The part with the writes made, and whether the sheet is protected. Besides
/// the written cells, the part loses the optional `<dimension>` and the `spans`
/// of the rows written to.
pub(crate) fn patch(
    part: &[u8],
    mut writes: BTreeMap<Position, Write>,
) -> Result<(Vec<u8>, bool), String> {
    let mut reader = Reader::from_reader(part);
    let mut out = Vec::with_capacity(part.len() + 1024);
    let mut at = (0, 0);
    let mut open: Option<OpenCell> = None;
    let mut protected = false;
    loop {
        let start = reader.buffer_position() as usize;
        let event = reader.read_event().map_err(|e| e.to_string())?;
        let end = reader.buffer_position() as usize;
        let empty = matches!(event, Event::Empty(_));
        if let Some(cell) = open.as_mut() {
            match event {
                Event::Start(e) if e.name().0 == "f" => cell.formula = start..end,
                Event::Empty(e) if e.name().0 == "f" => cell.formula = start..end,
                Event::End(e) if e.name().0 == "f" => cell.formula.end = end,
                Event::End(e) if e.name().0 == "c" => {
                    let formula = String::from_utf8_lossy(&part[cell.formula.clone()]);
                    out.extend(cell_xml(cell.tag.clone(), &formula, &cell.write).bytes());
                    open = None;
                }
                Event::Eof => return Err("a cell isn't closed".to_string()),
                _ => {}
            }
            continue;
        }
        match &event {
            Event::Eof => break,
            Event::Start(e) | Event::Empty(e) => match e.name().0 {
                "dimension" => continue,
                "sheetProtection" => protected = is_true(e, "sheet"),
                "sheetData" if empty => {
                    out.extend(b"<sheetData>");
                    out.extend(new_cells(&mut writes, (i32::MAX, 0), 0).bytes());
                    out.extend(b"</sheetData>");
                    continue;
                }
                "row" => {
                    let row = attribute(e, "r").and_then(|r| r.parse().ok()).unwrap_or(0);
                    if row <= at.0 {
                        return Err("its rows are not numbered in order".to_string());
                    }
                    out.extend(new_cells(&mut writes, (row, 0), 0).bytes());
                    at = (row, 0);
                    if writes.range((row, 0)..(row + 1, 0)).next().is_some() {
                        out.extend(format!("<{}>", &*without(e, &["spans"])).bytes());
                        if empty {
                            out.extend(new_cells(&mut writes, (row + 1, 0), row).bytes());
                            out.extend(b"</row>");
                        }
                        continue;
                    }
                }
                "c" => {
                    let position = position(e);
                    if position.0 != at.0 || position <= at {
                        return Err("its cells are out of order".to_string());
                    }
                    at = position;
                    out.extend(new_cells(&mut writes, position, position.0).bytes());
                    if let Some(write) = writes.remove(&position) {
                        let has_metadata = ["cm", "vm"].iter().any(|a| attribute(e, a).is_some());
                        if write.style.is_some() && has_metadata {
                            let name = cell_name(position);
                            return Err(format!("{name} carries cell metadata (cm/vm)"));
                        }
                        // Value metadata belongs to the result it was written with.
                        let tag = without(e, &["t", "vm"]);
                        match empty {
                            true => out.extend(cell_xml(tag, "", &write).bytes()),
                            false => {
                                open = Some(OpenCell {
                                    tag,
                                    formula: 0..0,
                                    write,
                                })
                            }
                        }
                        continue;
                    }
                }
                _ => {}
            },
            Event::End(e) => match e.name().0 {
                "dimension" => continue,
                "row" => out.extend(new_cells(&mut writes, (at.0 + 1, 0), at.0).bytes()),
                "sheetData" => out.extend(new_cells(&mut writes, (i32::MAX, 0), 0).bytes()),
                _ => {}
            },
            _ => {}
        }
        out.extend(&part[start..end]);
    }
    match writes.is_empty() {
        true => Ok((out, protected)),
        false => Err("its cells can't be found".to_string()),
    }
}
