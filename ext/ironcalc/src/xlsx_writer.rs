use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::io::{self, Cursor, Write};

use serde::Deserialize;
use xlsx::base::expressions::utils::{is_valid_column_number, is_valid_row};
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::xlsx_package::{inspect, Archive, WORKBOOK};
use crate::xlsx_sheet::{write_values, Value, Values};
use crate::xml::{Edit, Tags};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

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
    let mut sheets: BTreeMap<usize, Values> = BTreeMap::new();
    for cell in cells {
        check(cell)?;
        let values = sheets.entry(cell.sheet).or_default();
        let row = values.entry(cell.row).or_default();
        row.insert(cell.column, &cell.value);
    }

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

fn read(archive: &mut Archive, file: &str) -> Result<String> {
    let xml = io::read_to_string(archive.by_name(file)?).map_err(|e| format!("{file}: {e}"))?;
    Ok(xml.trim_start_matches('\u{feff}').to_string())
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
                writer.start_file(
                    name,
                    options.compression_method(CompressionMethod::Deflated),
                )?;
                writer.write_all(xml.as_bytes())?;
            }
            None => writer.raw_copy_file(file)?,
        }
    }
    Ok(writer.finish()?.into_inner())
}

/// The elements of a workbook that a `<calcPr>` can follow directly.
const BEFORE_CALC_PR: [&str; 4] = [
    "sheets",
    "functionGroups",
    "externalReferences",
    "definedNames",
];

fn recalculate_on_load(xml: &str) -> Result<String> {
    let mut edit = Edit::new(xml);
    let mut place = None;
    for tag in Tags::new(xml) {
        let tag = tag?;
        match (tag.name(), tag.is_end()) {
            ("calcPr", false) => {
                let end = if xml[tag.range.clone()].ends_with("/>") {
                    "/>"
                } else {
                    ">"
                };
                let new = tag.without(&["fullCalcOnLoad"]);
                edit.replace(&tag.range, &format!(r#"<{new} fullCalcOnLoad="1"{end}"#));
                return Ok(edit.finish());
            }
            (name, true) if BEFORE_CALC_PR.contains(&name) => {
                place = Some((tag.range.end, tag.prefix.clone()));
            }
            _ => {}
        }
    }
    let (place, prefix) = place.ok_or("the workbook has no sheets")?;
    edit.insert(place, &format!(r#"<{prefix}calcPr fullCalcOnLoad="1"/>"#));
    Ok(edit.finish())
}
