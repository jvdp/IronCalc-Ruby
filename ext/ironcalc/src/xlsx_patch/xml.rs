use std::ops::Range;

use quick_xml::events::{BytesRef, BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

/// An attribute as the file has it: the value still escaped.
pub(crate) struct Attribute {
    pub(crate) key: String,
    pub(crate) raw: String,
}

impl Attribute {
    /// `raw` must need no escaping.
    pub(crate) fn new(key: &str, raw: String) -> Attribute {
        let key = key.to_string();
        Attribute { key, raw }
    }

    /// The value with entities resolved, as the engine's importer reads it.
    pub(crate) fn value(&self) -> String {
        let attribute = quick_xml::events::attributes::Attribute {
            key: quick_xml::name::QName(&self.key),
            value: self.raw.as_str().into(),
        };
        attribute
            .normalized_value(XmlVersion::Implicit1_0)
            .map(|v| v.into_owned())
            .unwrap_or_else(|_| self.raw.clone())
    }
}

pub(crate) fn attributes(element: &BytesStart) -> Result<Vec<Attribute>, String> {
    element
        .attributes()
        .map(|attribute| {
            let attribute = attribute.map_err(|e| e.to_string())?;
            Ok(Attribute {
                key: attribute.key.0.to_string(),
                raw: attribute.value.into_owned(),
            })
        })
        .collect()
}

pub(crate) fn find<'a>(attributes: &'a [Attribute], key: &str) -> Option<&'a Attribute> {
    attributes.iter().find(|a| a.key == key)
}

pub(crate) fn is_true(attributes: &[Attribute], key: &str) -> bool {
    find(attributes, key).is_some_and(|a| matches!(a.value().as_str(), "1" | "true"))
}

/// A start tag from its parts; values are written as they were read.
pub(crate) fn start_tag(name: &str, attributes: &[Attribute], empty: bool) -> String {
    let mut tag = format!("<{name}");
    for attribute in attributes {
        let quote = if attribute.raw.contains('"') {
            '\''
        } else {
            '"'
        };
        tag.push_str(&format!(
            " {}={quote}{}{quote}",
            attribute.key, attribute.raw
        ));
    }
    tag.push_str(if empty { "/>" } else { ">" });
    tag
}

pub(crate) fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            // A literal CR would be read back as LF.
            '\r' => escaped.push_str("&#13;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

/// Whether XML 1.0 can hold every character of `text`.
pub(crate) fn can_hold(text: &str) -> bool {
    text.chars().all(|ch| {
        matches!(ch, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}')
            || ch >= '\u{10000}'
    })
}

fn escape_at(text: &str, at: usize) -> Option<char> {
    let candidate = text.get(at..at + 7)?;
    let hex = candidate.strip_prefix("_x")?.strip_suffix('_')?;
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    char::from_u32(u32::from_str_radix(hex, 16).ok()?)
}

/// Decodes Excel's `_xHHHH_` escapes in a `t="str"` value, as the importer does.
pub(crate) fn decode_escapes(text: &str) -> String {
    let mut decoded = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(ch) = text[at..].chars().next() {
        match escape_at(text, at) {
            Some(escaped) => {
                decoded.push(escaped);
                at += 7;
            }
            None => {
                decoded.push(ch);
                at += ch.len_utf8();
            }
        }
    }
    decoded
}

/// The inverse of [`decode_escapes`]: characters XML can't hold become
/// `_xHHHH_`, and a literal `_xHHHH_` keeps its underscore as `_x005F_`.
pub(crate) fn encode_escapes(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for (at, ch) in text.char_indices() {
        if ch == '_' && escape_at(text, at).is_some() {
            encoded.push_str("_x005F_");
        } else if can_hold(ch.encode_utf8(&mut [0; 4])) {
            encoded.push(ch);
        } else {
            encoded.push_str(&format!("_x{:04X}_", ch as u32));
        }
    }
    encoded
}

pub(crate) fn reference_text(reference: &BytesRef) -> Result<String, String> {
    if let Some(ch) = reference.resolve_char_ref().map_err(|e| e.to_string())? {
        return Ok(ch.to_string());
    }
    quick_xml::escape::resolve_predefined_entity(reference)
        .map(str::to_string)
        .ok_or_else(|| format!("unknown entity &{};", &**reference))
}

/// Walks a document, handing each event the byte range it occupies.
pub(crate) fn walk<'a>(
    xml: &'a [u8],
    mut visit: impl FnMut(Event<'a>, Range<usize>) -> Result<(), String>,
) -> Result<(), String> {
    let mut reader = Reader::from_reader(xml);
    loop {
        let start = reader.buffer_position() as usize;
        let event = reader.read_event().map_err(|e| e.to_string())?;
        let end = reader.buffer_position() as usize;
        if matches!(event, Event::Eof) {
            return Ok(());
        }
        visit(event, start..end)?;
    }
}

/// `(row, column)` of an A1 reference such as `B7`.
pub(crate) fn parse_cell(reference: &str) -> Option<(i32, i32)> {
    let split = reference.find(|c: char| c.is_ascii_digit())?;
    let (letters, digits) = reference.split_at(split);
    if letters.is_empty() || !letters.chars().all(|c| c.is_ascii_uppercase()) {
        return None;
    }
    let column = xlsx::base::expressions::utils::column_to_number(letters).ok()?;
    let row = digits.parse().ok()?;
    Some((row, column))
}

/// `(first row, first column, last row, last column)` of `A1:C3` or `A1`.
pub(crate) fn parse_range(reference: &str) -> Option<(i32, i32, i32, i32)> {
    let (first, last) = reference.split_once(':').unwrap_or((reference, reference));
    let (r1, c1) = parse_cell(first)?;
    let (r2, c2) = parse_cell(last)?;
    Some((r1.min(r2), c1.min(c2), r1.max(r2), c1.max(c2)))
}

pub(crate) fn cell_name(row: i32, column: i32) -> String {
    let letters = xlsx::base::expressions::utils::number_to_column(column).unwrap_or_default();
    format!("{letters}{row}")
}

pub(crate) fn range_name((r1, c1, r2, c2): &(i32, i32, i32, i32)) -> String {
    format!("{}:{}", cell_name(*r1, *c1), cell_name(*r2, *c2))
}
