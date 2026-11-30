//! Go module ecosystem parser — go.mod dependencies.
//!
//! Handles:
//! - Manifest: `go.mod` (which also serves as the pinned resolution source)
//!
//! All go.mod deps are `ResolutionKind::Pinned` because Go pins exact versions
//! in the go.mod file. `replace` directives override module path/version.

use crate::error::DepParseError;
use crate::payload::{FileEvidence, Hash, HashKind, ReferenceKind, SourceKind};
use crate::types::{
    DepKind, DependencyEvidenceKind, Ecosystem, PackageId, PackageSource, Provenance,
    PublishedPackage, ResolutionKind, ResolvedEdge,
};

use super::EcosystemParser;

pub struct GoParser;

impl EcosystemParser for GoParser {
    fn manifest_patterns(&self) -> &[&str] {
        &["go.mod"]
    }

    fn lock_patterns(&self) -> &[&str] {
        &[]
    }

    fn checksum_patterns(&self) -> &[&str] {
        &["go.sum"]
    }

    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::Go
    }

    fn parse_manifest(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Vec<ResolvedEdge>, DepParseError> {
        let mut module_name = String::new();
        let mut requires: Vec<(String, String, bool)> = Vec::new(); // (path, version, is_indirect)
        let mut replaces: Vec<(String, String, String, String)> = Vec::new(); // (old_path, old_ver, new_path, new_ver)
        let mut excludes: Vec<(String, String)> = Vec::new(); // (path, version)

        let mut in_require = false;
        let mut in_replace = false;
        let mut in_exclude = false;

        for line in content.lines() {
            let trimmed = line.trim();

            // Skip empty lines and comments
            if trimmed.is_empty() || trimmed.starts_with("//") {
                continue;
            }

            // Module directive
            if trimmed.starts_with("module ") {
                module_name = trimmed
                    .strip_prefix("module ")
                    .unwrap_or("")
                    .trim()
                    .to_string();
                continue;
            }

            // Block starts
            if trimmed.starts_with("require") && trimmed.contains('(') {
                in_require = true;
                continue;
            }
            if trimmed.starts_with("replace") && trimmed.contains('(') {
                in_replace = true;
                continue;
            }
            if trimmed.starts_with("exclude") && trimmed.contains('(') {
                in_exclude = true;
                continue;
            }

            // Block ends
            if trimmed == ")" {
                in_require = false;
                in_replace = false;
                in_exclude = false;
                continue;
            }

            // Single-line require
            if trimmed.starts_with("require ") && !trimmed.contains('(') {
                let rest = trimmed.strip_prefix("require ").unwrap_or("").trim();
                if let Some((path, ver, indirect)) = parse_require_entry(rest) {
                    requires.push((path, ver, indirect));
                }
                continue;
            }

            // Single-line replace
            if trimmed.starts_with("replace ") && !trimmed.contains('(') {
                let rest = trimmed.strip_prefix("replace ").unwrap_or("").trim();
                if let Some(r) = parse_replace_entry(rest) {
                    replaces.push(r);
                }
                continue;
            }

            // Single-line exclude
            if trimmed.starts_with("exclude ") && !trimmed.contains('(') {
                let rest = trimmed.strip_prefix("exclude ").unwrap_or("").trim();
                if let Some((path, ver)) = parse_module_version(rest) {
                    excludes.push((path, ver));
                }
                continue;
            }

            // Inside blocks
            if in_require {
                if let Some((path, ver, indirect)) = parse_require_entry(trimmed) {
                    requires.push((path, ver, indirect));
                }
            } else if in_replace {
                if let Some(r) = parse_replace_entry(trimmed) {
                    replaces.push(r);
                }
            } else if in_exclude && let Some((path, ver)) = parse_module_version(trimmed) {
                excludes.push((path, ver));
            }
        }

        let root = PackageId {
            ecosystem: Ecosystem::Go,
            name: module_name.clone(),
            version: String::new(),
            namespace: go_namespace(&module_name),
        };

        let mut edges = Vec::new();

        for (path, version, _indirect) in &requires {
            // Skip excluded modules
            if excludes.iter().any(|(ep, ev)| ep == path && ev == version) {
                continue;
            }

            // A replacement by another module names that module; one by a local directory keeps the required
            // module and version and names the directory as its source.
            let replacement = replaces.iter().find(|(old_path, old_ver, _, _)| {
                old_path == path && (old_ver.is_empty() || old_ver == version)
            });
            let mut provenance = Provenance::default();
            let (final_path, final_version) = match replacement {
                Some((_, _, new_path, _)) if is_local_path(new_path) => {
                    provenance = Provenance {
                        source_kind: Some(SourceKind::Local),
                        source: Some(new_path.clone()),
                        reference_kind: Some(ReferenceKind::Location),
                        ..Provenance::default()
                    };
                    (path.clone(), version.clone())
                }
                Some((_, _, new_path, new_ver)) => (new_path.clone(), new_ver.clone()),
                None => (path.clone(), version.clone()),
            };

            edges.push(ResolvedEdge {
                from: root.clone(),
                to: PackageId {
                    ecosystem: Ecosystem::Go,
                    name: final_path.clone(),
                    version: final_version,
                    namespace: go_namespace(&final_path),
                },
                dep_kind: DepKind::Runtime,
                resolution_kind: ResolutionKind::Pinned,
                source_path: file_path.to_string(),
                evidence_kind: DependencyEvidenceKind::ManifestDeclared,
                is_direct: None,
                provenance,
                context: None,
            });
        }

        Ok(edges)
    }

    fn parse_lock(
        &self,
        _file_path: &str,
        _content: &str,
    ) -> Result<Option<Vec<ResolvedEdge>>, DepParseError> {
        // Go has no lock file — go.mod IS the pinned source
        Ok(None)
    }

    /// go.sum: lines of module path, version and `h1:<base64>`. A version ending in `/go.mod` hashes only that
    /// module's go.mod file; any other version hashes the module zip contents. Blank lines are ignored, as the go
    /// command does.
    fn parse_checksums(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<FileEvidence, DepParseError> {
        let mut evidence = FileEvidence::default();
        for (number, line) in content.lines().enumerate() {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.is_empty() {
                continue;
            }
            let [module, version, hash] = fields[..] else {
                return Err(DepParseError::ParseFailure {
                    file_path: file_path.into(),
                    message: format!("line {}", number + 1),
                });
            };
            let Some((scheme, _)) = hash.split_once(':') else {
                return Err(DepParseError::ParseFailure {
                    file_path: file_path.into(),
                    message: format!("line {}", number + 1),
                });
            };
            if scheme != "h1" {
                return Err(DepParseError::HashScheme {
                    file_path: file_path.into(),
                });
            }
            let (version, kind) = match version.strip_suffix("/go.mod") {
                Some(version) => (version, HashKind::GoModH1),
                None => (version, HashKind::GoModuleH1),
            };
            evidence.hashes.push(Hash::of_version(
                module.into(),
                version.into(),
                kind,
                hash.into(),
            ));
        }
        Ok(evidence)
    }

    fn published_packages(&self, file_path: &str, content: &str) -> Vec<PublishedPackage> {
        for line in content.lines() {
            let trimmed = line.trim();
            if let Some(module_path) = trimmed.strip_prefix("module ") {
                let module_path = module_path.trim();
                if !module_path.is_empty() {
                    return vec![PublishedPackage {
                        name: module_path.to_string(),
                        source_path: file_path.to_string(),
                        ecosystem: Ecosystem::Go,
                        source: PackageSource::ManifestName,
                        namespace: go_namespace(module_path),
                    }];
                }
            }
        }
        Vec::new()
    }
}

/// A replacement path is a directory when it is absolute or starts with `./` or `../`.
fn is_local_path(path: &str) -> bool {
    path.starts_with("./")
        || path.starts_with("../")
        || path.starts_with('/')
        || path.starts_with(".\\")
        || path.starts_with("..\\")
        || path.as_bytes().get(1..3) == Some(b":\\")
}

/// Extract Go module namespace from a module path.
/// Takes the path prefix up to (but not including) the third segment
/// (e.g., "github.com/org" from "github.com/org/repo").
/// For paths with 2 or fewer segments, returns the full path as namespace
/// (e.g., "golang.org/x" from "golang.org/x").
/// Returns None if only 1 segment.
fn go_namespace(module_path: &str) -> Option<String> {
    let segments: Vec<&str> = module_path.split('/').collect();
    if segments.len() >= 3 {
        // Take first 2 segments: "github.com/org" from "github.com/org/repo"
        Some(segments[..2].join("/"))
    } else if segments.len() == 2 {
        Some(segments[..2].join("/"))
    } else {
        None
    }
}

/// Parse a require entry line like "golang.org/x/text v0.14.0" or
/// "golang.org/x/text v0.14.0 // indirect".
fn parse_require_entry(line: &str) -> Option<(String, String, bool)> {
    let is_indirect = line.contains("// indirect");
    let line = line.split("//").next().unwrap_or(line).trim();
    let (path, version) = parse_module_version(line)?;
    Some((path, version, is_indirect))
}

/// Parse "module/path version" into (path, version).
fn parse_module_version(s: &str) -> Option<(String, String)> {
    let mut parts = s.split_whitespace();
    let path = parts.next()?;
    let version = parts.next().unwrap_or("");
    if path.is_empty() || version.is_empty() {
        return None;
    }
    Some((path.to_string(), version.to_string()))
}

/// Parse a replace directive line.
/// Formats:
/// - "old/path v1.0.0 => new/path v2.0.0"
/// - "old/path => new/path v2.0.0"
/// - "old/path => ./local/path"
fn parse_replace_entry(line: &str) -> Option<(String, String, String, String)> {
    let line = line.split("//").next().unwrap_or(line).trim();
    let parts: Vec<&str> = line.splitn(2, "=>").collect();
    if parts.len() != 2 {
        return None;
    }

    let left = parts[0].trim();
    let right = parts[1].trim();

    let mut left_parts = left.split_whitespace();
    let old_path = left_parts.next()?.to_string();
    let old_ver = left_parts.next().unwrap_or("").to_string();

    let mut right_parts = right.split_whitespace();
    let new_path = right_parts.next()?.to_string();
    let new_ver = right_parts.next().unwrap_or("").to_string();

    Some((old_path, old_ver, new_path, new_ver))
}

#[cfg(test)]
#[path = "../../tests/unit/ecosystems/go.rs"]
mod unit_tests;
