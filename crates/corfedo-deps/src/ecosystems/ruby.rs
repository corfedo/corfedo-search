//! Ruby ecosystem parser — RubyGems dependencies from Gemfile and Gemfile.lock.
//!
//! Handles:
//! - Manifest: `Gemfile` (regex-based line extraction)
//! - Lock file: `Gemfile.lock` (section-based text format with indentation semantics)

use std::sync::LazyLock;

use regex::Regex;

use std::collections::{HashMap, HashSet};

use crate::checkout::Checkout;
use crate::error::DepParseError;
use crate::payload::{
    FileEvidence, HashKind, ReferenceKind, Requirement, Resolution, SourceKind, is_commit,
};
use crate::sanitize;
use crate::types::{
    DepKind, DependencyEvidenceKind, Ecosystem, PackageId, Provenance, PublishedPackage,
    ResolutionKind, ResolvedEdge,
};

use super::{EcosystemParser, Lockfile};

/// Maximum lines to process in a Gemfile.lock to prevent DoS on malformed files.
const MAX_LOCK_LINES: usize = 100_000;

/// Matches `gem "name"` or `gem 'name', '~> version'` or `gem "name", ">= version", "< other"`
static GEM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)^\s*gem\s+['"]([^'"]+)['"](?:\s*,\s*['"]([^'"]+)['"])?"#)
        .expect("gem regex must compile")
});

/// Matches group block start: `group :development do` or `group :test, :development do`
static GROUP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)^\s*group\s+(.*?)\s+do\s*$"#).expect("group regex must compile")
});

pub struct RubyParser;

impl EcosystemParser for RubyParser {
    fn manifest_patterns(&self) -> &[&str] {
        &["Gemfile"]
    }

    fn lock_patterns(&self) -> &[&str] {
        &["Gemfile.lock"]
    }

    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::Rubygems
    }

    fn parse_manifest(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Vec<ResolvedEdge>, DepParseError> {
        let root = PackageId {
            ecosystem: Ecosystem::Rubygems,
            name: String::new(),
            version: String::new(),
            namespace: None,
        };

        let mut edges = Vec::new();
        let mut in_dev_group = false;
        let mut group_depth = 0;

        for line in content.lines() {
            let trimmed = line.trim();

            // Skip comments
            if trimmed.starts_with('#') {
                continue;
            }

            // Track group blocks
            if let Some(cap) = GROUP_RE.captures(line) {
                let groups_str = &cap[1];
                in_dev_group = groups_str.contains(":development") || groups_str.contains(":test");
                group_depth += 1;
                continue;
            }

            if trimmed == "end" && group_depth > 0 {
                group_depth -= 1;
                if group_depth == 0 {
                    in_dev_group = false;
                }
                continue;
            }

            // Match gem declarations
            if let Some(cap) = GEM_RE.captures(line) {
                let name = cap[1].to_string();
                let version = cap.get(2).map_or(String::new(), |m| m.as_str().to_string());

                let dep_kind = if in_dev_group {
                    DepKind::Dev
                } else {
                    DepKind::Runtime
                };

                edges.push(ResolvedEdge {
                    from: root.clone(),
                    to: PackageId {
                        ecosystem: Ecosystem::Rubygems,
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
        parse_gemfile_lock(file_path, content)
    }

    fn parse_lockfile(
        &self,
        file_path: &str,
        content: &str,
        _checkout: &dyn Checkout,
    ) -> Result<Lockfile, DepParseError> {
        let edges = parse_gemfile_lock(file_path, content)?.unwrap_or_default();
        let mut evidence = crate::convert::lockfile(file_path, edges)?;
        resolve_gemfile_lock(&mut evidence, content);
        Ok(Lockfile {
            version: None,
            evidence,
        })
    }

    fn published_packages(&self, _file_path: &str, _content: &str) -> Vec<PublishedPackage> {
        // Gemfile doesn't declare what it publishes (that's in .gemspec)
        Vec::new()
    }
}

/// Parse Gemfile.lock section-based format.
///
/// Sections: GEM, GIT, PATH, PLATFORMS, DEPENDENCIES, BUNDLED WITH.
/// Under GEM > specs:, 4-space indent = parent gem with version in parens,
/// 6-space indent = child dependency with optional version constraint.
fn parse_gemfile_lock(
    file_path: &str,
    content: &str,
) -> Result<Option<Vec<ResolvedEdge>>, DepParseError> {
    let mut edges = Vec::new();
    let mut in_gem_section = false;
    let mut in_specs = false;
    let mut current_parent: Option<PackageId> = None;
    let mut line_count = 0;
    let mut section = "";
    let mut remotes: Vec<&str> = Vec::new();
    let mut revision: Option<&str> = None;
    let checksums = gemfile_checksums(content);
    let invalid = || DepParseError::InvalidValue {
        file_path: file_path.into(),
    };

    for line in content.lines() {
        line_count += 1;
        if line_count > MAX_LOCK_LINES {
            return Err(DepParseError::Limit {
                file_path: file_path.into(),
                message: "lockfile line budget".into(),
            });
        }

        // Section headers are non-indented, all-caps
        if !line.starts_with(' ') && !line.is_empty() {
            section = line.trim();
            in_gem_section = section == "GEM" || section == "GIT" || section == "PATH";
            remotes.clear();
            revision = None;
            in_specs = false;
            current_parent = None;
            continue;
        }

        if !in_gem_section {
            continue;
        }

        let trimmed = line.trim();

        // "specs:" subsection (at 2-space indent)
        if trimmed == "specs:" {
            in_specs = true;
            continue;
        }

        if !in_specs {
            if let Some(remote) = trimmed.strip_prefix("remote:") {
                remotes.push(remote.trim());
            } else if let Some(r) = trimmed.strip_prefix("revision:") {
                revision = Some(r.trim());
            }
            continue;
        }

        // Count leading spaces to determine indentation level
        let indent = line.len() - line.trim_start().len();

        if indent == 4 {
            // Parent gem: "    rails (7.1.3)"
            if let Some((name, version)) = parse_gem_with_version(trimmed) {
                let pkg = PackageId {
                    ecosystem: Ecosystem::Rubygems,
                    name: name.to_string(),
                    version: version.to_string(),
                    namespace: None,
                };

                let mut provenance =
                    section_source(section, &remotes, revision).ok_or_else(invalid)?;
                provenance.hashes = checksums
                    .get(&(name, version))
                    .into_iter()
                    .flatten()
                    .map(|h| (HashKind::GemFile, h.to_string()))
                    .collect();

                // Emit edge from root to this gem
                edges.push(ResolvedEdge {
                    from: PackageId {
                        ecosystem: Ecosystem::Rubygems,
                        name: String::new(),
                        version: String::new(),
                        namespace: None,
                    },
                    to: pkg.clone(),
                    dep_kind: DepKind::Runtime,
                    resolution_kind: ResolutionKind::Pinned,
                    source_path: file_path.to_string(),
                    evidence_kind: DependencyEvidenceKind::LockfileResolved,
                    is_direct: None,
                    provenance,
                    context: None,
                });

                current_parent = Some(pkg);
            }
        } else if indent >= 6 {
            // Child dependency: "      activesupport (= 7.1.3)"
            if let Some(parent) = &current_parent
                && let Some((name, version)) = parse_gem_with_version(trimmed)
            {
                edges.push(ResolvedEdge {
                    from: parent.clone(),
                    to: PackageId {
                        ecosystem: Ecosystem::Rubygems,
                        name: name.to_string(),
                        version: version.to_string(),
                        namespace: None,
                    },
                    dep_kind: DepKind::Runtime,
                    resolution_kind: ResolutionKind::Declared,
                    source_path: file_path.to_string(),
                    evidence_kind: DependencyEvidenceKind::LockfileTransitive,
                    is_direct: None,
                    provenance: Default::default(),
                    context: None,
                });
            }
        } else {
            // Indent less than 4 means we left the specs section
            in_specs = false;
            current_parent = None;
        }
    }

    Ok(Some(edges))
}

/// Bundler locks one version of a gem, as one spec or as one spec per platform build (`nokogiri (1.16.0-x86_64-linux)`),
/// writing the platform after the first dash of the version. The builds of a version are one package with that version:
/// the first build gives its position and source, every build's checksum is its hash, and its requirements are the
/// builds' dependencies, each name and constraint once. A dependency resolves to the only package of its name. Each
/// `DEPENDENCIES` entry is a root requirement with its constraint, resolved the same way; the packages of the gems it
/// names are direct and the others not. Without that section directness is not stated.
fn resolve_gemfile_lock(evidence: &mut FileEvidence, content: &str) {
    let builds = std::mem::take(&mut evidence.packages);
    let mut merged = HashMap::<(String, String), u32>::new();
    let mut position = Vec::with_capacity(builds.len());
    for mut package in builds {
        let version = package
            .version
            .split_once('-')
            .map_or(package.version.as_str(), |(version, _)| version)
            .to_string();
        let key = (package.name.clone(), version.clone());
        let index = *merged.entry(key).or_insert_with(|| {
            package.version = version;
            evidence.packages.push(package);
            (evidence.packages.len() - 1) as u32
        });
        position.push(index);
    }
    let mut hashes = HashSet::new();
    evidence.hashes.retain_mut(|h| {
        h.package = h.package.map(|p| position[p as usize]);
        hashes.insert((h.package, h.kind, h.value.clone()))
    });
    let mut stated = HashSet::new();
    evidence.requirements.retain_mut(|r| {
        r.from = r.from.map(|p| position[p as usize]);
        stated.insert((r.from, r.name.clone(), r.constraint.clone()))
    });

    let mut by_name = HashMap::<&str, Option<u32>>::new();
    for (index, package) in evidence.packages.iter().enumerate() {
        by_name
            .entry(package.name.as_str())
            .and_modify(|only| *only = None)
            .or_insert(Some(index as u32));
    }
    let resolve = |name: &str| by_name.get(name).copied().flatten();
    for r in &mut evidence.requirements {
        r.resolved_to = resolve(&r.name);
        r.resolution = r.resolved_to.map(|_| Resolution::LockfileName);
    }
    let Some(dependencies) = gemfile_dependencies(content) else {
        return;
    };
    let named: HashSet<&str> = dependencies.iter().map(|(name, _)| *name).collect();
    let direct: Vec<bool> = evidence
        .packages
        .iter()
        .map(|p| named.contains(p.name.as_str()))
        .collect();
    let mut roots = Vec::with_capacity(dependencies.len());
    for (name, constraint) in dependencies {
        let resolved_to = resolve(name);
        roots.push(Requirement {
            file: 0,
            from: None,
            ecosystem: Ecosystem::Rubygems,
            namespace: None,
            name: name.to_string(),
            constraint: constraint.to_string(),
            dep_kind: None,
            resolved_to,
            resolution: resolved_to.map(|_| Resolution::LockfileName),
            source_kind: None,
            source: None,
            reference_kind: None,
            reference: None,
            context: None,
            strength: None,
            version: None,
            supplied: None,
            condition: None,
            gap: None,
        });
    }
    evidence.requirements.extend(roots);
    for (package, direct) in evidence.packages.iter_mut().zip(direct) {
        package.is_direct = Some(direct);
    }
}

/// The entries of the `DEPENDENCIES` section as name and constraint (`rails (~> 7.1)`, or `rails!` for a gem from a
/// `GIT` or `PATH` source, whose constraint may be empty); `None` when the lockfile has no such section.
fn gemfile_dependencies(content: &str) -> Option<Vec<(&str, &str)>> {
    let mut entries = None;
    let mut in_section = false;
    for line in content.lines().take(MAX_LOCK_LINES) {
        if !line.starts_with(' ') && !line.is_empty() {
            in_section = line.trim() == "DEPENDENCIES";
            if in_section {
                entries = Some(Vec::new());
            }
            continue;
        }
        let entry = line.trim().trim_end_matches('!');
        if let Some(entries) = entries.as_mut().filter(|_| in_section)
            && let Some((name, constraint)) = parse_gem_with_version(entry)
        {
            entries.push((name, constraint));
        }
    }
    entries
}

/// The source of a lockfile section's specs: `GEM` is a registry (its `remote` when it names exactly one), `GIT` a
/// git repository at `revision`, and `PATH` a local directory.
fn section_source(section: &str, remotes: &[&str], revision: Option<&str>) -> Option<Provenance> {
    let remote = match remotes {
        [remote] => Some(*remote),
        _ => None,
    };
    Some(match section {
        "GEM" => Provenance {
            source_kind: Some(SourceKind::Registry),
            source: sanitize::optional_locator(remote)?,
            ..Provenance::default()
        },
        "GIT" => Provenance {
            source_kind: Some(SourceKind::Git),
            source: sanitize::optional_locator(remote)?,
            reference_kind: Some(match revision {
                Some(r) if is_commit(r) => ReferenceKind::Commit,
                _ => ReferenceKind::Symbolic,
            }),
            reference: revision.map(Into::into),
            hashes: Vec::new(),
        },
        _ => Provenance {
            source_kind: Some(SourceKind::Local),
            source: remote.map(Into::into),
            reference_kind: Some(ReferenceKind::Location),
            ..Provenance::default()
        },
    })
}

/// The `CHECKSUMS` section: `name (version) algorithm=digest[,algorithm=digest]` per gem, its version including any
/// platform suffix.
fn gemfile_checksums(content: &str) -> HashMap<(&str, &str), Vec<&str>> {
    let mut out = HashMap::new();
    let mut in_checksums = false;
    for line in content.lines().take(MAX_LOCK_LINES) {
        if !line.starts_with(' ') && !line.is_empty() {
            in_checksums = line.trim() == "CHECKSUMS";
            continue;
        }
        let Some(close) = line.find(')').filter(|_| in_checksums) else {
            continue;
        };
        if let Some((name, version)) = parse_gem_with_version(&line[..=close]) {
            let hashes: Vec<&str> = line[close + 1..]
                .split(',')
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .collect();
            if !hashes.is_empty() {
                out.insert((name, version), hashes);
            }
        }
    }
    out
}

/// Parse a gem entry like "rails (7.1.3)" or "activesupport (>= 7.0, < 8)"
/// Returns (name, version_constraint).
fn parse_gem_with_version(s: &str) -> Option<(&str, &str)> {
    let trimmed = s.trim();
    if let Some(paren_start) = trimmed.find('(') {
        let name = trimmed[..paren_start].trim();
        let version = trimmed[paren_start + 1..].trim_end_matches(')').trim();
        if !name.is_empty() {
            return Some((name, version));
        }
    }
    // Gem name without version (rare in lock files but possible)
    if !trimmed.is_empty() && !trimmed.contains(' ') {
        return Some((trimmed, ""));
    }
    None
}

#[cfg(test)]
#[path = "../../tests/unit/ecosystems/ruby.rs"]
mod unit_tests;
