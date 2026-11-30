//! Read-only file-backed bytes under the immutable artifact store contract.

use anyhow::{Result, ensure};
use std::{fs::File, path::Path};

pub(crate) struct Mapping {
    map: Option<memmap2::Mmap>,
    len: u64,
}

impl Mapping {
    pub(crate) fn open(path: &Path, expected_len: u64) -> Result<Self> {
        let file = File::open(path)?;
        ensure!(file.metadata()?.len() == expected_len, "artifact size");
        if expected_len == 0 {
            return Ok(Self { map: None, len: 0 });
        }
        // SAFETY: artifact writers finish staging, sync, close their write handles,
        // set mode 0o444 and commit under a unique name. The process never writes,
        // truncates or replaces a mapped inode. Removal only unlinks, retaining
        // the inode until the last mapping drops. The store contract forbids other
        // processes from modifying, truncating or rewriting an artifact file.
        let map = unsafe { memmap2::Mmap::map(&file)? };
        ensure!(map.len() as u64 == expected_len, "artifact size");
        Ok(Self {
            map: Some(map),
            len: expected_len,
        })
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        self.map.as_deref().unwrap_or(&[])
    }

    pub(crate) fn len(&self) -> u64 {
        self.len
    }
}
