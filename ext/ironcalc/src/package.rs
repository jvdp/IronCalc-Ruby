use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};

use quick_xml::escape::unescape;
use quick_xml::events::Event;
use quick_xml::name::{Namespace, ResolveResult};
use quick_xml::{NsReader, XmlVersion};
use serde::Serialize;
use zip::ZipArchive;

const WORKBOOK: &str = "xl/workbook.xml";
const WORKBOOK_RELS: &str = "xl/_rels/workbook.xml.rels";
const RELATIONSHIPS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

/// The most `inspect` unpacks of each of these two parts.
const MAX_INSPECTED: u64 = 32 << 20;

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
    let problems = problems(package)?;
    let mut archive = ZipArchive::new(Cursor::new(package)).map_err(|e| e.to_string())?;
    let mut entries = Vec::new();
    let mut is_readable = true;
    for index in 0..archive.len() {
        let file = archive.by_index_raw(index).map_err(|e| e.to_string())?;
        let entry = Entry {
            name: file.name().map_err(|e| e.to_string())?.into_owned(),
            size: file.size(),
            compressed_size: file.compressed_size(),
        };
        if [WORKBOOK, WORKBOOK_RELS].contains(&entry.name.as_str()) {
            // Reading an entry fails when it turns out larger than it declares.
            if entry.size > MAX_INSPECTED {
                return Err(format!("{} is larger than 32 MB", entry.name));
            }
            is_readable &= !file.encrypted();
        }
        entries.push(entry);
    }
    let sheets = match is_readable {
        true => worksheets(package)?,
        false => Vec::new(),
    };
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

/// Some attributes of each element with this local name. As in the engine, an
/// attribute matches by its namespace, and one with an undeclared prefix has none.
fn attributes<const N: usize>(
    xml: &[u8],
    element: &str,
    wanted: [(Option<&str>, &str); N],
) -> Result<Vec<[Option<String>; N]>, String> {
    let mut reader = NsReader::from_reader(xml);
    let mut found = Vec::new();
    loop {
        let start = match reader.read_event().map_err(|e| e.to_string())? {
            Event::Eof => return Ok(found),
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == element => e,
            _ => continue,
        };
        let mut values = [const { None }; N];
        for attribute in start.attributes() {
            let attribute = attribute.map_err(|e| e.to_string())?;
            let (namespace, name) = reader.resolver().resolve_attribute(attribute.key);
            let namespace = match namespace {
                ResolveResult::Bound(Namespace(n)) => Some(unescape(n).map_err(|e| e.to_string())?),
                _ => None,
            };
            let this = (namespace.as_deref(), name.as_ref());
            let Some(at) = wanted.iter().position(|w| *w == this) else {
                continue;
            };
            let value = attribute.normalized_value(XmlVersion::Implicit1_0);
            values[at].get_or_insert(value.map_err(|e| e.to_string())?.into_owned());
        }
        found.push(values);
    }
}

/// The name and part of each worksheet, in the order the engine loads them. No
/// two share a part: a small file could repeat a long part name very often.
pub(crate) fn worksheets(package: &[u8]) -> Result<Vec<(String, String)>, String> {
    let wanted = [(None, "Id"), (None, "Type"), (None, "Target")];
    let mut rels = HashMap::new();
    for rel in attributes(&read(package, WORKBOOK_RELS)?, "Relationship", wanted)? {
        let [Some(id), Some(kind), Some(target)] = rel else {
            return Err(format!("{WORKBOOK_RELS}: a relationship is incomplete"));
        };
        rels.insert(id, (kind, target));
    }
    let wanted = [(None, "name"), (Some(RELATIONSHIPS), "id")];
    let (mut sheets, mut parts) = (Vec::new(), HashSet::new());
    for sheet in attributes(&read(package, WORKBOOK)?, "sheet", wanted)? {
        let [Some(name), Some(id)] = sheet else {
            return Err(format!("{WORKBOOK}: a sheet has no name or relationship"));
        };
        let Some((kind, target)) = rels.get(&id) else {
            return Err(format!(
                "{WORKBOOK}: sheet {name:?} has no relationship {id:?}"
            ));
        };
        if !kind.ends_with("worksheet") {
            continue;
        }
        let part = match target.strip_prefix('/') {
            Some(absolute) => absolute.to_string(),
            None => format!("xl/{target}"),
        };
        if !parts.insert(part.clone()) {
            return Err(format!(
                "{WORKBOOK}: sheet {name:?} shares its part with another"
            ));
        }
        sheets.push((name, part));
    }
    Ok(sheets)
}
