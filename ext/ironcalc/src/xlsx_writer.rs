use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::io::{self, Cursor, Write};
use std::ops::Range;

use quick_xml::escape::partial_escape;
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use serde::Deserialize;
use xlsx::base::expressions::utils::{
    is_valid_column_number, is_valid_row, number_to_column, parse_reference_a1,
};
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::xlsx_package::{inspect, Archive, WORKBOOK};

#[derive(Deserialize)]
pub(crate) struct Cell {
    sheet: usize,
    row: i32,
    column: i32,
    value: Value,
}

#[derive(Deserialize)]
#[serde(
    untagged,
    expecting = "a value must be a number, a String, true, false or nil"
)]
enum Value {
    Blank,
    Bool(bool),
    Number(f64),
    Text(String),
}

type Position = (i32, i32);
/// The values by row and column.
type Values<'a> = BTreeMap<i32, BTreeMap<i32, &'a Value>>;
type Result<T> = std::result::Result<T, Box<dyn Error>>;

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

/// A copy of some XML with pieces of it replaced, from front to back.
struct Edit<'a> {
    xml: &'a str,
    copied: usize,
    out: String,
}

impl<'a> Edit<'a> {
    fn new(xml: &'a str) -> Self {
        let out = String::with_capacity(xml.len() + 1024);
        Edit {
            xml,
            copied: 0,
            out,
        }
    }

    fn replace(&mut self, range: Range<usize>, with: &str) {
        self.out += &self.xml[self.copied..range.start];
        self.out += with;
        self.copied = range.end;
    }

    /// Replaces a start tag, and tells whether it was an empty one, such as
    /// `<row/>`, that now needs an end tag.
    fn open(&mut self, tag: &Range<usize>, with: &str) -> bool {
        self.replace(tag.clone(), &format!("<{with}>"));
        self.xml[tag.clone()].ends_with("/>")
    }

    fn insert(&mut self, at: usize, xml: &str) {
        self.replace(at..at, xml);
    }

    fn finish(self) -> String {
        self.out + &self.xml[self.copied..]
    }
}

/// Where things are in the XML of a sheet.
#[derive(Default)]
struct Sheet {
    /// Some programs write every tag with a prefix, such as `<x:c>`.
    prefix: String,
    /// The first and last column, and the style, of the `<col>` tags.
    column_styles: Vec<(i32, i32, String)>,
    /// The start tag of each row.
    rows: BTreeMap<i32, Range<usize>>,
    /// The cells of the rows that get values.
    cells: BTreeMap<Position, Range<usize>>,
    dimension: Range<usize>,
    start_of_rows: Range<usize>,
    end_of_rows: usize,
}

fn read_sheet(xml: &str, values: &Values) -> Result<Sheet> {
    let mut sheet = Sheet::default();
    let mut reader = Reader::from_str(xml);
    // Reads `<row/>` as `<row></row>`.
    reader.config_mut().expand_empty_elements = true;
    let mut at = (0, 0);
    loop {
        let start = reader.buffer_position() as usize;
        let event = reader.read_event()?;
        let tag = start..reader.buffer_position() as usize;
        let e = match event {
            Event::Start(e) => e,
            Event::End(e) if unprefixed(e.name().0, &sheet.prefix) == "sheetData" => {
                sheet.end_of_rows = start;
                continue;
            }
            Event::Eof => return Ok(sheet),
            _ => continue,
        };
        if e.local_name().as_ref() == "worksheet" {
            sheet.prefix = e.name().0.replace("worksheet", "");
        }
        match unprefixed(e.name().0, &sheet.prefix) {
            "dimension" if sheet.start_of_rows.is_empty() => {
                reader.read_to_end(e.name())?;
                sheet.dimension = start..reader.buffer_position() as usize;
            }
            "col" => sheet.column_styles.extend(column_style(&e)),
            "sheetData" => sheet.start_of_rows = tag,
            "row" => {
                let row = attribute(&e, "r").map_or(at.0 + 1, |r| r.parse().unwrap_or(0));
                if row <= at.0 {
                    return Err("its rows aren't numbered in order".into());
                }
                at = (row, 0);
                sheet.rows.insert(row, tag);
            }
            "c" => {
                let cell = attribute(&e, "r").map_or((at.0, at.1 + 1), |r| {
                    parse_reference_a1(&r).map_or((0, 0), |r| (r.row, r.column))
                });
                if cell.0 != at.0 || cell <= at {
                    return Err("its cells aren't numbered in order".into());
                }
                at = cell;
                if values.contains_key(&cell.0) {
                    reader.read_to_end(e.name())?;
                    let end = reader.buffer_position() as usize;
                    sheet.cells.insert(cell, start..end);
                }
            }
            _ => {}
        }
    }
}

impl Sheet {
    fn place_for_row(&self, row: i32) -> usize {
        let next = self.rows.range(row..).next();
        next.map_or(self.end_of_rows, |(_, tag)| tag.start)
    }

    /// Right after the cell before it, or at the start of the row.
    fn place_for_cell(&self, (row, column): Position, row_tag: &Range<usize>) -> usize {
        let before = self.cells.range((row, 0)..(row, column)).next_back();
        before.map_or(row_tag.end, |(_, cell)| cell.end)
    }

    fn column_style(&self, column: i32) -> Option<&String> {
        let mut columns = self.column_styles.iter();
        let found = columns.find(|(first, last, _)| (*first..=*last).contains(&column));
        found.map(|(_, _, style)| style)
    }

    fn new_cell(&self, cell: Position, value: &Value, row_style: Option<&String>) -> String {
        let style = row_style.or(self.column_style(cell.1));
        let style = style.map_or(String::new(), |s| format!(" s=\"{s}\""));
        let tag = format!("{}c r=\"{}\"{style}", self.prefix, name(cell));
        cell_xml(&tag, value, &self.prefix)
    }
}

fn write_values(xml: &str, values: Values) -> Result<String> {
    let sheet = read_sheet(xml, &values)?;
    if sheet.start_of_rows.is_empty() {
        return Err("it has no place for cells".into());
    }
    let p = &sheet.prefix;
    let mut edit = Edit::new(xml);
    edit.replace(sheet.dimension.clone(), "");
    let is_empty = edit.open(&sheet.start_of_rows, &format!("{p}sheetData"));
    for (row, values) in values {
        match sheet.rows.get(&row) {
            Some(tag) => write_row(&mut edit, &sheet, row, tag, values)?,
            None => {
                let cells = values.into_iter();
                let cells = cells.map(|(column, value)| sheet.new_cell((row, column), value, None));
                let cells: String = cells.collect();
                let xml = format!("<{p}row r=\"{row}\">{cells}</{p}row>");
                edit.insert(sheet.place_for_row(row), &xml);
            }
        }
    }
    if is_empty {
        edit.insert(sheet.end_of_rows, &format!("</{p}sheetData>"));
    }
    Ok(edit.finish())
}

/// Writes values into a row that is there.
fn write_row(
    edit: &mut Edit,
    sheet: &Sheet,
    row: i32,
    tag: &Range<usize>,
    values: BTreeMap<i32, &Value>,
) -> Result<()> {
    let old = start_tag(&edit.xml[tag.clone()])?;
    let style = attribute(&old, "s").filter(|_| is_true(&old, "customFormat"));
    let is_empty = edit.open(tag, &without(&old, &["spans"]));
    for (column, value) in values {
        let position = (row, column);
        match sheet.cells.get(&position) {
            Some(cell) => {
                let old = &edit.xml[cell.clone()];
                if holds_formula(old, &sheet.prefix) {
                    return Err(format!("{} holds a formula", name(position)).into());
                }
                let tag = without(&start_tag(old)?, &["t", "vm"]);
                edit.replace(cell.clone(), &cell_xml(&tag, value, &sheet.prefix));
            }
            None => {
                let xml = sheet.new_cell(position, value, style.as_ref());
                edit.insert(sheet.place_for_cell(position, tag), &xml);
            }
        }
    }
    if is_empty {
        edit.insert(tag.end, &format!("</{}>", old.name().0));
    }
    Ok(())
}

fn holds_formula(cell: &str, prefix: &str) -> bool {
    [">", " ", "/"]
        .iter()
        .any(|end| cell.contains(&format!("<{prefix}f{end}")))
}

fn start_tag(xml: &str) -> Result<BytesStart<'_>> {
    match Reader::from_str(xml).read_event()? {
        Event::Start(tag) | Event::Empty(tag) => Ok(tag),
        _ => Err("it has a tag that can't be read".into()),
    }
}

fn column_style(col: &BytesStart) -> Option<(i32, i32, String)> {
    let style = attribute(col, "style")?;
    Some((number(col, "min"), number(col, "max"), style))
}

/// The name of a sheet's or workbook's own tag, or nothing for a tag of
/// something else in it, such as the `<xdr:row>` of a form control.
fn unprefixed<'a>(tag: &'a str, prefix: &str) -> &'a str {
    let name = tag.strip_prefix(prefix).unwrap_or_default();
    if name.contains(':') {
        return "";
    }
    name
}

/// Where an element ends, after skipping what is in it.
fn end_of(reader: &mut Reader<&[u8]>, element: &BytesStart, is_empty: bool) -> Result<usize> {
    if !is_empty {
        reader.read_to_end(element.name())?;
    }
    Ok(reader.buffer_position() as usize)
}

fn cell_xml(tag: &str, value: &Value, p: &str) -> String {
    match value {
        Value::Blank => format!("<{tag}/>"),
        Value::Bool(value) => format!("<{tag} t=\"b\"><{p}v>{}</{p}v></{p}c>", u8::from(*value)),
        Value::Number(value) => {
            let number = format!("{value:?}");
            let number = number.trim_end_matches(".0");
            format!("<{tag}><{p}v>{number}</{p}v></{p}c>")
        }
        Value::Text(text) => {
            let encoded = encode(text);
            // A literal CR would be read back as LF.
            let xml = partial_escape(&encoded).replace('\r', "&#13;");
            // The engine doesn't decode `_xHHHH_` in inline strings.
            match encoded == *text {
                true => format!(
                    "<{tag} t=\"inlineStr\"><{p}is><{p}t xml:space=\"preserve\">{xml}</{p}t></{p}is></{p}c>"
                ),
                false => format!("<{tag} t=\"str\"><{p}v>{xml}</{p}v></{p}c>"),
            }
        }
    }
}

/// Writes the characters XML can't hold as Excel's `_xHHHH_`, and the first
/// underscore of text that looks like one as `_x005F_`.
fn encode(text: &str) -> String {
    let looks_encoded = |at: usize| {
        let rest = &text.as_bytes()[at..];
        rest.starts_with(b"_x")
            && rest.get(6) == Some(&b'_')
            && rest[2..6].iter().all(u8::is_ascii_hexdigit)
    };
    let encode = |(at, c): (usize, char)| match c {
        '_' if looks_encoded(at) => "_x005F_".to_string(),
        '\t' | '\n' | '\r' | ' '..='\u{FFFD}' | '\u{10000}'.. => c.to_string(),
        _ => format!("_x{:04X}_", c as u32),
    };
    text.char_indices().map(encode).collect()
}

fn name((row, column): Position) -> String {
    format!("{}{row}", number_to_column(column).unwrap_or_default())
}

fn attribute(element: &BytesStart, name: &str) -> Option<String> {
    let attribute = element.try_get_attribute(name).ok()??;
    Some(attribute.value.into_owned())
}

fn number(element: &BytesStart, name: &str) -> i32 {
    let number = attribute(element, name).and_then(|n| n.parse().ok());
    number.unwrap_or(0)
}

fn is_true(element: &BytesStart, name: &str) -> bool {
    attribute(element, name).is_some_and(|value| value == "1" || value == "true")
}

/// The inside of a tag without some of its attributes.
fn without(element: &BytesStart, dropped: &[&str]) -> String {
    let attributes = element.attributes().flatten();
    let kept = attributes.filter(|a| !dropped.contains(&a.key.0));
    let kept = kept.map(|a| format!(" {}=\"{}\"", a.key.0, a.value.replace('"', "&quot;")));
    element.name().0.to_string() + &kept.collect::<String>()
}

/// The elements of a workbook that a `<calcPr>` can follow directly.
const BEFORE_CALC_PR: [&str; 4] = [
    "sheets",
    "functionGroups",
    "externalReferences",
    "definedNames",
];

fn recalculate_on_load(xml: &str) -> Result<String> {
    let mut reader = Reader::from_str(xml);
    let mut edit = Edit::new(xml);
    let mut prefix = String::new();
    let mut place = None;
    loop {
        let start = reader.buffer_position() as usize;
        let event = reader.read_event()?;
        let end = reader.buffer_position() as usize;
        let close = if matches!(event, Event::Empty(_)) {
            "/>"
        } else {
            ">"
        };
        match event {
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == "workbook" => {
                prefix = e.name().0.replace("workbook", "");
            }
            Event::Start(e) | Event::Empty(e) if unprefixed(e.name().0, &prefix) == "calcPr" => {
                let tag = without(&e, &["fullCalcOnLoad"]);
                edit.replace(start..end, &format!("<{tag} fullCalcOnLoad=\"1\"{close}"));
                return Ok(edit.finish());
            }
            Event::Start(e) | Event::Empty(e)
                if BEFORE_CALC_PR.contains(&unprefixed(e.name().0, &prefix)) =>
            {
                place = Some(end_of(&mut reader, &e, close == "/>")?);
            }
            Event::Eof => {
                let place = place.ok_or("the workbook has no sheets")?;
                edit.insert(place, &format!("<{prefix}calcPr fullCalcOnLoad=\"1\"/>"));
                return Ok(edit.finish());
            }
            _ => {}
        }
    }
}
