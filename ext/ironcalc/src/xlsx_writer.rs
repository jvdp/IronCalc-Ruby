use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Write};

use serde::Deserialize;
use xlsx::base::expressions::utils::{is_valid_column_number, is_valid_row};
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::xlsx_package::{inspect, read, Archive, WORKBOOK};
use crate::xlsx_refusals;
use crate::xlsx_sheet::{read_sheet, write_values, Result, Value, Values};
use crate::xml::{Edit, Tags};

#[derive(Deserialize)]
pub(crate) struct Cell {
    sheet: usize,
    row: i32,
    column: i32,
    value: Value,
}

/// The most text a cell can hold, in UTF-16 code units.
const MAX_TEXT: usize = 32_767;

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
        let xml = fill_in(&mut archive, &sheet.file, &xml, values);
        let xml = xml.map_err(|e| format!("{}: {e}", sheet.name))?;
        changed.insert(sheet.file.as_str(), xml);
    }
    if !changed.is_empty() {
        let xml = read(&mut archive, WORKBOOK)?;
        changed.insert(WORKBOOK, recalculate_on_load(&xml)?);
    }
    replace_files(archive, &changed)
}

fn fill_in(archive: &mut Archive, file: &str, xml: &str, values: Values) -> Result<String> {
    let sheet = read_sheet(xml, &values)?;
    xlsx_refusals::check(archive, file, &sheet, &values)?;
    write_values(&sheet, values)
}

/// Of two values for the same cell, the last one counts.
fn values_by_sheet(cells: &[Cell]) -> Result<BTreeMap<usize, Values<'_>>> {
    let mut sheets: BTreeMap<usize, Values> = BTreeMap::new();
    for cell in cells {
        check(cell)?;
        let values = sheets.entry(cell.sheet).or_default();
        let row = values.entry(cell.row).or_default();
        row.insert(cell.column, &cell.value);
    }
    Ok(sheets)
}

fn check(cell: &Cell) -> Result<()> {
    let (row, column) = (cell.row, cell.column);
    if !is_valid_row(row) || !is_valid_column_number(column) {
        return Err(format!("there is no cell at row {row}, column {column}").into());
    }
    match &cell.value {
        Value::Number(number) if !number.is_finite() => {
            Err(format!("a cell can't hold {number}").into())
        }
        Value::Text(text) if text.encode_utf16().count() > MAX_TEXT => {
            Err(format!("a cell can't hold more than {MAX_TEXT} characters").into())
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

/// The elements of a workbook that a `<calcPr>` can follow directly.
const BEFORE_CALC_PR: [&str; 4] = [
    "sheets",
    "functionGroups",
    "externalReferences",
    "definedNames",
];

fn recalculate_on_load(xml: &str) -> Result<String> {
    let mut edit = Edit::new(xml);
    // `inspect` has read the whole workbook, so its tags have no errors.
    let tags = || Tags::new(xml).flatten();
    if let Some(tag) = tags().find(|tag| tag.name() == "calcPr") {
        let new = tag.without(&["fullCalcOnLoad"]);
        let end = if tag.is_empty { "/>" } else { ">" };
        edit.replace(&tag.range, &format!(r#"<{new} fullCalcOnLoad="1"{end}"#));
        return Ok(edit.finish()?);
    }
    let before = tags().filter(|tag| tag.is_end && BEFORE_CALC_PR.contains(&tag.name()));
    let before = before.last().ok_or("the workbook has no sheets")?;
    let new = format!(r#"<{}calcPr fullCalcOnLoad="1"/>"#, before.prefix);
    edit.insert(before.range.end, &new);
    Ok(edit.finish()?)
}
