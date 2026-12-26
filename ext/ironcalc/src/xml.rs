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

#[derive(Default)]
pub(crate) struct Token<'a> {
    /// The token as it is in the XML. `<a/>` gives two tokens: a start tag with
    /// `<a/>` here, and an end tag with nothing here.
    pub(crate) xml: &'a str,
    pub(crate) tag: Option<Tag<'a>>,
}

pub(crate) struct Tag<'a> {
    /// The name and the attributes. An end tag has only a name.
    content: BytesStart<'a>,
    pub(crate) is_end: bool,
}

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

    /// Reads on until the end tag for this start tag, which has to be the last
    /// token read. Gives all of it as one token, such as `<c><v>1</v></c>`.
    pub(crate) fn whole_element(&mut self, token: Token<'a>) -> Result<Token<'a>> {
        let start = self.offset() - token.xml.len();
        if let Some(tag) = &token.tag {
            self.reader.read_to_end(tag.content.name())?;
            self.open_tags -= 1;
        }
        let xml = &self.xml[start..self.offset()];
        Ok(Token { xml, ..token })
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Result<Token<'a>>;

    fn next(&mut self) -> Option<Self::Item> {
        let start = self.offset();
        let tag = match self.reader.read_event() {
            Ok(Event::Eof) if self.open_tags > 0 => {
                self.open_tags = 0;
                return Some(Err("a tag isn't closed".into()));
            }
            Ok(Event::Eof) => return None,
            Ok(Event::Start(content)) => {
                self.open_tags += 1;
                let is_end = false;
                Some(Tag { content, is_end })
            }
            Ok(Event::End(tag)) => {
                self.open_tags -= 1;
                Some(Tag::end(tag.name().0.to_string()))
            }
            Ok(_) => None,
            Err(error) => return Some(Err(error.into())),
        };
        let xml = &self.xml[start..self.offset()];
        Some(Ok(Token { xml, tag }))
    }
}

impl<'a> Tag<'a> {
    pub(crate) fn start(name: String) -> Tag<'static> {
        let content = BytesStart::new(name);
        let is_end = false;
        Tag { content, is_end }
    }

    pub(crate) fn end(name: String) -> Tag<'static> {
        let content = BytesStart::new(name);
        let is_end = true;
        Tag { content, is_end }
    }

    pub(crate) fn with(mut self, attribute: &str, value: &str) -> Self {
        self.content.push_attribute((attribute, value));
        self
    }

    pub(crate) fn full_name(&self) -> &str {
        self.content.name().0
    }

    /// The name without its prefix, such as `sheet` for `<x:sheet>`.
    pub(crate) fn local_name(&self) -> &str {
        self.content.local_name().into_inner()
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
        let attributes = self.content.attributes();
        T::deserialize(attributes.into_map_access(XmlVersion::Implicit1_0, ""))
    }

    /// The value as it is in the XML, so with `&amp;` for `&`.
    pub(crate) fn attribute(&self, name: &str) -> Option<String> {
        let attribute = self.content.try_get_attribute(name).ok()??;
        Some(attribute.value.into_owned())
    }

    pub(crate) fn without(&self, dropped: &[&str]) -> Tag<'static> {
        // Checking for duplicates can take seconds on a tag with thousands of
        // attributes that repeat.
        let mut attributes = self.content.attributes();
        let kept = attributes.with_checks(false).flatten();
        let kept = kept.filter(|attribute| !dropped.contains(&attribute.key.0));
        // A value in single quotes can hold a double quote.
        let kept = kept.map(|Attribute { key, value }| {
            let value = value.replace('"', "&quot;").into();
            Attribute { key, value }
        });
        let mut tag = Tag::start(self.full_name().to_string());
        tag.content.extend_attributes(kept);
        tag
    }

    /// The tag of an element with nothing in it, such as `<c r="A1"/>`.
    pub(crate) fn empty(&self) -> String {
        format!("<{}/>", &*self.content)
    }
}

/// Writes `<row r="5">` or `</row>`.
impl Display for Tag<'_> {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        let slash = if self.is_end { "/" } else { "" };
        write!(f, "<{slash}{}>", &*self.content)
    }
}
