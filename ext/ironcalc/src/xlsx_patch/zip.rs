use std::collections::HashMap;
use std::io::{Cursor, Read, Write};

use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// An xlsx package.
pub(crate) struct Package {
    bytes: Vec<u8>,
}

impl Package {
    pub(crate) fn open(bytes: Vec<u8>) -> Result<Package, String> {
        let package = Package { bytes };
        let mut archive = package
            .archive()
            .map_err(|e| format!("not a readable zip: {e}"))?;
        if archive.has_duplicate_names() {
            return Err("the zip has duplicate entries".to_string());
        }
        for index in 0..archive.len() {
            let file = archive.by_index_raw(index).map_err(|e| e.to_string())?;
            // A raw copy would lose the flag and leave the entry unreadable.
            if file.encrypted() {
                return Err("the zip has encrypted entries".to_string());
            }
        }
        Ok(package)
    }

    fn archive(&self) -> Result<ZipArchive<Cursor<&[u8]>>, String> {
        ZipArchive::new(Cursor::new(&self.bytes[..])).map_err(|e| e.to_string())
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(crate) fn contains(&self, name: &str) -> bool {
        self.archive()
            .is_ok_and(|archive| archive.index_for_name(name).is_some())
    }

    /// The inflated content of an entry, its CRC checked.
    pub(crate) fn read(&self, name: &str) -> Result<Vec<u8>, String> {
        let mut archive = self.archive()?;
        let mut file = archive.by_name(name).map_err(|e| format!("{name}: {e}"))?;
        let mut content = Vec::with_capacity(file.size() as usize);
        file.read_to_end(&mut content)
            .map_err(|e| format!("{name}: {e}"))?;
        Ok(content)
    }

    /// Every entry's name and compressed data, in order.
    pub(crate) fn raw_entries(&self) -> Result<Vec<(String, Vec<u8>)>, String> {
        let mut archive = self.archive()?;
        (0..archive.len())
            .map(|index| {
                let mut file = archive.by_index_raw(index).map_err(|e| e.to_string())?;
                let name = file.name().map_err(|e| e.to_string())?.into_owned();
                let mut data = Vec::with_capacity(file.compressed_size() as usize);
                file.read_to_end(&mut data).map_err(|e| e.to_string())?;
                Ok((name, data))
            })
            .collect()
    }

    /// The package with the content of each entry in `replaced` compressed
    /// afresh and the compressed data of every other entry copied as it is.
    pub(crate) fn rebuild(&self, replaced: &HashMap<String, Vec<u8>>) -> Result<Vec<u8>, String> {
        let mut archive = self.archive()?;
        let mut writer = ZipWriter::new(Cursor::new(Vec::with_capacity(self.bytes.len())));
        writer
            .set_raw_comment(archive.comment().into())
            .map_err(|e| e.to_string())?;
        for index in 0..archive.len() {
            let file = archive.by_index_raw(index).map_err(|e| e.to_string())?;
            let name = file.name().map_err(|e| e.to_string())?.into_owned();
            match replaced.get(&name) {
                Some(content) => {
                    let options = file
                        .options()
                        .compression_method(CompressionMethod::Deflated);
                    writer
                        .start_file(name, options)
                        .map_err(|e| e.to_string())?;
                    writer.write_all(content).map_err(|e| e.to_string())?;
                }
                None => writer.raw_copy_file(file).map_err(|e| e.to_string())?,
            }
        }
        let out = writer.finish().map_err(|e| e.to_string())?;
        Ok(out.into_inner())
    }
}
