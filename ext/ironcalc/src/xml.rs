use std::error::Error;

use quick_xml::events::{BytesStart, Event};
use quick_xml::{DeError, Reader, XmlVersion};
use serde::de::DeserializeOwned;

pub(crate) type Result<T, E = Box<dyn Error>> = std::result::Result<T, E>;

/// The start and end tags in some XML, in order. `<a/>` counts as `<a></a>`.
pub(crate) struct Tags<'a> {
    reader: Reader<&'a [u8]>,
    open_tags: usize,
}

pub(crate) struct Tag<'a> {
    /// The name and the attributes. An end tag has only a name.
    content: BytesStart<'a>,
    pub(crate) is_end: bool,
}

impl<'a> Tags<'a> {
    pub(crate) fn new(xml: &'a str) -> Self {
        let mut reader = Reader::from_str(xml);
        reader.config_mut().expand_empty_elements = true;
        Tags {
            reader,
            open_tags: 0,
        }
    }
}

impl<'a> Iterator for Tags<'a> {
    type Item = Result<Tag<'a>, DeError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let (content, is_end) = match self.reader.read_event() {
                Ok(Event::Eof) if self.open_tags > 0 => {
                    self.open_tags = 0;
                    let error = "a tag isn't closed".to_string();
                    return Some(Err(DeError::Custom(error)));
                }
                Ok(Event::Eof) => return None,
                Ok(Event::Start(tag)) => (tag, false),
                Ok(Event::End(tag)) => (BytesStart::new(tag.name().0.to_string()), true),
                Ok(_) => continue,
                Err(error) => return Some(Err(error.into())),
            };
            match is_end {
                true => self.open_tags -= 1,
                false => self.open_tags += 1,
            }
            return Some(Ok(Tag { content, is_end }));
        }
    }
}

impl Tag<'_> {
    /// The name without its prefix, such as `sheet` for `<x:sheet>`.
    pub(crate) fn local_name(&self) -> &str {
        self.content.local_name().into_inner()
    }

    /// The attributes as a struct. Its fields have the names without their
    /// prefix, such as `id` for `r:id`.
    pub(crate) fn attributes<T: DeserializeOwned>(&self) -> Result<T, DeError> {
        let attributes = self.content.attributes();
        T::deserialize(attributes.into_map_access(XmlVersion::Implicit1_0, ""))
    }
}

/// An element with everything in it, such as `<row r="1"><c r="A1"/></row>`.
pub(crate) struct Element<'a> {
    tag: BytesStart<'a>,
    /// All of it, as it is in the XML.
    pub(crate) xml: &'a str,
    /// What is between its start and end tag.
    pub(crate) content: &'a str,
}

/// The outer elements in some XML, not those inside them.
pub(crate) fn elements(xml: &str) -> Result<Vec<Element<'_>>> {
    let mut found = Vec::new();
    let mut reader = Reader::from_str(xml);
    while let Some((_, element)) = next_piece(xml, &mut reader)? {
        found.extend(element);
    }
    Ok(found)
}

/// The XML in which each outer element is replaced by what `change` gives for
/// it, if that is something.
pub(crate) fn replace_elements(
    xml: &str,
    mut change: impl FnMut(&Element) -> Result<Option<String>>,
) -> Result<String> {
    let mut out = String::with_capacity(xml.len());
    let mut reader = Reader::from_str(xml);
    while let Some((piece, element)) = next_piece(xml, &mut reader)? {
        let new = element.map_or(Ok(None), |element| change(&element))?;
        out += new.as_deref().unwrap_or(piece);
    }
    Ok(out)
}

/// The elements directly inside the root, such as `<sheetData>` in a sheet.
pub(crate) fn children(xml: &str) -> Result<Vec<Element<'_>>> {
    let root = elements(xml)?;
    elements(root.first().map_or("", |root| root.content))
}

/// As `replace_elements`, for the elements directly inside the root.
pub(crate) fn replace_children(
    xml: &str,
    mut change: impl FnMut(&Element) -> Result<Option<String>>,
) -> Result<String> {
    replace_elements(xml, |root| {
        let content = replace_elements(root.content, &mut change)?;
        Ok(Some(root.with_content(&content)))
    })
}

type Piece<'a> = (&'a str, Option<Element<'a>>);

/// The next element, or what is between two, such as a line break.
fn next_piece<'a>(xml: &'a str, reader: &mut Reader<&'a [u8]>) -> Result<Option<Piece<'a>>> {
    let start = reader.buffer_position() as usize;
    let (tag, content) = match reader.read_event()? {
        Event::Eof => return Ok(None),
        Event::Start(tag) => {
            let content = reader.read_to_end(tag.name())?;
            (Some(tag), content.start as usize..content.end as usize)
        }
        Event::Empty(tag) => (Some(tag), 0..0),
        _ => (None, 0..0),
    };
    let piece = &xml[start..reader.buffer_position() as usize];
    let content = &xml[content];
    let element = tag.map(|tag| Element {
        tag,
        xml: piece,
        content,
    });
    Ok(Some((piece, element)))
}

impl Element<'_> {
    /// An empty element that isn't in the XML yet, from its name and attributes.
    pub(crate) fn new(tag: String) -> Element<'static> {
        let name_length = tag.find(' ').unwrap_or(tag.len());
        Element {
            tag: BytesStart::from_content(tag, name_length),
            xml: "",
            content: "",
        }
    }

    fn full_name(&self) -> &str {
        self.tag.name().0
    }

    /// The name without its prefix, such as `row` for `<x:row>`.
    pub(crate) fn name(&self) -> &str {
        self.tag.local_name().into_inner()
    }

    /// The prefix with its colon. Some programs write one before every tag, such
    /// as `<x:row>`.
    pub(crate) fn prefix(&self) -> &str {
        let prefix = self.full_name().strip_suffix(self.name());
        prefix.unwrap_or_default()
    }

    pub(crate) fn attribute(&self, name: &str) -> Option<String> {
        let attribute = self.tag.try_get_attribute(name).ok()??;
        Some(attribute.value.into_owned())
    }

    pub(crate) fn is_true(&self, attribute: &str) -> bool {
        let value = self.attribute(attribute);
        value.is_some_and(|value| value == "1" || value == "true")
    }

    /// The name and the attributes, without some of these.
    pub(crate) fn without(&self, dropped: &[&str]) -> String {
        // Checking for duplicates takes very long on a tag with many of them.
        let mut attributes = self.tag.attributes();
        let kept = attributes.with_checks(false).flatten();
        let kept = kept.filter(|a| !dropped.contains(&a.key.0));
        let kept = kept.map(|a| format!(r#" {}="{}""#, a.key.0, a.value.replace('"', "&quot;")));
        self.full_name().to_string() + &kept.collect::<String>()
    }

    pub(crate) fn with_content(&self, content: &str) -> String {
        format!("<{}>{content}</{}>", &*self.tag, self.full_name())
    }
}
