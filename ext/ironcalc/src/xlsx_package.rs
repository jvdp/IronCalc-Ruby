use std::collections::{HashMap, HashSet};
use std::io::{BufReader, Cursor};

use quick_xml::events::Event;
use quick_xml::{Reader, XmlVersion};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zip::result::ZipResult;
use zip::ZipArchive;

const WORKBOOK: &str = "xl/workbook.xml";
const WORKBOOK_RELS: &str = "xl/_rels/workbook.xml.rels";
const MAX_PARSED: u64 = 32 << 20;
const MAX_MESSAGE: usize = 300;

type Archive<'a> = ZipArchive<Cursor<&'a [u8]>>;

#[derive(Serialize)]
struct File {
    name: String,
    size: u64,
    compressed_size: u64,
    #[serde(skip)]
    encrypted: bool,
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
    let mut archive =
        ZipArchive::new(Cursor::new(package)).map_err(|e| format!("not a readable zip: {e}"))?;
    let files = files(&mut archive).map_err(|e| format!("not a readable zip: {e}"))?;
    let (sheets, unreadable) = match worksheets(&mut archive, &files) {
        Ok(sheets) => (sheets, None),
        // It can quote names from the file.
        Err(problem) => (
            Vec::new(),
            Some(problem.chars().take(MAX_MESSAGE).collect()),
        ),
    };
    let problem = |applies: bool, problem: &str| applies.then(|| problem.to_string());
    let problems = [
        problem(archive.has_duplicate_names(), "the zip has duplicate files"),
        problem(
            files.iter().any(|f| f.encrypted),
            "the zip has encrypted files",
        ),
        unreadable,
    ];
    Ok(Inspection {
        files,
        sheets,
        problems: problems.into_iter().flatten().collect(),
    })
}

fn files(archive: &mut Archive) -> ZipResult<Vec<File>> {
    let indexes = 0..archive.len();
    let file = |index| {
        let file = archive.by_index_raw(index)?;
        Ok(File {
            name: file.name()?.into_owned(),
            size: file.size(),
            compressed_size: file.compressed_size(),
            encrypted: file.encrypted(),
        })
    };
    indexes.map(file).collect()
}

#[derive(Deserialize)]
struct SheetTag {
    name: String,
    id: String,
}

#[derive(Deserialize)]
struct Relationship {
    #[serde(rename = "Id")]
    id: String,
    #[serde(rename = "Type")]
    kind: String,
    #[serde(rename = "Target")]
    target: String,
}

/// The tags with this name at any depth, as the engine finds them.
fn tags<T: DeserializeOwned>(
    archive: &mut Archive,
    file: &str,
    tag: &str,
) -> Result<Vec<T>, String> {
    let zipped = archive.by_name(file).map_err(|e| format!("{file}: {e}"))?;
    // Reading a file fails when it turns out larger than it declares.
    if zipped.size() > MAX_PARSED {
        return Err(format!("{file} is larger than 32 MB"));
    }
    let mut reader = Reader::from_reader(BufReader::new(zipped));
    let (mut buffer, mut found) = (Vec::new(), Vec::new());
    loop {
        let event = reader.read_event_into(&mut buffer);
        match event.map_err(|e| format!("{file}: {e}"))? {
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == tag => {
                let attributes = e.attributes().into_map_access(XmlVersion::Implicit1_0, "");
                found.push(T::deserialize(attributes).map_err(|e| format!("{file}: {e}"))?);
            }
            Event::Eof => return Ok(found),
            _ => {}
        }
        buffer.clear();
    }
}

/// The worksheets in the order the engine loads them. No two share a file: a
/// small xlsx could repeat a long file name very often.
fn worksheets(archive: &mut Archive, files: &[File]) -> Result<Vec<Sheet>, String> {
    let rels: Vec<Relationship> = tags(archive, WORKBOOK_RELS, "Relationship")?;
    let rels = rels.into_iter().map(|r| (r.id.clone(), r)).collect();
    let mut unused: HashSet<&str> = files.iter().map(|f| f.name.as_str()).collect();
    let sheets = tags(archive, WORKBOOK, "sheet")?.into_iter();
    let worksheets = sheets.filter_map(|tag| worksheet(tag, &rels).transpose());
    worksheets
        .map(|sheet| match sheet? {
            sheet if unused.remove(sheet.file.as_str()) => Ok(sheet),
            Sheet { name, file } => Err(format!("sheet \"{name}\" has no file of its own: {file}")),
        })
        .collect()
}

fn worksheet(
    SheetTag { name, id }: SheetTag,
    rels: &HashMap<String, Relationship>,
) -> Result<Option<Sheet>, String> {
    let rel = rels.get(&id);
    let rel = rel.ok_or_else(|| format!("sheet \"{name}\" has no relationship \"{id}\""))?;
    let file = match rel.target.strip_prefix('/') {
        Some(absolute) => absolute.to_string(),
        None => format!("xl/{}", rel.target),
    };
    Ok(rel
        .kind
        .ends_with("worksheet")
        .then_some(Sheet { name, file }))
}
