use std::error::Error;
use std::fmt::{self, Display, Formatter};

use quick_xml::events::attributes::Attribute;
use quick_xml::events::{BytesStart, Event};
use quick_xml::{DeError, Reader, XmlVersion};
use serde::de::DeserializeOwned;

pub(crate) type Result<T, E = Box<dyn Error>> = std::result::Result<T, E>;

/// Cuts XML into tokens, in order: each tag, and what is between two tags. All
/// tokens together are the XML again.
pub(crate) struct Tokens<'a> {
    xml: &'a str,
    reader: Reader<&'a [u8]>,
    open_tags: usize,
}

/// Each with the token as it is in the XML. `<a/>` gives two tokens: a start tag
/// with `<a/>`, and an end tag with nothing.
pub(crate) enum Token<'a> {
    Start(Tag<'a>, &'a str),
    End(Tag<'a>, &'a str),
    Other(&'a str),
}

impl<'a> Token<'a> {
    pub(crate) fn xml(&self) -> &'a str {
        match self {
            Token::Start(_, xml) | Token::End(_, xml) | Token::Other(xml) => xml,
        }
    }
}

/// An element with everything in it, such as `<row r="1"><c r="A1"/></row>`.
pub(crate) struct Element<'a> {
    pub(crate) tag: Tag<'a>,
    pub(crate) content: &'a str,
    /// All of it as it is in the XML, and what comes before it if that isn't one
    /// of the elements asked for, such as a line break.
    pub(crate) xml: &'a str,
}

/// The outer elements with this name, and what comes after the last one.
pub(crate) fn elements<'a>(xml: &'a str, name: &str) -> Result<(Vec<Element<'a>>, &'a str)> {
    let mut found = Vec::new();
    let mut tokens = Tokens::new(xml);
    let mut rest = xml;
    while let Some(token) = tokens.next().transpose()? {
        if let Token::Start(tag, _) = token {
            let content = tokens.content(&tag)?;
            if tag.local_name() == name {
                let xml = &rest[..rest.len() - tokens.rest().len()];
                rest = tokens.rest();
                found.push(Element { tag, content, xml });
            }
        }
    }
    Ok((found, rest))
}

/// What is in a tag: its name and, in a start tag, the attributes.
pub(crate) struct Tag<'a>(BytesStart<'a>);

impl<'a> Tokens<'a> {
    pub(crate) fn new(xml: &'a str) -> Self {
        let mut reader = Reader::from_str(xml);
        reader.config_mut().expand_empty_elements = true;
        Tokens {
            xml,
            reader,
            open_tags: 0,
        }
    }

    fn offset(&self) -> usize {
        self.reader.buffer_position() as usize
    }

    /// What is between this start tag, which has to be the last token read, and
    /// its end tag. Goes on after that.
    pub(crate) fn content(&mut self, start: &Tag) -> Result<&'a str> {
        let content = self.reader.read_to_end(start.0.name())?;
        self.open_tags -= 1;
        Ok(&self.xml[content.start as usize..content.end as usize])
    }

    /// What hasn't been read yet.
    pub(crate) fn rest(&self) -> &'a str {
        &self.xml[self.offset()..]
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Result<Token<'a>>;

    fn next(&mut self) -> Option<Self::Item> {
        let start = self.offset();
        let event = match self.reader.read_event() {
            Ok(event) => event,
            Err(error) => return Some(Err(error.into())),
        };
        let xml = &self.xml[start..self.offset()];
        Some(Ok(match event {
            Event::Eof if self.open_tags > 0 => {
                self.open_tags = 0;
                return Some(Err("a tag isn't closed".into()));
            }
            Event::Eof => return None,
            Event::Start(tag) => {
                self.open_tags += 1;
                Token::Start(Tag(tag), xml)
            }
            Event::End(tag) => {
                self.open_tags -= 1;
                Token::End(Tag::new(tag.name().0.to_string()), xml)
            }
            _ => Token::Other(xml),
        }))
    }
}

impl<'a> Tag<'a> {
    pub(crate) fn new(name: String) -> Tag<'static> {
        Tag(BytesStart::new(name))
    }

    pub(crate) fn with(mut self, attribute: &str, value: &str) -> Self {
        self.0.push_attribute((attribute, value));
        self
    }

    pub(crate) fn full_name(&self) -> &str {
        self.0.name().0
    }

    /// The name without its prefix, such as `sheet` for `<x:sheet>`.
    pub(crate) fn local_name(&self) -> &str {
        self.0.local_name().into_inner()
    }

    /// The prefix with its colon, such as `x:` for `<x:row>`. Some programs write
    /// one before every tag.
    pub(crate) fn prefix(&self) -> &str {
        let prefix = self.full_name().strip_suffix(self.local_name());
        prefix.unwrap_or_default()
    }

    /// The attributes as a struct. Its fields have the names without their
    /// prefix, such as `id` for `r:id`.
    pub(crate) fn attributes<T: DeserializeOwned>(&self) -> Result<T, DeError> {
        let attributes = self.0.attributes();
        T::deserialize(attributes.into_map_access(XmlVersion::Implicit1_0, ""))
    }

    /// The value as it is in the XML, so with `&amp;` for `&`.
    pub(crate) fn attribute(&self, name: &str) -> Option<String> {
        let attribute = self.0.try_get_attribute(name).ok()??;
        Some(attribute.value.into_owned())
    }

    pub(crate) fn without(&self, dropped: &[&str]) -> Tag<'static> {
        // Checking for duplicates can take seconds on a tag with thousands of
        // attributes that repeat.
        let mut attributes = self.0.attributes();
        let kept = attributes.with_checks(false).flatten();
        let kept = kept.filter(|attribute| !dropped.contains(&attribute.key.0));
        // A value in single quotes can hold a double quote.
        let kept = kept.map(|Attribute { key, value }| {
            let value = value.replace('"', "&quot;").into();
            Attribute { key, value }
        });
        let mut tag = Tag::new(self.full_name().to_string());
        tag.0.extend_attributes(kept);
        tag
    }
}

/// Without the brackets, so for `<{tag}>`, `</{tag}>` or `<{tag}/>`.
impl Display for Tag<'_> {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}
