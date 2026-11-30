//! Rust/Cargo ecosystem parser — crate dependencies.
//!
//! Handles:
//! - Manifest: `Cargo.toml`
//! - Lock file: `Cargo.lock` (v3/v4), resolved by the lock's own package naming

use std::sync::LazyLock;

use regex::Regex;

use crate::checkout::Checkout;
use crate::error::DepParseError;
use crate::payload::{
    FileEvidence, Hash, HashKind, Package, ReferenceKind, Requirement, Resolution, SourceKind,
    Supplied, is_commit,
};
use crate::sanitize;
use crate::types::{
    DepKind, DependencyEvidenceKind, Ecosystem, PackageId, PackageSource, Provenance,
    PublishedPackage, ResolutionKind, ResolvedEdge,
};

use super::{EcosystemParser, Lockfile};

pub struct RustParser;

impl EcosystemParser for RustParser {
    fn manifest_patterns(&self) -> &[&str] {
        &["Cargo.toml"]
    }

    fn lock_patterns(&self) -> &[&str] {
        &["Cargo.lock"]
    }

    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::Cargo
    }

    fn parse_manifest(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Vec<ResolvedEdge>, DepParseError> {
        let table: toml::Table =
            content
                .parse()
                .map_err(|e: toml::de::Error| DepParseError::ParseFailure {
                    file_path: file_path.to_string(),
                    message: e.to_string(),
                })?;

        let pkg_name = table
            .get("package")
            .and_then(|v| v.as_table())
            .and_then(|p| p.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let pkg_version = table
            .get("package")
            .and_then(|v| v.as_table())
            .and_then(|p| p.get("version"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let root = PackageId {
            ecosystem: Ecosystem::Cargo,
            name: pkg_name,
            version: pkg_version,
            namespace: None,
        };

        let mut edges = Vec::new();
        for (deps, dep_kind) in dependency_tables(&table) {
            extract_cargo_deps(&root, deps, dep_kind, file_path, &mut edges)?;
        }
        Ok(edges)
    }

    /// A dependency with `workspace = true` takes its package name, source and version from the entry of the same key
    /// in the workspace root's `[workspace.dependencies]`; the version is supplied by the root manifest.
    fn parse_manifest_in(
        &self,
        file_path: &str,
        content: &str,
        checkout: &dyn Checkout,
    ) -> Result<FileEvidence, DepParseError> {
        let mut evidence = crate::convert::manifest(
            self.parse_manifest(file_path, content)?,
            self.published_packages(file_path, content),
        );
        let Ok(table) = content.parse::<toml::Table>() else {
            return Ok(evidence);
        };
        let inherited: Vec<Option<&str>> = dependency_tables(&table)
            .into_iter()
            .flat_map(|(deps, _)| deps.iter())
            .map(|(key, value)| {
                let workspace = value.get("workspace").and_then(|w| w.as_bool()) == Some(true);
                workspace.then_some(key.as_str())
            })
            .collect();
        if inherited.iter().all(Option::is_none) {
            return Ok(evidence);
        }
        let Some((root, workspace)) = workspace_root(file_path, content, checkout) else {
            return Ok(evidence);
        };
        let dependencies = workspace
            .get("workspace")
            .and_then(|w| w.get("dependencies"))
            .and_then(|d| d.as_table());
        for (r, key) in evidence.requirements.iter_mut().zip(inherited) {
            if let Some(entry) = key.and_then(|k| dependencies?.get(k)) {
                inherit(r, &root, entry).ok_or_else(|| invalid(file_path))?;
            }
        }
        Ok(evidence)
    }

    /// Each `[[package]]` is an installed package. A dependency entry names its package by name, adding the version
    /// and then the source only when the lock needs them to be unique. A package is direct when a dependency entry of
    /// a workspace member resolves to it; directness is null when the workspace cannot be established.
    fn parse_lockfile(
        &self,
        file_path: &str,
        content: &str,
        checkout: &dyn Checkout,
    ) -> Result<Lockfile, DepParseError> {
        let structure = |message: String| DepParseError::Structure {
            file_path: file_path.into(),
            message,
        };
        let table: toml::Table =
            content
                .parse()
                .map_err(|e: toml::de::Error| DepParseError::ParseFailure {
                    file_path: file_path.to_string(),
                    message: e.to_string(),
                })?;
        let version = match table.get("version").map(|v| v.as_integer()) {
            Some(Some(v @ (3 | 4))) => v,
            other => {
                return Err(DepParseError::UnsupportedFormatVersion {
                    format: "Cargo.lock".to_string(),
                    version: other.flatten().map_or("unknown".into(), |v| v.to_string()),
                    file_path: file_path.to_string(),
                });
            }
        };
        let packages = match table.get("package") {
            None => &Vec::new(),
            Some(p) => p.as_array().ok_or_else(|| structure("package".into()))?,
        };
        let mut evidence = FileEvidence::default();
        let mut entries = Vec::new();
        for package in packages {
            let package = package
                .as_table()
                .ok_or_else(|| structure("package".into()))?;
            let field = |name: &str| package.get(name).and_then(|v| v.as_str());
            let (Some(name), Some(version)) = (field("name"), field("version")) else {
                return Err(structure("package name and version".into()));
            };
            entries.push((name, version, field("source"), package));
            let source = lock_source(field("source")).ok_or_else(|| invalid(file_path))?;
            let index = evidence.packages.len() as u32;
            if let Some(checksum) = field("checksum") {
                evidence.hashes.push(Hash::of_package(
                    index,
                    HashKind::CargoCrate,
                    checksum.into(),
                ));
            }
            evidence.packages.push(Package {
                file: 0,
                ecosystem: Ecosystem::Cargo,
                namespace: None,
                name: name.into(),
                version: version.into(),
                location: None,
                directory: None,
                dep_kind: None,
                is_direct: None,
                reference_kind: crate::convert::package_reference(&source, version),
                source_kind: source.source_kind,
                source: source.source,
                reference: source.reference,
                contexts: Vec::new(),
            });
        }
        for (from, (_, _, _, package)) in entries.iter().enumerate() {
            let Some(dependencies) = package.get("dependencies") else {
                continue;
            };
            let dependencies = dependencies
                .as_array()
                .ok_or_else(|| structure("dependencies".into()))?;
            for dependency in dependencies {
                let entry = dependency
                    .as_str()
                    .ok_or_else(|| structure("dependency".into()))?;
                let mut parts = entry.splitn(3, ' ');
                let name = parts.next().unwrap_or_default();
                let version = parts.next();
                let source = parts
                    .next()
                    .map(|s| {
                        s.strip_prefix('(')
                            .and_then(|s| s.strip_suffix(')'))
                            .ok_or(s)
                    })
                    .transpose()
                    .map_err(|s| structure(format!("dependency source {s}")))?;
                let mut matches = entries.iter().enumerate().filter(|(_, (n, v, s, _))| {
                    *n == name
                        && version.is_none_or(|x| x == *v)
                        && source.is_none_or(|x| Some(x) == *s)
                });
                let target = match (matches.next(), matches.next()) {
                    (Some((i, _)), None) => Some(i as u32),
                    _ => None,
                };
                evidence.requirements.push(Requirement {
                    file: 0,
                    from: Some(from as u32),
                    ecosystem: Ecosystem::Cargo,
                    namespace: None,
                    name: name.into(),
                    constraint: version.unwrap_or_default().into(),
                    dep_kind: None,
                    resolved_to: target,
                    resolution: target.map(|_| Resolution::LockfileName),
                    source_kind: None,
                    source: None,
                    reference_kind: version.map(|_| ReferenceKind::Version),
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
        // Each member and each other path crate is the one source-less package of its name and version; directness needs
        // every member.
        let locate = |name: &str, version: &str| {
            let mut matches = entries
                .iter()
                .enumerate()
                .filter(|(_, (n, v, s, _))| *n == name && *v == version && s.is_none());
            match (matches.next(), matches.next()) {
                (Some((i, _)), None) => Some(i),
                _ => None,
            }
        };
        let crates = workspace_members(file_path, checkout);
        let members: Option<Vec<(Option<usize>, String)>> = crates.as_ref().map(|c| {
            c.members
                .iter()
                .map(|(name, version, dir)| (locate(name, version), dir.clone()))
                .collect()
        });
        for (i, dir) in members.iter().flatten() {
            if let Some(i) = i {
                evidence.packages[*i].directory = Some(dir.clone());
            }
        }
        for (name, version, dir) in crates.iter().flat_map(|c| &c.path_crates) {
            if let Some(i) = locate(name, version)
                && evidence.packages[i].directory.is_none()
            {
                evidence.packages[i].directory = Some(dir.clone());
            }
        }
        let is_member = members.and_then(|members| {
            let mut is_member = vec![false; entries.len()];
            for (i, _) in members {
                is_member[i?] = true;
            }
            Some(is_member)
        });
        if let Some(is_member) = is_member {
            let mut direct = vec![false; evidence.packages.len()];
            for r in &evidence.requirements {
                if let (Some(from), Some(to)) = (r.from, r.resolved_to)
                    && is_member[from as usize]
                {
                    direct[to as usize] = true;
                }
            }
            for (p, direct) in evidence.packages.iter_mut().zip(direct) {
                p.is_direct = Some(direct);
            }
        }
        Ok(Lockfile {
            version: Some(format!("v{version}")),
            evidence,
        })
    }

    fn published_packages(&self, file_path: &str, content: &str) -> Vec<PublishedPackage> {
        let table: toml::Table = match content.parse() {
            Ok(t) => t,
            Err(_) => return Vec::new(),
        };

        let name = table
            .get("package")
            .and_then(|v| v.as_table())
            .and_then(|p| p.get("name"))
            .and_then(|v| v.as_str());

        match name {
            Some(n) if !n.is_empty() => vec![PublishedPackage {
                name: n.to_string(),
                source_path: file_path.to_string(),
                ecosystem: Ecosystem::Cargo,
                source: PackageSource::ManifestName,
                namespace: None,
            }],
            _ => Vec::new(),
        }
    }
}

/// The local crates of the workspace whose `Cargo.lock` is at `lock_path`, as (name, version, directory).
struct WorkspaceCrates {
    /// The members, by Cargo's rule.
    members: Vec<(String, String, String)>,
    /// The other crates reached through `path` dependencies of members and of these crates: path crates outside the
    /// workspace directory, under an `exclude` entry, or of a root without a `[workspace]` table.
    path_crates: Vec<(String, String, String)>,
}

/// The crates of the workspace whose `Cargo.lock` is at `lock_path`. Members follow Cargo's rule: the package of the
/// `Cargo.toml` beside the lock, and with a `[workspace]` table its `members` (paths or globs of directories holding a
/// `Cargo.toml`) and the path dependencies of members inside the workspace directory, except paths under an `exclude`
/// entry that no `members` entry names. A version may be inherited from `[workspace.package]`, and a missing one is
/// `0.0.0`. `None` when the workspace cannot be established: the root manifest or a member's manifest is unreadable or
/// names no package, a member path has no manifest, or the manifest is malformed. Any other path dependency in the
/// repository is a path crate; one whose manifest is missing, malformed, names no package or inherits its version is
/// left out alone.
fn workspace_members(lock_path: &str, checkout: &dyn Checkout) -> Option<WorkspaceCrates> {
    use crate::checkout::{globbed, join, parent, within};
    let root = parent(lock_path);
    let manifest = |dir: &str| {
        if dir.is_empty() {
            "Cargo.toml".to_string()
        } else {
            format!("{dir}/Cargo.toml")
        }
    };
    let read = |dir: &str| checkout.read(&manifest(dir))?.parse::<toml::Table>().ok();
    let root_table = read(root)?;
    let workspace = match root_table.get("workspace") {
        None => None,
        Some(w) => Some(w.as_table()?),
    };
    let paths = |key: &str| -> Option<Vec<&str>> {
        match workspace.and_then(|w| w.get(key)) {
            None => Some(Vec::new()),
            Some(list) => list.as_array()?.iter().map(|v| v.as_str()).collect(),
        }
    };
    let (members, exclude) = (paths("members")?, paths("exclude")?);
    let named = |dir: &str| {
        members
            .iter()
            .any(|m| join(root, m).is_some_and(|m| within(dir, &m)))
    };
    let excluded = |dir: &str| {
        !named(dir)
            && exclude
                .iter()
                .any(|e| join(root, e).is_some_and(|e| within(dir, &e)))
    };
    let inherited = workspace
        .and_then(|w| w.get("package"))
        .and_then(|p| p.get("version"))
        .and_then(|v| v.as_str());
    let workspace_paths = workspace
        .and_then(|w| w.get("dependencies"))
        .and_then(|d| d.as_table());
    let manifests: std::collections::BTreeSet<String> = checkout
        .files_named(root, "Cargo.toml")
        .into_iter()
        .collect();
    // The directories a crate's `path` dependencies name, with whether the entry inherits from the workspace root.
    let path_dependencies = |table: &toml::Table, dir: &str| -> Vec<(String, bool)> {
        let mut tables = vec![table];
        if let Some(targets) = table.get("target").and_then(|t| t.as_table()) {
            tables.extend(targets.values().filter_map(|t| t.as_table()));
        }
        let mut found = Vec::new();
        for section in tables.into_iter().flat_map(|t| {
            ["dependencies", "dev-dependencies", "build-dependencies"]
                .into_iter()
                .filter_map(|s| t.get(s)?.as_table())
        }) {
            for (key, value) in section {
                let Some(value) = value.as_table() else {
                    continue;
                };
                let inherits = value.get("workspace").and_then(|w| w.as_bool()) == Some(true);
                let path = if inherits {
                    workspace_paths
                        .and_then(|d| d.get(key))
                        .and_then(|d| d.get("path"))
                        .and_then(|p| p.as_str())
                        .and_then(|p| join(root, p))
                } else {
                    value
                        .get("path")
                        .and_then(|p| p.as_str())
                        .and_then(|p| join(dir, p))
                };
                found.extend(path.map(|p| (p, inherits)));
            }
        }
        found
    };
    let mut queue = std::collections::VecDeque::new();
    if root_table.contains_key("package") {
        queue.push_back(root.to_string());
    }
    for member in &members {
        if member.contains(['*', '?', '[']) {
            for path in globbed(checkout, root, "Cargo.toml", &[member])? {
                queue.push_back(parent(&path).to_string());
            }
        } else {
            let dir = join(root, member)?;
            if !manifests.contains(&manifest(&dir)) {
                return None;
            }
            queue.push_back(dir);
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut found = Vec::new();
    let mut others = std::collections::VecDeque::new();
    while let Some(dir) = queue.pop_front() {
        if excluded(&dir) || !seen.insert(dir.clone()) {
            continue;
        }
        let table = if dir == root {
            root_table.clone()
        } else {
            read(&dir)?
        };
        let package = table.get("package")?.as_table()?;
        let name = package.get("name")?.as_str()?;
        let version = match package.get("version") {
            None => "0.0.0",
            Some(toml::Value::String(v)) => v.as_str(),
            Some(toml::Value::Table(t)) if t.get("workspace")?.as_bool()? => inherited?,
            Some(_) => return None,
        };
        found.push((name.to_string(), version.to_string(), dir.clone()));
        for (path, _) in path_dependencies(&table, &dir) {
            if workspace.is_none() || !within(&path, root) || excluded(&path) {
                others.push_back(path);
                continue;
            }
            if !manifests.contains(&manifest(&path)) {
                return None;
            }
            queue.push_back(path);
        }
    }
    // Path crates are not members: they only state where they live. Their `workspace = true` entries and inherited
    // versions belong to another workspace, so only written versions and plain `path` dependencies are read.
    let mut path_crates = Vec::new();
    while let Some(dir) = others.pop_front() {
        if !seen.insert(dir.clone()) {
            continue;
        }
        let Some(table) = read(&dir) else {
            continue;
        };
        let Some(package) = table.get("package").and_then(|p| p.as_table()) else {
            continue;
        };
        let Some(name) = package.get("name").and_then(|n| n.as_str()) else {
            continue;
        };
        let version = match package.get("version") {
            None => "0.0.0",
            Some(toml::Value::String(v)) => v.as_str(),
            Some(_) => continue,
        };
        path_crates.push((name.to_string(), version.to_string(), dir.clone()));
        others.extend(
            path_dependencies(&table, &dir)
                .into_iter()
                .filter(|(_, inherits)| !inherits)
                .map(|(p, _)| p),
        );
    }
    Some(WorkspaceCrates {
        members: found,
        path_crates,
    })
}

/// The dependency tables of a manifest with their kinds, in declaration order: the top-level sections, then each
/// target's.
fn dependency_tables(table: &toml::Table) -> Vec<(&toml::Table, DepKind)> {
    const SECTIONS: [(&str, DepKind); 3] = [
        ("dependencies", DepKind::Runtime),
        ("dev-dependencies", DepKind::Dev),
        ("build-dependencies", DepKind::Build),
    ];
    let mut tables = vec![table];
    if let Some(targets) = table.get("target").and_then(|v| v.as_table()) {
        tables.extend(targets.values().filter_map(|t| t.as_table()));
    }
    tables
        .into_iter()
        .flat_map(|t| {
            SECTIONS
                .iter()
                .filter_map(|&(section, kind)| Some((t.get(section)?.as_table()?, kind)))
        })
        .collect()
}

/// The workspace root of a member manifest, as Cargo finds it: the directory `package.workspace` names, else the
/// nearest directory at or above the manifest whose `Cargo.toml` has a `[workspace]` table. Returns the root
/// manifest's path and table; `None` when it is not in the checkout or does not parse.
fn workspace_root(
    file_path: &str,
    content: &str,
    checkout: &dyn Checkout,
) -> Option<(String, std::rc::Rc<toml::Table>)> {
    use crate::checkout::{join, parent, parsed};
    let manifest = |dir: &str| {
        if dir.is_empty() {
            "Cargo.toml".to_string()
        } else {
            format!("{dir}/Cargo.toml")
        }
    };
    let read = |path: &str| {
        let own = (path == file_path).then_some(content);
        parsed(checkout, path, own, |c| c.parse::<toml::Table>().ok())
    };
    let own = read(file_path)?;
    if let Some(dir) = own
        .get("package")
        .and_then(|p| p.get("workspace"))
        .and_then(|w| w.as_str())
    {
        let path = manifest(&join(parent(file_path), dir)?);
        let table = read(&path).filter(|t| t.contains_key("workspace"))?;
        return Some((path, table));
    }
    let mut dir = parent(file_path);
    loop {
        let path = manifest(dir);
        if let Some(table) = read(&path).filter(|t| t.contains_key("workspace")) {
            return Some((path, table));
        }
        if dir.is_empty() {
            return None;
        }
        dir = parent(dir);
    }
}

/// Fills a `workspace = true` requirement from its `[workspace.dependencies]` entry in the root manifest `root`: the
/// package the entry names, its source, and its version as supplied. `None` when the entry's URL does not parse.
fn inherit(r: &mut Requirement, root: &str, entry: &toml::Value) -> Option<()> {
    let table = entry.as_table();
    let key = |k: &str| table.and_then(|t| t.get(k)).and_then(|v| v.as_str());
    let version = match entry {
        toml::Value::String(v) => v.as_str(),
        _ => key("version").unwrap_or(""),
    };
    let provenance = manifest_source(table, version)?;
    if let Some(package) = key("package") {
        r.name = package.into();
    }
    r.source_kind = provenance.source_kind;
    r.source = provenance.source;
    r.reference_kind = provenance.reference_kind;
    r.reference = provenance.reference;
    if !version.trim().is_empty() {
        r.supplied = Some(Supplied {
            value: version.into(),
            path: root.into(),
            property: None,
        });
    }
    Some(())
}

fn extract_cargo_deps(
    root: &PackageId,
    deps: &toml::Table,
    dep_kind: DepKind,
    file_path: &str,
    edges: &mut Vec<ResolvedEdge>,
) -> Result<(), DepParseError> {
    for (name, value) in deps {
        let table = value.as_table();
        let key = |k: &str| table.and_then(|t| t.get(k)?.as_str());
        let workspace = table
            .and_then(|t| t.get("workspace"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let version = match value {
            toml::Value::String(v) => v.clone(),
            toml::Value::Table(_) if !workspace => key("version").unwrap_or("").to_string(),
            _ => String::new(),
        };
        let provenance = if workspace {
            Provenance::default()
        } else {
            manifest_source(table, &version).ok_or_else(|| invalid(file_path))?
        };

        edges.push(ResolvedEdge {
            from: root.clone(),
            to: PackageId {
                ecosystem: Ecosystem::Cargo,
                name: key("package").unwrap_or(name).to_owned(),
                version,
                namespace: None,
            },
            dep_kind,
            resolution_kind: ResolutionKind::Declared,
            source_path: file_path.to_string(),
            evidence_kind: DependencyEvidenceKind::ManifestDeclared,
            is_direct: None,
            provenance,
            context: None,
        });
    }
    Ok(())
}

fn source(
    kind: SourceKind,
    source: Option<String>,
    reference_kind: Option<ReferenceKind>,
    reference: Option<String>,
) -> Provenance {
    Provenance {
        source_kind: Some(kind),
        source,
        reference_kind,
        reference,
        hashes: Vec::new(),
    }
}

/// A git reference: `rev` is a commit when it is a full commit id, otherwise symbolic like `tag` and `branch`; none
/// names the default branch.
fn git_reference(rev: Option<&str>, symbolic: Option<&str>) -> (ReferenceKind, Option<String>) {
    match (rev, symbolic) {
        (Some(rev), _) if is_commit(rev) => (ReferenceKind::Commit, Some(rev.into())),
        (Some(r), _) | (None, Some(r)) => (ReferenceKind::Symbolic, Some(r.into())),
        (None, None) => (ReferenceKind::Symbolic, None),
    }
}

/// A Cargo.toml dependency's source: `git`, `path`, a named `registry`, or crates.io; a version requirement `=x.y.z`
/// names one version and any other a range.
fn manifest_source(table: Option<&toml::Table>, version: &str) -> Option<Provenance> {
    let key = |k: &str| table.and_then(|t| t.get(k)).and_then(|v| v.as_str());
    if let Some(url) = key("git") {
        let (kind, reference) = git_reference(key("rev"), key("tag").or(key("branch")));
        return Some(source(
            SourceKind::Git,
            Some(sanitize::locator(url)?),
            Some(kind),
            reference,
        ));
    }
    if let Some(path) = key("path") {
        return Some(source(
            SourceKind::Local,
            Some(path.into()),
            Some(ReferenceKind::Location),
            None,
        ));
    }
    let kind = if cargo_exact(version) {
        Some(ReferenceKind::Version)
    } else {
        (!version.is_empty()).then_some(ReferenceKind::Range)
    };
    Some(source(
        SourceKind::Registry,
        key("registry").map(Into::into),
        kind,
        None,
    ))
}

/// A Cargo.lock `source`: `registry+` and `sparse+` URLs are registries; `git+URL?…#<commit>` names the locked
/// commit, or the `rev`, `tag` or `branch` query when there is no fragment; no source is a path or workspace package.
fn lock_source(value: Option<&str>) -> Option<Provenance> {
    let Some(value) = value else {
        return Some(source(SourceKind::Local, None, None, None));
    };
    if value.starts_with("registry+") || value.starts_with("sparse+") {
        return Some(source(
            SourceKind::Registry,
            Some(sanitize::locator(value)?),
            None,
            None,
        ));
    }
    if value.starts_with("git+") {
        let fragment = value
            .split_once('#')
            .map(|(_, f)| f)
            .filter(|f| !f.is_empty());
        let query = |k| sanitize::query(value, k);
        let (kind, reference) = match fragment {
            Some(commit) => git_reference(Some(commit), None),
            None => git_reference(
                query("rev").as_deref(),
                query("tag").or_else(|| query("branch")).as_deref(),
            ),
        };
        return Some(source(
            SourceKind::Git,
            Some(sanitize::locator(value)?),
            Some(kind),
            reference,
        ));
    }
    Some(Provenance::default())
}

fn invalid(file_path: &str) -> DepParseError {
    DepParseError::InvalidValue {
        file_path: file_path.into(),
    }
}

/// Whether a Cargo version requirement names exactly one version (`=` with a full version).
pub(crate) fn cargo_exact(constraint: &str) -> bool {
    static EXACT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^=\s*(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$",
        )
        .expect("cargo exact version regex")
    });
    EXACT.is_match(constraint.trim())
}

#[cfg(test)]
#[path = "../../tests/unit/ecosystems/rust.rs"]
mod unit_tests;
