use std::collections::{HashMap, HashSet};
use std::io::{BufReader, Cursor};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zip::result::ZipResult;
use zip::ZipArchive;

const WORKBOOK: &str = "xl/workbook.xml";
const WORKBOOK_RELS: &str = "xl/_rels/workbook.xml.rels";
const MAX_PARSED: u64 = 32 << 20;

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
    let files = files(&mut archive).map_err(|e| e.to_string())?;
    let (sheets, unreadable) = match worksheets(&mut archive) {
        Ok(sheets) => (sheets, None),
        Err(problem) => (Vec::new(), Some(problem)),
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

fn parse<T: DeserializeOwned>(archive: &mut Archive, name: &str) -> Result<T, String> {
    let file = archive.by_name(name).map_err(|e| format!("{name}: {e}"))?;
    // Reading a file fails when it turns out larger than it declares.
    if file.size() > MAX_PARSED {
        return Err(format!("{name} is larger than 32 MB"));
    }
    quick_xml::de::from_reader(BufReader::new(file)).map_err(|e| format!("{name}: {e}"))
}

/// The worksheets in the order the engine loads them. No two share a file: a
/// small xlsx could repeat a long file name very often.
fn worksheets(archive: &mut Archive) -> Result<Vec<Sheet>, String> {
    let rels: Relationships = parse(archive, WORKBOOK_RELS)?;
    let rels = rels
        .relationships
        .into_iter()
        .map(|r| (r.id.clone(), r))
        .collect();
    let workbook: Workbook = parse(archive, WORKBOOK)?;
    let mut files = HashSet::new();
    let sheets = workbook.sheets.sheet.into_iter();
    let worksheets = sheets.filter_map(|tag| worksheet(tag, &rels).transpose());
    worksheets
        .map(|sheet| match sheet? {
            sheet if files.insert(sheet.file.clone()) => Ok(sheet),
            Sheet { name, .. } => Err(format!("sheet {name:?} shares its file with another")),
        })
        .collect()
}

fn worksheet(
    SheetTag { name, id }: SheetTag,
    rels: &HashMap<String, Relationship>,
) -> Result<Option<Sheet>, String> {
    let rel = rels.get(&id);
    let rel = rel.ok_or_else(|| format!("sheet {name:?} has no relationship {id:?}"))?;
    let file = match rel.target.strip_prefix('/') {
        Some(absolute) => absolute.to_string(),
        None => format!("xl/{}", rel.target),
    };
    Ok(rel
        .kind
        .ends_with("worksheet")
        .then_some(Sheet { name, file }))
}
