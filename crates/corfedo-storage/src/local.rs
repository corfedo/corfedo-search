use crate::*;
use cap_std::fs::{Dir, OpenOptions};
use corfedo_model::{ArtifactReference, StorageKey};
use std::{path::Path, sync::Arc};

/// Directory capabilities confine every object operation, including symlink resolution.
#[derive(Clone)]
pub struct LocalFs {
    root: Arc<Dir>,
    backend: String,
}

struct Staging {
    root: Arc<Dir>,
    name: String,
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = self.root.remove_file(&self.name);
    }
}

impl LocalFs {
    pub fn new(backend: impl Into<String>, root: &Path) -> Result<Self, StorageError> {
        let backend = backend.into();
        validate_backend(&backend)?;
        std::fs::create_dir_all(root)?;
        let root = Dir::open_ambient_dir(root, cap_std::ambient_authority())?;
        Ok(Self {
            root: Arc::new(root),
            backend,
        })
    }

    fn verify_existing(&self, r: &ArtifactReference) -> Result<(), StorageError> {
        copy_verified(
            self.root.open(r.location().key().as_str())?,
            std::io::sink(),
            r,
        )
        .map_err(|_| StorageError::Conflict)
    }
}

#[async_trait::async_trait]
impl ArtifactStorage for LocalFs {
    fn backend(&self) -> &str {
        &self.backend
    }

    async fn head(&self, key: &StorageKey) -> Result<ObjectMeta, StorageError> {
        let root = self.root.clone();
        let key = key.clone();
        tokio::task::spawn_blocking(move || {
            let f = root.open(key.as_str()).map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    StorageError::NotFound
                } else {
                    e.into()
                }
            })?;
            let m = f.metadata()?;
            if !m.is_file() {
                return Err(StorageError::Invalid("object is not a regular file"));
            }
            Ok(ObjectMeta { size: m.len() })
        })
        .await
        .map_err(|e| StorageError::Backend(e.to_string()))?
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
        let this = self.clone();
        let src = src.to_owned();
        let r = r.clone();
        tokio::task::spawn_blocking(move || {
            let key = r.location().key().as_str();
            let parent = Path::new(key)
                .parent()
                .filter(|p| !p.as_os_str().is_empty());
            if let Some(parent) = parent {
                this.root.create_dir_all(parent)?;
            }
            // Staging beside the key keeps a file that a terminated publisher leaves behind under
            // the key's own prefix, where reclamation of that prefix removes it.
            let file = format!(".corfedo-staging-{}", uuid::Uuid::new_v4());
            let name = parent.map_or_else(
                || file.clone(),
                |parent| parent.join(&file).to_string_lossy().into_owned(),
            );
            let staging = Staging {
                root: this.root.clone(),
                name,
            };
            let mut out = this.root.open_with(
                &staging.name,
                OpenOptions::new().write(true).create_new(true),
            )?;
            copy_verified_cancellable(std::fs::File::open(src)?, &mut out, &r, &cancel)?;
            out.sync_all()?;
            check_cancel(&cancel)?;
            match this.root.hard_link(&staging.name, &this.root, key) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    this.verify_existing(&r)?;
                }
                Err(e) => return Err(e.into()),
            }
            let mut parent = Path::new(key)
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            // Readable handles support fsync; directory capabilities may be
            // path-only handles. Retries also persist every created ancestor.
            loop {
                this.root.open(parent)?.sync_all()?;
                match parent.parent().filter(|p| !p.as_os_str().is_empty()) {
                    Some(next) => parent = next,
                    None if parent != Path::new(".") => parent = Path::new("."),
                    None => break,
                }
            }
            Ok(())
        })
        .await
        .map_err(|e| StorageError::Backend(e.to_string()))?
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
        let this = self.clone();
        let dest = dest.to_owned();
        let r = r.clone();
        tokio::task::spawn_blocking(move || {
            let src = this.root.open(r.location().key().as_str()).map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    StorageError::NotFound
                } else {
                    e.into()
                }
            })?;
            let parent = dest
                .parent()
                .ok_or(StorageError::Invalid("destination directory"))?;
            let mut temp = tempfile::NamedTempFile::new_in(parent)?;
            copy_verified_cancellable(src, &mut temp, &r, &cancel)?;
            check_cancel(&cancel)?;
            commit_download(temp, &dest, &r)
        })
        .await
        .map_err(|e| StorageError::Backend(e.to_string()))?
    }

    async fn delete(&self, key: &StorageKey) -> Result<(), StorageError> {
        let root = self.root.clone();
        let key = key.clone();
        tokio::task::spawn_blocking(move || match root.remove_file(key.as_str()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        })
        .await
        .map_err(|e| StorageError::Backend(e.to_string()))?
    }
}
