//! Swift ecosystem parser — Swift Package Manager dependencies from Package.swift and Package.resolved.
//!
//! Handles:
//! - Manifest: `Package.swift` (regex-based extraction of .package(...) declarations)
//! - Lock file: `Package.resolved` (JSON v2/v3; v1 returns UnsupportedFormatVersion)

use std::sync::LazyLock;

use regex::Regex;

use crate::error::DepParseError;
use crate::payload::{ReferenceKind, SourceKind, is_commit};
use crate::sanitize;
use crate::types::{
    DepKind, DependencyEvidenceKind, Ecosystem, PackageId, PackageSource, Provenance,
    PublishedPackage, ResolutionKind, ResolvedEdge,
};

use super::EcosystemParser;

/// Matches `.package(url: "https://github.com/org/repo.git", from: "1.0.0")`
/// and variants like `.upToNextMajor(from: "...")`, `exact: "..."`, `.branch("...")`, etc.
static PACKAGE_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"\.package\s*\(\s*url:\s*"([^"]+)"[^)]*?(?:from:\s*"([^"]+)"|exact:\s*"([^"]+)"|\.upToNextMajor\s*\(\s*from:\s*"([^"]+)"\s*\)|\.upToNextMinor\s*\(\s*from:\s*"([^"]+)"\s*\)|"([^"]+)")"#,
    )
    .expect("swift package url regex must compile")
});

/// Matches `let package = Package(name: "PackageName", ...)`
static PACKAGE_NAME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"Package\s*\(\s*name:\s*"([^"]+)""#)
        .expect("swift package name regex must compile")
});

pub struct SwiftParser;

impl EcosystemParser for SwiftParser {
    fn manifest_patterns(&self) -> &[&str] {
        &["Package.swift"]
    }

    fn lock_patterns(&self) -> &[&str] {
        &["Package.resolved"]
    }

    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::Swift
    }

    fn parse_manifest(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Vec<ResolvedEdge>, DepParseError> {
        let root = PackageId {
            ecosystem: Ecosystem::Swift,
            name: String::new(),
            version: String::new(),
            namespace: None,
        };

        let mut edges = Vec::new();

        for cap in PACKAGE_URL_RE.captures_iter(content) {
            let url = &cap[1];
            let name = extract_package_name_from_url(url);

            // Version comes from whichever capture group matched
            let version = cap
                .get(2)
                .or_else(|| cap.get(3))
                .or_else(|| cap.get(4))
                .or_else(|| cap.get(5))
                .or_else(|| cap.get(6))
                .map(|m| m.as_str().to_string())
                .unwrap_or_default();

            edges.push(ResolvedEdge {
                from: root.clone(),
                to: PackageId {
                    ecosystem: Ecosystem::Swift,
                    name,
                    version,
                    namespace: None,
                },
                dep_kind: DepKind::Runtime,
                resolution_kind: ResolutionKind::Declared,
                source_path: file_path.to_string(),
                evidence_kind: DependencyEvidenceKind::ManifestDeclared,
                is_direct: None,
                provenance: Default::default(),
                context: None,
            });
        }

        Ok(edges)
    }

    fn parse_lock(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Option<Vec<ResolvedEdge>>, DepParseError> {
        parse_package_resolved(file_path, content)
    }

    fn published_packages(&self, _file_path: &str, content: &str) -> Vec<PublishedPackage> {
        if let Some(cap) = PACKAGE_NAME_RE.captures(content) {
            let name = cap[1].to_string();
            if !name.is_empty() {
                return vec![PublishedPackage {
                    name,
                    source_path: _file_path.to_string(),
                    ecosystem: Ecosystem::Swift,
                    source: PackageSource::ManifestName,
                    namespace: None,
                }];
            }
        }
        Vec::new()
    }
}

/// Extract package name from a git URL by taking the last path component and stripping .git.
fn extract_package_name_from_url(url: &str) -> String {
    let path = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .or_else(|| url.strip_prefix("git@"))
        .unwrap_or(url);

    let last_segment = path.rsplit('/').next().unwrap_or(path);
    last_segment
        .strip_suffix(".git")
        .unwrap_or(last_segment)
        .to_string()
}

/// Parse Package.resolved (JSON). Supports v2 and v3 (v1 returns UnsupportedFormatVersion).
fn parse_package_resolved(
    file_path: &str,
    content: &str,
) -> Result<Option<Vec<ResolvedEdge>>, DepParseError> {
    let data: serde_json::Value =
        serde_json::from_str(content).map_err(|e| DepParseError::ParseFailure {
            file_path: file_path.to_string(),
            message: e.to_string(),
        })?;

    let version = data.get("version").and_then(|v| v.as_u64()).unwrap_or(0);

    if version == 1 {
        return Err(DepParseError::UnsupportedFormatVersion {
            format: "Package.resolved".to_string(),
            version: "1".to_string(),
            file_path: file_path.to_string(),
        });
    }

    if version != 2 && version != 3 {
        return Err(DepParseError::UnsupportedFormatVersion {
            format: "Package.resolved".to_string(),
            version: version.to_string(),
            file_path: file_path.to_string(),
        });
    }

    let root = PackageId {
        ecosystem: Ecosystem::Swift,
        name: String::new(),
        version: String::new(),
        namespace: None,
    };

    let pins = match data.get("pins").and_then(|v| v.as_array()) {
        Some(p) => p,
        None => return Ok(Some(Vec::new())),
    };

    let mut edges = Vec::new();

    for pin in pins {
        let identity = pin
            .get("identity")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        if identity.is_empty() {
            continue;
        }

        let pin_version = pin
            .get("state")
            .and_then(|s| s.get("version"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        edges.push(ResolvedEdge {
            from: root.clone(),
            to: PackageId {
                ecosystem: Ecosystem::Swift,
                name: identity,
                version: pin_version,
                namespace: None,
            },
            dep_kind: DepKind::Runtime,
            resolution_kind: ResolutionKind::Pinned,
            source_path: file_path.to_string(),
            evidence_kind: DependencyEvidenceKind::LockfileResolved,
            is_direct: None,
            provenance: pin_source(pin).ok_or_else(|| DepParseError::InvalidValue {
                file_path: file_path.into(),
            })?,
            context: None,
        });
    }

    Ok(Some(edges))
}

/// A Package.resolved pin's `kind`: a remote repository at `state.revision` (for version and branch pins too), a local
/// repository, or a registry package.
fn pin_source(pin: &serde_json::Value) -> Option<Provenance> {
    let location = pin.get("location").and_then(|v| v.as_str());
    Some(match pin.get("kind").and_then(|v| v.as_str()) {
        Some("remoteSourceControl") => {
            let revision = pin
                .get("state")
                .and_then(|s| s.get("revision"))
                .and_then(|v| v.as_str());
            Provenance {
                source_kind: Some(SourceKind::Git),
                source: sanitize::optional_locator(location)?,
                reference_kind: Some(match revision {
                    Some(r) if is_commit(r) => ReferenceKind::Commit,
                    _ => ReferenceKind::Symbolic,
                }),
                reference: revision.map(Into::into),
                hashes: Vec::new(),
            }
        }
        Some("localSourceControl") => Provenance {
            source_kind: Some(SourceKind::Local),
            source: location.map(Into::into),
            reference_kind: Some(ReferenceKind::Location),
            ..Provenance::default()
        },
        Some("registry") => Provenance {
            source_kind: Some(SourceKind::Registry),
            ..Provenance::default()
        },
        _ => Provenance::default(),
    })
}

#[cfg(test)]
#[path = "../../tests/unit/ecosystems/swift.rs"]
mod unit_tests;
