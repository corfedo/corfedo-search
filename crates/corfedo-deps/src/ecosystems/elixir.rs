//! Elixir ecosystem parser — Hex dependencies from mix.exs and mix.lock.
//!
//! Handles:
//! - Manifest: `mix.exs` (regex-based extraction from `defp deps` blocks)
//! - Lock file: `mix.lock` (Elixir term literal format with regex parsing)

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use crate::checkout::{Checkout, join, parent};
use crate::payload::Resolution;

use crate::error::DepParseError;
use crate::payload::{HashKind, ReferenceKind, SourceKind, is_commit};
use crate::sanitize;
use crate::types::{
    DepKind, DependencyEvidenceKind, Ecosystem, PackageId, PackageSource, Provenance,
    PublishedPackage, ResolutionKind, ResolvedEdge,
};

use super::{EcosystemParser, Lockfile};

/// Maximum lines to process in mix.lock to prevent DoS on malformed files.
const MAX_LOCK_LINES: usize = 100_000;

/// Matches `{:dep_name, "version"}` or `{:dep_name, "version", opts}` in deps list.
/// Uses non-greedy quantifiers to limit backtracking.
static DEP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\{:(\w+)\s*,\s*"([^"]*?)""#).expect("elixir dep regex must compile")
});

/// Matches `only:` option to detect dev/test dependencies.
/// Covers `only: :dev`, `only: :test`, `only: [:dev, :test]`.
static ONLY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"only:\s*(?::(\w+)|\[([^\]]*)\])"#).expect("elixir only regex must compile")
});

/// Matches git dependency tuples: `{:dep_name, git: "url"}`, or `{:dep_name, github: "owner/repo"}`, which Mix reads as
/// that GitHub repository.
static GIT_DEP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\{:(\w+)\s*,\s*(?:git|github):\s*"([^"]*?)""#)
        .expect("elixir git dep regex must compile")
});

/// Matches tag/branch for git deps: `tag: "v1.0.0"` or `branch: "main"`
static GIT_REF_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:tag|branch):\s*"([^"]*?)""#).expect("elixir git ref regex must compile")
});

/// Matches a lock line's key and the start of its tuple: `"dep_name": {`.
static LOCK_ENTRY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^\s*"(\w+)":\s*\{"#).expect("elixir lock entry regex must compile")
});

/// Matches a dependency of a mix.lock `:hex` entry: `{:app, "requirement", [hex: :package, repo: "hexpm", optional: false]}`.
static LOCK_DEP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\{:(\w+),\s*(?:"([^"]*)"|nil),\s*\[([^\]]*)\]\}"#)
        .expect("elixir lock dependency regex must compile")
});

/// Matches the Hex package name option of a lock dependency: `hex: :package`.
static HEX_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"hex:\s*:(\w+)"#).expect("elixir hex name regex must compile"));

/// Matches project app name: `def project.*app: :name`
static APP_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"app:\s*:(\w+)"#).expect("elixir app name regex must compile"));

pub struct ElixirParser;

impl EcosystemParser for ElixirParser {
    fn manifest_patterns(&self) -> &[&str] {
        &["mix.exs"]
    }

    fn lock_patterns(&self) -> &[&str] {
        &["mix.lock"]
    }

    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::Hex
    }

    fn parse_manifest(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Vec<ResolvedEdge>, DepParseError> {
        let root = PackageId {
            ecosystem: Ecosystem::Hex,
            name: String::new(),
            version: String::new(),
            namespace: None,
        };

        let mut edges = Vec::new();

        // Process line by line to properly handle comments and detect dep context
        for line in content.lines() {
            let trimmed = line.trim();

            // Skip comments
            if trimmed.starts_with('#') {
                continue;
            }

            // Try to match hex dependencies: {:name, "version", opts}
            if let Some(cap) = DEP_RE.captures(line) {
                let name = cap[1].to_string();
                let version = cap[2].to_string();

                // Determine dep kind from `only:` option
                let dep_kind = determine_dep_kind(line);

                edges.push(ResolvedEdge {
                    from: root.clone(),
                    to: PackageId {
                        ecosystem: Ecosystem::Hex,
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
            } else if let Some(cap) = GIT_DEP_RE.captures(line) {
                // Git dependency: {:name, git: "url", tag: "v1.0"}
                let name = cap[1].to_string();
                let version = GIT_REF_RE
                    .captures(line)
                    .map(|c| c[1].to_string())
                    .unwrap_or_default();

                let dep_kind = determine_dep_kind(line);

                edges.push(ResolvedEdge {
                    from: root.clone(),
                    to: PackageId {
                        ecosystem: Ecosystem::Hex,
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

    fn parse_lock(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Option<Vec<ResolvedEdge>>, DepParseError> {
        let (edges, _) = lock_edges(file_path, content)?;
        Ok((!edges.is_empty()).then_some(edges))
    }

    fn parse_lockfile(
        &self,
        file_path: &str,
        content: &str,
        checkout: &dyn Checkout,
    ) -> Result<Lockfile, DepParseError> {
        let (edges, apps) = lock_edges(file_path, content)?;
        if edges.is_empty() {
            return Err(DepParseError::UnsupportedFormatVersion {
                format: file_path.into(),
                version: "unrecognized".into(),
                file_path: file_path.into(),
            });
        }
        let mut evidence = crate::convert::lockfile(file_path, edges)?;
        // Mix keys the lock by application name, and a dependency names the application it requires.
        let by_key: HashMap<&str, u32> = apps
            .entries
            .iter()
            .enumerate()
            .map(|(index, key)| (key.as_str(), index as u32))
            .collect();
        for (r, app) in evidence.requirements.iter_mut().zip(&apps.dependencies) {
            r.resolved_to = by_key.get(app.as_str()).copied();
            r.resolution = r.resolved_to.map(|_| Resolution::LockfileName);
        }
        // The project's dependencies are in the `mix.exs` beside the lock, which is code: what its declarations name is
        // direct, and the rest is not stated, because a dependency computed by a function call is not read.
        if let Some(manifest) = join(parent(file_path), "mix.exs")
            && let Some(content) = checkout.read(&manifest)
            && let Ok(declarations) = self.parse_manifest(&manifest, &content)
        {
            for declaration in declarations {
                if let Some(&index) = by_key.get(declaration.to.name.as_str()) {
                    evidence.packages[index as usize].is_direct = Some(true);
                }
            }
        }
        Ok(Lockfile {
            version: None,
            evidence,
        })
    }

    fn published_packages(&self, file_path: &str, content: &str) -> Vec<PublishedPackage> {
        if let Some(cap) = APP_NAME_RE.captures(content) {
            let name = cap[1].to_string();
            if !name.is_empty() {
                return vec![PublishedPackage {
                    name,
                    source_path: file_path.to_string(),
                    ecosystem: Ecosystem::Hex,
                    source: PackageSource::ManifestName,
                    namespace: None,
                }];
            }
        }
        Vec::new()
    }
}

/// The application names of a lock's entries and of their dependencies, in the order of the package and requirement
/// edges they belong to.
#[derive(Default)]
struct LockApps {
    entries: Vec<String>,
    dependencies: Vec<String>,
}

/// One package edge per lock entry, followed by a requirement edge per dependency a `:hex` entry lists (a `:git` entry
/// lists none). A requirement names the Hex package of its `hex:` option, otherwise its application, and is optional
/// when its `optional: true` option says so.
fn lock_edges(
    file_path: &str,
    content: &str,
) -> Result<(Vec<ResolvedEdge>, LockApps), DepParseError> {
    let root = PackageId {
        ecosystem: Ecosystem::Hex,
        name: String::new(),
        version: String::new(),
        namespace: None,
    };
    let mut edges = Vec::new();
    let mut apps = LockApps::default();
    for (line_count, line) in content.lines().enumerate() {
        if line_count >= MAX_LOCK_LINES {
            return Err(DepParseError::Limit {
                file_path: file_path.into(),
                message: "lockfile line budget".into(),
            });
        }
        let Some((key, terms)) = lock_entry(line) else {
            continue;
        };
        let Some((name, version, provenance)) = lock_package(key, &terms) else {
            continue;
        };
        let package = PackageId {
            ecosystem: Ecosystem::Hex,
            name,
            version,
            namespace: None,
        };
        edges.push(ResolvedEdge {
            from: root.clone(),
            to: package.clone(),
            dep_kind: DepKind::Runtime,
            resolution_kind: ResolutionKind::Pinned,
            source_path: file_path.to_string(),
            evidence_kind: DependencyEvidenceKind::LockfileResolved,
            is_direct: None,
            provenance: provenance.ok_or_else(|| DepParseError::InvalidValue {
                file_path: file_path.into(),
            })?,
            context: None,
        });
        apps.entries.push(key.to_string());
        let dependencies = match terms.first() {
            Some(&":hex") => terms.get(5).copied().unwrap_or_default(),
            _ => "",
        };
        for dependency in LOCK_DEP_RE.captures_iter(dependencies) {
            let options = &dependency[3];
            let app = &dependency[1];
            let name = HEX_NAME_RE
                .captures(options)
                .map_or(app, |c| c.get(1).map_or(app, |m| m.as_str()));
            let optional = options
                .split(',')
                .any(|o| o.split_whitespace().collect::<String>() == "optional:true");
            edges.push(ResolvedEdge {
                from: package.clone(),
                to: PackageId {
                    ecosystem: Ecosystem::Hex,
                    name: name.to_string(),
                    version: dependency.get(2).map_or("", |m| m.as_str()).to_string(),
                    namespace: None,
                },
                dep_kind: if optional {
                    DepKind::Optional
                } else {
                    DepKind::Runtime
                },
                resolution_kind: ResolutionKind::Declared,
                source_path: file_path.to_string(),
                evidence_kind: DependencyEvidenceKind::LockfileTransitive,
                is_direct: None,
                provenance: Provenance::default(),
                context: None,
            });
            apps.dependencies.push(app.to_string());
        }
    }
    Ok((edges, apps))
}

/// A lock line's key and the top-level terms of its tuple, split at commas outside strings, lists and tuples.
fn lock_entry(line: &str) -> Option<(&str, Vec<&str>)> {
    let cap = LOCK_ENTRY_RE.captures(line)?;
    let key = cap.get(1)?.as_str();
    let body = &line[cap.get(0)?.end()..];
    let (mut depth, mut quoted, mut start) = (0usize, false, 0);
    let mut terms = Vec::new();
    let mut chars = body.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' if quoted => {
                chars.next();
            }
            '"' => quoted = !quoted,
            _ if quoted => {}
            '[' | '{' => depth += 1,
            ']' | '}' if depth > 0 => depth -= 1,
            '}' => {
                terms.push(body[start..i].trim());
                return Some((key, terms));
            }
            ',' if depth == 0 => {
                terms.push(body[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    None
}

/// A mix.lock package: `{:hex, :name, "version", "inner", managers, deps, "repo", "outer"}` from a Hex repository with
/// its inner (contents) and outer (tarball) checksums, or `{:git, "url", "revision", opts}` at a commit. The inner
/// value of `None` means a URL that does not parse.
fn lock_package(key: &str, terms: &[&str]) -> Option<(String, String, Option<Provenance>)> {
    let string = |i: usize| {
        terms
            .get(i)?
            .strip_prefix('"')?
            .strip_suffix('"')
            .filter(|v| !v.is_empty())
    };
    match *terms.first()? {
        ":hex" => {
            let name = terms.get(1)?.strip_prefix(':')?;
            let version = string(2)?;
            let mut hashes = Vec::new();
            if let Some(inner) = string(3) {
                hashes.push((HashKind::HexInner, inner.to_string()));
            }
            if let Some(outer) = string(7) {
                hashes.push((HashKind::HexOuter, outer.to_string()));
            }
            let provenance = Provenance {
                source_kind: Some(SourceKind::Registry),
                source: string(6).map(Into::into),
                hashes,
                ..Provenance::default()
            };
            Some((name.into(), version.into(), Some(provenance)))
        }
        ":git" => {
            let revision = string(2)?;
            let provenance = sanitize::locator(string(1)?).map(|source| Provenance {
                source_kind: Some(SourceKind::Git),
                source: Some(source),
                reference_kind: Some(if is_commit(revision) {
                    ReferenceKind::Commit
                } else {
                    ReferenceKind::Symbolic
                }),
                reference: Some(revision.into()),
                hashes: Vec::new(),
            });
            Some((key.into(), String::new(), provenance))
        }
        _ => None,
    }
}

/// Determine DepKind from the `only:` option in a dep line.
fn determine_dep_kind(line: &str) -> DepKind {
    if let Some(cap) = ONLY_RE.captures(line) {
        // Single atom: `only: :dev` or `only: :test`
        if let Some(atom) = cap.get(1) {
            let val = atom.as_str();
            if val == "dev" || val == "test" {
                return DepKind::Dev;
            }
        }
        // List: `only: [:dev, :test]`
        if let Some(list) = cap.get(2) {
            let list_str = list.as_str();
            if list_str.contains("dev") || list_str.contains("test") {
                return DepKind::Dev;
            }
        }
    }
    DepKind::Runtime
}

#[cfg(test)]
#[path = "../../tests/unit/ecosystems/elixir.rs"]
mod unit_tests;
