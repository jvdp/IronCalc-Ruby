use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Write};

use serde::de::Error;
use serde::{Deserialize, Deserializer};
use xlsx::base::expressions::utils::{is_valid_column_number, is_valid_row};
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::xlsx_package::{inspect, read, Archive, WORKBOOK};
use crate::xlsx_sheet::{write_values, Value, Values};
use crate::xml::{Pieces, Result, Tag};

#[derive(Deserialize)]
pub(crate) struct Cell {
    sheet: usize,
    row: i32,
    column: i32,
    #[serde(deserialize_with = "read_value")]
    value: Value,
}

/// As serde does it, but with one message for whatever isn't a value.
fn read_value<'de, D: Deserializer<'de>>(value: D) -> Result<Value, D::Error> {
    let message = "a value must be a number, a String, true, false or nil";
    Value::deserialize(value).map_err(|_| D::Error::custom(message))
}

/// The xlsx with these values in it. Everything else stays as it is, except for
/// `<dimension>` and `spans` in a changed sheet, and a setting that makes Excel
/// recalculate the workbook when it opens it.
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
        values.insert((cell.row, cell.column), &cell.value);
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
        // The copy would lose the mark that says it is encrypted.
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

/// The tags in a workbook have a fixed order: `<calcPr>` comes right after the
/// last of these. `<sheets>` is always there, so tags before it don't matter.
const BEFORE_CALC_PR: [&str; 4] = [
    "sheets",
    "functionGroups",
    "externalReferences",
    "definedNames",
];

/// The XML of the workbook with `<calcPr fullCalcOnLoad="1"/>`, which makes
/// Excel recalculate.
fn recalculate_on_load(xml: &str) -> Result<String> {
    let prefix = root_prefix(xml)?;
    let mut calc_pr = None;
    let mut place = 0;
    let mut out = String::with_capacity(xml.len());
    let mut pieces = Pieces::new(xml);
    while let Some(piece) = pieces.next().transpose()? {
        let name = piece.tag.as_ref().map(Tag::full_name);
        // Settings of newer Excel versions can have the same names with another
        // prefix, such as `<x14:definedNames>`.
        match name.and_then(|name| name.strip_prefix(&prefix)) {
            Some("calcPr") => {
                place = out.len();
                calc_pr = pieces.whole(piece)?.tag;
            }
            Some(name) if BEFORE_CALC_PR.contains(&name) => {
                out += piece.xml;
                place = out.len();
            }
            _ => out += piece.xml,
        }
    }
    let tag = calc_pr.unwrap_or_else(|| Tag::start(prefix + "calcPr"));
    let tag = tag.without(&["fullCalcOnLoad"]);
    out.insert_str(place, &format!(r#"<{tag} fullCalcOnLoad="1"/>"#));
    Ok(out)
}

fn root_prefix(xml: &str) -> Result<String> {
    for piece in Pieces::new(xml) {
        if let Some(root) = piece?.tag {
            return Ok(root.prefix().to_string());
        }
    }
    Ok(String::new())
}
