//! Per-directory module metadata accumulated from shared build evidence without filesystem access.
pub mod concepts;
mod imports;
mod index;
pub use index::{ModuleIndexWriter, encode_module_index};
pub mod quality;
use corfedo_extract::ExtractedSymbol;
use corfedo_model::{Diagnostic, RepositoryId, RepositoryPath};
use corfedo_tokenizer::{analyze, build_code_analyzer};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Bounds of module evidence; extraction stays within them.
pub mod limits {
    pub const FILENAMES: usize = 100_000;
    pub const IDENTIFIERS: usize = 262_144;
    pub const IMPORTS: usize = 100_000;
    pub const IMPORT_TERMS: usize = 262_144;
    pub const CONCEPTS: usize = 4096;
    pub const DIAGNOSTICS: usize = 1024;
    pub const IDENTIFIER_BYTES: usize = 1024;
    /// Applies to each import statement and each import term.
    pub const IMPORT_BYTES: usize = 4096;
    pub const CONCEPT_NAME_BYTES: usize = 1024;
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModuleIdentity {
    pub repository_id: RepositoryId,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Concept {
    pub name: String,
    pub confidence_millis: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModuleMetadata {
    pub identity: ModuleIdentity,
    pub filenames: Vec<String>,
    pub identifiers: Vec<(String, u32)>,
    pub imports: Vec<String>,
    pub import_terms: Vec<String>,
    pub concepts: Vec<Concept>,
    pub file_count: u32,
    pub source_file_count: u32,
    pub total_lines: u64,
    pub symbol_count: u32,
    pub has_entrypoint: bool,
    pub quality_millis: u32,
    pub category: String,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, Clone)]
pub struct RawModuleMetadata {
    pub module_path: String,
    pub leaf_dir: String,
    pub filenames: Vec<String>,
    pub identifiers: Vec<(String, u32)>,
    pub imports: Vec<String>,
    pub file_count: u32,
    pub source_file_count: u32,
    pub total_lines: u64,
    pub symbol_count: u32,
    pub has_entrypoint: bool,
    pub depth: u32,
}

#[derive(Debug, Clone)]
pub struct EvidenceBudget {
    pub filenames: usize,
    pub identifiers: usize,
    pub imports: usize,
    pub concepts: usize,
}

impl Default for EvidenceBudget {
    fn default() -> Self {
        Self {
            filenames: 4096,
            identifiers: 4096,
            imports: 4096,
            concepts: 32,
        }
    }
}

struct Accumulator {
    raw: RawModuleMetadata,
    identifiers: BTreeMap<String, u32>,
    imports: BTreeSet<String>,
    concepts: concepts::ConceptEvidence,
    omitted: [u64; 3],
}

pub struct ModuleExtractor {
    repository: RepositoryId,
    budget: EvidenceBudget,
    modules: BTreeMap<String, Accumulator>,
    memory_bytes: usize,
}

impl ModuleExtractor {
    pub fn new(repository: RepositoryId, budget: EvidenceBudget) -> Self {
        let budget = EvidenceBudget {
            filenames: budget.filenames.min(limits::FILENAMES),
            identifiers: budget.identifiers.min(limits::IDENTIFIERS),
            imports: budget.imports.min(limits::IMPORTS),
            concepts: budget.concepts.min(limits::CONCEPTS),
        };
        Self {
            repository,
            budget,
            modules: BTreeMap::new(),
            memory_bytes: 0,
        }
    }

    /// Each eligible file contributes counts even if evidence budgets omit individual terms.
    /// `imports` are the file's parsed imports (`corfedo_extract::Extraction::imports`).
    pub fn add_file(
        &mut self,
        path: &RepositoryPath,
        text: &str,
        source: bool,
        symbols: &[ExtractedSymbol],
        imports: &[String],
    ) -> Result<(), EvidenceLimit> {
        let (dir, filename) = path
            .as_str()
            .rsplit_once('/')
            .unwrap_or((".", path.as_str()));
        if !self.modules.contains_key(dir) {
            self.memory_bytes += dir.len() + 1024;
            if self.memory_bytes > 16 * 1024 * 1024 {
                return Err(EvidenceLimit);
            }
        }
        let acc = self
            .modules
            .entry(dir.into())
            .or_insert_with(|| Accumulator {
                raw: RawModuleMetadata {
                    module_path: dir.into(),
                    leaf_dir: dir.rsplit('/').next().unwrap_or(dir).into(),
                    filenames: vec![],
                    identifiers: vec![],
                    imports: vec![],
                    file_count: 0,
                    source_file_count: 0,
                    total_lines: 0,
                    symbol_count: 0,
                    has_entrypoint: false,
                    depth: if dir == "." {
                        0
                    } else {
                        dir.split('/').count() as u32
                    },
                },
                identifiers: BTreeMap::new(),
                imports: BTreeSet::new(),
                concepts: concepts::ConceptEvidence::new(),
                omitted: [0; 3],
            });
        acc.raw.file_count += 1;
        if !source {
            return Ok(());
        }
        acc.raw.source_file_count += 1;
        acc.raw.total_lines += text.lines().count() as u64;
        acc.raw.symbol_count += symbols.len() as u32;
        acc.raw.has_entrypoint |= [
            "main.rs",
            "lib.rs",
            "mod.rs",
            "index.ts",
            "index.js",
            "__init__.py",
            "main.go",
            "program.cs",
            "main.py",
            "app.tsx",
            "server.js",
        ]
        .contains(&filename.to_ascii_lowercase().as_str());
        if acc.raw.filenames.len() < self.budget.filenames {
            self.memory_bytes += filename.len() + 32;
            acc.raw.filenames.push(filename.into());
        } else {
            acc.omitted[0] += 1;
        }
        let mut analyzer = build_code_analyzer();
        for symbol in symbols {
            for term in analyze(&mut analyzer, &symbol.name) {
                if term.is_empty() || term.len() > limits::IDENTIFIER_BYTES {
                    continue;
                }
                if let Some(count) = acc.identifiers.get_mut(&term) {
                    *count = count.saturating_add(1);
                } else if acc.identifiers.len() < self.budget.identifiers {
                    self.memory_bytes += term.len() + 64;
                    acc.identifiers.insert(term, 1);
                } else {
                    acc.omitted[1] += 1;
                }
            }
        }
        for import in imports {
            if acc.imports.contains(import) {
                continue;
            }
            // An import this long (a generated client importing dozens of names) matches almost
            // any query; it is noise rather than evidence, so it is omitted, not truncated.
            if import.len() <= limits::IMPORT_BYTES && acc.imports.len() < self.budget.imports {
                self.memory_bytes += import.len() + 64;
                acc.imports.insert(import.clone());
            } else {
                acc.omitted[2] += 1;
            }
        }
        acc.concepts
            .merge(concepts::derive_concepts(&[(filename, text.as_bytes())]));
        if self.memory_bytes > 16 * 1024 * 1024 {
            return Err(EvidenceLimit);
        }
        Ok(())
    }

    pub fn finish(self) -> Vec<ModuleMetadata> {
        self.modules
            .into_iter()
            .filter(|(_, a)| a.raw.source_file_count > 0)
            .map(|(path, mut a)| {
                a.raw.filenames.sort();
                a.raw.identifiers = a.identifiers.into_iter().collect();
                a.raw.imports = a.imports.into_iter().collect();
                let mut diagnostics = Vec::new();
                for (i, name) in ["filenames", "identifiers", "imports"].iter().enumerate() {
                    if a.omitted[i] > 0 {
                        diagnostics.push(Diagnostic {
                            code: "evidence-budget".into(),
                            message: format!("{} {name} observations omitted", a.omitted[i]),
                            path: None,
                        });
                    }
                }
                let all = a.concepts.finalize();
                if all.len() > self.budget.concepts {
                    diagnostics.push(Diagnostic {
                        code: "evidence-budget".into(),
                        message: format!("{} concepts omitted", all.len() - self.budget.concepts),
                        path: None,
                    });
                }
                let concepts = all
                    .into_iter()
                    .take(self.budget.concepts)
                    .map(|(name, confidence)| Concept {
                        name: name.into(),
                        confidence_millis: (confidence * 1000.0).round() as u32,
                    })
                    .collect();
                let quality_millis =
                    (quality::compute_quality_score(&a.raw) * 1000.0).round() as u32;
                let category = module_category(&path);
                let import_terms = imports::import_terms(&a.raw.imports);
                ModuleMetadata {
                    identity: ModuleIdentity {
                        repository_id: self.repository,
                        path,
                    },
                    filenames: a.raw.filenames,
                    identifiers: a.raw.identifiers,
                    imports: a.raw.imports,
                    import_terms,
                    concepts,
                    file_count: a.raw.file_count,
                    source_file_count: a.raw.source_file_count,
                    total_lines: a.raw.total_lines,
                    symbol_count: a.raw.symbol_count,
                    has_entrypoint: a.raw.has_entrypoint,
                    quality_millis,
                    category: category.into(),
                    diagnostics,
                }
            })
            .collect()
    }
}

/// The category of the module directory `path`: its first trait of the shared classifier
/// (`tests`, `generated`, `vendor`), then `examples` for an example or sample directory, else
/// `source`.
pub fn module_category(path: &str) -> &'static str {
    let traits = corfedo_scoring::file_traits(&format!("{path}/"));
    if traits.test {
        "tests"
    } else if traits.generated {
        "generated"
    } else if traits.vendor {
        "vendor"
    } else if path
        .split('/')
        .any(|s| ["example", "examples", "samples"].contains(&s))
    {
        "examples"
    } else {
        "source"
    }
}

#[derive(Debug, thiserror::Error)]
#[error("module evidence exceeds 16 MiB accounted memory budget")]
pub struct EvidenceLimit;
