use std::ops::Range;

use quick_xml::events::Event;
use quick_xml::{DeError, Reader, XmlVersion};
use serde::de::DeserializeOwned;

/// The start and end tags in some XML, in order. `<a/>` counts as `<a></a>`.
pub(crate) struct Tags<'a> {
    reader: Reader<&'a [u8]>,
    prefix: Option<String>,
}

pub(crate) struct Tag<'a> {
    event: Event<'a>,
    /// Where it is in the XML.
    pub(crate) range: Range<usize>,
    /// The prefix of the first tag. Some programs write one before every tag,
    /// such as `<x:row>`.
    pub(crate) prefix: String,
}

impl<'a> Tags<'a> {
    pub(crate) fn new(xml: &'a str) -> Self {
        let mut reader = Reader::from_str(xml);
        reader.config_mut().expand_empty_elements = true;
        Tags {
            reader,
            prefix: None,
        }
    }
}

impl<'a> Iterator for Tags<'a> {
    type Item = Result<Tag<'a>, DeError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let start = self.reader.buffer_position() as usize;
            let event = match self.reader.read_event() {
                Ok(Event::Eof) => return None,
                Ok(event @ (Event::Start(_) | Event::End(_))) => event,
                Ok(_) => continue,
                Err(error) => return Some(Err(error.into())),
            };
            let mut tag = Tag {
                event,
                range: start..self.reader.buffer_position() as usize,
                prefix: String::new(),
            };
            let prefix = self.prefix.get_or_insert_with(|| {
                let prefix = tag.full_name().split_once(':');
                prefix.map_or(String::new(), |(prefix, _)| format!("{prefix}:"))
            });
            tag.prefix.clone_from(prefix);
            return Some(Ok(tag));
        }
    }
}

impl Tag<'_> {
    fn full_name(&self) -> &str {
        match &self.event {
            Event::Start(tag) => tag.name().0,
            Event::End(tag) => tag.name().0,
            _ => "",
        }
    }

    /// The name without the prefix, or nothing for a tag with another prefix, such
    /// as the `<xdr:row>` of a form control.
    pub(crate) fn name(&self) -> &str {
        let name = self.full_name().strip_prefix(self.prefix.as_str());
        name.filter(|name| !name.contains(':')).unwrap_or_default()
    }

    /// The name without the prefix, whatever that is.
    pub(crate) fn local_name(&self) -> &str {
        let name = self.full_name();
        name.split_once(':').map_or(name, |(_, name)| name)
    }

    pub(crate) fn is_end(&self) -> bool {
        matches!(self.event, Event::End(_))
    }

    pub(crate) fn attribute(&self, name: &str) -> Option<String> {
        let Event::Start(tag) = &self.event else {
            return None;
        };
        let attribute = tag.try_get_attribute(name).ok()??;
        Some(attribute.value.into_owned())
    }

    /// The attributes by their names without a prefix. Two with the same name are
    /// an error.
    pub(crate) fn attributes<T: DeserializeOwned>(&self) -> Result<T, DeError> {
        let Event::Start(tag) = &self.event else {
            return Err(DeError::Custom("an end tag has no attributes".to_string()));
        };
        T::deserialize(
            tag.attributes()
                .into_map_access(XmlVersion::Implicit1_0, ""),
        )
    }

    pub(crate) fn is_true(&self, attribute: &str) -> bool {
        let value = self.attribute(attribute);
        value.is_some_and(|value| value == "1" || value == "true")
    }

    /// The inside of the tag without some of its attributes.
    pub(crate) fn without(&self, dropped: &[&str]) -> String {
        let Event::Start(tag) = &self.event else {
            return String::new();
        };
        let kept = tag.attributes().flatten();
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
}

impl<'a> Edit<'a> {
    pub(crate) fn new(xml: &'a str) -> Self {
        let out = String::with_capacity(xml.len() + 1024);
        Edit {
            xml,
            copied: 0,
            out,
        }
    }

    pub(crate) fn replace(&mut self, range: &Range<usize>, with: &str) {
        self.out += &self.xml[self.copied..range.start];
        self.out += with;
        self.copied = range.end;
    }

    pub(crate) fn insert(&mut self, at: usize, xml: &str) {
        self.replace(&(at..at), xml);
    }

    /// Replaces a start tag, and tells whether it was an empty one, such as
    /// `<row/>`, that now needs an end tag.
    pub(crate) fn open(&mut self, tag: &Range<usize>, with: &str) -> bool {
        self.replace(tag, &format!("<{with}>"));
        self.xml[tag.clone()].ends_with("/>")
    }

    pub(crate) fn finish(self) -> String {
        self.out + &self.xml[self.copied..]
    }
}
