use crate::{
    Cancellation,
    inventory_spool::{Record, Sorted, Sorter},
};
use anyhow::{Result, ensure};
use cap_std::fs::Dir;
use corfedo_deps::DepRegistry;
use corfedo_model::{Diagnostic, RepositoryPath};
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::{io::Read, path::Path};

/// The prefix of a text candidate that is checked for binary content before the rest is read.
const TEXT_PREFIX_BYTES: u64 = 8 * 1024;
/// Directories at a deeper level are left out with a diagnostic.
const MAX_DIRECTORY_DEPTH: usize = 128;
/// Diagnostic code of an entry whose name is not a valid `RepositoryPath`. Its diagnostic has no path.
pub const UNREPRESENTABLE_PATH: &str = "unrepresentable-path";

/// Which files the build drops, stores or searches. The build's assignment carries every pattern; the engine has no
/// defaults. Include overrides make a file searchable; otherwise any exclusion drops it, and a stored pattern keeps its
/// content for reading while only its path is searched.
#[derive(Debug, Clone)]
pub struct ExclusionPolicy {
    pub base_excludes: Vec<String>,
    pub excludes: Vec<String>,
    pub includes: Vec<String>,
    pub stored: Vec<String>,
    /// Recognized dependency files bypass text filename exclusions, not directory exclusions.
    pub include_dependency_files: bool,
    /// Governs text inclusion. A stored file above it keeps a record without content.
    pub max_file_bytes: u64,
    /// Governs dependency parsing, independently of the text limit.
    pub max_dependency_file_bytes: u64,
    /// A text file of at least this many bytes is stored, not searched, when one of the two signals below holds.
    /// 0 turns the rule off.
    pub dense_min_file_bytes: u64,
    /// Lines (bytes between `\n`) of at least this many bytes count as long. 0 turns the long-line signal off.
    pub dense_long_line_bytes: u64,
    /// Signal: long lines make up at least this percentage of the bytes. 0 turns the signal off.
    pub dense_long_line_percent: u32,
    /// Signal: runs of at least 100 base64 characters make up at least this percentage of the bytes. 0 turns the
    /// signal off.
    pub dense_encoded_percent: u32,
}

impl Default for ExclusionPolicy {
    fn default() -> Self {
        Self {
            base_excludes: vec![],
            excludes: vec![],
            includes: vec![],
            stored: vec![],
            include_dependency_files: true,
            max_file_bytes: 8 * 1024 * 1024,
            max_dependency_file_bytes: corfedo_deps::MAX_DEPENDENCY_FILE_BYTES as u64,
            dense_min_file_bytes: 0,
            dense_long_line_bytes: 0,
            dense_long_line_percent: 0,
            dense_encoded_percent: 0,
        }
    }
}

/// How the build treats a recognized dependency file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DependencyInput {
    /// Not a recognized dependency file.
    None,
    Parse,
    /// Recognized, but excluded by policy in a visited directory.
    Excluded,
    /// Recognized, but larger than the dependency size limit.
    Oversized,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct InventoryFile {
    pub path: RepositoryPath,
    pub size: u64,
    /// The content goes into the shard.
    pub text: bool,
    /// Only the path is searched: with `text` the content is kept for reading, without it the file is above the
    /// file limit and its record has no content.
    pub stored: bool,
    /// An include override matched: the file is searched even when its content is dense.
    pub include_override: bool,
    pub dependencies: DependencyInput,
}

impl InventoryFile {
    /// A stored file above the file limit: a shard record with path and size, no content.
    pub fn content_omitted(&self) -> bool {
        self.stored && !self.text
    }

    /// Whether the build reads the file's content.
    pub fn read_for(&self, dependencies: bool) -> bool {
        self.text || dependencies && self.dependencies == DependencyInput::Parse
    }
}

pub struct Inventory {
    records: Sorted,
    pub file_count: u64,
    pub visited_entries: u64,
    root: Dir,
}

fn globs(patterns: &[String]) -> Result<GlobSet> {
    let mut b = GlobSetBuilder::new();
    for p in patterns {
        b.add(Glob::new(p)?);
    }
    Ok(b.build()?)
}

impl Inventory {
    pub fn scan(
        root: &Path,
        policy: &ExclusionPolicy,
        deps: &DepRegistry,
        cancel: &Cancellation,
    ) -> Result<Self> {
        ensure!(
            policy.max_file_bytes > 0
                && policy.max_file_bytes <= crate::MAX_BUILD_FILE_BYTES as u64,
            "file byte budget must be 1 byte..32 MiB"
        );
        ensure!(
            policy.max_dependency_file_bytes > 0
                && policy.max_dependency_file_bytes
                    <= corfedo_deps::MAX_DEPENDENCY_FILE_BYTES as u64,
            "dependency file byte budget must be 1 byte..8 MiB"
        );

        let base = globs(&policy.base_excludes)?;
        let excludes = globs(&policy.excludes)?;
        let includes = globs(&policy.includes)?;
        let stored_globs = globs(&policy.stored)?;
        // Literal prefixes prove when an override cannot reach an excluded tree.
        // A leading wildcard yields an empty prefix and conservatively visits it.
        let include_prefixes: Vec<_> = policy
            .includes
            .iter()
            .map(|pattern| {
                pattern
                    .split(['*', '?', '[', '{', '\\'])
                    .next()
                    .unwrap_or("")
            })
            .collect();

        // Walk the tree depth-first, one open directory listing per level, and record every file
        // and every entry left out with its diagnostic.
        let root = Dir::open_ambient_dir(root, cap_std::ambient_authority())?;
        let mut stack = vec![(String::new(), root.read_dir(".")?)];
        let mut records = Sorter::new()?;
        let mut file_count = 0;
        let mut visited_entries = 0;
        while let Some((dir, entries)) = stack.last_mut() {
            cancel.check()?;
            let Some(entry) = entries.next() else {
                stack.pop();
                continue;
            };
            let e = entry?;
            visited_entries += 1;
            let name = e.file_name();
            let joined = name.to_str().map(|name| {
                if dir.is_empty() {
                    name.to_owned()
                } else {
                    format!("{dir}/{name}")
                }
            });
            let Some((rel, path)) =
                joined.and_then(|rel| Some((rel.clone(), RepositoryPath::new(rel).ok()?)))
            else {
                // A name the repository path rule cannot hold is left out with its subtree; the diagnostic has
                // no path, so the message carries the escaped name.
                records.push(
                    Record::Diagnostic(Diagnostic {
                        code: UNREPRESENTABLE_PATH.into(),
                        message: format!(
                            "{:?} is left out: a repository path is UTF-8 text of at most 4096 bytes without control characters",
                            Path::new(dir.as_str()).join(&name)
                        ),
                        path: None,
                    }),
                    cancel,
                )?;
                continue;
            };

            let metadata = root.symlink_metadata(&rel)?;
            let diag = |code: &str, message: String| Diagnostic {
                code: code.into(),
                message,
                path: Some(path.clone()),
            };
            if metadata.file_type().is_symlink() {
                records.push(
                    Record::Diagnostic(diag("symlink-policy", "symlinks are excluded".into())),
                    cancel,
                )?;
                continue;
            }

            if metadata.is_dir() {
                if rel.split('/').count() > MAX_DIRECTORY_DEPTH {
                    records.push(
                        Record::Diagnostic(diag(
                            "directory-depth-policy",
                            format!("directory deeper than {MAX_DIRECTORY_DEPTH} levels"),
                        )),
                        cancel,
                    )?;
                    continue;
                }
                // Descendant overrides can restore excluded trees. A directory matches the exclusion
                // patterns when a path inside it does; the probe name stands for any such path.
                let dirprobe = format!("{rel}/.corfedo-probe");
                if (base.is_match(&dirprobe) || excludes.is_match(&dirprobe))
                    && !include_prefixes.iter().any(|prefix| {
                        let directory = format!("{rel}/");
                        prefix.starts_with(&directory) || directory.starts_with(prefix)
                    })
                {
                    records.push(
                        Record::Diagnostic(diag(
                            "excluded-directory",
                            "directory exclusion policy".into(),
                        )),
                        cancel,
                    )?;
                    continue;
                }
                let entries = root.read_dir(&rel)?;
                stack.push((rel, entries));
                continue;
            }

            if !metadata.is_file() {
                records.push(
                    Record::Diagnostic(diag(
                        "file-type-policy",
                        "non-regular file excluded".into(),
                    )),
                    cancel,
                )?;
                continue;
            }

            // A regular file: decide whether its text is indexed or stored and whether its
            // dependency evidence is read. A file under an excluded directory is blocked unless an
            // include pattern names it.
            let parent_blocked = rel.rsplit_once('/').is_some_and(|(parent, _)| {
                parent
                    .split('/')
                    .scan(String::new(), |s, p| {
                        if !s.is_empty() {
                            s.push('/');
                        }
                        s.push_str(p);
                        Some(format!("{s}/.corfedo-probe"))
                    })
                    .any(|p| base.is_match(&p) || excludes.is_match(&p))
            });
            let override_include = includes.is_match(&rel);
            let excluded = base.is_match(&rel) || excludes.is_match(&rel) || parent_blocked;
            let recognized = deps.recognizes(&rel);
            let dependency = recognized
                && (override_include
                    || !parent_blocked && (policy.include_dependency_files || !excluded));
            let mut text = override_include || !excluded;
            let stored = text && !override_include && stored_globs.is_match(&rel);
            let dependencies = if !recognized {
                DependencyInput::None
            } else if !dependency {
                DependencyInput::Excluded
            } else if metadata.len() > policy.max_dependency_file_bytes {
                DependencyInput::Oversized
            } else {
                DependencyInput::Parse
            };

            if !text && !dependency {
                records.push(
                    Record::Diagnostic(diag("excluded-file", "effective exclusion policy".into())),
                    cancel,
                )?;
            }
            if text && !stored && metadata.len() > policy.max_file_bytes {
                records.push(
                    Record::Diagnostic(diag(
                        "file-size-policy",
                        format!("{} bytes exceeds {}", metadata.len(), policy.max_file_bytes),
                    )),
                    cancel,
                )?;
                text = false;
            }
            if stored && metadata.len() > policy.max_file_bytes {
                text = false;
            }

            if !text && !stored && dependencies == DependencyInput::None {
                continue;
            }
            let file = InventoryFile {
                path,
                size: metadata.len(),
                text,
                stored,
                include_override: override_include,
                dependencies,
            };
            if file.read_for(true) || stored {
                file_count += 1;
            }
            records.push(Record::File(file), cancel)?;
        }

        Ok(Self {
            records: records.finish(cancel)?,
            file_count,
            visited_entries,
            root,
        })
    }

    /// Lexically ordered records are streamed from private temporary storage.
    pub fn files(&self) -> Result<impl Iterator<Item = Result<InventoryFile>> + '_> {
        Ok(self.records.records()?.filter_map(|record| match record {
            Ok(Record::File(file)) => Some(Ok(file)),
            Ok(Record::Diagnostic(_)) => None,
            Err(e) => Some(Err(e)),
        }))
    }

    pub fn diagnostics(&self) -> Result<impl Iterator<Item = Result<Diagnostic>> + '_> {
        Ok(self.records.records()?.filter_map(|record| match record {
            Ok(Record::Diagnostic(diagnostic)) => Some(Ok(diagnostic)),
            Ok(Record::File(_)) => None,
            Err(e) => Some(Err(e)),
        }))
    }

    pub fn spool_bytes(&self) -> Result<u64> {
        Ok(std::fs::metadata(&self.records.path)?.len())
    }

    pub fn merge_passes(&self) -> usize {
        self.records.merge_passes
    }

    pub fn read(&self, file: &InventoryFile) -> Result<Vec<u8>> {
        let mut reader = self.open(file)?;
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes)?;
        Self::check_size(file, &bytes)?;
        Ok(bytes)
    }

    /// Reads a text candidate. Returns only the prefix and `false` when the prefix already contains NUL or invalid
    /// UTF-8; otherwise the whole file and `true`, and the caller's whole-file check decides the rest.
    pub fn read_text(&self, file: &InventoryFile) -> Result<(Vec<u8>, bool)> {
        let mut reader = self.open(file)?;
        let mut bytes = Vec::with_capacity(file.size.min(TEXT_PREFIX_BYTES) as usize);
        (&mut reader)
            .take(TEXT_PREFIX_BYTES)
            .read_to_end(&mut bytes)?;
        // A multi-byte character cut by the prefix boundary is not evidence of binary content.
        let complete = bytes.len() as u64 >= file.size;
        if bytes.contains(&0)
            || std::str::from_utf8(&bytes).is_err_and(|e| e.error_len().is_some() || complete)
        {
            return Ok((bytes, false));
        }
        reader.read_to_end(&mut bytes)?;
        Self::check_size(file, &bytes)?;
        Ok((bytes, true))
    }

    fn open(&self, file: &InventoryFile) -> Result<impl Read> {
        let handle = self.root.open(file.path.as_str())?;
        let metadata = handle.metadata()?;
        ensure!(
            metadata.is_file() && metadata.len() == file.size,
            "inventory file changed type/size"
        );
        Ok(handle.take(file.size + 1))
    }

    fn check_size(file: &InventoryFile, bytes: &[u8]) -> Result<()> {
        ensure!(
            bytes.len() as u64 == file.size,
            "inventory file changed size"
        );
        Ok(())
    }
}
