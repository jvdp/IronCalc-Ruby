use serde::Deserialize;

use crate::xlsx_package::{read, read_tags, related_files, Archive};
use crate::xlsx_sheet::{cell_name, parse_area, Area, Position, Result, Sheet, Value, Values};

/// The most text a cell can hold, in UTF-16 code units.
const MAX_TEXT: usize = 32_767;

/// The cells whose value would get lost, would damage the file, or isn't meant
/// to be filled in, each with the reason.
pub(crate) fn problems(
    archive: &mut Archive,
    file: &str,
    sheet: &Sheet,
    values: &Values,
) -> Result<Vec<String>> {
    let headers = table_headers(archive, file)?;
    let pivots = pivot_tables(archive, file)?;
    let locked = match sheet.is_protected {
        true => locked_styles(archive)?,
        false => Vec::new(),
    };
    let mut problems = Vec::new();
    for (row, values) in values {
        for (column, value) in values {
            let cell = (*row, *column);
            let problem = value_problem(value)
                .or_else(|| cell_problem(cell, sheet, &headers, &pivots, &locked));
            if let Some(problem) = problem {
                problems.push(format!("{} {problem}", cell_name(cell)));
            }
        }
    }
    Ok(problems)
}

fn value_problem(value: &Value) -> Option<String> {
    match value {
        Value::Number(number) if !number.is_finite() => Some(format!("can't hold {number}")),
        Value::Text(text) if text.encode_utf16().count() > MAX_TEXT => {
            Some(format!("can't hold more than {MAX_TEXT} characters"))
        }
        _ => None,
    }
}

fn cell_problem(
    cell: Position,
    sheet: &Sheet,
    headers: &[Area],
    pivots: &[Area],
    locked: &[bool],
) -> Option<String> {
    let in_merged = sheet.merged.iter().any(|area| area.covers(cell));
    let in_array = sheet.arrays.iter().any(|area| area.covers(cell));
    let in_header = headers.iter().any(|area| area.contains(cell));
    let in_pivot = pivots.iter().any(|area| area.contains(cell));
    let is_locked = sheet.is_protected && locked.get(sheet.style(cell)).copied().unwrap_or(true);
    let problems = [
        (sheet.holds_formula(cell), "holds a formula"),
        (in_merged, "is inside a merged range"),
        (in_array, "is inside an array formula's range"),
        (in_header, "is a table's column header"),
        (in_pivot, "is inside a pivot table"),
        (is_locked, "is locked on a protected sheet"),
    ];
    let first = problems.iter().find(|(applies, _)| *applies);
    first.map(|(_, problem)| problem.to_string())
}

#[derive(Deserialize)]
struct Table {
    /// Missing in the extension that holds the alt text of a table.
    #[serde(rename = "ref")]
    range: Option<String>,
    #[serde(rename = "headerRowCount")]
    header_rows: Option<i32>,
}

fn table_headers(archive: &mut Archive, sheet_file: &str) -> Result<Vec<Area>> {
    let mut headers = Vec::new();
    for file in related_files(archive, sheet_file, "/table")? {
        for table in read_tags::<Table>(archive, &file, "table")? {
            if let Some(range) = &table.range {
                headers.push(header(range, table.header_rows)?);
            }
        }
    }
    Ok(headers)
}

fn header(range: &str, rows: Option<i32>) -> Result<Area> {
    let mut area = parse_area(range).ok_or("it has a table without a range")?;
    let first = *area.rows.start();
    area.rows = first..=first.saturating_add(rows.unwrap_or(1)) - 1;
    Ok(area)
}

/// Where a pivot table is on the sheet, without its filters.
#[derive(Deserialize)]
struct Location {
    #[serde(rename = "ref")]
    range: String,
}

fn pivot_tables(archive: &mut Archive, sheet_file: &str) -> Result<Vec<Area>> {
    let mut pivots = Vec::new();
    for file in related_files(archive, sheet_file, "/pivotTable")? {
        for location in read_tags::<Location>(archive, &file, "location")? {
            let area = parse_area(&location.range).ok_or("it has a pivot table without a range")?;
            pivots.push(area);
        }
    }
    Ok(pivots)
}

#[derive(Deserialize)]
struct Styles {
    #[serde(rename = "cellXfs", default)]
    cells: CellStyles,
}

#[derive(Deserialize, Default)]
struct CellStyles {
    #[serde(default)]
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
    let file = "xl/styles.xml";
    let styles: Styles = quick_xml::de::from_str(&read(archive, file)?)
        .map_err(|error| format!("{file}: {error}"))?;
    let styles = styles.cells.xf.into_iter();
    let locked = styles.map(|style| style.protection.and_then(|p| p.locked).unwrap_or(true));
    Ok(locked.collect())
}
