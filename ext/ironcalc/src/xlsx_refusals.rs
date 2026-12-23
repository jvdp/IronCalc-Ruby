use serde::Deserialize;

use crate::xlsx_package::{read, read_tags, Archive, Relationship};
use crate::xlsx_sheet::{cell_name, parse_area, Area, Position, Result, Sheet, Values};

/// Refuses values that would get lost, that would damage the file, or that
/// aren't meant to be filled in.
pub(crate) fn check(
    archive: &mut Archive,
    file: &str,
    sheet: &Sheet,
    values: &Values,
) -> Result<()> {
    let headers = table_headers(archive, file)?;
    let locked = match sheet.is_protected {
        true => locked_styles(archive)?,
        false => Vec::new(),
    };
    for (row, values) in values {
        for column in values.keys() {
            check_cell((*row, *column), sheet, &headers, &locked)?;
        }
    }
    Ok(())
}

fn check_cell(cell: Position, sheet: &Sheet, headers: &[Area], locked: &[bool]) -> Result<()> {
    let in_merged = covers(&sheet.merged, cell);
    let in_array = covers(&sheet.arrays, cell);
    let in_header = headers.iter().any(|header| contains(header, cell));
    let is_locked = sheet.is_protected && locked.get(sheet.style(cell)).copied().unwrap_or(true);
    let problems = [
        (sheet.holds_formula(cell), "holds a formula"),
        (in_merged, "is inside a merged range"),
        (in_array, "is inside an array formula's range"),
        (in_header, "is a table's column header"),
        (is_locked, "is locked on a protected sheet"),
    ];
    match problems.iter().find(|(applies, _)| *applies) {
        Some((_, problem)) => Err(format!("{} {problem}", cell_name(cell)).into()),
        None => Ok(()),
    }
}

/// Whether the cell is in one of the areas, but isn't the first cell of it.
fn covers(areas: &[Area], cell: Position) -> bool {
    let mut others = areas.iter().filter(|(first, _)| *first != cell);
    others.any(|area| contains(area, cell))
}

fn contains((first, last): &Area, cell: Position) -> bool {
    (first.0..=last.0).contains(&cell.0) && (first.1..=last.1).contains(&cell.1)
}

#[derive(Deserialize)]
struct Table {
    #[serde(rename = "ref")]
    area: String,
    #[serde(rename = "headerRowCount")]
    header_rows: Option<i32>,
}

fn table_headers(archive: &mut Archive, sheet: &str) -> Result<Vec<Area>> {
    let (folder, name) = sheet.rsplit_once('/').unwrap_or_default();
    let rels = format!("{folder}/_rels/{name}.rels");
    if archive.index_for_name(&rels).is_none() {
        return Ok(Vec::new());
    }
    let mut headers = Vec::new();
    let rels: Vec<Relationship> = read_tags(archive, &rels, "Relationship")?;
    for rel in rels.iter().filter(|rel| rel.kind.ends_with("/table")) {
        let tables: Vec<Table> = read_tags(archive, &resolve(folder, &rel.target), "table")?;
        for table in tables {
            let (first, last) = parse_area(&table.area).ok_or("it has a table without a range")?;
            let last_row = first.0 + table.header_rows.unwrap_or(1) - 1;
            headers.push((first, (last_row, last.1)));
        }
    }
    Ok(headers)
}

/// The path in the zip of a file that is given as seen from a folder.
fn resolve(folder: &str, target: &str) -> String {
    if let Some(absolute) = target.strip_prefix('/') {
        return absolute.to_string();
    }
    let mut path: Vec<&str> = folder.split('/').collect();
    for step in target.split('/') {
        match step {
            ".." => drop(path.pop()),
            step => path.push(step),
        }
    }
    path.join("/")
}

#[derive(Deserialize)]
struct Styles {
    #[serde(rename = "cellXfs")]
    cells: CellStyles,
}

#[derive(Deserialize)]
struct CellStyles {
    xf: Vec<CellStyle>,
}

#[derive(Deserialize)]
struct CellStyle {
    protection: Option<Protection>,
}

#[derive(Deserialize)]
struct Protection {
    #[serde(rename = "@locked")]
    locked: Option<bool>,
}

/// Whether each style locks its cells, which is the default.
fn locked_styles(archive: &mut Archive) -> Result<Vec<bool>> {
    let styles: Styles = quick_xml::de::from_str(&read(archive, "xl/styles.xml")?)?;
    let styles = styles.cells.xf.into_iter();
    let locked = styles.map(|style| style.protection.and_then(|p| p.locked).unwrap_or(true));
    Ok(locked.collect())
}
