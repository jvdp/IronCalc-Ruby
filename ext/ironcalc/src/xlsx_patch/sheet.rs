use std::collections::{BTreeMap, HashSet};
use std::ops::Range;

use quick_xml::events::{BytesStart, Event};
use quick_xml::XmlVersion;

use super::xml::{self, Attribute};

pub(crate) type Position = (i32, i32);
pub(crate) type Area = (i32, i32, i32, i32);

pub(crate) fn contains(area: &Area, (row, column): Position) -> bool {
    (area.0..=area.2).contains(&row) && (area.1..=area.3).contains(&column)
}

fn local_name(name: &str) -> &str {
    name.split_once(':').map_or(name, |(_, local)| local)
}

fn area(attributes: &[Attribute]) -> Option<Area> {
    xml::parse_range(&xml::find(attributes, "ref")?.value())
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

/// A row of the part. The offsets are into the part, as are all others here.
struct Row {
    number: i32,
    tag: Range<usize>,
    /// Column and range of each `<c>`.
    cells: Vec<(i32, Range<usize>)>,
}

/// What the patch needs from a worksheet part.
#[derive(Default)]
pub(crate) struct SheetXml {
    pub(crate) name: String,
    pub(crate) part: String,
    /// The cached results of formula cells and the values of the cells in array
    /// formula ranges; None where the file has no result.
    pub(crate) results: BTreeMap<Position, Option<Value>>,
    /// Array formula anchors and their ranges.
    pub(crate) arrays: BTreeMap<Position, Area>,
    /// Cells with a type but no value (`<c t="n"></c>`), which the engine
    /// reads as 0.
    pub(crate) valueless: HashSet<Position>,
    pub(crate) protected: bool,
    pub(crate) merges: Vec<Area>,
    /// Why the part can't be patched.
    pub(crate) problems: Vec<String>,
    dimension: Option<Range<usize>>,
    /// The `<sheetData>` tag, and where `</sheetData>` starts.
    sheet_data: Option<(Range<usize>, usize)>,
    rows: Vec<Row>,
}

#[derive(Default)]
struct OpenCell {
    start: usize,
    attributes: Vec<Attribute>,
    position: Option<Position>,
    formula: bool,
    inline: bool,
    in_value: bool,
    value: Option<String>,
}

struct Scan<'a> {
    sheet: SheetXml,
    shared_strings: &'a [String],
    in_sheet_data: bool,
    row: Option<Row>,
    cell: Option<OpenCell>,
    /// The array formula ranges that reach the current row or a later one.
    open_arrays: Vec<Area>,
}

impl SheetXml {
    pub(crate) fn read(
        name: String,
        part: String,
        content: &[u8],
        shared_strings: &[String],
    ) -> Result<SheetXml, String> {
        let mut scan = Scan {
            sheet: SheetXml {
                name,
                part,
                ..Default::default()
            },
            shared_strings,
            in_sheet_data: false,
            row: None,
            cell: None,
            open_arrays: Vec::new(),
        };
        xml::walk(content, |event, range| {
            match event {
                Event::Start(e) => scan.open(&e, range)?,
                Event::Empty(e) => {
                    let end = range.end;
                    scan.open(&e, range)?;
                    scan.close(local_name(e.name().0), end..end);
                }
                Event::End(e) => scan.close(local_name(e.name().0), range),
                Event::Text(text) => scan.text(&text.xml_content(XmlVersion::Implicit1_0)),
                Event::CData(data) => scan.text(&data.xml_content(XmlVersion::Implicit1_0)),
                Event::GeneralRef(reference) if scan.in_value() => {
                    scan.text(&xml::reference_text(&reference)?)
                }
                _ => {}
            }
            Ok(())
        })?;
        if scan.sheet.sheet_data.is_none() {
            scan.problem("it has no sheetData");
        }
        Ok(scan.sheet)
    }

    /// The cell's element, if the file has one.
    pub(crate) fn cell(
        &self,
        part: &[u8],
        (row, column): Position,
    ) -> Result<Option<CellXml>, String> {
        let Ok(row) = self.rows.binary_search_by_key(&row, |r| r.number) else {
            return Ok(None);
        };
        let cells = &self.rows[row].cells;
        match cells.binary_search_by_key(&column, |(column, _)| *column) {
            Ok(index) => CellXml::read(&part[cells[index].1.clone()]).map(Some),
            Err(_) => Ok(None),
        }
    }
}

impl Scan<'_> {
    fn problem(&mut self, text: &str) {
        if !self.sheet.problems.iter().any(|p| p == text) {
            self.sheet.problems.push(text.to_string());
        }
    }

    fn in_value(&self) -> bool {
        self.cell.as_ref().is_some_and(|cell| cell.in_value)
    }

    fn text(&mut self, text: &str) {
        if let Some(cell) = self.cell.as_mut().filter(|cell| cell.in_value) {
            cell.value.get_or_insert_default().push_str(text);
        }
    }

    fn open(&mut self, element: &BytesStart, range: Range<usize>) -> Result<(), String> {
        let name = local_name(element.name().0);
        if matches!(name, "sheetData" | "row" | "c") && name != element.name().0 {
            self.problem("its cells are prefixed elements");
        }
        if let Some(cell) = self.cell.as_mut() {
            match name {
                "v" => cell.in_value = true,
                "is" => cell.inline = true,
                "f" => {
                    cell.formula = true;
                    let attributes = xml::attributes(element)?;
                    let is_array =
                        xml::find(&attributes, "t").is_some_and(|t| t.value() == "array");
                    if let (true, Some(area), Some(position)) =
                        (is_array, area(&attributes), cell.position)
                    {
                        self.sheet.arrays.insert(position, area);
                        self.open_arrays.push(area);
                    }
                }
                _ => {}
            }
            return Ok(());
        }
        match name {
            "sheetData" => {
                self.in_sheet_data = true;
                self.sheet.sheet_data = Some((range.clone(), range.end));
            }
            "row" if self.in_sheet_data => {
                let attributes = xml::attributes(element)?;
                let number = xml::find(&attributes, "r").and_then(|r| r.value().parse().ok());
                self.row = Some(Row {
                    number: number.unwrap_or(0),
                    tag: range,
                    cells: Vec::new(),
                });
            }
            "c" if self.row.is_some() => {
                let attributes = xml::attributes(element)?;
                self.cell = Some(OpenCell {
                    start: range.start,
                    position: xml::find(&attributes, "r").and_then(|r| xml::parse_cell(&r.value())),
                    attributes,
                    ..Default::default()
                });
            }
            "dimension" if !self.in_sheet_data => self.sheet.dimension = Some(range),
            "sheetProtection" if !self.in_sheet_data => {
                self.sheet.protected = xml::is_true(&xml::attributes(element)?, "sheet");
            }
            "mergeCell" if !self.in_sheet_data => {
                self.sheet.merges.extend(area(&xml::attributes(element)?));
            }
            _ => {}
        }
        Ok(())
    }

    fn close(&mut self, name: &str, range: Range<usize>) {
        match name {
            "v" => {
                if let Some(cell) = self.cell.as_mut() {
                    cell.in_value = false;
                }
            }
            "c" => {
                if let Some(cell) = self.cell.take() {
                    self.finish_cell(cell, range.end);
                }
            }
            "row" => {
                if let Some(row) = self.row.take() {
                    if row.number <= self.sheet.rows.last().map_or(0, |last| last.number) {
                        self.problem("its rows are not numbered in order");
                    }
                    self.sheet.rows.push(row);
                }
            }
            "sheetData" => {
                self.in_sheet_data = false;
                if let Some((_, close)) = self.sheet.sheet_data.as_mut() {
                    *close = range.start;
                }
            }
            _ => {}
        }
    }

    fn finish_cell(&mut self, cell: OpenCell, end: usize) {
        let (Some(position), Some(row)) = (cell.position, self.row.as_mut()) else {
            self.problem("a cell has no valid reference");
            return;
        };
        if row.number == 0 {
            row.number = position.0;
        }
        let last_column = row.cells.last().map_or(0, |(column, _)| *column);
        let in_order = position.0 == row.number && position.1 > last_column;
        row.cells.push((position.1, cell.start..end));
        if !in_order {
            self.problem("its cells are out of order");
        }

        self.open_arrays.retain(|area| area.2 >= position.0);
        let cell_type = xml::find(&cell.attributes, "t").map(Attribute::value);
        if cell.formula || self.open_arrays.iter().any(|area| contains(area, position)) {
            let mut value = cell.value;
            // As the importer reads it: Excel stores these two as #VALUE!.
            if cell_type.as_deref() == Some("e") && value.as_deref() == Some("#VALUE!") {
                let metadata = xml::find(&cell.attributes, "vm").map(Attribute::value);
                match metadata.as_deref() {
                    Some("1") => value = Some("#CALC!".to_string()),
                    Some("2") => value = Some("#SPILL!".to_string()),
                    _ => {}
                }
            }
            let result = parse_result(cell_type.as_deref(), value, self.shared_strings);
            self.sheet.results.insert(position, result);
        } else if cell_type.as_deref() == Some("n")
            && !cell.inline
            && cell.value.is_none_or(|value| value.trim().is_empty())
        {
            self.sheet.valueless.insert(position);
        }
    }
}

/// None without a `<v>`, or with one that doesn't parse as its type.
fn parse_result(
    cell_type: Option<&str>,
    value: Option<String>,
    shared_strings: &[String],
) -> Option<Value> {
    if cell_type == Some("str") {
        return Some(Value::Text(xml::decode_escapes(&value.unwrap_or_default())));
    }
    let value = value?;
    match cell_type.unwrap_or("n") {
        "n" => value.trim().parse().ok().map(Value::Number),
        "b" => match value.trim() {
            "1" | "true" => Some(Value::Bool(true)),
            "0" | "false" => Some(Value::Bool(false)),
            _ => None,
        },
        "e" => Some(Value::Error(value)),
        "s" => {
            let index: usize = value.trim().parse().ok()?;
            shared_strings.get(index).cloned().map(Value::Text)
        }
        _ => None,
    }
}

/// A `<c>` element.
pub(crate) struct CellXml {
    pub(crate) attributes: Vec<Attribute>,
    /// The `<f>` element.
    pub(crate) formula: Option<String>,
}

impl CellXml {
    fn read(element: &[u8]) -> Result<CellXml, String> {
        let mut formula_start = None;
        let mut formula = None;
        xml::walk(element, |event, range| {
            match &event {
                Event::Start(e) if local_name(e.name().0) == "f" => {
                    formula_start = Some(range.start);
                }
                Event::Empty(e) if local_name(e.name().0) == "f" => formula = Some(range),
                Event::End(e) if local_name(e.name().0) == "f" => {
                    formula = formula_start.map(|start| start..range.end);
                }
                _ => {}
            }
            Ok(())
        })?;
        Ok(CellXml {
            attributes: tag_attributes(element)?,
            formula: formula.map(|range| String::from_utf8_lossy(&element[range]).into_owned()),
        })
    }
}

/// The attributes of the first tag in `xml`.
fn tag_attributes(xml: &[u8]) -> Result<Vec<Attribute>, String> {
    match quick_xml::Reader::from_reader(xml).read_event() {
        Ok(Event::Start(e) | Event::Empty(e)) => xml::attributes(&e),
        _ => Err("expected a start tag".to_string()),
    }
}

/// What is written into one cell.
#[derive(Debug, Clone)]
pub(crate) enum Write {
    /// A value cell's new value.
    Value(Value),
    /// The new cached result of a formula cell or a cell in an array
    /// formula's range.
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
fn cell_xml(write: &CellWrite, existing: Option<CellXml>) -> Option<String> {
    let mut attributes = vec![Attribute::new("r", xml::cell_name(write.row, write.column))];
    let mut formula = None;
    match existing {
        Some(cell) => {
            // A result written over an error drops the error's value metadata.
            let keeps_vm = matches!(write.write, Write::Value(_));
            attributes.extend(
                cell.attributes
                    .into_iter()
                    .filter(|a| match a.key.as_str() {
                        "r" | "t" => false,
                        "vm" => keeps_vm,
                        _ => true,
                    }),
            );
            formula = cell.formula;
        }
        None if write.style != 0 => {
            attributes.push(Attribute::new("s", write.style.to_string()));
        }
        None if matches!(write.write, Write::Value(Value::Blank)) => return None,
        None => {}
    }
    let (cell_type, content) = match &write.write {
        Write::Value(Value::Blank) => return Some(xml::start_tag("c", &attributes, true)),
        Write::Value(Value::Text(text)) => {
            let edge = |c: char| matches!(c, ' ' | '\t' | '\n' | '\r');
            let space = if text.starts_with(edge) || text.ends_with(edge) || text.contains('\n') {
                " xml:space=\"preserve\""
            } else {
                ""
            };
            let text = xml::escape(text);
            (Some("inlineStr"), format!("<is><t{space}>{text}</t></is>"))
        }
        Write::Value(value) => value_element(value),
        Write::Result(value) => {
            let (cell_type, v) = value_element(value);
            (cell_type, formula.unwrap_or_default() + &v)
        }
    };
    attributes.extend(cell_type.map(|t| Attribute::new("t", t.to_string())));
    let tag = xml::start_tag("c", &attributes, false);
    Some(format!("{tag}{content}</c>"))
}

/// The part with the writes made, sorted by row and column. Only the written
/// `<c>` elements change, plus `<dimension>` when a write lands outside it,
/// the `spans` of a row that gains a cell, and the rows that are new.
pub(crate) fn patch(
    part: &[u8],
    sheet: &SheetXml,
    writes: &[CellWrite],
) -> Result<Vec<u8>, String> {
    let self_closing = |tag: &Range<usize>| part[..tag.end].ends_with(b"/>");
    let (sheet_data, sheet_data_close) = sheet
        .sheet_data
        .as_ref()
        .ok_or("the sheet has no sheetData")?;
    // Edits at the same offset apply in the order they are pushed.
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();

    for group in writes.chunk_by(|a, b| a.row == b.row) {
        let number = group[0].row;
        let row = match sheet.rows.binary_search_by_key(&number, |r| r.number) {
            Ok(index) => &sheet.rows[index],
            Err(next) => {
                let cells: String = group.iter().filter_map(|w| cell_xml(w, None)).collect();
                if !cells.is_empty() {
                    let at = sheet
                        .rows
                        .get(next)
                        .map_or(*sheet_data_close, |row| row.tag.start);
                    edits.push((at..at, format!("<row r=\"{number}\">{cells}</row>")));
                }
                continue;
            }
        };
        let mut gains_a_cell = false;
        for write in group {
            let next = row.cells.partition_point(|(c, _)| *c < write.column);
            let range = match row.cells.get(next) {
                Some((column, range)) if *column == write.column => range.clone(),
                Some((_, range)) => range.start..range.start,
                None => {
                    let at = row.cells.last().map_or(row.tag.end, |(_, last)| last.end);
                    at..at
                }
            };
            let existing = match range.is_empty() {
                true => None,
                false => Some(CellXml::read(&part[range.clone()])?),
            };
            if let Some(text) = cell_xml(write, existing) {
                gains_a_cell |= range.is_empty();
                edits.push((range, text));
            }
        }
        if gains_a_cell {
            // `spans` is an optional hint.
            let mut attributes = tag_attributes(&part[row.tag.clone()])?;
            attributes.retain(|a| a.key != "spans");
            let tag = xml::start_tag("row", &attributes, false);
            edits.push((row.tag.clone(), tag));
            if self_closing(&row.tag) {
                edits.push((row.tag.end..row.tag.end, "</row>".to_string()));
            }
        }
    }
    if self_closing(sheet_data) && !edits.is_empty() {
        edits.push((sheet_data.clone(), "<sheetData>".to_string()));
        edits.push((sheet_data.end..sheet_data.end, "</sheetData>".to_string()));
    }
    edits.extend(wider_dimension(part, sheet, writes)?);
    edits.sort_by_key(|(range, _)| range.start);

    let mut out = Vec::with_capacity(part.len() + 1024);
    let mut at = 0;
    for (range, text) in edits {
        out.extend_from_slice(&part[at..range.start]);
        out.extend_from_slice(text.as_bytes());
        at = range.end;
    }
    out.extend_from_slice(&part[at..]);
    Ok(out)
}

/// The edit that makes `<dimension>` include the writes, if it doesn't yet.
fn wider_dimension(
    part: &[u8],
    sheet: &SheetXml,
    writes: &[CellWrite],
) -> Result<Option<(Range<usize>, String)>, String> {
    let Some(range) = sheet.dimension.clone() else {
        return Ok(None);
    };
    let mut attributes = tag_attributes(&part[range.clone()])?;
    let Some(current) = area(&attributes) else {
        return Ok(None);
    };
    let wider = writes.iter().fold(current, |(r1, c1, r2, c2), w| {
        (
            r1.min(w.row),
            c1.min(w.column),
            r2.max(w.row),
            c2.max(w.column),
        )
    });
    if wider == current {
        return Ok(None);
    }
    attributes.retain(|a| a.key != "ref");
    attributes.push(Attribute::new("ref", xml::range_name(&wider)));
    let empty = part[..range.end].ends_with(b"/>");
    Ok(Some((
        range,
        xml::start_tag("dimension", &attributes, empty),
    )))
}
