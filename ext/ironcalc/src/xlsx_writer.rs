use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Write};

use serde::Deserialize;
use xlsx::base::expressions::utils::{is_valid_column_number, is_valid_row};
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::xlsx_package::{inspect, read, Archive, WORKBOOK};
use crate::xlsx_sheet::{write_values, Value, Values, ROW_END, ROW_START};
use crate::xml::{Pieces, Result};

#[derive(Deserialize)]
pub(crate) struct Cell {
    sheet: usize,
    row: i32,
    column: i32,
    value: Value,
}

/// The xlsx with these values in it. Everything else stays as it is, except
/// that Excel recalculates the workbook when it opens it.
pub(crate) fn write(package: &[u8], cells: &[Cell]) -> Result<Vec<u8>> {
    let inspection = inspect(package)?;
    if let Some(problem) = inspection.problems.into_iter().next() {
        return Err(problem.into());
    }
    let sheets = values_by_sheet(cells)?;
    let mut archive = ZipArchive::new(Cursor::new(package))?;
    let mut changed = HashMap::new();
    for (index, values) in sheets {
        let sheet = inspection.sheets.get(index);
        let sheet = sheet.ok_or_else(|| format!("there is no sheet {index}"))?;
        let xml = read(&mut archive, &sheet.file)?;
        let xml = write_values(&xml, values).map_err(|e| format!("{}: {e}", sheet.name))?;
        changed.insert(sheet.file.as_str(), xml);
    }
    if !changed.is_empty() {
        let xml = read(&mut archive, WORKBOOK)?;
        changed.insert(WORKBOOK, recalculate_on_load(&xml)?);
    }
    replace_files(archive, &changed)
}

/// Of two values for the same cell, the last one counts.
fn values_by_sheet(cells: &[Cell]) -> Result<BTreeMap<usize, Values<'_>>> {
    let mut sheets: BTreeMap<usize, Values> = BTreeMap::new();
    for cell in cells {
        check(cell)?;
        let values = sheets.entry(cell.sheet).or_default();
        values.insert((cell.row, ROW_START), None);
        values.insert((cell.row, cell.column), Some(&cell.value));
        values.insert((cell.row, ROW_END), None);
    }
    Ok(sheets)
}

fn check(cell: &Cell) -> Result<()> {
    let (row, column) = (cell.row, cell.column);
    if !is_valid_row(row) || !is_valid_column_number(column) {
        return Err(format!("there is no cell at row {row}, column {column}").into());
    }
    match cell.value {
        Value::Number(number) if !number.is_finite() => {
            Err(format!("a cell can't hold {number}").into())
        }
        _ => Ok(()),
    }
}

fn replace_files(mut archive: Archive, changed: &HashMap<&str, String>) -> Result<Vec<u8>> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer.set_raw_comment(archive.comment().into())?;
    for index in 0..archive.len() {
        let file = archive.by_index_raw(index)?;
        let name = file.name()?.into_owned();
        if file.encrypted() {
            return Err(format!("{name} is encrypted").into());
        }
        match changed.get(name.as_str()) {
            Some(xml) => {
                let options = file.options();
                let options = options.compression_method(CompressionMethod::Deflated);
                writer.start_file(name, options)?;
                writer.write_all(xml.as_bytes())?;
            }
            None => writer.raw_copy_file(file)?,
        }
    }
    Ok(writer.finish()?.into_inner())
}

/// The tags that have to come before `<calcPr>` in a workbook.
const BEFORE_CALC_PR: [&str; 4] = [
    "sheets",
    "functionGroups",
    "externalReferences",
    "definedNames",
];

/// The XML of the workbook with the setting that makes Excel recalculate.
fn recalculate_on_load(xml: &str) -> Result<String> {
    let mut at = 0;
    let mut place = 0..0;
    let mut calc_pr = None;
    let mut prefix = None;
    for piece in Pieces::new(xml) {
        let piece = piece?;
        let start = at;
        at += piece.xml.len();
        let Some(tag) = piece.tag else { continue };
        let prefix = prefix.get_or_insert_with(|| tag.prefix().to_string());
        // An extension can have tags with these names, but with another prefix.
        if tag.prefix() != prefix {
            continue;
        }
        match (tag.local_name(), tag.is_end) {
            ("calcPr", false) => {
                place = start..at;
                calc_pr = Some(tag.without(&["fullCalcOnLoad"]));
            }
            ("calcPr", true) => place.end = at,
            (name, true) if calc_pr.is_none() && BEFORE_CALC_PR.contains(&name) => place = at..at,
            _ => {}
        }
    }
    let tag = calc_pr.unwrap_or(prefix.unwrap_or_default() + "calcPr");
    let calc_pr = format!(r#"<{tag} fullCalcOnLoad="1"/>"#);
    Ok(format!(
        "{}{calc_pr}{}",
        &xml[..place.start],
        &xml[place.end..]
    ))
}
