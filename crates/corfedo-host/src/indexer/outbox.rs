//! Stable terminal identities survive transport failures and process restarts.
use anyhow::{Result, ensure};
use corfedo_protocol::{MAX_MESSAGE_BYTES, engine as p};
use corfedo_runtime::durable;
use prost::Message;
use std::{collections::BTreeMap, path::PathBuf, sync::Mutex};
/// One process-owned instance serializes committed-record snapshots and mutations.
pub struct Outbox {
    root: PathBuf,
    limit: usize,
    operation: Mutex<()>,
}

impl Outbox {
    pub fn open(root: PathBuf, limit: usize) -> Result<Self> {
        std::fs::create_dir_all(&root)?;
        Ok(Self {
            root,
            limit,
            operation: Mutex::new(()),
        })
    }

    /// Requires exclusive process ownership before any reporting or persistence starts.
    pub(crate) fn cleanup_staging(&self) -> Result<()> {
        let _operation = self.operation.lock().expect("outbox operation");
        for entry in std::fs::read_dir(&self.root)? {
            let entry = entry?;
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(".corfedo-record-")
            {
                ensure!(entry.file_type()?.is_file(), "outbox staging type");
                std::fs::remove_file(entry.path())?;
            }
        }
        durable::sync_dir(&self.root)
    }

    fn path(&self, id: &str) -> Result<PathBuf> {
        let _: corfedo_model::CompletionId = id.parse()?;
        Ok(self.root.join(format!("{id}.pending")))
    }

    pub fn recover(&self) -> Result<BTreeMap<String, p::CompleteBuildRequest>> {
        let _operation = self.operation.lock().expect("outbox operation");
        let mut results = BTreeMap::new();
        for entry in std::fs::read_dir(&self.root)? {
            let path = entry?.path();
            if path.extension().is_none_or(|e| e != "pending") {
                continue;
            }
            ensure!(results.len() < self.limit, "pending result capacity");
            let result = p::CompleteBuildRequest::decode(
                durable::read_record(&path, MAX_MESSAGE_BYTES as u64)?.as_slice(),
            )?;
            let _: corfedo_model::BuildCompletion = (&result).try_into()?;
            ensure!(
                self.path(&corfedo_model::uuid_from_bytes(&result.completion_id)?.to_string())?
                    == path
                    && results
                        .insert(
                            corfedo_model::uuid_from_bytes(&result.completion_id)?.to_string(),
                            result
                        )
                        .is_none(),
                "pending identity conflict"
            );
        }
        Ok(results)
    }

    pub fn persist(&self, result: &p::CompleteBuildRequest) -> Result<()> {
        let _operation = self.operation.lock().expect("outbox operation");
        let _: corfedo_model::BuildCompletion = result.try_into()?;
        ensure!(
            result.encoded_len() <= MAX_MESSAGE_BYTES,
            "terminal result size"
        );
        let path =
            self.path(&corfedo_model::uuid_from_bytes(&result.completion_id)?.to_string())?;
        if path.exists() {
            ensure!(
                durable::read_record(&path, MAX_MESSAGE_BYTES as u64)? == result.encode_to_vec(),
                "completion identity conflict"
            );
            return Ok(());
        }
        let mut committed = 0;
        for entry in std::fs::read_dir(&self.root)? {
            if entry?.path().extension().is_some_and(|e| e == "pending") {
                committed += 1;
            }
        }
        ensure!(committed < self.limit, "pending capacity");
        durable::write_record(&path, &result.encode_to_vec())
    }

    /// Removes the report `id`; true when this call removed it, false when it was already gone.
    pub fn retire(&self, id: &str) -> Result<bool> {
        let _operation = self.operation.lock().expect("outbox operation");
        let removed = match std::fs::remove_file(self.path(id)?) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
        };
        durable::sync_dir(&self.root)?;
        Ok(removed)
    }
}
