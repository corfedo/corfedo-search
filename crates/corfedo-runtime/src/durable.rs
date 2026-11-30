//! Atomic, directory-synced records. A process owns one locked private runtime directory.
use anyhow::{Result, ensure};
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
};

pub struct DirectoryLock(File);
impl DirectoryLock {
    pub fn acquire(root: &Path) -> Result<Self> {
        std::fs::create_dir_all(root)?;
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join("process.lock"))?;
        file.try_lock()?;
        Ok(Self(file))
    }
}

impl Drop for DirectoryLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub fn sync_dir(path: &Path) -> Result<()> {
    File::open(path)?.sync_all()?;
    Ok(())
}

pub fn write(path: &Path, data: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("record parent"))?;
    let mut file = tempfile::Builder::new()
        .prefix(".corfedo-record-")
        .tempfile_in(parent)?;
    file.write_all(data)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    sync_dir(parent)
}

pub fn read(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let file = File::open(path)?;
    ensure!(
        file.metadata()?.is_file() && file.metadata()?.len() <= limit,
        "record size/type"
    );
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "record size");
    Ok(bytes)
}

pub fn remove(path: &Path) -> Result<()> {
    std::fs::remove_file(path)?;
    sync_dir(path.parent().expect("record parent"))
}

pub fn write_record(path: &Path, data: &[u8]) -> Result<()> {
    use sha2::{Digest, Sha256};
    let mut record = b"CORFEDO_RUNTIME_V1\0".to_vec();
    record.extend_from_slice(&Sha256::digest(data));
    record.extend_from_slice(data);
    write(path, &record)
}

pub fn read_record(path: &Path, limit: u64) -> Result<Vec<u8>> {
    use sha2::{Digest, Sha256};
    let magic = b"CORFEDO_RUNTIME_V1\0";
    let start = magic.len() + 32;
    let record = read(path, limit + start as u64)?;
    ensure!(
        record.len() >= start && &record[..magic.len()] == magic,
        "runtime record version"
    );
    ensure!(
        Sha256::digest(&record[start..]).as_slice() == &record[magic.len()..start],
        "runtime record checksum"
    );
    Ok(record[start..].to_vec())
}
