//! Bounded verified object transfers and immutable publication by backend and portable key.
mod local;
#[cfg(feature = "s3")]
mod s3;
use corfedo_model::{ArtifactReference, StorageKey, StorageLocation};
pub use local::LocalFs;
#[cfg(feature = "s3")]
pub use s3::S3Storage;
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    path::Path,
};

pub const MAX_OBJECT_BYTES: u64 = 256 * 1024 * 1024;
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("storage transfer cancelled")]
    Cancelled,
    #[error("object not found")]
    NotFound,
    #[error("immutable object conflict")]
    Conflict,
    #[error("invalid artifact: {0}")]
    Invalid(&'static str),
    #[error("storage I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("retryable object transport failure: {0}")]
    Retryable(String),
    #[error("object backend failure: {0}")]
    Backend(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectMeta {
    pub size: u64,
}

#[async_trait::async_trait]
pub trait ArtifactStorage: Send + Sync {
    fn backend(&self) -> &str;
    async fn publish_cancellable(
        &self,
        src: &Path,
        reference: &ArtifactReference,
        cancel: corfedo_model::WorkCancellation,
    ) -> Result<(), StorageError> {
        check_cancel(&cancel)?;
        self.publish(src, reference).await?;
        check_cancel(&cancel)
    }

    async fn download_cancellable(
        &self,
        reference: &ArtifactReference,
        dest: &Path,
        cancel: corfedo_model::WorkCancellation,
    ) -> Result<(), StorageError> {
        check_cancel(&cancel)?;
        self.download(reference, dest).await?;
        check_cancel(&cancel)
    }

    async fn head(&self, key: &StorageKey) -> Result<ObjectMeta, StorageError>;
    async fn publish(&self, src: &Path, reference: &ArtifactReference) -> Result<(), StorageError>;
    async fn download(
        &self,
        reference: &ArtifactReference,
        dest: &Path,
    ) -> Result<(), StorageError>;
    async fn delete(&self, key: &StorageKey) -> Result<(), StorageError>;
}

pub fn validate_backend(name: &str) -> Result<(), StorageError> {
    StorageLocation::new(
        name.into(),
        StorageKey::new("validation".into()).expect("constant key"),
    )
    .map(|_| ())
    .map_err(|_| StorageError::Invalid("backend identifier"))
}

pub fn validate_reference(backend: &str, r: &ArtifactReference) -> Result<(), StorageError> {
    if r.location().backend() != backend || r.size_bytes() > MAX_OBJECT_BYTES {
        return Err(StorageError::Invalid("backend or object byte budget"));
    }
    Ok(())
}

/// Transfers through a 64 KiB buffer, verifying exact length and SHA-256 before publication.
pub fn copy_verified(
    src: impl Read,
    dest: impl Write,
    r: &ArtifactReference,
) -> Result<(), StorageError> {
    copy_verified_cancellable(src, dest, r, &corfedo_model::WorkCancellation::default())
}

pub fn check_cancel(cancel: &corfedo_model::WorkCancellation) -> Result<(), StorageError> {
    if cancel.is_cancelled() {
        Err(StorageError::Cancelled)
    } else {
        Ok(())
    }
}

pub fn copy_verified_cancellable(
    mut src: impl Read,
    mut dest: impl Write,
    r: &ArtifactReference,
    cancel: &corfedo_model::WorkCancellation,
) -> Result<(), StorageError> {
    check_cancel(cancel)?;
    if r.size_bytes() > MAX_OBJECT_BYTES {
        return Err(StorageError::Invalid("object byte budget"));
    }
    let mut hash = Sha256::new();
    let mut total = 0u64;
    let mut buf = [0u8; 64 * 1024];
    loop {
        check_cancel(cancel)?;
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total
            .checked_add(n as u64)
            .ok_or(StorageError::Invalid("size overflow"))?;
        if total > r.size_bytes() {
            return Err(StorageError::Invalid("object size"));
        }
        hash.update(&buf[..n]);
        dest.write_all(&buf[..n])?;
    }
    if total != r.size_bytes() || <[u8; 32]>::from(hash.finalize()) != *r.sha256() {
        return Err(StorageError::Invalid("object checksum/size"));
    }
    Ok(())
}

pub(crate) fn commit_download(
    temp: tempfile::NamedTempFile,
    dest: &Path,
    r: &ArtifactReference,
) -> Result<(), StorageError> {
    temp.as_file().sync_all()?;
    match temp.persist_noclobber(dest) {
        Ok(_) => Ok(()),
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
            copy_verified(std::fs::File::open(dest)?, std::io::sink(), r)
                .map_err(|_| StorageError::Conflict)
        }
        Err(e) => Err(e.error.into()),
    }
}
