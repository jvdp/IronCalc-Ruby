use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Write};

use xlsx::base::expressions::utils::{is_valid_column_number, is_valid_row};
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use crate::xlsx_package::{inspect, read, Archive, WORKBOOK};
use crate::xlsx_sheet::{write_values, Cell, Value};
use crate::xml::{elements, Result, Tag};

/// The xlsx with these values in it. Everything else stays as it is, except for
/// `<dimension>` in a changed sheet, and a setting that makes Excel recalculate
/// the workbook when it opens it.
pub(crate) fn write(package: &[u8], cells: &[Cell]) -> Result<Vec<u8>> {
    let inspection = inspect(package)?;
    if let Some(problem) = inspection.problems.into_iter().next() {
        return Err(problem.into());
    }
    let sheets = by_sheet(cells)?;
    let mut archive = ZipArchive::new(Cursor::new(package))?;
    let mut changed = HashMap::new();
    for (index, cells) in sheets {
        let sheet = inspection.sheets.get(index);
        let sheet = sheet.ok_or_else(|| format!("there is no sheet {index}"))?;
        let xml = read(&mut archive, &sheet.file)?;
        let xml = write_values(&xml, &cells).map_err(|e| format!("{}: {e}", sheet.name))?;
        changed.insert(sheet.file.as_str(), xml);
    }
    let xml = read(&mut archive, WORKBOOK)?;
    changed.insert(WORKBOOK, recalculate_on_load(&xml)?);
    replace_files(archive, &changed)
}

fn by_sheet(cells: &[Cell]) -> Result<BTreeMap<usize, Vec<&Cell>>> {
    let mut sheets: BTreeMap<usize, Vec<&Cell>> = BTreeMap::new();
    for cell in cells {
        check(cell)?;
        sheets.entry(cell.sheet).or_default().push(cell);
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
    for index in 0..archive.len() {
        let file = archive.by_index_raw(index)?;
        let name = file.name()?.into_owned();
        match changed.get(name.as_str()) {
            Some(xml) => {
                writer.start_file(name, SimpleFileOptions::default())?;
                writer.write_all(xml.as_bytes())?;
            }
            None => writer.raw_copy_file(file)?,
        }
    }
    Ok(writer.finish()?.into_inner())
}

/// The XML of the workbook with `<calcPr fullCalcOnLoad="1"/>`, which makes
/// Excel recalculate.
fn recalculate_on_load(xml: &str) -> Result<String> {
    let (workbooks, _) = elements(xml, "workbook")?;
    let workbook = workbooks.first().ok_or("it has no workbook")?;
    let (start, end) = xml.split_once(workbook.content).unwrap_or_default();
    // `<calcPr>` comes right after these. Only `<sheets>` is always there.
    let mut after = workbook.content;
    for name in ["sheets", "externalReferences", "definedNames"] {
        (_, after) = elements(after, name)?;
    }
    let before = &workbook.content[..workbook.content.len() - after.len()];
    let (calc_prs, after) = elements(after, "calcPr")?;
    let calc_pr = match calc_prs.first() {
        Some(calc_pr) => calc_pr.tag.without(&["fullCalcOnLoad"]),
        None => Tag::new(format!("{}calcPr", workbook.tag.prefix())),
    };
    let calc_pr = calc_pr.with("fullCalcOnLoad", "1");
    Ok(format!("{start}{before}<{calc_pr}/>{after}{end}"))
}
