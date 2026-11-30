//! Dart/Flutter ecosystem parser — Pub dependencies from pubspec.yaml and pubspec.lock.
//!
//! Handles:
//! - Manifest: `pubspec.yaml` (YAML with dependencies/dev_dependencies maps)
//! - Lock file: `pubspec.lock` (YAML with packages map)

use crate::error::DepParseError;
use crate::payload::{HashKind, ReferenceKind, SourceKind, is_commit};
use crate::sanitize;
use crate::types::{
    DepKind, DependencyEvidenceKind, Ecosystem, PackageId, PackageSource, Provenance,
    PublishedPackage, ResolutionKind, ResolvedEdge,
};

use super::EcosystemParser;

pub struct DartParser;

impl EcosystemParser for DartParser {
    fn manifest_patterns(&self) -> &[&str] {
        &["pubspec.yaml"]
    }

    fn lock_patterns(&self) -> &[&str] {
        &["pubspec.lock"]
    }

    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::Pub
    }

    fn parse_manifest(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Vec<ResolvedEdge>, DepParseError> {
        let data: serde_yml::Value =
            serde_yml::from_str(content).map_err(|e| DepParseError::ParseFailure {
                file_path: file_path.to_string(),
                message: format!("pubspec.yaml parse error: {e}"),
            })?;

        let root_name = data
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let root = PackageId {
            ecosystem: Ecosystem::Pub,
            name: root_name,
            version: String::new(),
            namespace: None,
        };

        let mut edges = Vec::new();

        let sections: &[(&str, DepKind)] = &[
            ("dependencies", DepKind::Runtime),
            ("dev_dependencies", DepKind::Dev),
        ];

        for &(section, dep_kind) in sections {
            if let Some(deps) = data.get(section).and_then(|v| v.as_mapping()) {
                for (key, value) in deps {
                    let name = match key.as_str() {
                        Some(n) => n.to_string(),
                        None => continue,
                    };

                    // Skip flutter SDK deps
                    if name == "flutter"
                        || name == "flutter_test"
                        || name == "flutter_localizations"
                    {
                        continue;
                    }

                    // Version can be: a string ("^1.0.0"), a map with "version" key, or null (path/git dep)
                    let version = match value {
                        serde_yml::Value::String(s) => s.clone(),
                        serde_yml::Value::Mapping(m) => m
                            .get(serde_yml::Value::String("version".to_string()))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        _ => String::new(),
                    };

                    edges.push(ResolvedEdge {
                        from: root.clone(),
                        to: PackageId {
                            ecosystem: Ecosystem::Pub,
                            name,
                            version,
                            namespace: None,
                        },
                        dep_kind,
                        resolution_kind: ResolutionKind::Declared,
                        source_path: file_path.to_string(),
                        evidence_kind: DependencyEvidenceKind::ManifestDeclared,
                        is_direct: None,
                        provenance: Default::default(),
                        context: None,
                    });
                }
            }
        }

        Ok(edges)
    }

    fn parse_lock(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Option<Vec<ResolvedEdge>>, DepParseError> {
        let data: serde_yml::Value =
            serde_yml::from_str(content).map_err(|e| DepParseError::ParseFailure {
                file_path: file_path.to_string(),
                message: format!("pubspec.lock parse error: {e}"),
            })?;

        let packages = match data.get("packages").and_then(|v| v.as_mapping()) {
            Some(p) => p,
            None => return Ok(Some(Vec::new())),
        };

        let root = PackageId {
            ecosystem: Ecosystem::Pub,
            name: String::new(),
            version: String::new(),
            namespace: None,
        };

        let mut edges = Vec::new();

        for (key, value) in packages {
            let pkg_name = match key.as_str() {
                Some(n) => n.to_string(),
                None => continue,
            };

            let pkg_version = value
                .get("version")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            let dependency_type = value
                .get("dependency")
                .and_then(|v| v.as_str())
                .unwrap_or("");

            let dep_kind = match dependency_type {
                "direct dev" => DepKind::Dev,
                _ => DepKind::Runtime,
            };
            // `direct main` and `direct dev` are the root package's own dependencies. pub writes `direct overridden` only
            // for a package that is in `dependency_overrides` and neither of those sections, so it is not one.
            let is_direct = match dependency_type {
                "direct main" | "direct dev" => Some(true),
                "transitive" | "direct overridden" => Some(false),
                _ => None,
            };

            edges.push(ResolvedEdge {
                from: root.clone(),
                to: PackageId {
                    ecosystem: Ecosystem::Pub,
                    name: pkg_name,
                    version: pkg_version,
                    namespace: None,
                },
                dep_kind,
                resolution_kind: ResolutionKind::Pinned,
                source_path: file_path.to_string(),
                evidence_kind: DependencyEvidenceKind::LockfileResolved,
                is_direct,
                provenance: lock_source(value).ok_or_else(|| DepParseError::InvalidValue {
                    file_path: file_path.into(),
                })?,
                context: None,
            });
        }

        Ok(Some(edges))
    }

    fn published_packages(&self, file_path: &str, content: &str) -> Vec<PublishedPackage> {
        let data: serde_yml::Value = match serde_yml::from_str(content) {
            Ok(v) => v,
            Err(_) => return Vec::new(),
        };

        let name = match data.get("name").and_then(|v| v.as_str()) {
            Some(n) if !n.is_empty() => n.to_string(),
            _ => return Vec::new(),
        };

        vec![PublishedPackage {
            name,
            source_path: file_path.to_string(),
            ecosystem: Ecosystem::Pub,
            source: PackageSource::ManifestName,
            namespace: None,
        }]
    }
}

/// A pubspec.lock package's `source`: `hosted` registries and `git` repositories name their URL in `description`,
/// `path` packages their directory; SDK packages state no source. `description.sha256` is the hosted archive's hash.
fn lock_source(package: &serde_yml::Value) -> Option<Provenance> {
    let description = |name: &str| package.get("description")?.get(name)?.as_str();
    let mut p = match package.get("source").and_then(|v| v.as_str()) {
        Some("hosted") => Provenance {
            source_kind: Some(SourceKind::Registry),
            source: sanitize::optional_locator(description("url"))?,
            ..Provenance::default()
        },
        Some("git") => {
            let commit = description("resolved-ref");
            Provenance {
                source_kind: Some(SourceKind::Git),
                source: sanitize::optional_locator(description("url"))?,
                reference_kind: Some(match commit {
                    Some(c) if is_commit(c) => ReferenceKind::Commit,
                    _ => ReferenceKind::Symbolic,
                }),
                reference: commit.map(Into::into),
                hashes: Vec::new(),
            }
        }
        Some("path") => Provenance {
            source_kind: Some(SourceKind::Local),
            source: description("path").map(Into::into),
            reference_kind: Some(ReferenceKind::Location),
            ..Provenance::default()
        },
        _ => Provenance::default(),
    };
    if let Some(sha256) = description("sha256") {
        p.hashes.push((HashKind::PubArchive, sha256.into()));
    }
    Some(p)
}

#[cfg(test)]
#[path = "../../tests/unit/ecosystems/dart.rs"]
mod unit_tests;
