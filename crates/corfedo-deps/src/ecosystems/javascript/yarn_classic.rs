//! Classic `yarn.lock` (version 1), whose requirements resolve to the entry whose key lists them, and the workspace
//! Yarn 1 reads from the `package.json` beside the lockfile.

use std::collections::{HashMap, HashSet};

use crate::checkout::Checkout;
use crate::ecosystems::Lockfile;
use crate::error::DepParseError;
use crate::payload::{FileEvidence, HashKind, Requirement, Resolution, SourceKind};
use crate::sanitize;
use crate::types::{DepKind, Provenance};

use super::lockfile::{
    NPM_SECTIONS, invalid, locate, mark_direct, name_aliases, push_package, requirement, structure,
    syntax,
};
use super::spec::{descriptor_name, git, integrity, is_git_url, local, npm_spec, package_name};

/// Splits a classic Yarn line into its items: quoted JSON strings or bare words, separated by `separator`.
fn yarn_items(text: &str, separator: char) -> Option<Vec<String>> {
    let mut items = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        if rest.starts_with('"') {
            let mut end = None;
            let mut escaped = false;
            for (i, c) in rest.char_indices().skip(1) {
                match c {
                    '\\' if !escaped => escaped = true,
                    '"' if !escaped => {
                        end = Some(i);
                        break;
                    }
                    _ => escaped = false,
                }
            }
            let end = end?;
            items.push(serde_json::from_str::<String>(&rest[..=end]).ok()?);
            rest = &rest[end + 1..];
        } else {
            let end = rest.find(separator).unwrap_or(rest.len());
            items.push(rest[..end].trim().to_string());
            rest = &rest[end..];
        }
        let separated = if separator == ' ' {
            rest.starts_with(' ').then_some(rest)
        } else {
            rest.trim_start().strip_prefix(separator)
        };
        match separated {
            Some(next) if !next.trim().is_empty() => rest = next.trim_start(),
            None if rest.trim().is_empty() => rest = "",
            _ => return None,
        }
    }
    Some(items)
}

/// Classic yarn.lock: each entry is keyed by the descriptors it satisfies; a requirement `name@range` resolves to
/// the entry whose key lists it. The lockfile records no workspace: the dependencies of the `package.json` beside it
/// are its root requirements, and each workspace (`yarn_workspace`) is a `local` package at its directory, named by its
/// `name`, that owns its requirements. A registry requirement no entry locks resolves to the workspace of that name,
/// which Yarn links instead of locking; peer dependencies stay unresolved. A package is direct when a root or
/// workspace requirement resolves to it, and only `true` is stated when a globbed manifest could not be read.
pub(super) fn yarn_classic(
    file_path: &str,
    content: &str,
    checkout: &dyn Checkout,
) -> Result<Lockfile, DepParseError> {
    struct Entry {
        keys: Vec<String>,
        version: Option<String>,
        resolved: Option<String>,
        integrity: Option<String>,
        requirements: Vec<(String, String, DepKind)>,
    }
    let mut entries: Vec<Entry> = Vec::new();
    let mut section: Option<Option<DepKind>> = None;
    for (number, line) in content.lines().enumerate() {
        let bad = || syntax(file_path, format!("line {}", number + 1));
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        let text = line.trim();
        match indent {
            0 => {
                let keys =
                    yarn_items(text.strip_suffix(':').ok_or_else(bad)?, ',').ok_or_else(bad)?;
                if keys.is_empty() {
                    return Err(bad());
                }
                entries.push(Entry {
                    keys,
                    version: None,
                    resolved: None,
                    integrity: None,
                    requirements: Vec::new(),
                });
                section = None;
            }
            2 => {
                let entry = entries.last_mut().ok_or_else(bad)?;
                if let Some(name) = text.strip_suffix(':') {
                    section = Some(match name {
                        "dependencies" => Some(DepKind::Runtime),
                        "optionalDependencies" => Some(DepKind::Optional),
                        _ => None,
                    });
                } else {
                    let field = yarn_items(text, ' ')
                        .filter(|f| f.len() == 2)
                        .ok_or_else(bad)?;
                    match field[0].as_str() {
                        "version" => entry.version = Some(field[1].clone()),
                        "resolved" => entry.resolved = Some(field[1].clone()),
                        "integrity" => entry.integrity = Some(field[1].clone()),
                        _ => {}
                    }
                    section = None;
                }
            }
            4 => {
                let entry = entries.last_mut().ok_or_else(bad)?;
                let field = yarn_items(text, ' ')
                    .filter(|f| f.len() == 2)
                    .ok_or_else(bad)?;
                match section {
                    Some(Some(kind)) => {
                        entry
                            .requirements
                            .push((field[0].clone(), field[1].clone(), kind))
                    }
                    Some(None) => {}
                    None => return Err(bad()),
                }
            }
            _ => return Err(bad()),
        }
    }
    let mut keys = HashMap::<&str, u32>::new();
    let mut evidence = FileEvidence::default();
    for (i, entry) in entries.iter().enumerate() {
        for key in &entry.keys {
            if keys.insert(key, i as u32).is_some() {
                return Err(structure(file_path, format!("duplicate key {key}")));
            }
        }
        let name = descriptor_name(&entry.keys[0])
            .ok_or_else(|| structure(file_path, format!("key {}", entry.keys[0])))?;
        let version = entry
            .version
            .clone()
            .ok_or_else(|| structure(file_path, format!("version of {}", entry.keys[0])))?;
        let provenance =
            yarn_classic_resolved(entry.resolved.as_deref(), entry.integrity.as_deref())
                .ok_or_else(|| invalid(file_path))?;
        push_package(
            &mut evidence,
            name.into(),
            version,
            entry.keys[0].clone(),
            None,
            provenance,
        );
    }
    let workspace = yarn_workspace(file_path, checkout);
    let mut members = HashMap::<String, u32>::new();
    let mut projects = vec![false; evidence.packages.len()];
    for member in workspace.iter().flat_map(|w| &w.members) {
        members.insert(member.name.clone(), evidence.packages.len() as u32);
        push_package(
            &mut evidence,
            member.name.clone(),
            String::new(),
            member.dir.clone(),
            None,
            local(&member.dir),
        );
        projects.push(true);
    }
    // Yarn 1 links a registry requirement to the workspace it names when no entry locks it, and never installs peers.
    let resolve = |r: &mut Requirement| {
        let target = if r.dep_kind == Some(DepKind::Peer) {
            None
        } else if let Some(&entry) = keys.get(format!("{}@{}", r.name, r.constraint).as_str()) {
            Some((entry, Resolution::LockfileEntry))
        } else if r.source_kind == Some(SourceKind::Registry) {
            members
                .get(r.name.as_str())
                .map(|&member| (member, Resolution::LockfileName))
        } else {
            None
        };
        r.resolved_to = target.map(|(t, _)| t);
        r.resolution = target.map(|(_, resolution)| resolution);
    };
    for (i, entry) in entries.iter().enumerate() {
        for (name, range, kind) in &entry.requirements {
            let mut r = requirement(
                Some(i as u32),
                name,
                range.clone(),
                npm_spec(range).ok_or_else(|| invalid(file_path))?,
                Some(*kind),
                None,
                Resolution::LockfileEntry,
            );
            resolve(&mut r);
            evidence.requirements.push(r);
        }
    }
    if let Some(workspace) = workspace {
        let owned = workspace.members.into_iter().map(|m| {
            let from = members[m.name.as_str()];
            (Some(from), m.requirements)
        });
        for (from, requirements) in std::iter::once((None, workspace.root)).chain(owned) {
            for mut r in requirements {
                r.from = from;
                resolve(&mut r);
                evidence.requirements.push(r);
            }
        }
        mark_direct(&mut evidence, &projects);
        if !workspace.complete {
            for p in &mut evidence.packages {
                p.is_direct = p.is_direct.filter(|&direct| direct);
            }
        }
    }
    locate(&mut evidence, file_path);
    name_aliases(&mut evidence);
    Ok(Lockfile {
        version: Some("v1".into()),
        evidence,
    })
}

/// Classic Yarn: a git `resolved` URL names the commit in its fragment; the fragment of any other URL is the
/// tarball's SHA-1. An `http(s)` tarball does not say whether it comes from a registry.
fn yarn_classic_resolved(
    resolved: Option<&str>,
    integrity_value: Option<&str>,
) -> Option<Provenance> {
    let mut p = match resolved {
        Some(r) if is_git_url(r) || r.starts_with("ssh://") => {
            let (base, fragment) = r.split_once('#').map_or((r, None), |(b, f)| (b, Some(f)));
            git(base, fragment)?
        }
        Some(r) if r.starts_with("file:") => local(r),
        Some(r) => {
            let mut p = Provenance::default();
            if let Some((_, fragment)) = r.split_once('#').filter(|(_, f)| !f.is_empty()) {
                p.hashes.push((HashKind::YarnTarballSha1, fragment.into()));
            }
            p
        }
        None => Provenance::default(),
    };
    if let Some(value) = integrity_value {
        p.hashes.extend(integrity(value));
    }
    Some(p)
}

/// The workspace a classic yarn.lock covers, as Yarn 1 reads it.
struct YarnWorkspace {
    /// The requirements of the `package.json` beside the lockfile, unresolved and as written.
    root: Vec<Requirement>,
    /// The workspaces, in path order.
    members: Vec<YarnMember>,
    /// Whether every manifest the `workspaces` globs name could be read; a member left out may make a package direct.
    complete: bool,
}

struct YarnMember {
    /// The directory relative to the lockfile's.
    dir: String,
    name: String,
    requirements: Vec<Requirement>,
}

/// The workspace of a classic yarn.lock: the `package.json` beside it, and, when that manifest is private, the
/// workspaces its `workspaces` globs name (a list, or the `packages` list of an object). Yarn 1 ignores a globbed
/// manifest without `name` or `version`; one that cannot be read or declares invalid dependencies is left out and
/// makes the workspace incomplete. `None` when the root manifest cannot be read, its dependencies or globs are invalid,
/// or two workspaces share a name, which Yarn refuses.
fn yarn_workspace(lock_path: &str, checkout: &dyn Checkout) -> Option<YarnWorkspace> {
    use crate::checkout::{globbed, parent};
    let root = parent(lock_path);
    let read = |path: &str| {
        serde_json::from_str::<serde_json::Value>(&checkout.read(path)?)
            .ok()
            .filter(|m| m.is_object())
    };
    let root_path = if root.is_empty() {
        "package.json".to_string()
    } else {
        format!("{root}/package.json")
    };
    let manifest = read(&root_path)?;
    let patterns = match manifest.get("workspaces") {
        None => Vec::new(),
        Some(serde_json::Value::Object(w)) => match w.get("packages") {
            None => Vec::new(),
            Some(p) => p
                .as_array()?
                .iter()
                .map(|v| v.as_str())
                .collect::<Option<_>>()?,
        },
        Some(w) => w
            .as_array()?
            .iter()
            .map(|v| v.as_str())
            .collect::<Option<_>>()?,
    };
    let mut workspace = YarnWorkspace {
        root: yarn_requirements(&manifest)?,
        members: Vec::new(),
        complete: true,
    };
    // Yarn 1 enables workspaces only in a private project.
    if patterns.is_empty() || !truthy(manifest.get("private")) {
        return Some(workspace);
    }
    let mut names = HashSet::new();
    for path in globbed(checkout, root, "package.json", &patterns)? {
        let Some(manifest) = read(&path) else {
            workspace.complete = false;
            continue;
        };
        let (Some(name), Some(version)) = (
            yarn_field(manifest.get("name")),
            yarn_field(manifest.get("version")),
        ) else {
            continue;
        };
        let (Some(name), Some(_), Some(requirements)) =
            (name, version, yarn_requirements(&manifest))
        else {
            workspace.complete = false;
            continue;
        };
        if !names.insert(name.clone()) {
            return None;
        }
        let dir = parent(&path);
        let dir = if root.is_empty() {
            dir
        } else {
            &dir[root.len() + 1..]
        };
        workspace.members.push(YarnMember {
            dir: dir.into(),
            name,
            requirements,
        });
    }
    Some(workspace)
}

/// A manifest field Yarn 1 reads as set: `None` when it is absent or empty, `Some(None)` when it is set but no valid
/// package name or version text.
fn yarn_field(value: Option<&serde_json::Value>) -> Option<Option<String>> {
    match value? {
        serde_json::Value::Null | serde_json::Value::Bool(false) => None,
        serde_json::Value::String(s) if s.is_empty() => None,
        serde_json::Value::String(s) => Some(package_name(s).then(|| s.clone())),
        _ => Some(None),
    }
}

/// Whether a JSON value is truthy as JavaScript reads it.
fn truthy(value: Option<&serde_json::Value>) -> bool {
    match value {
        None | Some(serde_json::Value::Null) | Some(serde_json::Value::Bool(false)) => false,
        Some(serde_json::Value::String(s)) => !s.is_empty(),
        Some(serde_json::Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(_) => true,
    }
}

/// A manifest's dependencies as unresolved requirements, as written; `None` when they are not valid evidence.
fn yarn_requirements(manifest: &serde_json::Value) -> Option<Vec<Requirement>> {
    let mut evidence = FileEvidence::default();
    for (section, kind) in NPM_SECTIONS {
        let Some(dependencies) = manifest.get(section) else {
            continue;
        };
        for (name, range) in dependencies.as_object()? {
            let range = match range {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let provenance = npm_spec(&range)?;
            evidence.requirements.push(requirement(
                None,
                name,
                range,
                provenance,
                Some(kind),
                None,
                Resolution::LockfileEntry,
            ));
        }
    }
    // Keys are matched against the constraints as written; the registry sanitizes the whole evidence afterwards.
    let mut checked = evidence.clone();
    crate::spec::complete(&mut checked);
    (sanitize::evidence(&mut checked).is_some() && checked.check_values())
        .then_some(evidence.requirements)
}
