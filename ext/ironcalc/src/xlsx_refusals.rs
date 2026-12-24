use std::ops::RangeInclusive;

use serde::Deserialize;
use xlsx::base::expressions::utils::parse_reference_a1;

use crate::xlsx_package::{find_tags, read, read_tags, related_files, Archive};
use crate::xlsx_sheet::{Position, Value};
use crate::xml::{elements, Element, Result};

/// The most text a cell can hold, in UTF-16 code units.
const MAX_TEXT: usize = 32_767;

/// Where values in a sheet would get lost, would damage the file, or aren't
/// meant to be filled in.
#[derive(Default)]
pub(crate) struct Refusals {
    merged: Vec<Area>,
    arrays: Vec<Area>,
    headers: Vec<Area>,
    pivots: Vec<Area>,
    /// Whether each style locks its cells, if the sheet is protected.
    locked: Option<Vec<bool>>,
}

impl Refusals {
    pub(crate) fn new(archive: &mut Archive, file: &str, xml: &str) -> Result<Refusals> {
        let mut refusals = Refusals {
            headers: table_headers(archive, file)?,
            pivots: pivot_tables(archive, file)?,
            ..Default::default()
        };
        for worksheet in elements(xml)? {
            for element in elements(worksheet.content)? {
                match element.name() {
                    "sheetData" => refusals.arrays = arrays(element.content)?,
                    "mergeCells" => refusals.merged = merged(element.content)?,
                    "sheetProtection" if element.is_true("sheet") => {
                        refusals.locked = Some(locked_styles(archive)?);
                    }
                    _ => {}
                }
            }
        }
        Ok(refusals)
    }

    /// Why this value can't go into a cell, which is `None` if it is new.
    pub(crate) fn problem(
        &self,
        at: Position,
        cell: Option<&Element>,
        style: Option<&str>,
        value: &Value,
    ) -> Result<Option<String>> {
        let content = elements(cell.map_or("", |cell| cell.content))?;
        let has_formula = content.iter().any(|element| element.name() == "f");
        let covers = |areas: &[Area]| areas.iter().any(|area| area.covers(at));
        let contains = |areas: &[Area]| areas.iter().any(|area| area.contains(at));
        let problems = [
            (has_formula, "holds a formula"),
            (covers(&self.merged), "is inside a merged range"),
            (covers(&self.arrays), "is inside an array formula's range"),
            (contains(&self.headers), "is a table's column header"),
            (contains(&self.pivots), "is inside a pivot table"),
            (self.is_locked(style), "is locked on a protected sheet"),
        ];
        let first = problems.iter().find(|(applies, _)| *applies);
        let first = first.map(|(_, problem)| problem.to_string());
        Ok(value_problem(value).or(first))
    }

    fn is_locked(&self, style: Option<&str>) -> bool {
        let style = style.and_then(|style| style.parse().ok()).unwrap_or(0);
        let locked = self.locked.as_ref();
        locked.is_some_and(|locked| locked.get(style).copied().unwrap_or(true))
    }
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

pub(crate) struct Area {
    rows: RangeInclusive<i32>,
    columns: RangeInclusive<i32>,
}

impl Area {
    pub(crate) fn parse(range: &str) -> Option<Area> {
        let (first, last) = range.split_once(':').unwrap_or((range, range));
        let (first, last) = (parse_reference_a1(first)?, parse_reference_a1(last)?);
        Some(Area {
            rows: first.row..=last.row,
            columns: first.column..=last.column,
        })
    }

    pub(crate) fn contains(&self, (row, column): Position) -> bool {
        self.rows.contains(&row) && self.columns.contains(&column)
    }

    /// Whether it contains the cell, but doesn't start with it.
    fn covers(&self, cell: Position) -> bool {
        self.contains(cell) && cell != (*self.rows.start(), *self.columns.start())
    }

    pub(crate) fn last_row(&self) -> i32 {
        *self.rows.end()
    }

    fn is_one_cell(&self) -> bool {
        self.rows.start() == self.rows.end() && self.columns.start() == self.columns.end()
    }
}

fn merged(merge_cells: &str) -> Result<Vec<Area>> {
    let merged = elements(merge_cells)?;
    let ranges = merged.iter().filter_map(|merged| merged.attribute("ref"));
    Ok(ranges.filter_map(|range| Area::parse(&range)).collect())
}

#[derive(Deserialize)]
struct Formula {
    #[serde(rename = "t", default)]
    kind: String,
    #[serde(rename = "ref", default)]
    range: String,
}

/// What array formulas and data tables fill. Those of a single cell are left
/// out, as there can be many and they don't fill others.
fn arrays(sheet_data: &str) -> Result<Vec<Area>> {
    let formulas: Vec<Formula> = find_tags(sheet_data, "f")?;
    let arrays = formulas
        .iter()
        .filter(|f| f.kind == "array" || f.kind == "dataTable");
    let areas = arrays.filter_map(|array| Area::parse(&array.range));
    Ok(areas.filter(|area| !area.is_one_cell()).collect())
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
    let mut area = Area::parse(range).ok_or("it has a table without a range")?;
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
            let area =
                Area::parse(&location.range).ok_or("it has a pivot table without a range")?;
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
