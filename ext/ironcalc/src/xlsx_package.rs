use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zip::ZipArchive;

const WORKBOOK: &str = "xl/workbook.xml";
const WORKBOOK_RELS: &str = "xl/_rels/workbook.xml.rels";
const MAX_INSPECTED: u64 = 32 << 20;

#[derive(Serialize)]
struct File {
    name: String,
    size: u64,
    compressed_size: u64,
}

#[derive(Serialize)]
struct Sheet {
    name: String,
    file: String,
}

#[derive(Serialize)]
pub(crate) struct Inspection {
    files: Vec<File>,
    sheets: Vec<Sheet>,
    problems: Vec<String>,
}

pub(crate) fn inspect(package: &[u8]) -> Result<Inspection, String> {
    let problems = problems(package)?;
    let mut archive = ZipArchive::new(Cursor::new(package)).map_err(|e| e.to_string())?;
    let mut files = Vec::new();
    let mut is_readable = true;
    for index in 0..archive.len() {
        let zipped = archive.by_index_raw(index).map_err(|e| e.to_string())?;
        let file = File {
            name: zipped.name().map_err(|e| e.to_string())?.into_owned(),
            size: zipped.size(),
            compressed_size: zipped.compressed_size(),
        };
        if [WORKBOOK, WORKBOOK_RELS].contains(&file.name.as_str()) {
            // Reading a file fails when it turns out larger than it declares.
            if file.size > MAX_INSPECTED {
                return Err(format!("{} is larger than 32 MB", file.name));
            }
            is_readable &= !zipped.encrypted();
        }
        files.push(file);
    }
    let sheets = match is_readable {
        true => worksheets(package)?,
        false => Vec::new(),
    };
    Ok(Inspection {
        files,
        sheets: sheets
            .into_iter()
            .map(|(name, file)| Sheet { name, file })
            .collect(),
        problems,
    })
}

pub(crate) fn problems(package: &[u8]) -> Result<Vec<String>, String> {
    let mut archive =
        ZipArchive::new(Cursor::new(package)).map_err(|e| format!("not a readable zip: {e}"))?;
    let mut problems = Vec::new();
    if archive.has_duplicate_names() {
        problems.push("the zip has duplicate files".to_string());
    }
    for index in 0..archive.len() {
        let file = archive.by_index_raw(index).map_err(|e| e.to_string())?;
        if file.encrypted() {
            problems.push("the zip has encrypted files".to_string());
            break;
        }
    }
    Ok(problems)
}

pub(crate) fn read(package: &[u8], name: &str) -> Result<Vec<u8>, String> {
    let mut archive = ZipArchive::new(Cursor::new(package)).map_err(|e| e.to_string())?;
    let mut file = archive.by_name(name).map_err(|e| format!("{name}: {e}"))?;
    // Not sized up front: the size the file declares can be anything.
    let mut content = Vec::new();
    file.read_to_end(&mut content)
        .map_err(|e| format!("{name}: {e}"))?;
    if content.starts_with(b"\xEF\xBB\xBF") {
        content.drain(..3);
    }
    Ok(content)
}

#[derive(Deserialize)]
struct Workbook {
    sheets: Sheets,
}

#[derive(Deserialize)]
struct Sheets {
    #[serde(default)]
    sheet: Vec<SheetTag>,
}

#[derive(Deserialize)]
struct SheetTag {
    #[serde(rename = "@name")]
    name: String,
    #[serde(rename = "@id")]
    id: String,
}

#[derive(Deserialize)]
struct Relationships {
    #[serde(default, rename = "Relationship")]
    relationships: Vec<Relationship>,
}

#[derive(Deserialize)]
struct Relationship {
    #[serde(rename = "@Id")]
    id: String,
    #[serde(rename = "@Type")]
    kind: String,
    #[serde(rename = "@Target")]
    target: String,
}

fn parse<T: DeserializeOwned>(package: &[u8], name: &str) -> Result<T, String> {
    let xml = read(package, name)?;
    quick_xml::de::from_reader(xml.as_slice()).map_err(|e| format!("{name}: {e}"))
}

/// The name and file of each worksheet, in the order the engine loads them. No
/// two share a file: a small xlsx could repeat a long file name very often.
pub(crate) fn worksheets(package: &[u8]) -> Result<Vec<(String, String)>, String> {
    let rels: Relationships = parse(package, WORKBOOK_RELS)?;
    let rels = rels.relationships.into_iter();
    let rels: HashMap<_, _> = rels.map(|rel| (rel.id, (rel.kind, rel.target))).collect();
    let workbook: Workbook = parse(package, WORKBOOK)?;
    let (mut sheets, mut files) = (Vec::new(), HashSet::new());
    for SheetTag { name, id } in workbook.sheets.sheet {
        let Some((kind, target)) = rels.get(&id) else {
            return Err(format!(
                "{WORKBOOK}: sheet {name:?} has no relationship {id:?}"
            ));
        };
        if !kind.ends_with("worksheet") {
            continue;
        }
        let file = match target.strip_prefix('/') {
            Some(absolute) => absolute.to_string(),
            None => format!("xl/{target}"),
        };
        if !files.insert(file.clone()) {
            return Err(format!(
                "{WORKBOOK}: sheet {name:?} shares its file with another"
            ));
        }
        sheets.push((name, file));
    }
    Ok(sheets)
}
