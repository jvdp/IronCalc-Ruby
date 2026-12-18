use std::collections::HashMap;
use std::io::{Cursor, Read, Write};
use std::ops::Range;

use flate2::write::DeflateEncoder;
use flate2::{Compression, Crc};
use zip::{CompressionMethod, ZipArchive};

const LOCAL_HEADER: u32 = 0x0403_4b50;
const CENTRAL_HEADER: u32 = 0x0201_4b50;
const END_OF_DIRECTORY: u32 = 0x0605_4b50;
const ZIP64_LOCATOR: u32 = 0x0706_4b50;
const UTF8_NAME_FLAG: u16 = 0x0800;

struct Entry {
    name: String,
    /// The local record: header, data and any data descriptor, up to the next
    /// record or the central directory.
    local: Range<usize>,
    central: Range<usize>,
}

/// An xlsx package. The `zip` crate validates it and inflates entries; the
/// records are located here so that untouched ones can be copied byte for byte
/// (the crate's `raw_copy_file` rewrites each entry's header).
pub(crate) struct Package {
    bytes: Vec<u8>,
    /// In central directory order.
    entries: Vec<Entry>,
    comment: Range<usize>,
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn end_of_directory(bytes: &[u8]) -> Option<usize> {
    let lowest = bytes.len().saturating_sub(22 + 0xFFFF);
    (lowest..=bytes.len().checked_sub(22)?)
        .rev()
        .find(|&at| u32_at(bytes, at) == Some(END_OF_DIRECTORY))
}

impl Package {
    pub(crate) fn open(bytes: Vec<u8>) -> Result<Package, String> {
        let mut archive =
            ZipArchive::new(Cursor::new(&bytes[..])).map_err(|e| format!("not a zip: {e}"))?;
        if archive.offset() != 0 {
            return Err("not a zip: data before the archive".to_string());
        }
        if archive.has_duplicate_names() {
            return Err("the zip has duplicate entries".to_string());
        }
        for index in 0..archive.len() {
            let file = archive.by_index_raw(index).map_err(|e| e.to_string())?;
            if file.encrypted() {
                return Err(format!("{} is encrypted", file.name().unwrap_or_default()));
            }
            if !matches!(
                file.compression(),
                CompressionMethod::Stored | CompressionMethod::Deflated
            ) {
                return Err(format!(
                    "{} uses compression method {}",
                    file.name().unwrap_or_default(),
                    file.compression()
                ));
            }
        }

        let damaged = || "damaged zip directory".to_string();
        let zip64 = || "zip64 archives are not supported".to_string();
        let eocd = end_of_directory(&bytes).ok_or_else(damaged)?;
        if eocd >= 20 && u32_at(&bytes, eocd - 20) == Some(ZIP64_LOCATOR) {
            return Err(zip64());
        }
        let count = u16_at(&bytes, eocd + 10).ok_or_else(damaged)?;
        let cd_size = u32_at(&bytes, eocd + 12).ok_or_else(damaged)?;
        let cd_offset = u32_at(&bytes, eocd + 16).ok_or_else(damaged)?;
        let comment_length = u16_at(&bytes, eocd + 20).ok_or_else(damaged)? as usize;
        if count == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF {
            return Err(zip64());
        }
        if u16_at(&bytes, eocd + 4) != Some(0) || u16_at(&bytes, eocd + 6) != Some(0) {
            return Err("multi-disk zip archives are not supported".to_string());
        }
        let cd_offset = cd_offset as usize;

        let mut entries = Vec::with_capacity(count as usize);
        let mut at = cd_offset;
        for _ in 0..count {
            if u32_at(&bytes, at) != Some(CENTRAL_HEADER) {
                return Err(damaged());
            }
            let sizes = [u32_at(&bytes, at + 20), u32_at(&bytes, at + 24)];
            let offset = u32_at(&bytes, at + 42).ok_or_else(damaged)?;
            if sizes.contains(&Some(0xFFFF_FFFF)) || offset == 0xFFFF_FFFF {
                return Err(zip64());
            }
            let name_length = u16_at(&bytes, at + 28).ok_or_else(damaged)? as usize;
            let extra_length = u16_at(&bytes, at + 30).ok_or_else(damaged)? as usize;
            let comment_length = u16_at(&bytes, at + 32).ok_or_else(damaged)? as usize;
            let end = at + 46 + name_length + extra_length + comment_length;
            let name = bytes
                .get(at + 46..at + 46 + name_length)
                .ok_or_else(damaged)?;
            let offset = offset as usize;
            if offset >= cd_offset || u32_at(&bytes, offset) != Some(LOCAL_HEADER) {
                return Err(damaged());
            }
            entries.push(Entry {
                name: String::from_utf8_lossy(name).into_owned(),
                local: offset..offset,
                central: at..end,
            });
            at = end;
        }
        if at != cd_offset + cd_size as usize || at > eocd {
            return Err(damaged());
        }
        let mut starts: Vec<usize> = entries.iter().map(|e| e.local.start).collect();
        starts.push(cd_offset);
        starts.sort_unstable();
        for entry in &mut entries {
            let next = starts.partition_point(|&s| s <= entry.local.start);
            entry.local.end = starts[next];
        }
        let comment = eocd + 22..eocd + 22 + comment_length;
        if comment.end > bytes.len() {
            return Err(damaged());
        }
        Ok(Package {
            bytes,
            entries,
            comment,
        })
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|e| e.name.as_str())
    }

    pub(crate) fn contains(&self, name: &str) -> bool {
        self.entries.iter().any(|e| e.name == name)
    }

    /// The inflated content of an entry, its CRC checked by the `zip` crate.
    pub(crate) fn read(&self, name: &str) -> Result<Vec<u8>, String> {
        let mut archive =
            ZipArchive::new(Cursor::new(&self.bytes[..])).map_err(|e| e.to_string())?;
        let mut file = archive.by_name(name).map_err(|e| format!("{name}: {e}"))?;
        let mut content = Vec::with_capacity(file.size() as usize);
        file.read_to_end(&mut content)
            .map_err(|e| format!("{name}: {e}"))?;
        Ok(content)
    }

    pub(crate) fn raw(&self, name: &str) -> Option<&[u8]> {
        let entry = self.entries.iter().find(|e| e.name == name)?;
        Some(&self.bytes[entry.local.clone()])
    }

    /// The package with each entry in `replaced` deflated afresh and every
    /// other local record copied as it is, in the original order.
    pub(crate) fn rebuild(&self, replaced: &HashMap<String, Vec<u8>>) -> Result<Vec<u8>, String> {
        let mut order: Vec<usize> = (0..self.entries.len()).collect();
        order.sort_by_key(|&index| self.entries[index].local.start);
        let mut out = Vec::with_capacity(self.bytes.len());
        let mut centrals: Vec<Vec<u8>> = self
            .entries
            .iter()
            .map(|entry| self.bytes[entry.central.clone()].to_vec())
            .collect();
        for index in order {
            let entry = &self.entries[index];
            let offset = u32::try_from(out.len()).map_err(|_| "the package is too large")?;
            let central = &mut centrals[index];
            central[42..46].copy_from_slice(&offset.to_le_bytes());
            if let Some(content) = replaced.get(&entry.name) {
                let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
                encoder.write_all(content).map_err(|e| e.to_string())?;
                let deflated = encoder.finish().map_err(|e| e.to_string())?;
                let mut crc = Crc::new();
                crc.update(content);
                let sizes = [deflated.len(), content.len()]
                    .map(|size| u32::try_from(size).map_err(|_| "a part is too large"));
                let [compressed, size] = [sizes[0]?, sizes[1]?];
                let flags = u16_at(central, 8).unwrap_or(0) & UTF8_NAME_FLAG;
                let name_length = u16_at(central, 28).unwrap_or(0) as usize;
                let name = central[46..46 + name_length].to_vec();
                out.extend_from_slice(&LOCAL_HEADER.to_le_bytes());
                out.extend_from_slice(&20u16.to_le_bytes());
                out.extend_from_slice(&flags.to_le_bytes());
                out.extend_from_slice(&8u16.to_le_bytes());
                out.extend_from_slice(&central[12..16]);
                out.extend_from_slice(&crc.sum().to_le_bytes());
                out.extend_from_slice(&compressed.to_le_bytes());
                out.extend_from_slice(&size.to_le_bytes());
                out.extend_from_slice(&(name_length as u16).to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&name);
                out.extend_from_slice(&deflated);
                central[6..8].copy_from_slice(&20u16.to_le_bytes());
                central[8..10].copy_from_slice(&flags.to_le_bytes());
                central[10..12].copy_from_slice(&8u16.to_le_bytes());
                central[16..20].copy_from_slice(&crc.sum().to_le_bytes());
                central[20..24].copy_from_slice(&compressed.to_le_bytes());
                central[24..28].copy_from_slice(&size.to_le_bytes());
            } else {
                out.extend_from_slice(&self.bytes[entry.local.clone()]);
            }
        }
        let cd_offset = out.len();
        for central in &centrals {
            out.extend_from_slice(central);
        }
        let cd_size = out.len() - cd_offset;
        let count = self.entries.len() as u16;
        out.extend_from_slice(&END_OF_DIRECTORY.to_le_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        for value in [cd_size, cd_offset] {
            let value = u32::try_from(value).map_err(|_| "the package is too large")?;
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend_from_slice(&(self.comment.len() as u16).to_le_bytes());
        out.extend_from_slice(&self.bytes[self.comment.clone()]);
        Ok(out)
    }
}
