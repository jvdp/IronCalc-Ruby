use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Cursor};

use quick_xml::events::Event;
use quick_xml::{DeError, Reader, XmlVersion};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zip::result::ZipResult;
use zip::ZipArchive;

pub(crate) const WORKBOOK: &str = "xl/workbook.xml";
const WORKBOOK_RELS: &str = "xl/_rels/workbook.xml.rels";
const MAX_PARSED: u64 = 32 << 20;
const MAX_MESSAGE: usize = 300;

pub(crate) type Archive<'a> = ZipArchive<Cursor<&'a [u8]>>;

#[derive(Serialize)]
struct File {
    name: String,
    size: u64,
    compressed_size: u64,
}

#[derive(Serialize)]
pub(crate) struct Sheet {
    pub(crate) name: String,
    pub(crate) file: String,
}

#[derive(Serialize)]
pub(crate) struct Inspection {
    files: Vec<File>,
    pub(crate) sheets: Vec<Sheet>,
    pub(crate) problems: Vec<String>,
}

pub(crate) fn inspect(package: &[u8]) -> Result<Inspection, String> {
    let mut archive =
        ZipArchive::new(Cursor::new(package)).map_err(|e| format!("not a readable zip: {e}"))?;
    let files = files(&mut archive).map_err(|e| format!("not a readable zip: {e}"))?;
    let (sheets, unreadable) = match worksheets(&mut archive, &files) {
        Ok(sheets) => (sheets, None),
        // It can quote a name of any length from the file.
        Err(problem) => (
            Vec::new(),
            Some(problem.chars().take(MAX_MESSAGE).collect()),
        ),
    };
    let duplicates = archive
        .has_duplicate_names()
        .then(|| "the zip has duplicate files".to_string());
    Ok(Inspection {
        files,
        sheets,
        problems: duplicates.into_iter().chain(unreadable).collect(),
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

fn read_tags<T: DeserializeOwned>(
    archive: &mut Archive,
    file: &str,
    tag: &str,
) -> Result<Vec<T>, String> {
    let zipped = archive.by_name(file).map_err(|e| format!("{file}: {e}"))?;
    if zipped.size() > MAX_PARSED {
        return Err(format!("{file} is larger than 32 MB"));
    }
    find_tags(BufReader::new(zipped), tag).map_err(|e| format!("{file}: {e}"))
}

/// The tags with this name at any depth, as the engine finds them.
fn find_tags<T: DeserializeOwned>(xml: impl BufRead, tag: &str) -> Result<Vec<T>, DeError> {
    let mut reader = Reader::from_reader(xml);
    let mut found = Vec::new();
    loop {
        match reader.read_event_into(&mut Vec::new())? {
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == tag => {
                let attributes = e.attributes().into_map_access(XmlVersion::Implicit1_0, "");
                found.push(T::deserialize(attributes)?);
            }
            Event::Eof => return Ok(found),
            _ => {}
        }
    }
}

/// The worksheets in the order the engine loads them. No two share a file, or
/// a small xlsx could repeat a long file name until memory runs out.
fn worksheets(archive: &mut Archive, files: &[File]) -> Result<Vec<Sheet>, String> {
    let rels: Vec<Relationship> = read_tags(archive, WORKBOOK_RELS, "Relationship")?;
    let rels = rels.into_iter().map(|r| (r.id.clone(), r)).collect();
    let mut unused: HashSet<&str> = files.iter().map(|f| f.name.as_str()).collect();
    let sheets = read_tags(archive, WORKBOOK, "sheet")?.into_iter();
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
