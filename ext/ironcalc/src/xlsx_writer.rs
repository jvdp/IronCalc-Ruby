use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Write};

use serde::Deserialize;
use xlsx::base::expressions::utils::{is_valid_column_number, is_valid_row};
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::xlsx_package::{inspect, read, Archive, Sheet, WORKBOOK};
use crate::xlsx_refusals::Refusals;
use crate::xlsx_results::without_results;
use crate::xlsx_sheet::{write_values, Value, Values};
use crate::xml::{elements, replace_elements, Element, Result};

#[derive(Deserialize)]
pub(crate) struct Cell {
    sheet: usize,
    row: i32,
    column: i32,
    value: Value,
}

/// The xlsx with these values in it. Everything else stays as it is, except
/// that it has no results of formulas, and that Excel recalculates the workbook
/// when it opens it.
pub(crate) fn write(package: &[u8], cells: &[Cell]) -> Result<Vec<u8>> {
    let changes = changes(package, cells)?;
    match changes.problems.into_iter().next() {
        Some(problem) => Err(problem.into()),
        None => replace_files(open(package)?, &changes.files),
    }
}

/// Why these values can't be written, with one reason for each cell.
pub(crate) fn problems(package: &[u8], cells: &[Cell]) -> Result<Vec<String>> {
    Ok(changes(package, cells)?.problems)
}

#[derive(Default)]
struct Changes {
    files: HashMap<String, String>,
    problems: Vec<String>,
}

fn changes(package: &[u8], cells: &[Cell]) -> Result<Changes> {
    let inspection = inspect(package)?;
    if let Some(problem) = inspection.problems.into_iter().next() {
        return Err(problem.into());
    }
    let mut archive = open(package)?;
    let mut changes = Changes::default();
    for (index, values) in values_by_sheet(cells)? {
        let sheet = inspection.sheets.get(index);
        let sheet = sheet.ok_or_else(|| format!("there is no sheet {index}"))?;
        let xml = read(&mut archive, &sheet.file)?;
        let (xml, problems) = fill_in(&mut archive, &sheet.file, &xml, values)
            .map_err(|e| format!("{}: {e}", sheet.name))?;
        let problems = problems.iter().map(|p| format!("{}: {p}", sheet.name));
        changes.problems.extend(problems);
        changes.files.insert(sheet.file.clone(), xml);
    }
    if !changes.files.is_empty() {
        let xml = read(&mut archive, WORKBOOK)?;
        if !is_iterative(&xml)? {
            leave_out_results(&mut archive, &inspection.sheets, &mut changes.files)?;
        }
        let xml = recalculate_on_load(&xml)?;
        changes.files.insert(WORKBOOK.to_string(), xml);
    }
    Ok(changes)
}

fn open(package: &[u8]) -> Result<Archive<'_>> {
    let mut archive = ZipArchive::new(Cursor::new(package))?;
    for index in 0..archive.len() {
        let file = archive.by_index_raw(index)?;
        if file.encrypted() {
            return Err(format!("{} is encrypted", file.name()?).into());
        }
    }
    Ok(archive)
}

/// The XML of the sheet with these values in it, and the problems with them.
fn fill_in(
    archive: &mut Archive,
    file: &str,
    xml: &str,
    values: Values,
) -> Result<(String, Vec<String>)> {
    let refusals = Refusals::new(archive, file, xml)?;
    write_values(xml, values, refusals)
}

/// Whether formulas can use their own previous result, which then is data.
fn is_iterative(xml: &str) -> Result<bool> {
    let is_iterative = |element: &Element| element.name() == "calcPr" && element.is_true("iterate");
    let workbook = elements(xml)?;
    let content = elements(workbook.first().map_or("", |workbook| workbook.content))?;
    Ok(content.iter().any(is_iterative))
}

/// Changes every sheet, not only those that get values.
fn leave_out_results(
    archive: &mut Archive,
    sheets: &[Sheet],
    changed: &mut HashMap<String, String>,
) -> Result<()> {
    for Sheet { name, file } in sheets {
        let xml = match changed.remove(file) {
            Some(xml) => xml,
            None => read(archive, file)?,
        };
        let xml = without_results(&xml).map_err(|e| format!("{name}: {e}"))?;
        changed.insert(file.clone(), xml);
    }
    Ok(())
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

fn replace_files(mut archive: Archive, changed: &HashMap<String, String>) -> Result<Vec<u8>> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer.set_raw_comment(archive.comment().into())?;
    for index in 0..archive.len() {
        let file = archive.by_index_raw(index)?;
        let name = file.name()?.into_owned();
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
