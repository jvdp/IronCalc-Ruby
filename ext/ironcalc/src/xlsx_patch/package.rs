use std::collections::HashMap;

use quick_xml::events::Event;

use super::xml::{self, Attribute};
use super::zip::Package;

fn local(name: &str) -> &str {
    name.split_once(':').map_or(name, |(_, local)| local)
}

/// The worksheets as the engine loads them: `<sheets>` in order, keeping those
/// whose relationship type ends in `worksheet`, the part path resolved as the
/// engine resolves it. Each is (name, part).
pub(crate) fn worksheets(package: &Package) -> Result<Vec<(String, String)>, String> {
    let rels = package.read("xl/_rels/workbook.xml.rels")?;
    let mut targets = HashMap::new();
    xml::walk(&rels, |event, _| {
        if let Event::Start(e) | Event::Empty(e) = event {
            if local(e.name().0) == "Relationship" {
                let attributes = xml::attributes(&e)?;
                let get = |key| xml::find(&attributes, key).map(Attribute::value);
                if let (Some(id), Some(kind), Some(target)) =
                    (get("Id"), get("Type"), get("Target"))
                {
                    targets.insert(id, (kind, target));
                }
            }
        }
        Ok(())
    })?;

    let workbook = package.read("xl/workbook.xml")?;
    let mut sheets = Vec::new();
    xml::walk(&workbook, |event, _| {
        if let Event::Start(e) | Event::Empty(e) = event {
            if local(e.name().0) == "sheet" {
                let attributes = xml::attributes(&e)?;
                let name = xml::find(&attributes, "name")
                    .map(Attribute::value)
                    .unwrap_or_default();
                let id = attributes
                    .iter()
                    .find(|a| a.key.contains(':') && a.key.ends_with(":id"))
                    .map(Attribute::value)
                    .unwrap_or_default();
                if let Some((kind, target)) = targets.get(&id) {
                    if kind.ends_with("worksheet") {
                        let part = match target.strip_prefix('/') {
                            Some(absolute) => absolute.to_string(),
                            None => format!("xl/{target}"),
                        };
                        sheets.push((name, part));
                    }
                }
            }
        }
        Ok(())
    })?;
    Ok(sheets)
}

const AFTER_CALC_PR: [&str; 9] = [
    "oleSize",
    "customWorkbookViews",
    "pivotCaches",
    "smartTagPr",
    "smartTagTypes",
    "webPublishing",
    "fileRecoveryPr",
    "webPublishObjects",
    "extLst",
];

/// `xl/workbook.xml` with `fullCalcOnLoad="1"` on `<calcPr>`, which is added
/// in schema order if missing. None when the flag is already set.
pub(crate) fn full_calc_on_load(workbook: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let mut calc_pr = None;
    let mut anchor = None;
    let mut prefix = String::new();
    let mut depth = 0;
    xml::walk(workbook, |event, range| {
        match &event {
            Event::Start(e) | Event::Empty(e) => {
                let name = e.name().0;
                if depth == 0 {
                    if let Some((root_prefix, _)) = name.split_once(':') {
                        prefix = format!("{root_prefix}:");
                    }
                } else if depth == 1 {
                    if local(name) == "calcPr" {
                        let empty = matches!(event, Event::Empty(_));
                        let tag = name.to_string();
                        calc_pr = Some((range.clone(), tag, xml::attributes(e)?, empty));
                    } else if anchor.is_none() && AFTER_CALC_PR.contains(&local(name)) {
                        anchor = Some(range.start);
                    }
                }
                if matches!(event, Event::Start(_)) {
                    depth += 1;
                }
            }
            Event::End(_) => {
                depth -= 1;
                if depth == 0 && anchor.is_none() {
                    anchor = Some(range.start);
                }
            }
            _ => {}
        }
        Ok(())
    })?;

    let (range, text) = match calc_pr {
        Some((range, name, attributes, empty)) => {
            if xml::is_true(&attributes, "fullCalcOnLoad") {
                return Ok(None);
            }
            let mut attributes: Vec<Attribute> = attributes
                .into_iter()
                .filter(|a| a.key != "fullCalcOnLoad")
                .collect();
            attributes.push(Attribute {
                key: "fullCalcOnLoad".to_string(),
                raw: "1".to_string(),
            });
            (range, xml::start_tag(&name, &attributes, empty))
        }
        None => {
            let at = anchor.ok_or("xl/workbook.xml has no root element")?;
            (at..at, format!("<{prefix}calcPr fullCalcOnLoad=\"1\"/>"))
        }
    };
    let mut out = workbook[..range.start].to_vec();
    out.extend_from_slice(text.as_bytes());
    out.extend_from_slice(&workbook[range.end..]);
    Ok(Some(out))
}

/// Whether each `cellXfs` entry locks its cells, which is the default.
pub(crate) fn locked_styles(styles: &[u8]) -> Result<Vec<bool>, String> {
    let mut locked = Vec::new();
    let mut in_cell_xfs = false;
    let mut in_xf = false;
    xml::walk(styles, |event, _| {
        match &event {
            Event::Start(e) | Event::Empty(e) => match local(e.name().0) {
                "cellXfs" => in_cell_xfs = matches!(event, Event::Start(_)),
                "xf" if in_cell_xfs => {
                    locked.push(true);
                    in_xf = matches!(event, Event::Start(_));
                }
                "protection" if in_xf => {
                    let attributes = xml::attributes(e)?;
                    if let (Some(last), Some(value)) =
                        (locked.last_mut(), xml::find(&attributes, "locked"))
                    {
                        *last = !matches!(value.value().as_str(), "0" | "false");
                    }
                }
                _ => {}
            },
            Event::End(e) => match local(e.name().0) {
                "cellXfs" => in_cell_xfs = false,
                "xf" => in_xf = false,
                _ => {}
            },
            _ => {}
        }
        Ok(())
    })?;
    Ok(locked)
}
