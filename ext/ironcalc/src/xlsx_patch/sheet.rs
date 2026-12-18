use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;

use quick_xml::events::{BytesStart, Event};
use quick_xml::XmlVersion;

use super::xml::{self, Attribute};

pub(crate) type Position = (i32, i32);
pub(crate) type Area = (i32, i32, i32, i32);

fn contains(area: &Area, (row, column): Position) -> bool {
    (area.0..=area.2).contains(&row) && (area.1..=area.3).contains(&column)
}

fn local_name<'a>(element: &'a BytesStart) -> &'a str {
    end_local_name(element.name().0)
}

fn end_local_name(name: &str) -> &str {
    name.split_once(':').map_or(name, |(_, local)| local)
}

fn cell_reference(attributes: &[Attribute]) -> Option<Position> {
    xml::parse_cell(&xml::find(attributes, "r")?.value())
}

/// A value as a `<c>` holds it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Value {
    Blank,
    Number(f64),
    Bool(bool),
    Text(String),
    Error(String),
}

/// The cached result of a formula cell, or the value of a cell in an array
/// formula's range, as the file stores it.
#[derive(Debug, Clone)]
pub(crate) enum Cached {
    Value(Value),
    SharedString(usize),
    /// No `<v>`, or one that doesn't parse as its type.
    Missing,
}

fn parse_cached(cell_type: Option<&str>, value: Option<String>) -> Cached {
    if cell_type == Some("str") {
        return Cached::Value(Value::Text(xml::decode_escapes(&value.unwrap_or_default())));
    }
    let Some(value) = value else {
        return Cached::Missing;
    };
    match cell_type.unwrap_or("n") {
        "n" => value
            .trim()
            .parse::<f64>()
            .map_or(Cached::Missing, |n| Cached::Value(Value::Number(n))),
        "b" => match value.trim() {
            "1" | "true" => Cached::Value(Value::Bool(true)),
            "0" | "false" => Cached::Value(Value::Bool(false)),
            _ => Cached::Missing,
        },
        "e" => Cached::Value(Value::Error(value)),
        "s" => value
            .trim()
            .parse()
            .map_or(Cached::Missing, Cached::SharedString),
        _ => Cached::Missing,
    }
}

/// What the load pass reads from a worksheet part.
pub(crate) struct Loaded {
    /// Formula cells and the cells of array formula ranges.
    pub(crate) cached: HashMap<Position, Cached>,
    /// Array formula anchors and their ranges.
    pub(crate) arrays: HashMap<Position, Area>,
    /// Cells with a type but no value (`<c t="n"></c>`), which the engine
    /// reads as 0.
    pub(crate) valueless: HashSet<Position>,
}

#[derive(Default)]
struct LoadCell {
    attributes: Vec<Attribute>,
    formula: bool,
    inline: bool,
    value: Option<String>,
}

pub(crate) fn load(part: &[u8]) -> Result<Loaded, String> {
    let mut cached = HashMap::new();
    let mut arrays = HashMap::new();
    let mut valueless = HashSet::new();
    let mut open_arrays: Vec<Area> = Vec::new();
    let mut in_sheet_data = false;
    let mut cell: Option<LoadCell> = None;
    let mut in_value = false;

    let mut finish = |cell: LoadCell, open_arrays: &mut Vec<Area>| -> Result<(), String> {
        let Some(position) = cell_reference(&cell.attributes) else {
            return Ok(());
        };
        open_arrays.retain(|area| area.2 >= position.0);
        if cell.formula || open_arrays.iter().any(|area| contains(area, position)) {
            let cell_type = xml::find(&cell.attributes, "t").map(Attribute::value);
            let mut value = cell.value;
            // As the importer reads it: Excel stores these two as #VALUE!.
            if cell_type.as_deref() == Some("e") && value.as_deref() == Some("#VALUE!") {
                match xml::find(&cell.attributes, "vm")
                    .map(Attribute::value)
                    .as_deref()
                {
                    Some("1") => value = Some("#CALC!".to_string()),
                    Some("2") => value = Some("#SPILL!".to_string()),
                    _ => {}
                }
            }
            cached.insert(position, parse_cached(cell_type.as_deref(), value));
        } else if !cell.inline
            && cell.value.is_none_or(|value| value.trim().is_empty())
            && xml::find(&cell.attributes, "t").is_some_and(|t| t.value() == "n")
        {
            valueless.insert(position);
        }
        Ok(())
    };

    xml::walk(part, |event, _| {
        match event {
            Event::Start(e) if !in_sheet_data => in_sheet_data = local_name(&e) == "sheetData",
            Event::Empty(_) if !in_sheet_data => {}
            Event::Start(e) => {
                open(&e, &mut cell, &mut in_value, &mut arrays, &mut open_arrays)?;
            }
            Event::Empty(e) => {
                let is_cell = local_name(&e) == "c";
                open(&e, &mut cell, &mut in_value, &mut arrays, &mut open_arrays)?;
                in_value = false;
                if is_cell {
                    if let Some(done) = cell.take() {
                        finish(done, &mut open_arrays)?;
                    }
                }
            }
            Event::End(e) => match end_local_name(e.name().0) {
                "sheetData" if cell.is_none() => in_sheet_data = false,
                "v" => in_value = false,
                "c" => {
                    if let Some(done) = cell.take() {
                        finish(done, &mut open_arrays)?;
                    }
                }
                _ => {}
            },
            Event::Text(text) if in_value => {
                if let Some(value) = cell.as_mut().and_then(|c| c.value.as_mut()) {
                    value.push_str(&text.xml_content(XmlVersion::Implicit1_0));
                }
            }
            Event::CData(data) if in_value => {
                if let Some(value) = cell.as_mut().and_then(|c| c.value.as_mut()) {
                    value.push_str(&data.xml_content(XmlVersion::Implicit1_0));
                }
            }
            Event::GeneralRef(reference) if in_value => {
                if let Some(value) = cell.as_mut().and_then(|c| c.value.as_mut()) {
                    value.push_str(&xml::reference_text(&reference)?);
                }
            }
            _ => {}
        }
        Ok(())
    })?;

    Ok(Loaded {
        cached,
        arrays,
        valueless,
    })
}

fn open(
    element: &BytesStart,
    cell: &mut Option<LoadCell>,
    in_value: &mut bool,
    arrays: &mut HashMap<Position, Area>,
    open_arrays: &mut Vec<Area>,
) -> Result<(), String> {
    match local_name(element) {
        "c" => {
            *cell = Some(LoadCell {
                attributes: xml::attributes(element)?,
                ..Default::default()
            });
        }
        name => {
            let Some(cell) = cell.as_mut() else {
                return Ok(());
            };
            match name {
                "v" => {
                    cell.value = Some(String::new());
                    *in_value = true;
                }
                "is" => cell.inline = true,
                "f" => {
                    cell.formula = true;
                    let attributes = xml::attributes(element)?;
                    let is_array =
                        xml::find(&attributes, "t").is_some_and(|t| t.value() == "array");
                    let area =
                        xml::find(&attributes, "ref").and_then(|r| xml::parse_range(&r.value()));
                    if let (true, Some(area), Some(position)) =
                        (is_array, area, cell_reference(&cell.attributes))
                    {
                        arrays.insert(position, area);
                        open_arrays.push(area);
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// The bytes with each range replaced; the ranges are in order and disjoint.
fn splice(bytes: &[u8], edits: Vec<(Range<usize>, String)>) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 1024);
    let mut at = 0;
    for (range, text) in edits {
        out.extend_from_slice(&bytes[at..range.start]);
        out.extend_from_slice(text.as_bytes());
        at = range.end;
    }
    out.extend_from_slice(&bytes[at..]);
    out
}

/// A `<c>` element of the part.
pub(crate) struct CellXml {
    pub(crate) range: Range<usize>,
    name: String,
    pub(crate) attributes: Vec<Attribute>,
    /// The `<f>` element.
    pub(crate) formula: Option<Range<usize>>,
}

struct RowXml {
    row: Option<i32>,
    open: Range<usize>,
    empty: bool,
    name: String,
    attributes: Vec<Attribute>,
    /// Where a cell after the last one goes: before `</row>` or `<extLst>`.
    content_end: usize,
    /// Column and start of each cell, for rows that hold a target.
    cells: Vec<(i32, usize)>,
}

/// What the patch needs from a worksheet part.
pub(crate) struct SheetXml {
    pub(crate) protected: bool,
    pub(crate) merges: Vec<Area>,
    pub(crate) arrays: Vec<Area>,
    /// The targets that are in the file.
    pub(crate) cells: HashMap<Position, CellXml>,
    /// Why the part can't be patched.
    pub(crate) problems: Vec<String>,
    dimension: Option<(Range<usize>, String, Vec<Attribute>)>,
    sheet_data: Option<SheetDataXml>,
    rows: Vec<RowXml>,
}

impl SheetXml {
    pub(crate) fn row_numbers(&self) -> HashSet<i32> {
        self.rows.iter().filter_map(|row| row.row).collect()
    }
}

struct SheetDataXml {
    tag: Range<usize>,
    name: String,
    attributes: Vec<Attribute>,
    empty: bool,
    /// Where `</sheetData>` starts.
    close: usize,
}

struct ScanCell {
    start: usize,
    name: String,
    attributes: Vec<Attribute>,
    formula_start: Option<usize>,
    formula: Option<Range<usize>>,
}

pub(crate) fn scan(part: &[u8], targets: &BTreeSet<Position>) -> Result<SheetXml, String> {
    let target_rows: HashSet<i32> = targets.iter().map(|&(row, _)| row).collect();
    let mut sheet = SheetXml {
        protected: false,
        merges: Vec::new(),
        arrays: Vec::new(),
        cells: HashMap::new(),
        problems: Vec::new(),
        dimension: None,
        sheet_data: None,
        rows: Vec::new(),
    };
    let mut in_sheet_data = false;
    let mut row: Option<RowXml> = None;
    let mut cell: Option<ScanCell> = None;
    let mut last_row = 0;
    let mut last_column = 0;

    xml::walk(part, |event, range| {
        let (element, empty) = match &event {
            Event::Start(e) => (Some(e), false),
            Event::Empty(e) => (Some(e), true),
            _ => (None, false),
        };
        if let Some(e) = element {
            let name = local_name(e);
            let prefixed = name.len() != e.name().0.len();
            match name {
                "sheetData" if !in_sheet_data => {
                    in_sheet_data = !empty;
                    sheet.sheet_data = Some(SheetDataXml {
                        tag: range.clone(),
                        name: e.name().0.to_string(),
                        attributes: xml::attributes(e)?,
                        empty,
                        close: range.end,
                    });
                }
                "dimension" if !in_sheet_data => {
                    let attributes = xml::attributes(e)?;
                    let name = e.name().0.to_string();
                    sheet.dimension = Some((range.clone(), name, attributes));
                }
                "sheetProtection" if !in_sheet_data => {
                    sheet.protected = xml::is_true(&xml::attributes(e)?, "sheet");
                }
                "mergeCell" if !in_sheet_data => {
                    let attributes = xml::attributes(e)?;
                    if let Some(area) =
                        xml::find(&attributes, "ref").and_then(|r| xml::parse_range(&r.value()))
                    {
                        sheet.merges.push(area);
                    }
                }
                "row" if in_sheet_data && row.is_none() => {
                    if prefixed {
                        add_problem(&mut sheet.problems, "its cells are prefixed elements");
                    }
                    let attributes = xml::attributes(e)?;
                    let number = xml::find(&attributes, "r").and_then(|r| r.value().parse().ok());
                    last_column = 0;
                    let new_row = RowXml {
                        row: number,
                        open: range.clone(),
                        empty,
                        name: e.name().0.to_string(),
                        attributes,
                        content_end: range.end,
                        cells: Vec::new(),
                    };
                    if empty {
                        finish_row(new_row, &mut sheet, &mut last_row);
                    } else {
                        row = Some(new_row);
                    }
                }
                "c" if row.is_some() && cell.is_none() => {
                    if prefixed {
                        add_problem(&mut sheet.problems, "its cells are prefixed elements");
                    }
                    let attributes = xml::attributes(e)?;
                    let current = row.as_mut().ok_or("cell outside a row")?;
                    let Some((r, column)) = cell_reference(&attributes) else {
                        add_problem(&mut sheet.problems, "a cell has no valid reference");
                        return Ok(());
                    };
                    let number = *current.row.get_or_insert(r);
                    if r != number || column <= last_column {
                        add_problem(&mut sheet.problems, "its cells are out of order");
                    }
                    last_column = column;
                    if target_rows.contains(&number) {
                        current.cells.push((column, range.start));
                    }
                    let new_cell = ScanCell {
                        start: range.start,
                        name: e.name().0.to_string(),
                        attributes,
                        formula_start: None,
                        formula: None,
                    };
                    if empty {
                        finish_cell(new_cell, range.end, targets, &mut sheet);
                    } else {
                        cell = Some(new_cell);
                    }
                }
                "f" if cell.is_some() => {
                    let attributes = xml::attributes(e)?;
                    let is_array =
                        xml::find(&attributes, "t").is_some_and(|t| t.value() == "array");
                    if let Some(area) =
                        xml::find(&attributes, "ref").and_then(|r| xml::parse_range(&r.value()))
                    {
                        if is_array {
                            sheet.arrays.push(area);
                        }
                    }
                    if let Some(current) = cell.as_mut() {
                        if empty {
                            current.formula = Some(range.clone());
                        } else {
                            current.formula_start = Some(range.start);
                        }
                    }
                }
                _ => {
                    if let (Some(current), None) = (row.as_mut(), cell.as_ref()) {
                        if current.content_end == current.open.end {
                            current.content_end = range.start;
                        }
                    }
                }
            }
            return Ok(());
        }
        if let Event::End(e) = &event {
            match end_local_name(e.name().0) {
                "sheetData" if in_sheet_data && row.is_none() => {
                    in_sheet_data = false;
                    if let Some(sheet_data) = sheet.sheet_data.as_mut() {
                        sheet_data.close = range.start;
                    }
                }
                "row" if cell.is_none() => {
                    if let Some(mut done) = row.take() {
                        if done.content_end == done.open.end {
                            done.content_end = range.start;
                        }
                        finish_row(done, &mut sheet, &mut last_row);
                    }
                }
                "f" => {
                    if let Some(current) = cell.as_mut() {
                        if let Some(start) = current.formula_start.take() {
                            current.formula = Some(start..range.end);
                        }
                    }
                }
                "c" => {
                    if let Some(done) = cell.take() {
                        finish_cell(done, range.end, targets, &mut sheet);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    })?;
    if sheet.sheet_data.is_none() {
        add_problem(&mut sheet.problems, "it has no sheetData");
    }
    Ok(sheet)
}

fn finish_cell(cell: ScanCell, end: usize, targets: &BTreeSet<Position>, sheet: &mut SheetXml) {
    let Some(position) = cell_reference(&cell.attributes) else {
        return;
    };
    if targets.contains(&position) {
        sheet.cells.insert(
            position,
            CellXml {
                range: cell.start..end,
                name: cell.name,
                attributes: cell.attributes,
                formula: cell.formula,
            },
        );
    }
}

fn add_problem(problems: &mut Vec<String>, text: &str) {
    if !problems.iter().any(|p| p == text) {
        problems.push(text.to_string());
    }
}

fn finish_row(row: RowXml, sheet: &mut SheetXml, last_row: &mut i32) {
    match row.row {
        Some(number) => {
            if number <= *last_row {
                add_problem(&mut sheet.problems, "its rows are out of order");
            }
            *last_row = number;
            sheet.rows.push(row);
        }
        None => add_problem(&mut sheet.problems, "a row has no number"),
    }
}

/// What is written into one cell.
#[derive(Debug, Clone)]
pub(crate) enum Write {
    /// A value cell's new value.
    Value(Value),
    /// A formula cell's new cached result.
    Result(Value),
}

pub(crate) struct CellWrite {
    pub(crate) row: i32,
    pub(crate) column: i32,
    /// The style a cell that isn't in the file yet gets.
    pub(crate) style: i32,
    pub(crate) write: Write,
}

fn number_text(n: f64) -> String {
    if n == 0.0 {
        "0".to_string()
    } else if (1e-5..1e15).contains(&n.abs()) {
        format!("{n}")
    } else {
        format!("{n:e}")
    }
}

fn value_element(value: &Value) -> (Option<&'static str>, String) {
    match value {
        Value::Blank => (None, String::new()),
        Value::Number(n) => (None, format!("<v>{}</v>", number_text(*n))),
        Value::Bool(b) => (Some("b"), format!("<v>{}</v>", u8::from(*b))),
        Value::Error(e) => (Some("e"), format!("<v>{}</v>", xml::escape(e))),
        Value::Text(t) => (
            Some("str"),
            format!("<v>{}</v>", xml::escape(&xml::encode_escapes(t))),
        ),
    }
}

/// The `<c>` element for a write; None for a blank that needs no element.
fn cell_xml(part: &[u8], write: &CellWrite, existing: Option<&CellXml>) -> Option<String> {
    let reference = xml::cell_name(write.row, write.column);
    let name = existing.map_or("c", |c| c.name.as_str());
    let mut attributes = vec![Attribute {
        key: "r".to_string(),
        raw: reference,
    }];
    match existing {
        Some(cell) => attributes.extend(
            cell.attributes
                .iter()
                // A result written over an error drops the error's value metadata.
                .filter(|a| a.key != "r" && a.key != "t")
                .filter(|a| a.key != "vm" || matches!(write.write, Write::Value(_)))
                .map(|a| Attribute {
                    key: a.key.clone(),
                    raw: a.raw.clone(),
                }),
        ),
        None if write.style != 0 => attributes.push(Attribute {
            key: "s".to_string(),
            raw: write.style.to_string(),
        }),
        None => {}
    }
    let (cell_type, content) = match &write.write {
        Write::Value(Value::Blank) => {
            if existing.is_none() && attributes.len() == 1 {
                return None;
            }
            return Some(xml::start_tag(name, &attributes, true));
        }
        Write::Value(Value::Text(text)) => {
            let edge = |c: Option<char>| c.is_some_and(|c| matches!(c, ' ' | '\t' | '\n' | '\r'));
            let space =
                if edge(text.chars().next()) || edge(text.chars().last()) || text.contains('\n') {
                    " xml:space=\"preserve\""
                } else {
                    ""
                };
            (
                Some("inlineStr"),
                format!("<is><t{space}>{}</t></is>", xml::escape(text)),
            )
        }
        Write::Value(value) => value_element(value),
        Write::Result(value) => {
            let formula = existing
                .and_then(|c| c.formula.clone())
                .map(|f| String::from_utf8_lossy(&part[f]).into_owned())
                .unwrap_or_default();
            let (cell_type, v) = value_element(value);
            (cell_type, formula + &v)
        }
    };
    if let Some(cell_type) = cell_type {
        attributes.push(Attribute {
            key: "t".to_string(),
            raw: cell_type.to_string(),
        });
    }
    Some(format!(
        "{}{content}</{name}>",
        xml::start_tag(name, &attributes, false)
    ))
}

fn single_span(attributes: &[Attribute]) -> Option<(i32, i32)> {
    let spans = xml::find(attributes, "spans")?.value();
    let (from, to) = spans.split_once(':')?;
    Some((from.parse().ok()?, to.parse().ok()?))
}

fn with_spans(attributes: &[Attribute], from: i32, to: i32) -> Vec<Attribute> {
    attributes
        .iter()
        .map(|a| Attribute {
            key: a.key.clone(),
            raw: if a.key == "spans" {
                format!("{from}:{to}")
            } else {
                a.raw.clone()
            },
        })
        .collect()
}

/// The part with the writes made, sorted by row and column. Only the written
/// `<c>` elements change, plus `<dimension>` and a row's single `spans` when a
/// new cell lands outside them, and the rows that are new.
pub(crate) fn patch(
    part: &[u8],
    sheet: &SheetXml,
    writes: &[CellWrite],
) -> Result<Vec<u8>, String> {
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    let sheet_data = sheet
        .sheet_data
        .as_ref()
        .ok_or("the sheet has no sheetData")?;
    let mut new_rows_for_empty_sheet_data = String::new();
    let mut bounds: Option<Area> = None;

    let mut index = 0;
    while index < writes.len() {
        let row_number = writes[index].row;
        let end = writes[index..]
            .iter()
            .position(|w| w.row != row_number)
            .map_or(writes.len(), |n| index + n);
        let group = &writes[index..end];
        index = end;
        for write in group {
            let (r, c) = (write.row, write.column);
            bounds = Some(match bounds {
                None => (r, c, r, c),
                Some((r1, c1, r2, c2)) => (r1.min(r), c1.min(c), r2.max(r), c2.max(c)),
            });
        }

        let existing_row = sheet
            .rows
            .binary_search_by_key(&row_number, |row| row.row.unwrap_or(0))
            .ok()
            .map(|i| &sheet.rows[i]);
        match existing_row {
            Some(row) => {
                let mut appended = String::new();
                let mut new_columns = Vec::new();
                let mut cell_edits = Vec::new();
                for write in group {
                    let existing = sheet.cells.get(&(write.row, write.column));
                    let Some(text) = cell_xml(part, write, existing) else {
                        continue;
                    };
                    match existing {
                        Some(cell) => cell_edits.push((cell.range.clone(), text)),
                        None => {
                            new_columns.push(write.column);
                            let at = row
                                .cells
                                .iter()
                                .find(|&&(column, _)| column > write.column)
                                .map_or(row.content_end, |&(_, start)| start);
                            if row.empty {
                                appended.push_str(&text);
                            } else {
                                cell_edits.push((at..at, text));
                            }
                        }
                    }
                }
                let mut attributes = None;
                if let (Some((from, to)), Some(&low), Some(&high)) = (
                    single_span(&row.attributes),
                    new_columns.iter().min(),
                    new_columns.iter().max(),
                ) {
                    if low < from || high > to {
                        attributes = Some(with_spans(&row.attributes, from.min(low), to.max(high)));
                    }
                }
                if row.empty {
                    if !appended.is_empty() {
                        let attributes = attributes.as_deref().unwrap_or(&row.attributes);
                        let tag = xml::start_tag(&row.name, attributes, false);
                        edits.push((row.open.clone(), format!("{tag}{appended}</{}>", row.name)));
                    }
                } else {
                    if let Some(attributes) = attributes {
                        edits.push((
                            row.open.clone(),
                            xml::start_tag(&row.name, &attributes, false),
                        ));
                    }
                    edits.extend(cell_edits);
                }
            }
            None => {
                let cells: Vec<String> = group
                    .iter()
                    .filter_map(|w| cell_xml(part, w, None))
                    .collect();
                if cells.is_empty() {
                    continue;
                }
                let from = group.first().map_or(1, |w| w.column);
                let to = group.last().map_or(1, |w| w.column);
                let text = format!(
                    "<row r=\"{row_number}\" spans=\"{from}:{to}\">{}</row>",
                    cells.concat()
                );
                if sheet_data.empty {
                    new_rows_for_empty_sheet_data.push_str(&text);
                } else {
                    let at = sheet
                        .rows
                        .iter()
                        .find(|row| row.row.unwrap_or(0) > row_number)
                        .map_or(sheet_data.close, |row| row.open.start);
                    edits.push((at..at, text));
                }
            }
        }
    }
    if !new_rows_for_empty_sheet_data.is_empty() {
        let open = xml::start_tag(&sheet_data.name, &sheet_data.attributes, false);
        let close = &sheet_data.name;
        edits.push((
            sheet_data.tag.clone(),
            format!("{open}{new_rows_for_empty_sheet_data}</{close}>"),
        ));
    }
    if let (Some((range, name, attributes)), Some((r1, c1, r2, c2))) = (&sheet.dimension, bounds) {
        let current = xml::find(attributes, "ref").and_then(|r| xml::parse_range(&r.value()));
        if let Some((d1, e1, d2, e2)) = current {
            if r1 < d1 || c1 < e1 || r2 > d2 || c2 > e2 {
                let reference = format!(
                    "{}:{}",
                    xml::cell_name(d1.min(r1), e1.min(c1)),
                    xml::cell_name(d2.max(r2), e2.max(c2))
                );
                let attributes: Vec<Attribute> = attributes
                    .iter()
                    .map(|a| Attribute {
                        key: a.key.clone(),
                        raw: if a.key == "ref" {
                            reference.clone()
                        } else {
                            a.raw.clone()
                        },
                    })
                    .collect();
                let empty = part[range.end - 2] == b'/';
                edits.push((range.clone(), xml::start_tag(name, &attributes, empty)));
            }
        }
    }
    edits.sort_by_key(|(range, _)| range.start);
    Ok(splice(part, edits))
}

/// The part with the written cells, `<dimension>`, the `<sheetData>` tags and
/// the `spans` of the written rows taken out, and rows not in `original_rows`
/// dropped: the self check compares the original and the patched part this way.
pub(crate) fn masked(
    part: &[u8],
    targets: &HashSet<Position>,
    original_rows: &HashSet<i32>,
) -> Result<Vec<u8>, String> {
    let rows: HashSet<i32> = targets.iter().map(|&(row, _)| row).collect();
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    let mut in_sheet_data = false;
    let mut row: Option<(i32, bool, usize)> = None;
    let mut skipped_cell: Option<usize> = None;
    xml::walk(part, |event, range| {
        match &event {
            Event::Start(e) | Event::Empty(e) => {
                let empty = matches!(event, Event::Empty(_));
                match local_name(e) {
                    "sheetData" => {
                        in_sheet_data = !empty;
                        edits.push((range, String::new()));
                    }
                    "dimension" if !in_sheet_data => edits.push((range, String::new())),
                    "row" if in_sheet_data => {
                        let attributes = xml::attributes(e)?;
                        let number =
                            xml::find(&attributes, "r").and_then(|r| r.value().parse().ok());
                        let Some(number) = number.filter(|n| rows.contains(n)) else {
                            return Ok(());
                        };
                        let dropped = !original_rows.contains(&number);
                        if dropped {
                            if empty {
                                edits.push((range, String::new()));
                            } else {
                                row = Some((number, true, range.start));
                            }
                        } else {
                            let kept: Vec<Attribute> = attributes
                                .into_iter()
                                .filter(|a| a.key != "spans")
                                .collect();
                            let name = e.name().0.to_string();
                            edits.push((range, xml::start_tag(&name, &kept, false)));
                            if !empty {
                                row = Some((number, false, 0));
                            }
                        }
                    }
                    "c" if in_sheet_data
                        && skipped_cell.is_none()
                        && !matches!(row, Some((_, true, _))) =>
                    {
                        let attributes = xml::attributes(e)?;
                        if cell_reference(&attributes).is_some_and(|p| targets.contains(&p)) {
                            if empty {
                                edits.push((range, String::new()));
                            } else {
                                skipped_cell = Some(range.start);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Event::End(e) => match end_local_name(e.name().0) {
                "sheetData" => {
                    in_sheet_data = false;
                    edits.push((range, String::new()));
                }
                "c" => {
                    if let Some(start) = skipped_cell.take() {
                        edits.push((start..range.end, String::new()));
                    }
                }
                "row" => match row.take() {
                    Some((_, true, start)) => edits.push((start..range.end, String::new())),
                    Some((_, false, _)) => edits.push((range, String::new())),
                    None => {}
                },
                _ => {}
            },
            _ => {}
        }
        Ok(())
    })?;
    Ok(splice(part, edits))
}
