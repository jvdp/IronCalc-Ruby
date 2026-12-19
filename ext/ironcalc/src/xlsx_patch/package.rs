use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{Cursor, Read, Write};

use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// Why the package can't be patched, if it can't.
pub(crate) fn check(package: &[u8]) -> Result<(), String> {
    let mut archive =
        ZipArchive::new(Cursor::new(package)).map_err(|e| format!("not a readable zip: {e}"))?;
    if archive.has_duplicate_names() {
        return Err("the zip has duplicate entries".to_string());
    }
    for index in 0..archive.len() {
        let file = archive.by_index_raw(index).map_err(|e| e.to_string())?;
        // A raw copy would lose the flag and leave the entry unreadable.
        if file.encrypted() {
            return Err("the zip has encrypted entries".to_string());
        }
    }
    Ok(())
}

/// The inflated XML of an entry, without its byte order mark.
pub(crate) fn read(package: &[u8], name: &str) -> Result<Vec<u8>, String> {
    let mut archive = ZipArchive::new(Cursor::new(package)).map_err(|e| e.to_string())?;
    let mut file = archive.by_name(name).map_err(|e| format!("{name}: {e}"))?;
    // The size the entry declares can be anything.
    let mut content = Vec::new();
    file.read_to_end(&mut content)
        .map_err(|e| format!("{name}: {e}"))?;
    if content.starts_with(b"\xEF\xBB\xBF") {
        content.drain(..3);
    }
    Ok(content)
}

/// Why a rewritten part can't be saved: XML that doesn't parse, or an encoding
/// other than the UTF-8 it is written in.
pub(crate) fn check_xml(xml: &[u8]) -> Result<(), String> {
    let invalid = |e: String| format!("it would not be valid XML: {e}");
    let mut reader = Reader::from_reader(xml);
    let mut depth = 0;
    loop {
        let event = reader.read_event().map_err(|e| invalid(e.to_string()))?;
        match &event {
            Event::Decl(declaration) => match declaration.encoding() {
                Some(Ok(encoding)) if !encoding.eq_ignore_ascii_case("utf-8") => {
                    return Err(format!("it is encoded as {encoding}"));
                }
                _ => {}
            },
            Event::Start(e) | Event::Empty(e) => {
                for attribute in e.attributes() {
                    attribute.map_err(|e| invalid(e.to_string()))?;
                }
                depth += i32::from(matches!(event, Event::Start(_)));
            }
            Event::End(_) => depth -= 1,
            Event::Eof if depth == 0 => return Ok(()),
            Event::Eof => return Err(invalid("an element isn't closed".to_string())),
            _ => {}
        }
    }
}

/// The package with the entries in `replaced` compressed afresh and the
/// compressed data of every other entry copied as it is.
pub(crate) fn rebuild(
    package: &[u8],
    replaced: &HashMap<String, Vec<u8>>,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut archive = ZipArchive::new(Cursor::new(package))?;
    let mut writer = ZipWriter::new(Cursor::new(Vec::with_capacity(package.len())));
    writer.set_raw_comment(archive.comment().into())?;
    for index in 0..archive.len() {
        let file = archive.by_index_raw(index)?;
        let name = file.name()?.into_owned();
        match replaced.get(&name) {
            Some(content) => {
                let options = file
                    .options()
                    .compression_method(CompressionMethod::Deflated);
                writer.start_file(name, options)?;
                writer.write_all(content)?;
            }
            None => writer.raw_copy_file(file)?,
        }
    }
    Ok(writer.finish()?.into_inner())
}

/// An attribute's value with entities resolved, by local name.
pub(crate) fn attribute(element: &BytesStart, name: &str) -> Option<String> {
    let found = element
        .attributes()
        .flatten()
        .find(|a| a.key.local_name().as_ref() == name)?;
    let value = found.normalized_value(XmlVersion::Implicit1_0).ok()?;
    Some(value.into_owned())
}

pub(crate) fn is_true(element: &BytesStart, name: &str) -> bool {
    attribute(element, name).is_some_and(|value| value == "1" || value == "true")
}

/// The start tags with one of these local names, in document order.
fn elements(xml: &[u8], names: &[&str]) -> Result<Vec<BytesStart<'static>>, String> {
    let mut reader = Reader::from_reader(xml);
    let mut found = Vec::new();
    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Eof => return Ok(found),
            Event::Start(e) | Event::Empty(e) if names.contains(&e.local_name().as_ref()) => {
                found.push(e.into_owned())
            }
            _ => {}
        }
    }
}

/// The name and part of each worksheet, in the order the engine loads them.
pub(crate) fn worksheets(package: &[u8]) -> Result<Vec<(String, String)>, String> {
    let rels = read(package, "xl/_rels/workbook.xml.rels")?;
    let rels = elements(&rels, &["Relationship"])?;
    let sheets = elements(&read(package, "xl/workbook.xml")?, &["sheet"])?;
    let part = |sheet: &BytesStart| {
        let id = attribute(sheet, "id");
        let rel = rels.iter().find(|rel| attribute(rel, "Id") == id)?;
        let target = attribute(rel, "Target")?;
        let part = match target.strip_prefix('/') {
            Some(absolute) => absolute.to_string(),
            None => format!("xl/{target}"),
        };
        let is_worksheet = attribute(rel, "Type")?.ends_with("worksheet");
        is_worksheet.then_some((attribute(sheet, "name")?, part))
    };
    Ok(sheets.iter().filter_map(part).collect())
}

/// A setting that makes Excel calculate differently from IronCalc, which
/// ignores it.
pub(crate) fn unsupported_setting(package: &[u8]) -> Result<Option<&'static str>, String> {
    let workbook = read(package, "xl/workbook.xml")?;
    let settings = elements(&workbook, &["workbookPr", "calcPr"])?;
    let full_precision = |e: &BytesStart| attribute(e, "fullPrecision");
    if settings.iter().any(|e| is_true(e, "date1904")) {
        return Ok(Some("1904 dates"));
    }
    let rounds = |value: String| value == "0" || value == "false";
    let rounded = settings.iter().filter_map(full_precision).any(rounds);
    Ok(rounded.then_some("precision as displayed"))
}

/// The elements of a workbook that a `<calcPr>` can follow directly.
const BEFORE_CALC_PR: [&str; 4] = [
    "sheets",
    "functionGroups",
    "externalReferences",
    "definedNames",
];

/// `xl/workbook.xml` with `fullCalcOnLoad="1"`, or None if it has it already.
pub(crate) fn full_calc_on_load(workbook: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let mut reader = Reader::from_reader(workbook);
    // Without a calcPr, one goes after the last of the elements before it.
    let mut place = 0..0;
    let mut tag = BytesStart::new("calcPr");
    let mut close = "/>";
    loop {
        let start = reader.buffer_position() as usize;
        let event = reader.read_event().map_err(|e| e.to_string())?;
        let end = reader.buffer_position() as usize;
        let empty = matches!(event, Event::Empty(_));
        match event {
            Event::Eof => break,
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == "calcPr" => {
                if is_true(&e, "fullCalcOnLoad") {
                    return Ok(None);
                }
                tag = without(&e, &["fullCalcOnLoad"]);
                place = start..end;
                close = if empty { "/>" } else { ">" };
                break;
            }
            Event::End(e) if BEFORE_CALC_PR.contains(&e.local_name().as_ref()) => {
                place = end..end;
                let prefix = e.name().0.trim_end_matches(e.local_name().as_ref());
                tag = BytesStart::new(format!("{prefix}calcPr"));
            }
            Event::Empty(e) if BEFORE_CALC_PR.contains(&e.local_name().as_ref()) => {
                place = end..end;
            }
            _ => {}
        }
    }
    tag.push_attribute(("fullCalcOnLoad", "1"));
    let tag = format!("<{}{close}", &*tag);
    Ok(Some(
        [
            &workbook[..place.start],
            tag.as_bytes(),
            &workbook[place.end..],
        ]
        .concat(),
    ))
}

/// The tag without some of its attributes; the others keep their values.
pub(crate) fn without(element: &BytesStart, dropped: &[&str]) -> BytesStart<'static> {
    let mut tag = BytesStart::new(element.name().0.to_string());
    for mut attribute in element.attributes().flatten() {
        if !dropped.contains(&attribute.key.0) {
            // A value in single quotes can hold double ones.
            attribute.value = Cow::Owned(attribute.value.replace('"', "&quot;"));
            tag.push_attribute(attribute);
        }
    }
    tag
}

/// Whether each `cellXfs` entry locks its cells, which is the default.
pub(crate) fn locked_styles(styles: &[u8]) -> Result<Vec<bool>, String> {
    let mut locked = Vec::new();
    for element in elements(
        styles,
        &["cellXfs", "xf", "protection", "cellStyles", "dxfs"],
    )? {
        match element.local_name().as_ref() {
            "cellXfs" => locked.clear(),
            "xf" => locked.push(true),
            "protection" => {
                let value = attribute(&element, "locked");
                if let Some(last) = locked.last_mut() {
                    *last = !value.is_some_and(|v| v == "0" || v == "false");
                }
            }
            _ => break,
        }
    }
    Ok(locked)
}
