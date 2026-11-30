//! Directory-ordered module extraction from immutable build spools.
use crate::{
    BuildOptions, Cancellation, SpooledFile,
    inventory_spool::{SortRecord, Sorted},
};
use anyhow::{Context, Result};
use corfedo_model::{Diagnostic, RepositoryPath};
use corfedo_module_extract::ModuleExtractor;
use corfedo_shard::MAX_METADATA_BYTES;
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Write},
    path::PathBuf,
};

#[derive(Serialize, Deserialize)]
pub(crate) struct ModuleFile {
    pub path: RepositoryPath,
    pub content: PathBuf,
    pub metadata: PathBuf,
}

impl SortRecord for ModuleFile {
    fn key(&self) -> (&str, &str) {
        self.path
            .as_str()
            .rsplit_once('/')
            .unwrap_or((".", self.path.as_str()))
    }
}

/// The module records of a build: the JSON object `{ "repository_name": …, "modules": [ … ] }`
/// of at most `MAX_METADATA_BYTES`.
pub(crate) struct ModuleOutput {
    pub records: Vec<u8>,
    pub count: u64,
    pub diagnostics: Vec<Diagnostic>,
}

impl Write for ModuleOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_METADATA_BYTES.saturating_sub(self.records.len()) {
            return Err(io::Error::other("module dataset metadata budget"));
        }
        self.records.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl ModuleOutput {
    fn append(&mut self, extractor: ModuleExtractor) -> Result<()> {
        for module in extractor.finish() {
            if self.count > 0 {
                self.write_all(b",")?;
            }
            serde_json::to_writer(&mut *self, &module)?;
            self.count += 1;
            self.diagnostics.extend(module.diagnostics);
        }
        Ok(())
    }
}

pub(crate) fn extract(
    sorted: Sorted<ModuleFile>,
    options: &BuildOptions,
    cancel: &Cancellation,
) -> Result<ModuleOutput> {
    let new_extractor = || {
        ModuleExtractor::new(
            options.content.repository_id,
            options.evidence_budget.clone(),
        )
    };
    let mut extractor = new_extractor();
    let mut directory = String::new();
    let mut output = ModuleOutput {
        records: Vec::new(),
        count: 0,
        diagnostics: vec![],
    };
    output.write_all(br#"{"repository_name":"#)?;
    serde_json::to_writer(&mut output, &options.repository_name)?;
    output.write_all(br#","modules":"#)?;
    output.write_all(b"[")?;
    for record in sorted.records()? {
        cancel.check()?;
        let record = record?;
        let dir = record.key().0;
        if dir != directory {
            output.append(extractor)?;
            extractor = new_extractor();
            directory = dir.to_owned();
        }
        let file: SpooledFile = serde_json::from_slice(&std::fs::read(record.metadata)?)?;
        let text = std::fs::read_to_string(record.content)?;
        extractor
            .add_file(
                &file.path,
                &text,
                corfedo_extract::classification::is_source_path(file.path.as_str()),
                &file.symbols,
                &file.imports,
            )
            .with_context(|| format!("module extraction failed: {}", file.path.as_str()))?;
    }
    cancel.check()?;
    output.append(extractor)?;
    output.write_all(b"]")?;
    output.write_all(b"}")?;
    Ok(output)
}

#[cfg(test)]
#[path = "../tests/unit/module_spool.rs"]
mod unit_tests;
