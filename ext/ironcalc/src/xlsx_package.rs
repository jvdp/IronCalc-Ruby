use std::collections::{HashMap, HashSet};
use std::io::{self, Cursor};

use quick_xml::DeError;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zip::result::ZipResult;
use zip::ZipArchive;

use crate::xml::Tags;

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

/// The text of a file in the zip, without the byte order mark that some
/// programs put in front.
pub(crate) fn read(archive: &mut Archive, file: &str) -> Result<String, String> {
    let zipped = archive.by_name(file).map_err(|e| format!("{file}: {e}"))?;
    let xml = io::read_to_string(zipped).map_err(|e| format!("{file}: {e}"))?;
    Ok(xml.trim_start_matches('\u{feff}').to_string())
}

pub(crate) fn read_tags<T: DeserializeOwned>(
    archive: &mut Archive,
    file: &str,
    name: &str,
) -> Result<Vec<T>, String> {
    let zipped = archive.by_name(file);
    if zipped.is_ok_and(|zipped| zipped.size() > MAX_PARSED) {
        return Err(format!("{file} is larger than 32 MB"));
    }
    find_tags(&read(archive, file)?, name).map_err(|e| format!("{file}: {e}"))
}

/// The tags with this name at any depth, as the engine finds them.
pub(crate) fn find_tags<T: DeserializeOwned>(xml: &str, name: &str) -> Result<Vec<T>, DeError> {
    let mut found = Vec::new();
    for tag in Tags::new(xml) {
        let tag = tag?;
        if tag.local_name() == name && !tag.is_end {
            found.push(tag.attributes()?);
        }
    }
    Ok(found)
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

/// The files of one kind that belong to a sheet, such as its tables.
pub(crate) fn related_files(
    archive: &mut Archive,
    sheet_file: &str,
    kind: &str,
) -> Result<Vec<String>, String> {
    let (folder, name) = sheet_file.rsplit_once('/').unwrap_or_default();
    let rels = format!("{folder}/_rels/{name}.rels");
    if archive.index_for_name(&rels).is_none() {
        return Ok(Vec::new());
    }
    let rels: Vec<Relationship> = read_tags(archive, &rels, "Relationship")?;
    let rels = rels.iter().filter(|rel| rel.kind.ends_with(kind));
    let files = rels.map(|rel| resolve(folder, &rel.target));
    // Reading a large file again for every link to it could take minutes.
    let mut seen = HashSet::new();
    Ok(files.filter(|file| seen.insert(file.clone())).collect())
}

/// The path in the zip of a file that is given as seen from a folder.
fn resolve(folder: &str, target: &str) -> String {
    if let Some(absolute) = target.strip_prefix('/') {
        return absolute.to_string();
    }
    let mut path: Vec<&str> = folder.split('/').collect();
    for step in target.split('/') {
        match step {
            "." => {}
            ".." => drop(path.pop()),
            step => path.push(step),
        }
    }
    path.join("/")
}
