//! Directory-ordered module extraction from immutable build spools.
use crate::{
    BuildOptions, Cancellation, SpooledFile,
    inventory_spool::{SortRecord, Sorted},
};
use anyhow::{Context, Result};
use corfedo_model::{Diagnostic, RepositoryPath};
use corfedo_module_extract::{ModuleExtractor, ModuleIndexWriter};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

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

/// The module index of a build (section 12 of its partition 0) with its module count and the
/// extraction diagnostics.
pub(crate) struct ModuleOutput {
    pub index: Vec<u8>,
    pub count: u64,
    pub diagnostics: Vec<Diagnostic>,
}

/// Adds a directory's modules, which follow the previous directories' modules in path order.
fn append(
    writer: &mut ModuleIndexWriter,
    output: &mut ModuleOutput,
    extractor: ModuleExtractor,
) -> Result<()> {
    for module in extractor.finish() {
        writer.add(&module)?;
        output.count += 1;
        output.diagnostics.extend(module.diagnostics);
    }
    Ok(())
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
    let mut writer = ModuleIndexWriter::new(&options.repository_name)?;
    let mut output = ModuleOutput {
        index: Vec::new(),
        count: 0,
        diagnostics: vec![],
    };
    for record in sorted.records()? {
        cancel.check()?;
        let record = record?;
        let dir = record.key().0;
        if dir != directory {
            append(&mut writer, &mut output, extractor)?;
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
    append(&mut writer, &mut output, extractor)?;
    output.index = writer.finish()?;
    Ok(output)
}

#[cfg(test)]
#[path = "../tests/unit/module_spool.rs"]
mod unit_tests;
