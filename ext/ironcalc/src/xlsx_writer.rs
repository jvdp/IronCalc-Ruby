use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Write};

use serde::Deserialize;
use xlsx::base::expressions::utils::{is_valid_column_number, is_valid_row};
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::xlsx_package::{inspect, read, Archive, WORKBOOK};
use crate::xlsx_refusals::Refusals;
use crate::xlsx_sheet::{write_values, Value, Values};
use crate::xml::{elements, replace_elements, Result};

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
    let refusals = Refusals::new(archive, file, xml)?;
    write_values(xml, values, &refusals)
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
    match is_valid_row(row) && is_valid_column_number(column) {
        true => Ok(()),
        false => Err(format!("there is no cell at row {row}, column {column}").into()),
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
    replace_elements(xml, |workbook| {
        let content = elements(workbook.content)?;
        let calc_pr = content.iter().find(|element| element.name() == "calcPr");
        let tag = match calc_pr {
            Some(calc_pr) => calc_pr.without(&["fullCalcOnLoad"]),
            None => format!("{}calcPr", workbook.prefix()),
        };
        let calc_pr = format!(r#"<{tag} fullCalcOnLoad="1"/>"#);
        let names = content.iter().map(|element| element.name());
        let before = names.filter(|name| BEFORE_CALC_PR.contains(name)).last();
        let content = replace_elements(workbook.content, |element| match element.name() {
            "calcPr" => Ok(Some(String::new())),
            name if Some(name) == before => Ok(Some(format!("{}{calc_pr}", element.xml))),
            _ => Ok(None),
        })?;
        Ok(Some(workbook.with_content(&content)))
    })
}
