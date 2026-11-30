//! `bun.lock` text lockfile versions 1 to 3, whose requirements resolve by Bun's install path rule.

use std::collections::HashMap;

use crate::ecosystems::Lockfile;
use crate::error::DepParseError;
use crate::payload::{FileEvidence, Resolution, SourceKind, is_commit};
use crate::sanitize;
use crate::types::DepKind;

use super::lockfile::{
    NPM_SECTIONS, invalid, locate, mark_direct, name_aliases, push_package, requirement, structure,
    syntax, unsupported,
};
use super::spec::{
    descriptor_name, git, integrity, local, npm_spec, package_name, provenance, semver, url,
};

/// bun.lock, text lockfile versions 1 to 3: `packages` is keyed by install path (`a/b` is `b` installed below `a`) and
/// each row starts with `name@resolution`, followed by the fields of its resolution kind. Requirements resolve by Bun's
/// path rule: the root workspace's at the root, another workspace's below the workspace's name and then at the root (an
/// unlinked workspace, whose name is another package's path, below `./name`), a package's from its own path up to the
/// root. A `catalog:` reference resolves like any other requirement: the path records what was installed for it.
/// Peer dependencies stay unresolved. Every workspace except the root is a project: its `workspace:` row, or a `local`
/// package at its directory when the lockfile has none, named by the workspace's `name`, else by the directory.
pub(super) fn bun_lock(file_path: &str, content: &str) -> Result<Lockfile, DepParseError> {
    let data: serde_json::Value = serde_json::from_str(&without_trailing_commas(content))
        .map_err(|e| syntax(file_path, e))?;
    let version = data.get("lockfileVersion").and_then(|v| v.as_u64());
    if !matches!(version, Some(1..=3)) {
        let version = version.map_or_else(|| "unknown".into(), |v| v.to_string());
        return Err(unsupported(file_path, "bun.lock", version));
    }
    let mut evidence = FileEvidence::default();
    let mut index = HashMap::<&str, u32>::new();
    let mut workspaces = HashMap::<&str, u32>::new();
    let mut projects = Vec::new();
    let mut infos = Vec::new();
    for (key, row) in json_map(file_path, &data, "packages")?
        .into_iter()
        .flatten()
    {
        let malformed = || structure(file_path, format!("package {key}"));
        let row = row.as_array().ok_or_else(malformed)?;
        let id = row.first().and_then(|v| v.as_str()).ok_or_else(malformed)?;
        let name = descriptor_name(id).ok_or_else(malformed)?;
        let resolution = &id[name.len() + 1..];
        let text = |i: usize| row.get(i).and_then(|v| v.as_str());
        // Row layouts by resolution: npm `[id, registry, info, integrity]` (an empty registry is the default one),
        // workspace `[id]`, git and GitHub `[id, info, resolved, integrity]`, tarball `[id, info, integrity]`, link and
        // folder `[id, info]`, root `[id, bin]`.
        let (version, mut provenance, info, hash) = if resolution.starts_with("root:") {
            continue;
        } else if let Some(path) = resolution.strip_prefix("workspace:") {
            workspaces.insert(path, evidence.packages.len() as u32);
            (String::new(), local(resolution), None, None)
        } else if resolution.starts_with("link:") || resolution.starts_with("file:") {
            (String::new(), local(resolution), row.get(1), None)
        } else if resolution.starts_with("git+") || resolution.starts_with("github:") {
            let (base, fragment) = resolution
                .split_once('#')
                .map_or((resolution, None), |(b, f)| (b, Some(f)));
            let resolved = text(2).filter(|r| is_commit(r)).or(fragment);
            let p = git(base, resolved).ok_or_else(|| invalid(file_path))?;
            (String::new(), p, row.get(1), text(3))
        } else if resolution.starts_with("http://") || resolution.starts_with("https://") {
            let p = url(resolution).ok_or_else(|| invalid(file_path))?;
            (String::new(), p, row.get(1), text(2))
        } else if semver(resolution) {
            let registry = match text(1).filter(|r| !r.is_empty()) {
                Some(r) => Some(sanitize::locator(r).ok_or_else(|| invalid(file_path))?),
                None => None,
            };
            let p = provenance(Some(SourceKind::Registry), registry, None, None);
            (resolution.to_string(), p, row.get(2), text(3))
        } else {
            (String::new(), local(resolution), row.get(1), text(2))
        };
        if let Some(value) = hash.filter(|h| !h.is_empty()) {
            provenance
                .hashes
                .extend(integrity(value).collect::<Vec<_>>());
        }
        let package = evidence.packages.len() as u32;
        index.insert(key, package);
        projects.push(resolution.starts_with("workspace:"));
        push_package(
            &mut evidence,
            name.into(),
            version,
            key.clone(),
            None,
            provenance,
        );
        infos.push((package, key.as_str(), info));
    }
    let lookup = |paths: Vec<String>| paths.iter().find_map(|p| index.get(p.as_str()).copied());
    let mut requirements = Vec::new();
    for (path, workspace) in json_map(file_path, &data, "workspaces")?
        .into_iter()
        .flatten()
    {
        let from = if path.is_empty() {
            None
        } else if let Some(&project) = workspaces.get(path.as_str()) {
            Some(project)
        } else {
            let project = evidence.packages.len() as u32;
            let name = workspace
                .get("name")
                .and_then(|v| v.as_str())
                .filter(|n| package_name(n));
            push_package(
                &mut evidence,
                name.map_or_else(|| path.clone(), Into::into),
                String::new(),
                path.clone(),
                None,
                local(path),
            );
            projects.push(true);
            Some(project)
        };
        let prefix = match (from, workspace.get("name").and_then(|v| v.as_str())) {
            (Some(from), Some(name)) if index.get(name) == Some(&from) => Some(name.to_string()),
            (Some(_), Some(name)) => Some(format!("./{name}")),
            _ => None,
        };
        for (section, kind) in NPM_SECTIONS {
            for (name, spec) in json_map(file_path, workspace, section)?
                .into_iter()
                .flatten()
            {
                let spec = spec.as_str().ok_or_else(|| structure(file_path, section))?;
                let mut paths: Vec<String> = prefix.iter().map(|p| format!("{p}/{name}")).collect();
                paths.push(name.clone());
                let target = (kind != DepKind::Peer).then(|| lookup(paths)).flatten();
                let provenance = npm_spec(spec).ok_or_else(|| invalid(file_path))?;
                requirements.push(requirement(
                    from,
                    name,
                    spec.into(),
                    provenance,
                    Some(kind),
                    target,
                    Resolution::LockfilePath,
                ));
            }
        }
    }
    for (package, path, info) in infos {
        let Some(info) = info else {
            continue;
        };
        for (section, kind) in [
            ("dependencies", DepKind::Runtime),
            ("optionalDependencies", DepKind::Optional),
            ("peerDependencies", DepKind::Peer),
        ] {
            for (name, spec) in json_map(file_path, info, section)?.into_iter().flatten() {
                let spec = spec.as_str().ok_or_else(|| structure(file_path, section))?;
                let target = (kind != DepKind::Peer)
                    .then(|| lookup(bun_paths(path, name)))
                    .flatten();
                let provenance = npm_spec(spec).ok_or_else(|| invalid(file_path))?;
                requirements.push(requirement(
                    Some(package),
                    name,
                    spec.into(),
                    provenance,
                    Some(kind),
                    target,
                    Resolution::LockfilePath,
                ));
            }
        }
    }
    evidence.requirements = requirements;
    mark_direct(&mut evidence, &projects);
    locate(&mut evidence, file_path);
    name_aliases(&mut evidence);
    Ok(Lockfile {
        version: Some(format!("v{}", version.unwrap_or_default())),
        evidence,
    })
}

/// bun.lock without the trailing commas Bun writes before `}` and `]`, outside strings, so that it reads as JSON.
fn without_trailing_commas(content: &str) -> String {
    let bytes = content.as_bytes();
    let mut out = String::with_capacity(content.len());
    let (mut in_string, mut escaped, mut start) = (false, false, 0);
    for (i, &b) in bytes.iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else if b == b'"' {
            in_string = true;
        } else if b == b','
            && bytes[i + 1..]
                .iter()
                .find(|c| !c.is_ascii_whitespace())
                .is_some_and(|c| matches!(c, b'}' | b']'))
        {
            out.push_str(&content[start..i]);
            start = i + 1;
        }
    }
    out.push_str(&content[start..]);
    out
}

fn json_map<'a>(
    file_path: &str,
    value: &'a serde_json::Value,
    field: &str,
) -> Result<Option<&'a serde_json::Map<String, serde_json::Value>>, DepParseError> {
    match value.get(field) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(v) => v
            .as_object()
            .map(Some)
            .ok_or_else(|| structure(file_path, field)),
    }
}

/// The install paths where Bun looks for the dependency `name` of the package installed at `path`, nearest first:
/// below the package, below each of its ancestors, then at the root. A scoped name is one path segment.
fn bun_paths(path: &str, name: &str) -> Vec<String> {
    let parts: Vec<&str> = path.split('/').collect();
    let mut ends = Vec::new();
    let mut i = 0;
    while i < parts.len() {
        let mut end = ends.last().map_or(0, |e| e + 1) + parts[i].len();
        if parts[i].starts_with('@') && i + 1 < parts.len() {
            i += 1;
            end += 1 + parts[i].len();
        }
        ends.push(end);
        i += 1;
    }
    let mut paths: Vec<String> = ends
        .iter()
        .rev()
        .map(|&end| format!("{}/{name}", &path[..end]))
        .collect();
    paths.push(name.into());
    paths
}
