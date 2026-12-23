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
type Values<'a> = BTreeMap<Position, &'a Value>;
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
        values.insert((cell.row, cell.column), &cell.value);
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

    fn insert(&mut self, at: usize, xml: &str) {
        self.replace(at..at, xml);
    }

    fn finish(self) -> String {
        self.out + &self.xml[self.copied..]
    }
}

/// The styles that new cells take from their row or column.
#[derive(Default)]
struct Styles {
    row: Option<String>,
    columns: Vec<(i32, i32, String)>,
}

impl Styles {
    fn read_column(&mut self, col: &BytesStart) {
        if let Some(style) = attribute(col, "style") {
            let columns = (number(col, "min"), number(col, "max"), style);
            self.columns.push(columns);
        }
    }

    fn read_row(&mut self, row: &BytesStart) {
        let custom = attribute(row, "customFormat").is_some_and(|c| c == "1" || c == "true");
        self.row = attribute(row, "s").filter(|_| custom);
    }

    fn of(&self, column: i32) -> Option<&String> {
        let mut columns = self.columns.iter();
        let found = columns.find(|(min, max, _)| (*min..=*max).contains(&column));
        self.row.as_ref().or(found.map(|(_, _, style)| style))
    }
}

fn write_values(xml: &str, mut values: Values) -> Result<String> {
    let mut reader = Reader::from_str(xml);
    let mut edit = Edit::new(xml);
    let mut styles = Styles::default();
    // Some programs write every tag with a prefix, such as `<x:c>`.
    let mut prefix = String::new();
    let mut at = (0, 0);
    loop {
        let start = reader.buffer_position() as usize;
        let event = reader.read_event()?;
        let end = reader.buffer_position() as usize;
        let is_empty = matches!(event, Event::Empty(_));
        match event {
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == "worksheet" => {
                prefix = e.name().0.replace("worksheet", "");
            }
            Event::Start(e) | Event::Empty(e) => match unprefixed(e.name().0, &prefix) {
                "dimension" => edit.replace(start..end_of(&mut reader, &e, is_empty)?, ""),
                "col" => styles.read_column(&e),
                "sheetData" if is_empty => {
                    let rows = new_rows(take_before(&mut values, (i32::MAX, 0)), &styles, &prefix);
                    let tag = e.name().0;
                    edit.replace(start..end, &format!("<{tag}>{rows}</{tag}>"));
                }
                "row" => {
                    let row = attribute(&e, "r").map_or(at.0 + 1, |r| r.parse().unwrap_or(0));
                    if row <= at.0 {
                        return Err("its rows aren't numbered in order".into());
                    }
                    at = (row, 0);
                    styles.row = None;
                    let before = take_before(&mut values, at);
                    edit.insert(start, &new_rows(before, &styles, &prefix));
                    styles.read_row(&e);
                    if values.range(..(row + 1, 0)).next().is_none() {
                        continue;
                    }
                    let mut tag = format!("<{}>", without(&e, &["spans"]));
                    if is_empty {
                        let cells = take_before(&mut values, (row + 1, 0));
                        tag += &new_cells(cells, &styles, &prefix);
                        tag += &format!("</{}>", e.name().0);
                    }
                    edit.replace(start..end, &tag);
                }
                "c" => {
                    let position = attribute(&e, "r").map_or((at.0, at.1 + 1), |r| {
                        parse_reference_a1(&r).map_or((0, 0), |r| (r.row, r.column))
                    });
                    if position.0 != at.0 || position <= at {
                        return Err("its cells aren't numbered in order".into());
                    }
                    at = position;
                    let before = take_before(&mut values, position);
                    edit.insert(start, &new_cells(before, &styles, &prefix));
                    if let Some(value) = values.remove(&position) {
                        let end = end_of(&mut reader, &e, is_empty)?;
                        let formula = [">", " ", "/"].map(|end| format!("<{prefix}f{end}"));
                        if formula.iter().any(|f| xml[start..end].contains(f)) {
                            return Err(format!("{} holds a formula", name(position)).into());
                        }
                        let tag = without(&e, &["t", "vm"]);
                        edit.replace(start..end, &cell(&tag, value, &prefix));
                    }
                }
                _ => {}
            },
            Event::End(e) => match unprefixed(e.name().0, &prefix) {
                "row" => {
                    let rest = take_before(&mut values, (at.0 + 1, 0));
                    edit.insert(start, &new_cells(rest, &styles, &prefix));
                }
                "sheetData" => {
                    styles.row = None;
                    let rest = take_before(&mut values, (i32::MAX, 0));
                    edit.insert(start, &new_rows(rest, &styles, &prefix));
                }
                _ => {}
            },
            Event::Eof if values.is_empty() => return Ok(edit.finish()),
            Event::Eof => return Err("it has no place for cells".into()),
            _ => {}
        }
    }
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

fn take_before<'a>(values: &mut Values<'a>, end: Position) -> Values<'a> {
    let rest = values.split_off(&end);
    std::mem::replace(values, rest)
}

fn new_rows(mut values: Values, styles: &Styles, prefix: &str) -> String {
    let mut rows = String::new();
    while let Some(&(row, _)) = values.keys().next() {
        let cells = new_cells(take_before(&mut values, (row + 1, 0)), styles, prefix);
        rows += &format!("<{prefix}row r=\"{row}\">{cells}</{prefix}row>");
    }
    rows
}

fn new_cells(values: Values, styles: &Styles, prefix: &str) -> String {
    let cells = values.into_iter().map(|(position, value)| {
        let style = styles.of(position.1);
        let style = style.map_or(String::new(), |s| format!(" s=\"{s}\""));
        let tag = format!("{prefix}c r=\"{}\"{style}", name(position));
        cell(&tag, value, prefix)
    });
    cells.collect()
}

fn cell(tag: &str, value: &Value, p: &str) -> String {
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
