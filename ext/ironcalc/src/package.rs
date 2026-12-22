use std::io::{Cursor, Read};

use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use serde::Serialize;
use zip::ZipArchive;

#[derive(Serialize)]
struct Entry {
    name: String,
    size: u64,
    compressed_size: u64,
}

#[derive(Serialize)]
struct Sheet {
    name: String,
    part: String,
}

/// What `IronCalc.inspect_xlsx` reports.
#[derive(Serialize)]
pub(crate) struct Inspection {
    entries: Vec<Entry>,
    sheets: Vec<Sheet>,
    problems: Vec<String>,
}

pub(crate) fn inspect(package: &[u8]) -> Result<Inspection, String> {
    let mut problems = problems(package)?;
    let mut archive = ZipArchive::new(Cursor::new(package)).map_err(|e| e.to_string())?;
    let mut entries = Vec::new();
    for index in 0..archive.len() {
        let file = archive.by_index_raw(index).map_err(|e| e.to_string())?;
        entries.push(Entry {
            name: file.name().map_err(|e| e.to_string())?.into_owned(),
            size: file.size(),
            compressed_size: file.compressed_size(),
        });
    }
    let sheets = worksheets(package)?;
    let settings = unsupported_settings(package)?;
    problems.extend(settings.iter().map(|s| format!("the workbook uses {s}")));
    Ok(Inspection {
        entries,
        sheets: sheets
            .into_iter()
            .map(|(name, part)| Sheet { name, part })
            .collect(),
        problems,
    })
}

/// What keeps the entries from being read or copied as they are, or Err if the
/// package isn't a zip that can be read.
pub(crate) fn problems(package: &[u8]) -> Result<Vec<String>, String> {
    let mut archive =
        ZipArchive::new(Cursor::new(package)).map_err(|e| format!("not a readable zip: {e}"))?;
    let mut problems = Vec::new();
    if archive.has_duplicate_names() {
        problems.push("the zip has duplicate entries".to_string());
    }
    for index in 0..archive.len() {
        let file = archive.by_index_raw(index).map_err(|e| e.to_string())?;
        // A raw copy would lose the flag and leave the entry unreadable.
        if file.encrypted() {
            problems.push("the zip has encrypted entries".to_string());
            break;
        }
    }
    Ok(problems)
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
pub(crate) fn elements(xml: &[u8], names: &[&str]) -> Result<Vec<BytesStart<'static>>, String> {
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

/// The settings that make Excel calculate differently from IronCalc, which
/// ignores them.
pub(crate) fn unsupported_settings(package: &[u8]) -> Result<Vec<&'static str>, String> {
    let workbook = read(package, "xl/workbook.xml")?;
    let settings = elements(&workbook, &["workbookPr", "calcPr"])?;
    let full_precision = |e: &BytesStart| attribute(e, "fullPrecision");
    let rounds = |value: String| value == "0" || value == "false";
    let found = [
        (
            settings.iter().any(|e| is_true(e, "date1904")),
            "1904 dates",
        ),
        (
            settings.iter().filter_map(full_precision).any(rounds),
            "precision as displayed",
        ),
    ];
    Ok(found
        .into_iter()
        .filter(|(uses, _)| *uses)
        .map(|(_, s)| s)
        .collect())
}
