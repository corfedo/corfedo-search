//! C++ ecosystem parser — Vcpkg and Conan dependencies.
//!
//! Handles:
//! - Manifest: `vcpkg.json` (JSON), `conanfile.txt` (section-based), `conanfile.py` (regex)
//! - Lock file: `vcpkg.json` overrides (pinned), `conan.lock` (JSON graph)

use std::sync::LazyLock;

use regex::Regex;

use crate::error::DepParseError;
use crate::types::{
    DepKind, DependencyEvidenceKind, Ecosystem, PackageId, PackageSource, PublishedPackage,
    ResolutionKind, ResolvedEdge,
};

use super::EcosystemParser;

/// Matches `self.requires("package/version")` in conanfile.py
static CONAN_REQUIRES_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"self\.requires\(\s*"([^"]+)"\s*\)"#).expect("conan requires regex must compile")
});

/// Matches `self.build_requires("package/version")` in conanfile.py
static CONAN_BUILD_REQUIRES_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"self\.(?:build_requires|tool_requires)\(\s*"([^"]+)"\s*\)"#)
        .expect("conan build_requires regex must compile")
});

/// Matches `name = "package-name"` attribute in conanfile.py for published_packages
static CONAN_NAME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)^\s*name\s*=\s*"([^"]+)""#).expect("conan name regex must compile")
});

pub struct CppParser;

impl EcosystemParser for CppParser {
    fn manifest_patterns(&self) -> &[&str] {
        &["vcpkg.json", "conanfile.txt", "conanfile.py"]
    }

    fn lock_patterns(&self) -> &[&str] {
        &["conan.lock"]
    }

    fn ecosystem(&self) -> Ecosystem {
        // Default -- but actual ecosystem is determined per-file
        Ecosystem::Vcpkg
    }

    fn parse_manifest(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Vec<ResolvedEdge>, DepParseError> {
        if file_path.ends_with("vcpkg.json") {
            parse_vcpkg_json(file_path, content)
        } else if file_path.ends_with("conanfile.txt") {
            parse_conanfile_txt(file_path, content)
        } else if file_path.ends_with("conanfile.py") {
            parse_conanfile_py(file_path, content)
        } else {
            Ok(Vec::new())
        }
    }

    fn parse_lock(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Option<Vec<ResolvedEdge>>, DepParseError> {
        if file_path.ends_with("vcpkg-configuration.json") {
            // vcpkg-configuration.json is not a lock file per se.
            // The real pinning is via vcpkg.json "overrides" array.
            // Return None since there's no separate lock format for vcpkg.
            Ok(None)
        } else if file_path.ends_with("conan.lock") {
            parse_conan_lock(file_path, content)
        } else {
            Ok(None)
        }
    }

    fn published_packages(&self, file_path: &str, content: &str) -> Vec<PublishedPackage> {
        if file_path.ends_with("vcpkg.json") {
            // vcpkg.json "name" field
            if let Ok(data) = serde_json::from_str::<serde_json::Value>(content)
                && let Some(name) = data.get("name").and_then(|v| v.as_str())
                && !name.is_empty()
            {
                return vec![PublishedPackage {
                    name: name.to_string(),
                    source_path: file_path.to_string(),
                    ecosystem: Ecosystem::Vcpkg,
                    source: PackageSource::ManifestName,
                    namespace: None,
                }];
            }
        } else if file_path.ends_with("conanfile.py")
            && let Some(cap) = CONAN_NAME_RE.captures(content)
        {
            let name = cap[1].to_string();
            if !name.is_empty() {
                return vec![PublishedPackage {
                    name,
                    source_path: file_path.to_string(),
                    ecosystem: Ecosystem::Conan,
                    source: PackageSource::ManifestName,
                    namespace: None,
                }];
            }
        }
        Vec::new()
    }
}

/// Parse vcpkg.json manifest.
fn parse_vcpkg_json(file_path: &str, content: &str) -> Result<Vec<ResolvedEdge>, DepParseError> {
    let data: serde_json::Value =
        serde_json::from_str(content).map_err(|e| DepParseError::ParseFailure {
            file_path: file_path.to_string(),
            message: format!("vcpkg.json parse error: {e}"),
        })?;

    let root = PackageId {
        ecosystem: Ecosystem::Vcpkg,
        name: String::new(),
        version: String::new(),
        namespace: None,
    };

    let mut edges = Vec::new();

    // Parse "dependencies" array
    if let Some(deps) = data.get("dependencies").and_then(|v| v.as_array()) {
        for dep in deps {
            let (name, version) = match dep {
                serde_json::Value::String(s) => {
                    // Strip feature list: "pkg[feature1,feature2]" -> "pkg"
                    let base = s.split('[').next().unwrap_or(s);
                    (base.to_string(), String::new())
                }
                serde_json::Value::Object(obj) => {
                    let name = obj
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    // Strip feature list from name
                    let name = name.split('[').next().unwrap_or(&name).to_string();
                    let version = obj
                        .get("version>=")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    (name, version)
                }
                _ => continue,
            };

            if name.is_empty() {
                continue;
            }

            edges.push(ResolvedEdge {
                from: root.clone(),
                to: PackageId {
                    ecosystem: Ecosystem::Vcpkg,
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
    }

    // Parse "overrides" array (pinned versions)
    if let Some(overrides) = data.get("overrides").and_then(|v| v.as_array()) {
        for ov in overrides {
            if let Some(obj) = ov.as_object() {
                let name = obj
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let version = obj
                    .get("version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();

                if !name.is_empty() && !version.is_empty() {
                    edges.push(ResolvedEdge {
                        from: root.clone(),
                        to: PackageId {
                            ecosystem: Ecosystem::Vcpkg,
                            name,
                            version,
                            namespace: None,
                        },
                        dep_kind: DepKind::Runtime,
                        resolution_kind: ResolutionKind::Pinned,
                        source_path: file_path.to_string(),
                        evidence_kind: DependencyEvidenceKind::ManifestDeclared,
                        is_direct: None,
                        provenance: Default::default(),
                        context: None,
                    });
                }
            }
        }
    }

    Ok(edges)
}

/// Parse conanfile.txt section-based format.
fn parse_conanfile_txt(file_path: &str, content: &str) -> Result<Vec<ResolvedEdge>, DepParseError> {
    let root = PackageId {
        ecosystem: Ecosystem::Conan,
        name: String::new(),
        version: String::new(),
        namespace: None,
    };

    let mut edges = Vec::new();
    let mut current_section = "";

    for line in content.lines() {
        let trimmed = line.trim();

        // Skip empty lines and comments
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        // Section headers: [requires], [build_requires], [tool_requires]
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            current_section = trimmed.trim_start_matches('[').trim_end_matches(']');
            continue;
        }

        let dep_kind = match current_section {
            "requires" => DepKind::Runtime,
            "build_requires" | "tool_requires" => DepKind::Build,
            _ => continue,
        };

        // Format: "package/version" or "package/version@user/channel"
        if let Some((name, version)) = parse_conan_ref(trimmed) {
            edges.push(ResolvedEdge {
                from: root.clone(),
                to: PackageId {
                    ecosystem: Ecosystem::Conan,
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

    Ok(edges)
}

/// Parse conanfile.py with regex for self.requires/self.build_requires calls.
fn parse_conanfile_py(file_path: &str, content: &str) -> Result<Vec<ResolvedEdge>, DepParseError> {
    let root = PackageId {
        ecosystem: Ecosystem::Conan,
        name: String::new(),
        version: String::new(),
        namespace: None,
    };

    let mut edges = Vec::new();

    // self.requires("package/version")
    for cap in CONAN_REQUIRES_RE.captures_iter(content) {
        let ref_str = &cap[1];
        if let Some((name, version)) = parse_conan_ref(ref_str) {
            edges.push(ResolvedEdge {
                from: root.clone(),
                to: PackageId {
                    ecosystem: Ecosystem::Conan,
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
    }

    // self.build_requires("package/version") and self.tool_requires("package/version")
    for cap in CONAN_BUILD_REQUIRES_RE.captures_iter(content) {
        let ref_str = &cap[1];
        if let Some((name, version)) = parse_conan_ref(ref_str) {
            edges.push(ResolvedEdge {
                from: root.clone(),
                to: PackageId {
                    ecosystem: Ecosystem::Conan,
                    name,
                    version,
                    namespace: None,
                },
                dep_kind: DepKind::Build,
                resolution_kind: ResolutionKind::Declared,
                source_path: file_path.to_string(),
                evidence_kind: DependencyEvidenceKind::ManifestDeclared,
                is_direct: None,
                provenance: Default::default(),
                context: None,
            });
        }
    }

    Ok(edges)
}

/// Parse a Conan reference string "package/version" or "package/version@user/channel".
fn parse_conan_ref(s: &str) -> Option<(String, String)> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }

    // Strip @user/channel suffix
    let without_channel = s.split('@').next().unwrap_or(s);

    // Split on first '/' to get name and version
    if let Some(slash_pos) = without_channel.find('/') {
        let name = without_channel[..slash_pos].to_string();
        let version = without_channel[slash_pos + 1..].to_string();
        if !name.is_empty() {
            return Some((name, version));
        }
    }

    None
}

/// Parse conan.lock JSON format.
fn parse_conan_lock(
    file_path: &str,
    content: &str,
) -> Result<Option<Vec<ResolvedEdge>>, DepParseError> {
    let data: serde_json::Value =
        serde_json::from_str(content).map_err(|e| DepParseError::ParseFailure {
            file_path: file_path.to_string(),
            message: format!("conan.lock parse error: {e}"),
        })?;

    // Check version field
    let version = data
        .get("version")
        .and_then(|v| v.as_str())
        .unwrap_or("0.5");

    if version != "0.5" {
        return Err(DepParseError::UnsupportedFormatVersion {
            format: "conan.lock".to_string(),
            version: version.to_string(),
            file_path: file_path.to_string(),
        });
    }

    let root = PackageId {
        ecosystem: Ecosystem::Conan,
        name: String::new(),
        version: String::new(),
        namespace: None,
    };

    let mut edges = Vec::new();

    // conan.lock format has "requires" list at top level (Conan 2.x format)
    if let Some(requires) = data.get("requires").and_then(|v| v.as_array()) {
        for req in requires {
            if let Some(ref_str) = req.as_str() {
                // Format: "package/version#revision" or "package/version"
                let without_rev = ref_str.split('#').next().unwrap_or(ref_str);
                if let Some((name, ver)) = parse_conan_ref(without_rev) {
                    edges.push(ResolvedEdge {
                        from: root.clone(),
                        to: PackageId {
                            ecosystem: Ecosystem::Conan,
                            name,
                            version: ver,
                            namespace: None,
                        },
                        dep_kind: DepKind::Runtime,
                        resolution_kind: ResolutionKind::Pinned,
                        source_path: file_path.to_string(),
                        evidence_kind: DependencyEvidenceKind::LockfileResolved,
                        is_direct: None,
                        provenance: Default::default(),
                        context: None,
                    });
                }
            }
        }
    }

    // Also handle Conan 1.x format: graph_lock.nodes
    if let Some(graph_lock) = data.get("graph_lock")
        && let Some(nodes) = graph_lock.get("nodes").and_then(|v| v.as_object())
    {
        for (_id, node) in nodes {
            if let Some(ref_str) = node.get("ref").and_then(|v| v.as_str())
                && let Some((name, ver)) = parse_conan_ref(ref_str)
            {
                edges.push(ResolvedEdge {
                    from: root.clone(),
                    to: PackageId {
                        ecosystem: Ecosystem::Conan,
                        name,
                        version: ver,
                        namespace: None,
                    },
                    dep_kind: DepKind::Runtime,
                    resolution_kind: ResolutionKind::Pinned,
                    source_path: file_path.to_string(),
                    evidence_kind: DependencyEvidenceKind::LockfileResolved,
                    is_direct: None,
                    provenance: Default::default(),
                    context: None,
                });
            }
        }
    }

    if edges.is_empty() {
        Ok(None)
    } else {
        Ok(Some(edges))
    }
}

#[cfg(test)]
#[path = "../../tests/unit/ecosystems/cpp.rs"]
mod unit_tests;
