use crate::*;
use aws_sdk_s3::{Client, primitives::ByteStream};
use base64::{Engine, engine::general_purpose::STANDARD};
use corfedo_model::{ArtifactReference, StorageKey};
use sha2::{Digest, Sha256};
use std::path::Path;
use tokio::io::AsyncWriteExt;

/// S3 conditional creation protects immutable keys. Credentials and endpoint belong to client configuration. Keys map to
/// `{prefix}/{key}` when the namespace has a prefix, so several namespaces can share a bucket.
pub struct S3Storage {
    client: Client,
    bucket: String,
    prefix: Option<String>,
    backend: String,
}

/// Transfers may take as long as moving their bytes at this rate, plus the fixed allowance below; a slower transfer is a stall.
const MIN_TRANSFER_BYTES_PER_SECOND: u64 = 1024 * 1024;
const TRANSFER_ALLOWANCE: std::time::Duration = std::time::Duration::from_secs(30);
/// A download whose body delivers no bytes for this long has stalled.
const BODY_IDLE: std::time::Duration = std::time::Duration::from_secs(30);
fn transfer_timeout(bytes: u64) -> std::time::Duration {
    TRANSFER_ALLOWANCE
        + std::time::Duration::from_secs(bytes.div_ceil(MIN_TRANSFER_BYTES_PER_SECOND))
}

impl S3Storage {
    pub fn new(
        backend: impl Into<String>,
        client: Client,
        bucket: impl Into<String>,
    ) -> Result<Self, StorageError> {
        let backend = backend.into();
        validate_backend(&backend)?;
        let bucket = bucket.into();
        if !(3..=63).contains(&bucket.len())
            || !bucket
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b".-".contains(&b))
            || !bucket
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            || !bucket
                .as_bytes()
                .last()
                .is_some_and(u8::is_ascii_alphanumeric)
            || bucket.contains("..")
        {
            return Err(StorageError::Invalid("S3 bucket"));
        }
        Ok(Self {
            client,
            bucket,
            prefix: None,
            backend,
        })
    }

    /// Places every key under `prefix`, a relative path without a trailing slash of at most 512 bytes.
    pub fn with_prefix(mut self, prefix: &str) -> Result<Self, StorageError> {
        if prefix.is_empty() {
            self.prefix = None;
            return Ok(self);
        }
        if prefix.len() > 512 || StorageKey::new(prefix.into()).is_err() {
            return Err(StorageError::Invalid("S3 prefix"));
        }
        self.prefix = Some(prefix.into());
        Ok(self)
    }

    fn key(&self, key: &StorageKey) -> String {
        match &self.prefix {
            Some(prefix) => format!("{prefix}/{}", key.as_str()),
            None => key.as_str().into(),
        }
    }

    fn transfer(size: u64) -> aws_sdk_s3::config::Builder {
        let timeout = transfer_timeout(size);
        aws_sdk_s3::config::Builder::default().timeout_config(
            aws_sdk_s3::config::timeout::TimeoutConfig::builder()
                .operation_timeout(timeout)
                .operation_attempt_timeout(timeout)
                .build(),
        )
    }
}

#[async_trait::async_trait]
impl ArtifactStorage for S3Storage {
    fn backend(&self) -> &str {
        &self.backend
    }

    async fn head(&self, key: &StorageKey) -> Result<ObjectMeta, StorageError> {
        let r = self
            .client
            .head_object()
            .bucket(&self.bucket)
            .key(self.key(key))
            .send()
            .await
            .map_err(|e| {
                if e.as_service_error().is_some_and(|s| s.is_not_found()) {
                    StorageError::NotFound
                } else if e
                    .raw_response()
                    .is_some_and(|r| matches!(r.status().as_u16(), 400 | 401 | 403))
                {
                    StorageError::Backend(e.to_string())
                } else {
                    StorageError::Retryable(e.to_string())
                }
            })?;
        let size = r
            .content_length()
            .and_then(|v| u64::try_from(v).ok())
            .ok_or(StorageError::Invalid("S3 content length"))?;
        Ok(ObjectMeta { size })
    }

    async fn publish(&self, src: &Path, r: &ArtifactReference) -> Result<(), StorageError> {
        self.publish_cancellable(src, r, Default::default()).await
    }

    async fn publish_cancellable(
        &self,
        src: &Path,
        r: &ArtifactReference,
        cancel: corfedo_model::WorkCancellation,
    ) -> Result<(), StorageError> {
        check_cancel(&cancel)?;
        validate_reference(&self.backend, r)?;
        // A private source snapshot keeps verification and the uploaded stream identical.
        let src = src.to_owned();
        let reference = r.clone();
        let copy_cancel = cancel.clone();
        let temp = tokio::task::spawn_blocking(move || {
            let mut temp = tempfile::NamedTempFile::new()?;
            copy_verified_cancellable(
                std::fs::File::open(src)?,
                &mut temp,
                &reference,
                &copy_cancel,
            )?;
            temp.as_file().sync_all()?;
            Ok::<_, StorageError>(temp)
        })
        .await
        .map_err(|e| StorageError::Backend(e.to_string()))??;
        let body = ByteStream::from_path(temp.path())
            .await
            .map_err(|e| StorageError::Backend(e.to_string()))?;
        check_cancel(&cancel)?;
        let result = self
            .client
            .put_object()
            .bucket(&self.bucket)
            .key(self.key(r.location().key()))
            .if_none_match("*")
            .content_length(
                i64::try_from(r.size_bytes()).map_err(|_| StorageError::Invalid("S3 size"))?,
            )
            .checksum_sha256(STANDARD.encode(r.sha256()))
            .body(body)
            .customize()
            .config_override(Self::transfer(r.size_bytes()))
            .send()
            .await;
        if let Err(e) = result {
            let status = e.raw_response().map(|r| r.status().as_u16());
            if status == Some(412) {
                let dir = tempfile::tempdir()?;
                return self
                    .download(r, &dir.path().join("verify"))
                    .await
                    .map_err(|error| match error {
                        StorageError::Invalid(_) => StorageError::Conflict,
                        other => other,
                    });
            }
            if status.is_some_and(|s| s == 400 || s == 403) {
                return Err(StorageError::Backend("S3 rejected publication".into()));
            }
            return Err(StorageError::Retryable(e.to_string()));
        }
        Ok(())
    }

    async fn download(&self, r: &ArtifactReference, dest: &Path) -> Result<(), StorageError> {
        self.download_cancellable(r, dest, Default::default()).await
    }

    async fn download_cancellable(
        &self,
        r: &ArtifactReference,
        dest: &Path,
        cancel: corfedo_model::WorkCancellation,
    ) -> Result<(), StorageError> {
        check_cancel(&cancel)?;
        validate_reference(&self.backend, r)?;
        let response = self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(self.key(r.location().key()))
            .customize()
            .config_override(Self::transfer(r.size_bytes()))
            .send()
            .await
            .map_err(|e| {
                if e.as_service_error().is_some_and(|s| s.is_no_such_key()) {
                    StorageError::NotFound
                } else if e
                    .raw_response()
                    .is_some_and(|r| matches!(r.status().as_u16(), 400 | 401 | 403))
                {
                    StorageError::Backend(e.to_string())
                } else {
                    StorageError::Retryable(e.to_string())
                }
            })?;
        if response
            .content_length()
            .and_then(|v| u64::try_from(v).ok())
            != Some(r.size_bytes())
        {
            return Err(StorageError::Invalid("S3 content length"));
        }
        let parent = dest
            .parent()
            .ok_or(StorageError::Invalid("destination directory"))?;
        let temp = tempfile::NamedTempFile::new_in(parent)?;
        let file = temp.reopen()?;
        let mut file = tokio::fs::File::from_std(file);
        let mut body = response.body.into_async_read();
        let mut buf = [0u8; 64 * 1024];
        let mut hash = Sha256::new();
        let mut total = 0u64;
        loop {
            check_cancel(&cancel)?;
            let n = tokio::time::timeout(
                BODY_IDLE,
                tokio::io::AsyncReadExt::read(&mut body, &mut buf),
            )
            .await
            .map_err(|_| StorageError::Retryable("S3 download stalled".into()))?
            .map_err(|e| StorageError::Retryable(e.to_string()))?;
            if n == 0 {
                break;
            }
            total = total
                .checked_add(n as u64)
                .ok_or(StorageError::Invalid("S3 length overflow"))?;
            if total > r.size_bytes() {
                return Err(StorageError::Invalid("S3 object size"));
            }
            hash.update(&buf[..n]);
            file.write_all(&buf[..n]).await?;
        }
        file.flush().await?;
        file.sync_all().await?;
        if total != r.size_bytes() || <[u8; 32]>::from(hash.finalize()) != *r.sha256() {
            return Err(StorageError::Invalid("S3 checksum/size"));
        }
        check_cancel(&cancel)?;
        let dest = dest.to_owned();
        let r = r.clone();
        tokio::task::spawn_blocking(move || commit_download(temp, &dest, &r))
            .await
            .map_err(|e| StorageError::Backend(e.to_string()))?
    }

    async fn delete(&self, key: &StorageKey) -> Result<(), StorageError> {
        self.client
            .delete_object()
            .bucket(&self.bucket)
            .key(self.key(key))
            .send()
            .await
            .map_err(|e| {
                if e.raw_response()
                    .is_some_and(|r| matches!(r.status().as_u16(), 400 | 401 | 403))
                {
                    StorageError::Backend(e.to_string())
                } else {
                    StorageError::Retryable(e.to_string())
                }
            })?;
        Ok(())
    }
}
