use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{Cursor, Write};

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::package::{attribute, elements};

/// Why a rewritten part can't be saved: XML that doesn't parse, or an encoding
/// other than the UTF-8 it is written in.
pub(crate) fn check_xml(xml: &[u8]) -> Result<(), String> {
    let invalid = |e: String| format!("it would not be valid XML: {e}");
    let mut reader = Reader::from_reader(xml);
    let mut depth = 0;
    loop {
        let event = reader.read_event().map_err(|e| invalid(e.to_string()))?;
        match &event {
            Event::Decl(declaration) => match declaration.encoding() {
                Some(Ok(encoding)) if !encoding.eq_ignore_ascii_case("utf-8") => {
                    return Err(format!("it is encoded as {encoding}"));
                }
                _ => {}
            },
            Event::Start(e) | Event::Empty(e) => {
                for attribute in e.attributes() {
                    attribute.map_err(|e| invalid(e.to_string()))?;
                }
                depth += i32::from(matches!(event, Event::Start(_)));
            }
            Event::End(_) => depth -= 1,
            Event::Eof if depth == 0 => return Ok(()),
            Event::Eof => return Err(invalid("an element isn't closed".to_string())),
            _ => {}
        }
    }
}

/// The package with the entries in `replaced` compressed afresh and the
/// compressed data of every other entry copied as it is.
pub(crate) fn rebuild(
    package: &[u8],
    replaced: &HashMap<String, Vec<u8>>,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut archive = ZipArchive::new(Cursor::new(package))?;
    let mut writer = ZipWriter::new(Cursor::new(Vec::with_capacity(package.len())));
    writer.set_raw_comment(archive.comment().into())?;
    for index in 0..archive.len() {
        let file = archive.by_index_raw(index)?;
        let name = file.name()?.into_owned();
        match replaced.get(&name) {
            Some(content) => {
                let options = file
                    .options()
                    .compression_method(CompressionMethod::Deflated);
                writer.start_file(name, options)?;
                writer.write_all(content)?;
            }
            None => writer.raw_copy_file(file)?,
        }
    }
    Ok(writer.finish()?.into_inner())
}

pub(crate) fn is_true(element: &BytesStart, name: &str) -> bool {
    attribute(element, name).is_some_and(|value| value == "1" || value == "true")
}

/// The settings that make Excel calculate differently from IronCalc, which
/// ignores them.
pub(crate) fn unsupported_settings(workbook: &[u8]) -> Result<Vec<&'static str>, String> {
    let settings = elements(workbook, &["workbookPr", "calcPr"])?;
    let full_precision = |e: &BytesStart| attribute(e, "fullPrecision");
    let rounds = |value: String| value == "0" || value == "false";
    let found = [
        (
            settings.iter().any(|e| is_true(e, "date1904")),
            "1904 dates",
        ),
        (
            settings.iter().filter_map(full_precision).any(rounds),
            "precision as displayed",
        ),
    ];
    let used = found.into_iter().filter(|(uses, _)| *uses);
    Ok(used.map(|(_, setting)| setting).collect())
}

/// The elements of a workbook that a `<calcPr>` can follow directly.
const BEFORE_CALC_PR: [&str; 4] = [
    "sheets",
    "functionGroups",
    "externalReferences",
    "definedNames",
];

/// `xl/workbook.xml` with `fullCalcOnLoad="1"`, or None if it has it already.
pub(crate) fn full_calc_on_load(workbook: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let mut reader = Reader::from_reader(workbook);
    // Without a calcPr, one goes after the last of the elements before it.
    let mut place = 0..0;
    let mut tag = BytesStart::new("calcPr");
    let mut close = "/>";
    loop {
        let start = reader.buffer_position() as usize;
        let event = reader.read_event().map_err(|e| e.to_string())?;
        let end = reader.buffer_position() as usize;
        let empty = matches!(event, Event::Empty(_));
        match event {
            Event::Eof => break,
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == "calcPr" => {
                if is_true(&e, "fullCalcOnLoad") {
                    return Ok(None);
                }
                tag = without(&e, &["fullCalcOnLoad"]);
                place = start..end;
                close = if empty { "/>" } else { ">" };
                break;
            }
            Event::End(e) if BEFORE_CALC_PR.contains(&e.local_name().as_ref()) => {
                place = end..end;
                let prefix = e.name().0.trim_end_matches(e.local_name().as_ref());
                tag = BytesStart::new(format!("{prefix}calcPr"));
            }
            Event::Empty(e) if BEFORE_CALC_PR.contains(&e.local_name().as_ref()) => {
                place = end..end;
            }
            _ => {}
        }
    }
    tag.push_attribute(("fullCalcOnLoad", "1"));
    let tag = format!("<{}{close}", &*tag);
    Ok(Some(
        [
            &workbook[..place.start],
            tag.as_bytes(),
            &workbook[place.end..],
        ]
        .concat(),
    ))
}

/// The tag without some of its attributes; the others keep their values.
pub(crate) fn without(element: &BytesStart, dropped: &[&str]) -> BytesStart<'static> {
    let mut tag = BytesStart::new(element.name().0.to_string());
    for mut attribute in element.attributes().flatten() {
        if !dropped.contains(&attribute.key.0) {
            // A value in single quotes can hold double ones.
            attribute.value = Cow::Owned(attribute.value.replace('"', "&quot;"));
            tag.push_attribute(attribute);
        }
    }
    tag
}

/// Whether each `cellXfs` entry locks its cells, which is the default.
pub(crate) fn locked_styles(styles: &[u8]) -> Result<Vec<bool>, String> {
    let mut locked = Vec::new();
    for element in elements(
        styles,
        &["cellXfs", "xf", "protection", "cellStyles", "dxfs"],
    )? {
        match element.local_name().as_ref() {
            "cellXfs" => locked.clear(),
            "xf" => locked.push(true),
            "protection" => {
                let value = attribute(&element, "locked");
                if let Some(last) = locked.last_mut() {
                    *last = !value.is_some_and(|v| v == "0" || v == "false");
                }
            }
            _ => break,
        }
    }
    Ok(locked)
}
