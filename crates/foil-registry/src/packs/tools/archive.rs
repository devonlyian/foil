use super::{PackageError, ToolPackage};
use crate::packs::{
    MANIFEST, MAX_ARCHIVE_BYTES, MAX_RESOURCE_BYTES, Pack, PackError, open_archive, read_entry,
    valid_path,
};
use std::collections::BTreeMap;

#[derive(Debug)]
pub enum Package {
    Resource(Pack),
    Tool(ToolPackage),
}

impl Package {
    pub fn read(bytes: &[u8]) -> Result<Self, PackageError> {
        let (mut zip, manifest, executable) = open_archive(bytes)?;
        if !executable {
            return Ok(Self::Resource(Pack::resource(zip, &manifest)?));
        }
        let mut remaining = MAX_ARCHIVE_BYTES as u64 - manifest.len() as u64;
        let mut files = BTreeMap::from([(MANIFEST.to_owned(), manifest)]);
        for index in 0..zip.len() {
            let entry = zip.by_index(index).map_err(|_| PackError::Archive)?;
            let name = std::str::from_utf8(entry.name_raw()).map_err(|_| PackError::Archive)?;
            let directory = name.ends_with('/');
            if !valid_path(name.strip_suffix('/').unwrap_or(name))
                || entry.name().map_err(|_| PackError::Archive)? != name
                || entry.encrypted()
                || entry.unix_mode().is_some_and(|mode| {
                    let kind = mode & 0o170000;
                    kind != 0 && kind != if directory { 0o040000 } else { 0o100000 }
                })
            {
                return Err(PackError::Archive.into());
            }
            if !matches!(
                name,
                MANIFEST | "l10n/" | "main.js" | "l10n/en.json" | "l10n/ko.json"
            ) {
                return Err(PackageError::Content);
            }
            if name == MANIFEST {
                continue;
            }
            let name = name.to_owned();
            drop(entry);
            let limit = if directory {
                0
            } else {
                remaining.min(MAX_RESOURCE_BYTES)
            };
            let data = read_entry(&mut zip, &name, limit)?;
            remaining -= data.len() as u64;
            if !directory {
                files.insert(name, data);
            }
        }
        Ok(Self::Tool(ToolPackage::from_files(files)?))
    }
}
