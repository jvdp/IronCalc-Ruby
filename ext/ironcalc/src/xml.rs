use quick_xml::events::{BytesStart, Event};
use quick_xml::{DeError, Reader, XmlVersion};
use serde::de::DeserializeOwned;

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
