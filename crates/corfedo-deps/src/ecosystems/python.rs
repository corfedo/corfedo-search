//! Python/PyPI ecosystem parser — pip, poetry, pipenv dependencies.
//!
//! Handles:
//! - Manifests: `pyproject.toml`, `requirements.txt`, `requirements*.txt`, `Pipfile`, and `setup.py` for its published
//!   names only (see [`setup_py`])
//! - Lock files: `poetry.lock`, `Pipfile.lock`, `uv.lock` (version 1), resolved by uv's own package identities

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;

use crate::checkout::{Checkout, join, parent};
use crate::error::DepParseError;
use crate::payload::{
    FileEvidence, Hash, HashKind, Package, ReferenceKind, Requirement, Resolution, SourceKind,
    is_commit,
};
use crate::sanitize;
use crate::types::{
    DepKind, DependencyEvidenceKind, Ecosystem, PackageId, PackageSource, Provenance,
    PublishedPackage, ResolutionKind, ResolvedEdge,
};

use super::{EcosystemParser, Lockfile};

mod setup_py;

/// A PEP 508 dependency specifier: the name, optional extras and the rest (a version specifier or `@ url`, then an
/// optional environment marker).
static PEP508_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*([A-Za-z0-9](?:[A-Za-z0-9._-]*[A-Za-z0-9])?)\s*(\[[^\]]*\])?\s*(.*)$")
        .expect("pep508 regex must compile")
});

/// A version specifier that names exactly one version: `==V` without a wildcard, or `===V`.
static EXACT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(==\s*[^\s*,;]+|===\s*[^\s,;]+)$").expect("exact specifier regex must compile")
});

/// The marker separator of a URL requirement, which needs whitespace before the `;`.
static URL_MARKER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s;").expect("url marker regex must compile"));

/// The reference kind of a version specifier as written: one version for `==V` and `===V`, otherwise a range
/// (including an empty specifier).
fn specifier_kind(specifier: &str) -> ReferenceKind {
    if EXACT_RE.is_match(specifier) {
        ReferenceKind::Version
    } else {
        ReferenceKind::Range
    }
}

/// The environment marker after `;`, trimmed; `None` when there is none.
fn marker(text: Option<&str>) -> Option<String> {
    text.map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string)
}

pub struct PythonParser;

impl EcosystemParser for PythonParser {
    fn manifest_patterns(&self) -> &[&str] {
        &[
            "pyproject.toml",
            "requirements.txt",
            "requirements*.txt",
            "Pipfile",
            "setup.py",
        ]
    }

    fn lock_patterns(&self) -> &[&str] {
        &["poetry.lock", "Pipfile.lock", "uv.lock"]
    }

    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::Pypi
    }

    fn parse_manifest(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Vec<ResolvedEdge>, DepParseError> {
        Ok(declarations(file_path, content)?
            .into_iter()
            .map(|(edge, _)| edge)
            .collect())
    }

    /// A PEP 508 environment marker is the declaration's condition.
    fn parse_manifest_in(
        &self,
        file_path: &str,
        content: &str,
        _checkout: &dyn Checkout,
    ) -> Result<FileEvidence, DepParseError> {
        let (edges, conditions): (Vec<_>, Vec<_>) =
            declarations(file_path, content)?.into_iter().unzip();
        let mut evidence =
            crate::convert::manifest(edges, self.published_packages(file_path, content));
        for (r, condition) in evidence.requirements.iter_mut().zip(conditions) {
            r.condition = condition;
        }
        Ok(evidence)
    }

    fn parse_lock(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Option<Vec<ResolvedEdge>>, DepParseError> {
        if file_path.ends_with("poetry.lock") {
            return parse_poetry_lock(file_path, content);
        }
        if file_path.ends_with("Pipfile.lock") {
            return parse_pipfile_lock(file_path, content);
        }
        Ok(None)
    }

    fn parse_lockfile(
        &self,
        file_path: &str,
        content: &str,
        checkout: &dyn Checkout,
    ) -> Result<Lockfile, DepParseError> {
        if file_path.ends_with("uv.lock") {
            return parse_uv_lock(file_path, content);
        }
        let edges = self.parse_lock(file_path, content)?.ok_or_else(|| {
            DepParseError::UnsupportedFormatVersion {
                format: file_path.into(),
                version: "unrecognized".into(),
                file_path: file_path.into(),
            }
        })?;
        let mut evidence = crate::convert::lockfile(file_path, edges)?;
        if file_path.ends_with("poetry.lock") {
            resolve_poetry(file_path, &mut evidence, checkout);
        } else if file_path.ends_with("Pipfile.lock") {
            pipfile_directness(file_path, &mut evidence, checkout);
        }
        Ok(Lockfile {
            version: None,
            evidence,
        })
    }

    fn manifest_diagnostics(&self, file_path: &str, content: &str) -> Vec<&'static str> {
        if is_setup_py(file_path) && setup_py::read(content).unresolved {
            vec![crate::registry::UNRESOLVED_PUBLISHED_NAME]
        } else {
            Vec::new()
        }
    }

    fn published_packages(&self, file_path: &str, content: &str) -> Vec<PublishedPackage> {
        if is_setup_py(file_path) {
            return setup_py::read(content)
                .names
                .into_iter()
                .map(|(name, source)| PublishedPackage {
                    name,
                    source_path: file_path.to_string(),
                    ecosystem: Ecosystem::Pypi,
                    source,
                    namespace: None,
                })
                .collect();
        }
        if !file_path.ends_with("pyproject.toml") {
            return Vec::new();
        }

        let table: toml::Table = match content.parse() {
            Ok(t) => t,
            Err(_) => return Vec::new(),
        };

        // [project].name (PEP 621)
        if let Some(name) = table
            .get("project")
            .and_then(|v| v.as_table())
            .and_then(|p| p.get("name"))
            .and_then(|v| v.as_str())
            && !name.is_empty()
        {
            return vec![PublishedPackage {
                name: name.to_string(),
                source_path: file_path.to_string(),
                ecosystem: Ecosystem::Pypi,
                source: PackageSource::ManifestName,
                namespace: None,
            }];
        }

        if let Some(name) = table
            .get("tool")
            .and_then(|v| v.as_table())
            .and_then(|t| t.get("poetry"))
            .and_then(|v| v.as_table())
            .and_then(|p| p.get("name"))
            .and_then(|v| v.as_str())
            && !name.is_empty()
        {
            return vec![PublishedPackage {
                name: name.to_string(),
                source_path: file_path.to_string(),
                ecosystem: Ecosystem::Pypi,
                source: PackageSource::ManifestName,
                namespace: None,
            }];
        }

        Vec::new()
    }
}

fn is_setup_py(file_path: &str) -> bool {
    file_path.rsplit('/').next() == Some("setup.py")
}

/// A manifest's declarations with their environment markers. A `setup.py` declares none: only its published names are
/// read.
fn declarations(
    file_path: &str,
    content: &str,
) -> Result<Vec<(ResolvedEdge, Option<String>)>, DepParseError> {
    if file_path.ends_with("pyproject.toml") {
        return parse_pyproject_toml(file_path, content);
    }
    if file_path.contains("requirements") && file_path.ends_with(".txt") {
        return parse_requirements_txt(file_path, content);
    }
    if file_path.ends_with("Pipfile") {
        return Ok(parse_pipfile(file_path, content)?
            .into_iter()
            .map(|edge| (edge, None))
            .collect());
    }
    Ok(Vec::new())
}

/// pyproject.toml: `[project]` dependencies keep their whole PEP 508 version specifier, classified as PEP 440 reads
/// it, with the environment marker as condition. Poetry tables use Poetry's own constraint grammar, which is kept as
/// written and not classified.
fn parse_pyproject_toml(
    file_path: &str,
    content: &str,
) -> Result<Vec<(ResolvedEdge, Option<String>)>, DepParseError> {
    let table: toml::Table =
        content
            .parse()
            .map_err(|e: toml::de::Error| DepParseError::ParseFailure {
                file_path: file_path.to_string(),
                message: e.to_string(),
            })?;

    let pkg_name = table
        .get("project")
        .and_then(|v| v.as_table())
        .and_then(|p| p.get("name"))
        .and_then(|v| v.as_str())
        .or_else(|| {
            table
                .get("tool")
                .and_then(|v| v.as_table())
                .and_then(|t| t.get("poetry"))
                .and_then(|v| v.as_table())
                .and_then(|p| p.get("name"))
                .and_then(|v| v.as_str())
        })
        .unwrap_or("")
        .to_string();

    let root = PackageId {
        ecosystem: Ecosystem::Pypi,
        name: pkg_name,
        version: String::new(),
        namespace: None,
    };

    let mut edges = Vec::new();

    // [project].dependencies array (Runtime)
    if let Some(project) = table.get("project").and_then(|v| v.as_table()) {
        if let Some(deps) = project.get("dependencies").and_then(|v| v.as_array()) {
            for dep in deps.iter().filter_map(|d| d.as_str()) {
                if let Some(declaration) = pep508(&root, file_path, dep, DepKind::Runtime)? {
                    edges.push(declaration);
                }
            }
        }

        // [project.optional-dependencies] (Optional)
        if let Some(opt_deps) = project
            .get("optional-dependencies")
            .and_then(|v| v.as_table())
        {
            for (_group, deps_val) in opt_deps {
                if let Some(deps) = deps_val.as_array() {
                    for dep in deps.iter().filter_map(|d| d.as_str()) {
                        if let Some(declaration) = pep508(&root, file_path, dep, DepKind::Optional)?
                        {
                            edges.push(declaration);
                        }
                    }
                }
            }
        }
    }

    // [tool.poetry.dependencies] (Runtime, skip "python")
    if let Some(poetry_deps) = table
        .get("tool")
        .and_then(|v| v.as_table())
        .and_then(|t| t.get("poetry"))
        .and_then(|v| v.as_table())
        .and_then(|p| p.get("dependencies"))
        .and_then(|v| v.as_table())
    {
        for (name, value) in poetry_deps {
            if name == "python" {
                continue;
            }
            let version = match value {
                toml::Value::String(v) => v.clone(),
                toml::Value::Table(t) => t
                    .get("version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                _ => String::new(),
            };
            edges.push((
                ResolvedEdge {
                    from: root.clone(),
                    to: PackageId {
                        ecosystem: Ecosystem::Pypi,
                        name: name.clone(),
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
                },
                None,
            ));
        }
    }

    // [tool.poetry.dev-dependencies] (Dev)
    if let Some(dev_deps) = table
        .get("tool")
        .and_then(|v| v.as_table())
        .and_then(|t| t.get("poetry"))
        .and_then(|v| v.as_table())
        .and_then(|p| p.get("dev-dependencies"))
        .and_then(|v| v.as_table())
    {
        for (name, value) in dev_deps {
            let version = match value {
                toml::Value::String(v) => v.clone(),
                toml::Value::Table(t) => t
                    .get("version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                _ => String::new(),
            };
            edges.push((
                ResolvedEdge {
                    from: root.clone(),
                    to: PackageId {
                        ecosystem: Ecosystem::Pypi,
                        name: name.clone(),
                        version,
                        namespace: None,
                    },
                    dep_kind: DepKind::Dev,
                    resolution_kind: ResolutionKind::Declared,
                    source_path: file_path.to_string(),
                    evidence_kind: DependencyEvidenceKind::ManifestDeclared,
                    is_direct: None,
                    provenance: Default::default(),
                    context: None,
                },
                None,
            ));
        }
    }

    Ok(edges)
}

/// requirements.txt by pip's file rules: lines ending in `\` continue on the next line, comments start at a `#` at
/// the line start or after whitespace, and a line's options begin at its first token starting with `-`. Only lines
/// that state a project name are requirements; `-r`, `-c`, `-e` and bare URLs or paths are not. A requirement's
/// environment marker is its condition.
fn parse_requirements_txt(
    file_path: &str,
    content: &str,
) -> Result<Vec<(ResolvedEdge, Option<String>)>, DepParseError> {
    static COMMENT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(^|\s+)#.*$").expect("requirements comment regex"));
    static REQUIREMENT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([A-Za-z0-9](?:[A-Za-z0-9._-]*[A-Za-z0-9])?)\s*(\[[^\]]*\])?\s*(.*)$")
            .expect("requirements name regex")
    });
    let root = PackageId {
        ecosystem: Ecosystem::Pypi,
        name: String::new(),
        version: String::new(),
        namespace: None,
    };
    let invalid = || DepParseError::InvalidValue {
        file_path: file_path.into(),
    };

    let mut logical = Vec::new();
    let mut joined = String::new();
    for line in content.lines() {
        if line.ends_with('\\') && !line.trim_start().starts_with('#') {
            joined.push_str(line.trim_end_matches('\\'));
        } else {
            joined.push_str(line);
            logical.push(std::mem::take(&mut joined));
        }
    }
    if !joined.is_empty() {
        logical.push(joined);
    }

    let mut edges = Vec::new();
    for line in &logical {
        let line = COMMENT.replace(line, "");
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let split = tokens
            .iter()
            .position(|t| t.starts_with('-'))
            .unwrap_or(tokens.len());
        let (args, options) = tokens.split_at(split);
        let args = args.join(" ");
        let Some(cap) = REQUIREMENT.captures(&args) else {
            continue;
        };
        let name = cap[1].to_string();
        let rest = cap[3].trim();
        let archive = [".whl", ".zip", ".tar.gz", ".tgz", ".tar.bz2", ".tar"]
            .iter()
            .any(|e| name.ends_with(e));
        let (constraint, provenance, condition) = if let Some(url) = rest.strip_prefix('@') {
            let mut parts = URL_MARKER_RE.splitn(url, 2);
            let url = parts.next().unwrap_or(url).trim();
            (
                String::new(),
                url_requirement(url).ok_or_else(invalid)?,
                marker(parts.next()),
            )
        } else if !archive
            && (rest.is_empty() || rest.starts_with(['=', '!', '<', '>', '~', ';', '(']))
        {
            let (specifier, condition) = rest.split_once(';').unwrap_or((rest, ""));
            let specifier = specifier.trim();
            let provenance = Provenance {
                source_kind: Some(SourceKind::Registry),
                reference_kind: Some(specifier_kind(specifier)),
                ..Provenance::default()
            };
            (specifier.to_string(), provenance, marker(Some(condition)))
        } else {
            continue;
        };
        let mut provenance = provenance;
        let mut options = options.iter();
        while let Some(option) = options.next() {
            let hash = match option.strip_prefix("--hash") {
                Some("") => options.next().copied(),
                Some(value) => value.strip_prefix('='),
                None => None,
            };
            if let Some(hash) = hash {
                provenance
                    .hashes
                    .push((HashKind::PythonDistribution, hash.to_string()));
            }
        }

        edges.push((
            ResolvedEdge {
                from: root.clone(),
                to: PackageId {
                    ecosystem: Ecosystem::Pypi,
                    name,
                    version: constraint,
                    namespace: None,
                },
                dep_kind: DepKind::Runtime,
                resolution_kind: ResolutionKind::Declared,
                source_path: file_path.to_string(),
                evidence_kind: DependencyEvidenceKind::ManifestDeclared,
                is_direct: None,
                provenance,
                context: None,
            },
            condition,
        ));
    }

    Ok(edges)
}

/// A PEP 508 URL requirement: `git+` URLs name a reference after the last `@` of their path, `file:` URLs are local
/// and any other URL is an archive. `None` when the URL does not parse.
fn url_requirement(url: &str) -> Option<Provenance> {
    let base = url.split('#').next().unwrap_or(url);
    if base.starts_with("git+") {
        let path_start = base
            .find("://")
            .and_then(|i| base[i + 3..].find('/').map(|j| i + 3 + j))
            .unwrap_or(base.len());
        let (base, reference) = match base[path_start..].rfind('@') {
            Some(at) => (
                &base[..path_start + at],
                Some(&base[path_start + at + 1..]).filter(|r| !r.is_empty()),
            ),
            None => (base, None),
        };
        let (kind, reference) = match reference {
            Some(r) if is_commit(r) => (ReferenceKind::Commit, Some(r.to_string())),
            Some(r) => (ReferenceKind::Symbolic, Some(r.to_string())),
            None => (ReferenceKind::Symbolic, None),
        };
        return Some(Provenance {
            source_kind: Some(SourceKind::Git),
            source: Some(sanitize::locator(base)?),
            reference_kind: Some(kind),
            reference,
            hashes: Vec::new(),
        });
    }
    let kind = if url.starts_with("file:") {
        SourceKind::Local
    } else {
        SourceKind::Url
    };
    Some(Provenance {
        source_kind: Some(kind),
        source: Some(sanitize::locator(url)?),
        reference_kind: Some(ReferenceKind::Location),
        reference: None,
        hashes: Vec::new(),
    })
}

fn parse_pipfile(file_path: &str, content: &str) -> Result<Vec<ResolvedEdge>, DepParseError> {
    let table: toml::Table =
        content
            .parse()
            .map_err(|e: toml::de::Error| DepParseError::ParseFailure {
                file_path: file_path.to_string(),
                message: e.to_string(),
            })?;

    let root = PackageId {
        ecosystem: Ecosystem::Pypi,
        name: String::new(),
        version: String::new(),
        namespace: None,
    };

    let mut edges = Vec::new();

    for (section, dep_kind) in [
        ("packages", DepKind::Runtime),
        ("dev-packages", DepKind::Dev),
    ] {
        if let Some(deps) = table.get(section).and_then(|v| v.as_table()) {
            for (key, value) in deps {
                let name = pipfile_name(key);
                let version = match value {
                    toml::Value::String(v) => {
                        if v == "*" {
                            String::new()
                        } else {
                            v.clone()
                        }
                    }
                    toml::Value::Table(t) => t
                        .get("version")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    _ => String::new(),
                };
                edges.push(ResolvedEdge {
                    from: root.clone(),
                    to: PackageId {
                        ecosystem: Ecosystem::Pypi,
                        name: name.to_string(),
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

/// The package a Pipfile key names: a PEP 508 name, whose optional extras (`name[extra]`) are not part of it.
fn pipfile_name(key: &str) -> &str {
    PEP508_RE
        .captures(key)
        .filter(|c| c[3].is_empty())
        .and_then(|c| c.get(1))
        .map_or(key, |m| m.as_str())
}

/// Poetry names a target unambiguously when the lock contains one entry with that normalized name. The adjacent
/// manifest identifies known direct dependencies; other packages keep unknown directness.
fn resolve_poetry(file_path: &str, evidence: &mut FileEvidence, checkout: &dyn Checkout) {
    let mut unique = HashMap::<String, Option<u32>>::new();
    for (index, package) in evidence.packages.iter().enumerate() {
        unique
            .entry(poetry_name(&package.name))
            .and_modify(|target| *target = None)
            .or_insert(Some(index as u32));
    }
    for requirement in &mut evidence.requirements {
        requirement.resolved_to = unique
            .get(&poetry_name(&requirement.name))
            .copied()
            .flatten();
        requirement.resolution = requirement.resolved_to.map(|_| Resolution::LockfileName);
    }

    if let Some(manifest_path) = join(parent(file_path), "pyproject.toml")
        && let Some(content) = checkout.read(&manifest_path)
        && let Ok(declarations) = parse_pyproject_toml(&manifest_path, &content)
    {
        for (declaration, _) in declarations {
            if let Some(index) = unique
                .get(&poetry_name(&declaration.to.name))
                .copied()
                .flatten()
            {
                evidence.packages[index as usize].is_direct = Some(true);
            }
        }
    }
}

/// A Pipfile.lock records neither which packages the project requires nor which package requires which. The `Pipfile`
/// beside it lists the project's packages, so a `default` package that `packages` names, or a `develop` package that
/// `dev-packages` names (compared by normalized name), is direct and any other is not. Without a readable `Pipfile`
/// directness is not stated.
fn pipfile_directness(file_path: &str, evidence: &mut FileEvidence, checkout: &dyn Checkout) {
    let Some(manifest) = join(parent(file_path), "Pipfile") else {
        return;
    };
    let Some(Ok(declarations)) = checkout
        .read(&manifest)
        .map(|content| parse_pipfile(&manifest, &content))
    else {
        return;
    };
    let direct: HashSet<(String, DepKind)> = declarations
        .iter()
        .map(|d| (poetry_name(&d.to.name), d.dep_kind))
        .collect();
    for package in &mut evidence.packages {
        package.is_direct = package
            .dep_kind
            .map(|kind| direct.contains(&(poetry_name(&package.name), kind)));
    }
}

fn poetry_name(name: &str) -> String {
    static SEPARATORS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[-_.]+").expect("Python package name separators"));
    SEPARATORS.replace_all(name, "-").to_ascii_lowercase()
}

fn parse_poetry_lock(
    file_path: &str,
    content: &str,
) -> Result<Option<Vec<ResolvedEdge>>, DepParseError> {
    let table: toml::Table =
        content
            .parse()
            .map_err(|e: toml::de::Error| DepParseError::ParseFailure {
                file_path: file_path.to_string(),
                message: e.to_string(),
            })?;

    // Check lock version from [metadata]
    let lock_version = table
        .get("metadata")
        .and_then(|v| v.as_table())
        .and_then(|m| m.get("lock-version"))
        .and_then(|v| v.as_str())
        .unwrap_or("");

    if !lock_version.is_empty() && !lock_version.starts_with("2.") {
        return Err(DepParseError::UnsupportedFormatVersion {
            format: "poetry.lock".to_string(),
            version: lock_version.to_string(),
            file_path: file_path.to_string(),
        });
    }

    let packages = match table.get("package").and_then(|v| v.as_array()) {
        Some(p) => p,
        None => return Ok(Some(Vec::new())),
    };

    let mut edges = Vec::new();

    for pkg in packages {
        let pkg_table = match pkg.as_table() {
            Some(t) => t,
            None => continue,
        };

        let name = pkg_table
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let version = pkg_table
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        if name.is_empty() {
            continue;
        }

        let from = PackageId {
            ecosystem: Ecosystem::Pypi,
            name: name.clone(),
            version: version.clone(),
            namespace: None,
        };

        // Emit root -> package edge
        edges.push(ResolvedEdge {
            from: PackageId {
                ecosystem: Ecosystem::Pypi,
                name: String::new(),
                version: String::new(),
                namespace: None,
            },
            to: from.clone(),
            dep_kind: DepKind::Runtime,
            resolution_kind: ResolutionKind::Pinned,
            source_path: file_path.to_string(),
            evidence_kind: DependencyEvidenceKind::LockfileResolved,
            is_direct: None,
            provenance: poetry_source(pkg_table).ok_or_else(|| DepParseError::InvalidValue {
                file_path: file_path.into(),
            })?,
            context: None,
        });

        // Parse [package.dependencies] table
        if let Some(deps) = pkg_table.get("dependencies").and_then(|v| v.as_table()) {
            for (dep_name, dep_val) in deps {
                let dep_version = match dep_val {
                    toml::Value::String(s) => s.clone(),
                    toml::Value::Table(t) => t
                        .get("version")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    _ => String::new(),
                };
                edges.push(ResolvedEdge {
                    from: from.clone(),
                    to: PackageId {
                        ecosystem: Ecosystem::Pypi,
                        name: dep_name.clone(),
                        version: dep_version,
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
        }
    }

    Ok(Some(edges))
}

fn parse_pipfile_lock(
    file_path: &str,
    content: &str,
) -> Result<Option<Vec<ResolvedEdge>>, DepParseError> {
    let data: serde_json::Value =
        serde_json::from_str(content).map_err(|e| DepParseError::ParseFailure {
            file_path: file_path.to_string(),
            message: e.to_string(),
        })?;

    // Check pipfile-spec version
    let spec_version = data
        .get("_meta")
        .and_then(|m| m.get("pipfile-spec"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    if spec_version != 6 && spec_version != 0 {
        return Err(DepParseError::UnsupportedFormatVersion {
            format: "Pipfile.lock".to_string(),
            version: spec_version.to_string(),
            file_path: file_path.to_string(),
        });
    }

    let sources: Vec<(&str, &str)> = data
        .get("_meta")
        .and_then(|m| m.get("sources"))
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|s| Some((s.get("name")?.as_str()?, s.get("url")?.as_str()?)))
        .collect();
    let mut edges = Vec::new();

    for (section, dep_kind) in [("default", DepKind::Runtime), ("develop", DepKind::Dev)] {
        if let Some(deps) = data.get(section).and_then(|v| v.as_object()) {
            for (name, value) in deps {
                let version = value
                    .get("version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .strip_prefix("==")
                    .unwrap_or(value.get("version").and_then(|v| v.as_str()).unwrap_or(""))
                    .to_string();

                edges.push(ResolvedEdge {
                    from: PackageId {
                        ecosystem: Ecosystem::Pypi,
                        name: String::new(),
                        version: String::new(),
                        namespace: None,
                    },
                    to: PackageId {
                        ecosystem: Ecosystem::Pypi,
                        name: name.clone(),
                        version,
                        namespace: None,
                    },
                    dep_kind,
                    resolution_kind: ResolutionKind::Pinned,
                    source_path: file_path.to_string(),
                    evidence_kind: DependencyEvidenceKind::LockfileResolved,
                    is_direct: None,
                    provenance: pipfile_lock_source(value, &sources).ok_or_else(|| {
                        DepParseError::InvalidValue {
                            file_path: file_path.into(),
                        }
                    })?,
                    context: None,
                });
            }
        }
    }

    Ok(Some(edges))
}

fn git_reference(reference: Option<&str>) -> (Option<ReferenceKind>, Option<String>) {
    match reference.filter(|r| !r.is_empty()) {
        Some(r) if is_commit(r) => (Some(ReferenceKind::Commit), Some(r.into())),
        Some(r) => (Some(ReferenceKind::Symbolic), Some(r.into())),
        None => (Some(ReferenceKind::Symbolic), None),
    }
}

fn located(kind: SourceKind, source: Option<String>) -> Provenance {
    Provenance {
        source_kind: Some(kind),
        source,
        reference_kind: Some(ReferenceKind::Location),
        ..Provenance::default()
    }
}

/// A poetry.lock package's `[package.source]`: none is the default registry, `legacy` another registry, `git` the
/// resolved commit, `url` an archive, `file` and `directory` local paths. Each `files` hash covers one distribution
/// file.
fn poetry_source(package: &toml::Table) -> Option<Provenance> {
    let source = package.get("source").and_then(|v| v.as_table());
    let field = |name: &str| source.and_then(|s| s.get(name)?.as_str());
    let url = || sanitize::optional_locator(field("url"));
    let mut p = match source.map(|_| field("type")) {
        None => Provenance {
            source_kind: Some(SourceKind::Registry),
            ..Provenance::default()
        },
        Some(Some("legacy")) => Provenance {
            source_kind: Some(SourceKind::Registry),
            source: url()?,
            ..Provenance::default()
        },
        Some(Some("git")) => {
            let (reference_kind, reference) = match field("resolved_reference") {
                Some(commit) => git_reference(Some(commit)),
                None => match field("reference") {
                    Some(r) => (Some(ReferenceKind::Symbolic), Some(r.to_string())),
                    None => git_reference(None),
                },
            };
            Provenance {
                source_kind: Some(SourceKind::Git),
                source: url()?,
                reference_kind,
                reference,
                hashes: Vec::new(),
            }
        }
        Some(Some("url")) => located(SourceKind::Url, url()?),
        Some(Some("file" | "directory")) => {
            located(SourceKind::Local, field("url").map(Into::into))
        }
        Some(_) => Provenance::default(),
    };
    p.hashes = package
        .get("files")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|f| f.get("hash")?.as_str())
        .map(|h| (HashKind::PythonDistribution, h.to_string()))
        .collect();
    Some(p)
}

/// A Pipfile.lock entry: `git` with its `ref`, a local `path`, an archive `file`, or a registry package from the
/// `_meta.sources` entry its `index` names. Each `hashes` entry covers one distribution file.
fn pipfile_lock_source(entry: &serde_json::Value, sources: &[(&str, &str)]) -> Option<Provenance> {
    let field = |name: &str| entry.get(name).and_then(|v| v.as_str());
    let mut p = if let Some(url) = field("git") {
        let (reference_kind, reference) = git_reference(field("ref"));
        Provenance {
            source_kind: Some(SourceKind::Git),
            source: Some(sanitize::locator(url)?),
            reference_kind,
            reference,
            hashes: Vec::new(),
        }
    } else if let Some(path) = field("path") {
        located(SourceKind::Local, Some(path.into()))
    } else if let Some(file) = field("file") {
        located(SourceKind::Url, Some(sanitize::locator(file)?))
    } else {
        let index = field("index").and_then(|i| sources.iter().find(|(name, _)| *name == i));
        Provenance {
            source_kind: Some(SourceKind::Registry),
            source: sanitize::optional_locator(index.map(|(_, url)| *url))?,
            ..Provenance::default()
        }
    };
    p.hashes = entry
        .get("hashes")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|h| h.as_str())
        .map(|h| (HashKind::PythonDistribution, h.to_string()))
        .collect();
    Some(p)
}

/// A uv.lock source as written: its kind, its value and a direct URL's `subdirectory`. Identities compare these raw
/// values, so Git sources that differ only in their query (for example `subdirectory`) stay distinct after their
/// emitted locators are sanitized.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct UvSource<'a> {
    kind: &'a str,
    value: &'a str,
    subdirectory: Option<&'a str>,
}

impl UvSource<'_> {
    const KINDS: [&'static str; 7] = [
        "registry",
        "git",
        "url",
        "path",
        "directory",
        "editable",
        "virtual",
    ];

    /// A table with exactly one known source key whose value is a string.
    fn parse(value: &toml::Value) -> Option<UvSource<'_>> {
        let table = value.as_table()?;
        let mut kinds = Self::KINDS
            .iter()
            .filter_map(|k| Some((*k, table.get(*k)?)));
        let (kind, value) = kinds.next()?;
        if kinds.next().is_some() {
            return None;
        }
        let subdirectory = match table.get("subdirectory") {
            Some(s) => Some(s.as_str()?),
            None => None,
        };
        Some(UvSource {
            kind,
            value: value.as_str()?,
            subdirectory,
        })
    }

    fn is_source_tree(&self) -> bool {
        matches!(self.kind, "directory" | "editable" | "virtual")
    }

    /// The root of a single-project lock, which uv may omit from `manifest.members`.
    fn is_implicit_root(&self) -> bool {
        matches!(self.kind, "editable" | "virtual") && self.value == "."
    }
}

/// A uv.lock package identity: name, version (absent for a source tree with a dynamic version) and source.
type UvId<'a> = (&'a str, Option<&'a str>, UvSource<'a>);

/// uv.lock version 1, any revision. Each `[[package]]` is a package identified by name, version and source; its sdist
/// and wheel hashes are `python-distribution` hashes. Dependency entries resolve by uv's rule: a missing `source` is
/// that of the name's only package, a missing `version` that of the name's only package or, for a source tree, no
/// version, and the completed identity names exactly one package. uv rejects a file that breaks this rule, so it is
/// malformed. `[manifest]` requirements and dependency groups belong to no package: they are lockfile-root
/// requirements that resolve to the name's only package and stay unresolved when the name has none or several.
/// `is_direct` marks the packages that a lockfile-root requirement or an edge of a workspace member
/// (`manifest.members`, else the implicit root) resolves to. When the lock identifies no member, only the targets of
/// lockfile-root requirements are stated, as direct.
fn parse_uv_lock(file_path: &str, content: &str) -> Result<Lockfile, DepParseError> {
    let structure = |message: &str| DepParseError::Structure {
        file_path: file_path.into(),
        message: message.into(),
    };
    let string = |table, key| uv_string(file_path, table, key);
    let array = |value, what| uv_array(file_path, value, what);
    let table: toml::Table =
        content
            .parse()
            .map_err(|e: toml::de::Error| DepParseError::ParseFailure {
                file_path: file_path.to_string(),
                message: e.to_string(),
            })?;
    match table.get("version").map(|v| v.as_integer()) {
        Some(Some(1)) => {}
        other => {
            return Err(DepParseError::UnsupportedFormatVersion {
                format: "uv.lock".into(),
                version: other.flatten().map_or("unknown".into(), |v| v.to_string()),
                file_path: file_path.into(),
            });
        }
    }
    let none = Vec::new();
    let packages = match (table.get("package"), table.get("distribution")) {
        (None, None) => &none,
        (Some(p), None) | (None, Some(p)) => array(p, "package")?,
        (Some(_), Some(_)) => return Err(structure("package and distribution")),
    };

    let mut evidence = FileEvidence::default();
    let mut tables = Vec::with_capacity(packages.len());
    let mut identities = Vec::with_capacity(packages.len());
    let mut by_id = HashMap::<UvId, u32>::new();
    for package in packages {
        let package = package.as_table().ok_or_else(|| structure("package"))?;
        let name = string(package, "name")?.ok_or_else(|| structure("package name"))?;
        let version = string(package, "version")?;
        let source = package
            .get("source")
            .and_then(UvSource::parse)
            .ok_or_else(|| structure("package source"))?;
        if source.kind == "registry" && version.is_none() {
            return Err(structure("registry package without version"));
        }
        let index =
            u32::try_from(evidence.packages.len()).map_err(|_| structure("package count"))?;
        if by_id.insert((name, version, source), index).is_some() {
            return Err(structure("duplicate package"));
        }
        let mut files = Vec::new();
        if let Some(sdist) = package.get("sdist") {
            files.push(sdist.as_table().ok_or_else(|| structure("sdist"))?);
        }
        if let Some(wheels) = package.get("wheels") {
            for wheel in array(wheels, "wheels")? {
                files.push(wheel.as_table().ok_or_else(|| structure("wheel"))?);
            }
        }
        for file in files {
            if let Some(hash) = string(file, "hash")? {
                evidence.hashes.push(Hash::of_package(
                    index,
                    HashKind::PythonDistribution,
                    hash.into(),
                ));
            }
        }
        let provenance = uv_provenance(file_path, source)?;
        let directory = match (provenance.source_kind, &provenance.source) {
            (Some(SourceKind::Local), Some(path)) => {
                crate::checkout::local_directory(crate::checkout::parent(file_path), path)
            }
            _ => None,
        };
        evidence.packages.push(Package {
            file: 0,
            ecosystem: Ecosystem::Pypi,
            namespace: None,
            name: name.into(),
            version: version.unwrap_or_default().into(),
            location: None,
            directory,
            dep_kind: None,
            is_direct: None,
            reference_kind: crate::convert::package_reference(
                &provenance,
                version.unwrap_or_default(),
            ),
            source_kind: provenance.source_kind,
            source: provenance.source,
            reference: provenance.reference,
            contexts: Vec::new(),
        });
        tables.push(package);
        identities.push((name, version, source));
    }

    let manifest = table
        .get("manifest")
        .map(|m| m.as_table().ok_or_else(|| structure("manifest")))
        .transpose()?;
    let mut members = HashSet::new();
    if let Some(list) = manifest.and_then(|m| m.get("members")) {
        for member in array(list, "members")? {
            members.insert(member.as_str().ok_or_else(|| structure("members"))?);
        }
    }
    let mut is_member: Vec<bool> = identities
        .iter()
        .map(|(name, _, _)| members.contains(name))
        .collect();
    if members.is_empty()
        && let Some(root) = (0..identities.len())
            .filter(|&i| identities[i].2.is_implicit_root())
            .min_by_key(|&i| (identities[i].0, identities[i].1))
    {
        is_member[root] = true;
    }

    let mut unique = HashMap::<&str, Option<UvId>>::new();
    for id in &identities {
        unique
            .entry(id.0)
            .and_modify(|only| *only = None)
            .or_insert(Some(*id));
    }
    let mut direct = vec![false; identities.len()];
    if let Some(manifest) = manifest {
        let keys = [
            ("requirements", DepKind::Runtime, false),
            ("dependency-groups", DepKind::Dev, true),
        ];
        for (kind, list) in uv_lists(file_path, manifest, &keys)? {
            for entry in list {
                let entry = entry.as_table().ok_or_else(|| structure("requirement"))?;
                let name = string(entry, "name")?.ok_or_else(|| structure("requirement name"))?;
                let target = unique.get(name).copied().flatten().map(|id| by_id[&id]);
                if let Some(target) = target {
                    direct[target as usize] = true;
                }
                evidence.requirements.push(Requirement {
                    file: 0,
                    from: None,
                    ecosystem: Ecosystem::Pypi,
                    namespace: None,
                    name: name.into(),
                    constraint: string(entry, "specifier")?.unwrap_or_default().into(),
                    dep_kind: Some(kind),
                    resolved_to: target,
                    resolution: target.map(|_| Resolution::LockfileName),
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
        }
    }

    for (from, package) in tables.iter().enumerate() {
        if package.contains_key("dev-dependencies") && package.contains_key("dependency-groups") {
            return Err(structure("dev-dependencies and dependency-groups"));
        }
        let keys = [
            ("dependencies", DepKind::Runtime, false),
            ("optional-dependencies", DepKind::Optional, true),
            ("dev-dependencies", DepKind::Dev, true),
            ("dependency-groups", DepKind::Dev, true),
        ];
        for (kind, list) in uv_lists(file_path, package, &keys)? {
            for entry in list {
                let entry = entry.as_table().ok_or_else(|| structure("dependency"))?;
                let name = string(entry, "name")?.ok_or_else(|| structure("dependency name"))?;
                let stated = string(entry, "version")?;
                let only = unique.get(name).copied().flatten();
                let source = match entry.get("source") {
                    Some(s) => UvSource::parse(s).ok_or_else(|| structure("dependency source"))?,
                    None => only
                        .map(|id| id.2)
                        .ok_or_else(|| structure("dependency without source"))?,
                };
                let version = match (stated, only) {
                    (Some(v), _) => Some(v),
                    (None, Some(id)) => id.1,
                    (None, None) if source.is_source_tree() => None,
                    (None, None) => return Err(structure("dependency without version")),
                };
                let target = *by_id
                    .get(&(name, version, source))
                    .ok_or_else(|| structure("dependency without a package"))?;
                if is_member[from] {
                    direct[target as usize] = true;
                }
                evidence.requirements.push(Requirement {
                    file: 0,
                    from: Some(from as u32),
                    ecosystem: Ecosystem::Pypi,
                    namespace: None,
                    name: name.into(),
                    constraint: stated.unwrap_or_default().into(),
                    dep_kind: Some(kind),
                    resolved_to: Some(target),
                    resolution: Some(Resolution::LockfileName),
                    source_kind: None,
                    source: None,
                    reference_kind: stated.map(|_| ReferenceKind::Version),
                    reference: None,
                    context: None,
                    strength: None,
                    version: None,
                    supplied: None,
                    condition: None,
                    gap: None,
                });
            }
        }
    }
    let any_member = is_member.contains(&true);
    for (package, direct) in evidence.packages.iter_mut().zip(direct) {
        package.is_direct = (any_member || direct).then_some(direct);
    }
    Ok(Lockfile {
        version: Some("v1".into()),
        evidence,
    })
}

fn uv_string<'a>(
    file_path: &str,
    table: &'a toml::Table,
    key: &str,
) -> Result<Option<&'a str>, DepParseError> {
    table
        .get(key)
        .map(|v| {
            v.as_str().ok_or_else(|| DepParseError::Structure {
                file_path: file_path.into(),
                message: key.into(),
            })
        })
        .transpose()
}

fn uv_array<'a>(
    file_path: &str,
    value: &'a toml::Value,
    what: &str,
) -> Result<&'a Vec<toml::Value>, DepParseError> {
    value.as_array().ok_or_else(|| DepParseError::Structure {
        file_path: file_path.into(),
        message: what.into(),
    })
}

/// The entry lists under `keys` with their dependency kinds: a list, or a table of named lists (extras or groups).
fn uv_lists<'a>(
    file_path: &str,
    owner: &'a toml::Table,
    keys: &[(&str, DepKind, bool)],
) -> Result<Vec<(DepKind, &'a Vec<toml::Value>)>, DepParseError> {
    let mut out = Vec::new();
    for &(key, kind, named) in keys {
        let Some(value) = owner.get(key) else {
            continue;
        };
        if named {
            let lists = value.as_table().ok_or_else(|| DepParseError::Structure {
                file_path: file_path.into(),
                message: key.into(),
            })?;
            for list in lists.values() {
                out.push((kind, uv_array(file_path, list, key)?));
            }
        } else {
            out.push((kind, uv_array(file_path, value, key)?));
        }
    }
    Ok(out)
}

/// A uv source's provenance: a registry URL or path, a Git repository locked to the commit in its URL fragment, a
/// direct URL, or a local archive or source tree with its path as written. A URL that does not parse is an invalid
/// value; a Git URL without a full commit fragment is a structure error, as uv rejects it.
fn uv_provenance(file_path: &str, source: UvSource) -> Result<Provenance, DepParseError> {
    let invalid = || DepParseError::InvalidValue {
        file_path: file_path.into(),
    };
    let locator = |value| sanitize::locator(value).ok_or_else(invalid);
    Ok(match source.kind {
        "registry" => Provenance {
            source_kind: Some(SourceKind::Registry),
            source: Some(locator(source.value)?),
            ..Provenance::default()
        },
        "git" => {
            let url = url::Url::parse(source.value).map_err(|_| invalid())?;
            let commit = url.fragment().filter(|f| is_commit(f)).ok_or_else(|| {
                DepParseError::Structure {
                    file_path: file_path.into(),
                    message: "git source without a commit".into(),
                }
            })?;
            Provenance {
                source_kind: Some(SourceKind::Git),
                source: Some(locator(source.value)?),
                reference_kind: Some(ReferenceKind::Commit),
                reference: Some(commit.into()),
                hashes: Vec::new(),
            }
        }
        "url" => located(SourceKind::Url, Some(locator(source.value)?)),
        _ => located(SourceKind::Local, Some(source.value.into())),
    })
}

/// A PEP 508 dependency of `pyproject.toml` with its environment marker: a URL requirement (`name @ url`) is located
/// by its URL; otherwise the version specifier is kept whole (every clause, without extras and enclosing parentheses).
/// `None` when the string names no project.
fn pep508(
    root: &PackageId,
    file_path: &str,
    dependency: &str,
    dep_kind: DepKind,
) -> Result<Option<(ResolvedEdge, Option<String>)>, DepParseError> {
    let Some(cap) = PEP508_RE.captures(dependency) else {
        return Ok(None);
    };
    let name = cap[1].to_string();
    let rest = cap[3].trim();
    let (constraint, provenance, condition) = if let Some(url) = rest.strip_prefix('@') {
        let mut parts = URL_MARKER_RE.splitn(url, 2);
        let url = parts.next().unwrap_or(url).trim();
        let provenance = url_requirement(url).ok_or_else(|| DepParseError::InvalidValue {
            file_path: file_path.into(),
        })?;
        (String::new(), provenance, marker(parts.next()))
    } else {
        let (specifier, condition) = rest.split_once(';').unwrap_or((rest, ""));
        let specifier = specifier.trim();
        let specifier = specifier
            .strip_prefix('(')
            .and_then(|s| s.strip_suffix(')'))
            .unwrap_or(specifier)
            .trim();
        let provenance = Provenance {
            source_kind: Some(SourceKind::Registry),
            reference_kind: Some(specifier_kind(specifier)),
            ..Provenance::default()
        };
        (specifier.to_string(), provenance, marker(Some(condition)))
    };
    Ok(Some((
        ResolvedEdge {
            from: root.clone(),
            to: PackageId {
                ecosystem: Ecosystem::Pypi,
                name,
                version: constraint,
                namespace: None,
            },
            dep_kind,
            resolution_kind: ResolutionKind::Declared,
            source_path: file_path.to_string(),
            evidence_kind: DependencyEvidenceKind::ManifestDeclared,
            is_direct: None,
            provenance,
            context: None,
        },
        condition,
    )))
}

#[cfg(test)]
#[path = "../../tests/unit/ecosystems/python.rs"]
mod unit_tests;
