//! Haskell ecosystem parser — Hackage dependencies from *.cabal, package.yaml,
//! stack.yaml, cabal.project.freeze, and stack.yaml.lock.
//!
//! Handles:
//! - Manifest: `*.cabal` (build-depends), `package.yaml` (hpack YAML), `stack.yaml` (extra-deps)
//! - Lock file: `cabal.project.freeze` (constraints), `stack.yaml.lock` (YAML packages)

use std::sync::LazyLock;

use regex::Regex;

use crate::error::DepParseError;
use crate::payload::{HashKind, SourceKind};
use crate::types::{
    DepKind, DependencyEvidenceKind, Ecosystem, PackageId, PackageSource, Provenance,
    PublishedPackage, ResolutionKind, ResolvedEdge,
};

use super::EcosystemParser;

/// Maximum continuation lines in cabal build-depends to prevent runaway parsing.
const MAX_CONTINUATION_LINES: usize = 10_000;

/// Matches `name:` field in a .cabal file (first occurrence).
static CABAL_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?mi)^name:\s*(.+)$").expect("cabal name regex must compile"));

/// Matches a build-depends section header.
static BUILD_DEPENDS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?mi)^\s*build-depends:\s*(.*)$").expect("build-depends regex must compile")
});

/// Matches a package spec in cabal format: `package-name >=1.0 && <2.0` or just `package-name`.
static CABAL_PKG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*([a-zA-Z][\w'-]*(?:-[\w'-]+)*)(?:\s+(.+))?$")
        .expect("cabal pkg regex must compile")
});

pub struct HaskellParser;

impl EcosystemParser for HaskellParser {
    fn manifest_patterns(&self) -> &[&str] {
        &["*.cabal", "package.yaml", "stack.yaml"]
    }

    fn lock_patterns(&self) -> &[&str] {
        &["cabal.project.freeze", "stack.yaml.lock"]
    }

    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::Hackage
    }

    fn parse_manifest(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Vec<ResolvedEdge>, DepParseError> {
        if file_path.ends_with(".cabal") {
            parse_cabal_file(file_path, content)
        } else if file_path.ends_with("package.yaml") {
            parse_package_yaml(file_path, content)
        } else if file_path.ends_with("stack.yaml") {
            parse_stack_yaml(file_path, content)
        } else {
            Ok(Vec::new())
        }
    }

    fn parse_lock(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Option<Vec<ResolvedEdge>>, DepParseError> {
        if file_path.ends_with("cabal.project.freeze") {
            parse_cabal_freeze(file_path, content)
        } else if file_path.ends_with("stack.yaml.lock") {
            parse_stack_yaml_lock(file_path, content)
        } else {
            Ok(None)
        }
    }

    fn published_packages(&self, file_path: &str, content: &str) -> Vec<PublishedPackage> {
        if file_path.ends_with(".cabal")
            && let Some(cap) = CABAL_NAME_RE.captures(content)
        {
            let name = cap[1].trim().to_string();
            if !name.is_empty() {
                return vec![PublishedPackage {
                    name,
                    source_path: file_path.to_string(),
                    ecosystem: Ecosystem::Hackage,
                    source: PackageSource::ManifestName,
                    namespace: None,
                }];
            }
        }
        Vec::new()
    }
}

/// Parse a .cabal file's build-depends sections.
fn parse_cabal_file(file_path: &str, content: &str) -> Result<Vec<ResolvedEdge>, DepParseError> {
    let root = PackageId {
        ecosystem: Ecosystem::Hackage,
        name: String::new(),
        version: String::new(),
        namespace: None,
    };

    let mut edges = Vec::new();
    let mut in_build_depends = false;
    let mut dep_kind = DepKind::Runtime;
    let mut continuation_count = 0;
    let mut in_test_section = false;

    for line in content.lines() {
        let trimmed = line.trim();

        // Skip comments
        if trimmed.starts_with("--") {
            continue;
        }

        // Detect test-suite/benchmark sections
        let lower = trimmed.to_lowercase();
        if lower.starts_with("test-suite") || lower.starts_with("benchmark") {
            in_test_section = true;
            in_build_depends = false;
            continue;
        }

        // Detect library/executable sections (reset to runtime)
        if lower.starts_with("library") || lower.starts_with("executable") {
            in_test_section = false;
            in_build_depends = false;
            continue;
        }

        // Check for build-depends field
        if let Some(cap) = BUILD_DEPENDS_RE.captures(line) {
            in_build_depends = true;
            continuation_count = 0;
            dep_kind = if in_test_section {
                DepKind::Dev
            } else {
                DepKind::Runtime
            };

            // Parse deps on the same line as build-depends:
            let rest = cap[1].trim();
            if !rest.is_empty() {
                parse_cabal_dep_list(rest, &root, dep_kind, file_path, &mut edges);
            }
            continue;
        }

        // Continuation lines for build-depends (indented or starting with comma)
        if in_build_depends {
            if trimmed.is_empty() {
                in_build_depends = false;
                continue;
            }

            // Non-indented line that is a new field ends the section
            let indent = line.len() - line.trim_start().len();
            if indent == 0 && !trimmed.starts_with(',') {
                in_build_depends = false;
                continue;
            }

            continuation_count += 1;
            if continuation_count > MAX_CONTINUATION_LINES {
                return Err(DepParseError::Limit {
                    file_path: file_path.into(),
                    message: "Cabal continuation budget".into(),
                });
            }

            parse_cabal_dep_list(trimmed, &root, dep_kind, file_path, &mut edges);
        }
    }

    Ok(edges)
}

/// Parse a comma-separated list of cabal dependency specs.
fn parse_cabal_dep_list(
    text: &str,
    root: &PackageId,
    dep_kind: DepKind,
    file_path: &str,
    edges: &mut Vec<ResolvedEdge>,
) {
    // Split on commas and parse each spec
    for spec in text.split(',') {
        let spec = spec.trim().trim_start_matches(',');
        if spec.is_empty() {
            continue;
        }

        if let Some(cap) = CABAL_PKG_RE.captures(spec) {
            let name = cap[1].to_string();
            // Skip common base libraries
            if name == "base" {
                continue;
            }
            let version = cap
                .get(2)
                .map_or(String::new(), |m| m.as_str().trim().to_string());

            edges.push(ResolvedEdge {
                from: root.clone(),
                to: PackageId {
                    ecosystem: Ecosystem::Hackage,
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

/// Parse package.yaml (hpack format) — YAML with dependencies lists.
fn parse_package_yaml(file_path: &str, content: &str) -> Result<Vec<ResolvedEdge>, DepParseError> {
    let data: serde_yml::Value =
        serde_yml::from_str(content).map_err(|e| DepParseError::ParseFailure {
            file_path: file_path.to_string(),
            message: format!("package.yaml parse error: {e}"),
        })?;

    let root = PackageId {
        ecosystem: Ecosystem::Hackage,
        name: String::new(),
        version: String::new(),
        namespace: None,
    };

    let mut edges = Vec::new();

    // Top-level dependencies (Runtime)
    if let Some(deps) = data.get("dependencies").and_then(|v| v.as_sequence()) {
        extract_hpack_deps(deps, &root, DepKind::Runtime, file_path, &mut edges);
    }

    // Test dependencies
    if let Some(tests) = data.get("tests").and_then(|v| v.as_mapping()) {
        for (_name, test_conf) in tests {
            if let Some(deps) = test_conf.get("dependencies").and_then(|v| v.as_sequence()) {
                extract_hpack_deps(deps, &root, DepKind::Dev, file_path, &mut edges);
            }
        }
    }

    Ok(edges)
}

/// Extract hpack-style dependencies from a YAML sequence.
/// Each entry is either a string "package-name" or a map with "name" key.
fn extract_hpack_deps(
    deps: &serde_yml::Sequence,
    root: &PackageId,
    dep_kind: DepKind,
    file_path: &str,
    edges: &mut Vec<ResolvedEdge>,
) {
    for dep in deps {
        let (name, version) = match dep {
            serde_yml::Value::String(s) => parse_hpack_dep_string(s),
            serde_yml::Value::Mapping(m) => {
                // Map with "name" key or single-key map
                if let Some(name_val) = m.get(serde_yml::Value::String("name".to_string())) {
                    let name = name_val.as_str().unwrap_or("").to_string();
                    let version = m
                        .get(serde_yml::Value::String("version".to_string()))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    (name, version)
                } else {
                    continue;
                }
            }
            _ => continue,
        };

        if name.is_empty() || name == "base" {
            continue;
        }

        edges.push(ResolvedEdge {
            from: root.clone(),
            to: PackageId {
                ecosystem: Ecosystem::Hackage,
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

/// Parse hpack dependency string: "package-name" or "package-name >= 1.0"
fn parse_hpack_dep_string(s: &str) -> (String, String) {
    // Split on first space, operator, or version indicator
    let s = s.trim();
    if let Some(pos) = s.find(['>', '<', '=', '^']) {
        let name = s[..pos].trim().to_string();
        let version = s[pos..].trim().to_string();
        (name, version)
    } else {
        (s.to_string(), String::new())
    }
}

/// Parse stack.yaml — extract extra-deps list.
fn parse_stack_yaml(file_path: &str, content: &str) -> Result<Vec<ResolvedEdge>, DepParseError> {
    let data: serde_yml::Value =
        serde_yml::from_str(content).map_err(|e| DepParseError::ParseFailure {
            file_path: file_path.to_string(),
            message: format!("stack.yaml parse error: {e}"),
        })?;

    let root = PackageId {
        ecosystem: Ecosystem::Hackage,
        name: String::new(),
        version: String::new(),
        namespace: None,
    };

    let mut edges = Vec::new();

    if let Some(extra_deps) = data.get("extra-deps").and_then(|v| v.as_sequence()) {
        for dep in extra_deps {
            match dep {
                serde_yml::Value::String(s) => {
                    // Format: "package-version" (e.g., "aeson-2.1.2.1")
                    if let Some((name, version)) = split_stack_dep(s) {
                        edges.push(ResolvedEdge {
                            from: root.clone(),
                            to: PackageId {
                                ecosystem: Ecosystem::Hackage,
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
                serde_yml::Value::Mapping(m) => {
                    // Git reference: {git: "url", commit: "hash"}
                    if let Some(git_url) = m
                        .get(serde_yml::Value::String("git".to_string()))
                        .and_then(|v| v.as_str())
                    {
                        let name = git_url.rsplit('/').next().unwrap_or("").to_string();
                        let name = name.strip_suffix(".git").unwrap_or(&name).to_string();
                        let version = m
                            .get(serde_yml::Value::String("commit".to_string()))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();

                        if !name.is_empty() {
                            edges.push(ResolvedEdge {
                                from: root.clone(),
                                to: PackageId {
                                    ecosystem: Ecosystem::Hackage,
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
                }
                _ => {}
            }
        }
    }

    Ok(edges)
}

/// Split a stack extra-dep string into (name, version).
/// Format: "package-name-1.2.3" — split on last `-` before version digits.
fn split_stack_dep(s: &str) -> Option<(String, String)> {
    let s = s.trim();
    // Handle @sha256 suffix
    let s = s.split('@').next().unwrap_or(s);

    // Find the last `-` that is followed by a digit
    let mut split_pos = None;
    for (i, _) in s.match_indices('-') {
        if s[i + 1..].starts_with(|c: char| c.is_ascii_digit()) {
            split_pos = Some(i);
        }
    }

    if let Some(pos) = split_pos {
        let name = s[..pos].to_string();
        let version = s[pos + 1..].to_string();
        if !name.is_empty() {
            return Some((name, version));
        }
    }
    None
}

/// Parse cabal.project.freeze — line-based constraints format.
fn parse_cabal_freeze(
    file_path: &str,
    content: &str,
) -> Result<Option<Vec<ResolvedEdge>>, DepParseError> {
    let root = PackageId {
        ecosystem: Ecosystem::Hackage,
        name: String::new(),
        version: String::new(),
        namespace: None,
    };

    let mut edges = Vec::new();

    for line in content.lines() {
        let trimmed = line.trim();

        // Skip empty lines and the `constraints:` header
        if trimmed.is_empty() || trimmed == "constraints:" {
            continue;
        }

        // Skip comment lines
        if trimmed.starts_with("--") {
            continue;
        }

        // Each constraint line looks like: "any.package-name ==1.2.3,"
        // or "package-name ==1.2.3,"
        // Remove leading comma and trailing comma
        let spec = trimmed.trim_start_matches(',').trim().trim_end_matches(',');

        // Parse `any.package-name ==version` or `package-name ==version`
        if let Some((name, version)) = parse_freeze_constraint(spec) {
            if name == "base" {
                continue;
            }
            edges.push(ResolvedEdge {
                from: root.clone(),
                to: PackageId {
                    ecosystem: Ecosystem::Hackage,
                    name,
                    version,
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

    if edges.is_empty() {
        Ok(None)
    } else {
        Ok(Some(edges))
    }
}

/// Parse a single freeze constraint like "any.aeson ==2.1.2.1" or "aeson ==2.1.2.1".
fn parse_freeze_constraint(spec: &str) -> Option<(String, String)> {
    let spec = spec.trim();
    if spec.is_empty() {
        return None;
    }

    // Split on " ==" to get name and version
    if let Some(eq_pos) = spec.find(" ==") {
        let name_part = spec[..eq_pos].trim();
        let version = spec[eq_pos + 3..].trim().trim_end_matches(',').to_string();

        // Strip `any.` prefix
        let name = name_part
            .strip_prefix("any.")
            .unwrap_or(name_part)
            .to_string();

        if !name.is_empty() && !version.is_empty() {
            return Some((name, version));
        }
    }

    None
}

/// Parse stack.yaml.lock — YAML with packages list.
fn parse_stack_yaml_lock(
    file_path: &str,
    content: &str,
) -> Result<Option<Vec<ResolvedEdge>>, DepParseError> {
    let data: serde_yml::Value =
        serde_yml::from_str(content).map_err(|e| DepParseError::ParseFailure {
            file_path: file_path.to_string(),
            message: format!("stack.yaml.lock parse error: {e}"),
        })?;

    let root = PackageId {
        ecosystem: Ecosystem::Hackage,
        name: String::new(),
        version: String::new(),
        namespace: None,
    };

    let packages = match data.get("packages").and_then(|v| v.as_sequence()) {
        Some(p) => p,
        None => return Ok(None),
    };

    let mut edges = Vec::new();

    for pkg in packages {
        let completed = match pkg.get("completed") {
            Some(c) => c,
            None => continue,
        };

        // Hackage format: "package-version@sha256:hash,size", the hash of the cabal file revision
        if let Some(hackage) = completed.get("hackage").and_then(|v| v.as_str()) {
            let (pkg_version, cabal_file) = match hackage.split_once('@') {
                Some((p, hash)) => (p, Some(hash)),
                None => (hackage, None),
            };
            let mut hashes: Vec<_> = cabal_file
                .map(|h| (HashKind::StackCabalFile, h.to_string()))
                .into_iter()
                .collect();
            if let Some(tree) = completed
                .get("pantry-tree")
                .and_then(|t| t.get("sha256"))
                .and_then(|v| v.as_str())
            {
                hashes.push((HashKind::StackPantryTree, tree.to_string()));
            }
            if let Some((name, version)) = split_stack_dep(pkg_version) {
                edges.push(ResolvedEdge {
                    from: root.clone(),
                    to: PackageId {
                        ecosystem: Ecosystem::Hackage,
                        name,
                        version,
                        namespace: None,
                    },
                    dep_kind: DepKind::Runtime,
                    resolution_kind: ResolutionKind::Pinned,
                    source_path: file_path.to_string(),
                    evidence_kind: DependencyEvidenceKind::LockfileResolved,
                    is_direct: None,
                    provenance: Provenance {
                        source_kind: Some(SourceKind::Registry),
                        hashes,
                        ..Provenance::default()
                    },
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
#[path = "../../tests/unit/ecosystems/haskell.rs"]
mod unit_tests;
