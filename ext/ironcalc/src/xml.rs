use std::ops::Range;

use quick_xml::events::{BytesStart, Event};
use quick_xml::{DeError, Reader, XmlVersion};
use serde::de::DeserializeOwned;

/// The start and end tags in some XML, in order. `<a/>` counts as `<a></a>`.
pub(crate) struct Tags<'a> {
    xml: &'a str,
    reader: Reader<&'a [u8]>,
    prefix: Option<&'a str>,
    open_tags: usize,
}

pub(crate) struct Tag<'a> {
    /// The name and the attributes. An end tag has only a name.
    content: BytesStart<'a>,
    pub(crate) is_end: bool,
    /// Where it is in the XML.
    pub(crate) range: Range<usize>,
    /// Whether it is written as `<a/>`.
    pub(crate) is_empty: bool,
    /// The prefix of the first tag. Some programs write one before every tag,
    /// such as `<x:row>`.
    pub(crate) prefix: &'a str,
}

impl<'a> Tags<'a> {
    pub(crate) fn new(xml: &'a str) -> Self {
        let mut reader = Reader::from_str(xml);
        reader.config_mut().expand_empty_elements = true;
        Tags {
            xml,
            reader,
            prefix: None,
            open_tags: 0,
        }
    }
}

impl<'a> Iterator for Tags<'a> {
    type Item = Result<Tag<'a>, DeError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let start = self.reader.buffer_position() as usize;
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
            let range = start..self.reader.buffer_position() as usize;
            let text = &self.xml[range.clone()];
            let prefix = self.prefix.get_or_insert_with(|| {
                let length = content.name().0.find(':').map_or(0, |colon| colon + 1);
                &text[1..1 + length]
            });
            return Some(Ok(Tag {
                content,
                is_end,
                range,
                is_empty: text.ends_with("/>"),
                prefix,
            }));
        }
    }
}

impl Tag<'_> {
    fn full_name(&self) -> &str {
        self.content.name().0
    }

    /// The name without the prefix. Empty for a tag with another prefix: the
    /// `<xdr:row>` of a form control isn't a row of the sheet.
    pub(crate) fn name(&self) -> &str {
        let name = self.full_name().strip_prefix(self.prefix);
        name.filter(|name| !name.contains(':')).unwrap_or_default()
    }

    /// The name without its prefix, such as `sheet` for `<x:sheet>`.
    pub(crate) fn local_name(&self) -> &str {
        self.content.local_name().into_inner()
    }

    pub(crate) fn attribute(&self, name: &str) -> Option<String> {
        let attribute = self.content.try_get_attribute(name).ok()??;
        Some(attribute.value.into_owned())
    }

    /// The attributes as a struct. Its fields have the names without their
    /// prefix, such as `id` for `r:id`.
    pub(crate) fn attributes<T: DeserializeOwned>(&self) -> Result<T, DeError> {
        let attributes = self.content.attributes();
        T::deserialize(attributes.into_map_access(XmlVersion::Implicit1_0, ""))
    }

    pub(crate) fn is_true(&self, attribute: &str) -> bool {
        let value = self.attribute(attribute);
        value.is_some_and(|value| value == "1" || value == "true")
    }

    /// What is between the `<` and the `>`, without some of the attributes.
    pub(crate) fn without(&self, dropped: &[&str]) -> String {
        // Checking for duplicates takes very long on a tag with many of them.
        let mut attributes = self.content.attributes();
        let kept = attributes.with_checks(false).flatten();
        let kept = kept.filter(|a| !dropped.contains(&a.key.0));
        let kept = kept.map(|a| format!(r#" {}="{}""#, a.key.0, a.value.replace('"', "&quot;")));
        self.full_name().to_string() + &kept.collect::<String>()
    }
}

/// A copy of some XML with pieces of it replaced, from front to back.
pub(crate) struct Edit<'a> {
    pub(crate) xml: &'a str,
    copied: usize,
    out: String,
    is_in_order: bool,
}

impl<'a> Edit<'a> {
    pub(crate) fn new(xml: &'a str) -> Self {
        let out = String::with_capacity(xml.len() + 1024);
        Edit {
            xml,
            copied: 0,
            out,
            is_in_order: true,
        }
    }

    pub(crate) fn replace(&mut self, range: &Range<usize>, with: &str) {
        match self.xml.get(self.copied..range.start) {
            Some(kept) => self.out += kept,
            None => self.is_in_order = false,
        }
        self.out += with;
        self.copied = range.end;
    }

    pub(crate) fn insert(&mut self, at: usize, xml: &str) {
        self.replace(&(at..at), xml);
    }

    pub(crate) fn finish(self) -> Result<String, String> {
        match self.is_in_order {
            true => Ok(self.out + &self.xml[self.copied..]),
            false => Err("its tags aren't in the usual order".to_string()),
        }
    }
}
