//! `pnpm-lock.yaml` versions 6 and 9, whose requirements resolve by their locked version reference, and the workspace
//! projects its importers name.

use std::collections::{HashMap, HashSet};

use serde::Deserialize;

use crate::checkout::Checkout;
use crate::ecosystems::Lockfile;
use crate::error::DepParseError;
use crate::payload::{FileEvidence, ReferenceKind, Resolution, SourceKind};
use crate::types::{DepKind, Provenance};

use super::lockfile::{
    invalid, locate, mark_direct, name_aliases, push_package, requirement, structure, syntax,
    unsupported, yaml_map, yaml_text,
};
use super::spec::{
    descriptor_name, git, integrity, local, npm_spec, package_name, provenance, semver, url,
};

/// pnpm-lock.yaml v6 and v9: installed instances are the `packages` entries (v6) or `snapshots` entries (v9), keyed
/// with their peer suffixes. Importers list each dependency's locked version reference, which names an entry, as do
/// the instances' own dependencies. The root importer (`.`) is the lockfile root. Every other importer is a workspace
/// project that owns its requirements: a `local` package at the importer's directory, named by the `name` of the
/// directory's `package.json` (the lockfile records no project name), else by the directory. A `link:` reference names
/// a directory, relative to the importer's directory in an importer and to the lockfile's directory in an instance's
/// dependencies, and resolves to the importer there; a link to any other directory stays unresolved.
pub(super) fn pnpm_lock(
    file_path: &str,
    content: &str,
    checkout: &dyn Checkout,
) -> Result<Lockfile, DepParseError> {
    let data = pnpm_main_document(file_path, content)?;
    let version = data
        .get("lockfileVersion")
        .and_then(yaml_text)
        .unwrap_or_else(|| "unknown".into());
    let v9 = match version.split('.').next() {
        Some("6") => false,
        Some("9") => true,
        _ => return Err(unsupported(file_path, "pnpm-lock.yaml", version)),
    };
    let metadata = yaml_map(file_path, &data, "packages")?;
    let instances = if v9 {
        yaml_map(file_path, &data, "snapshots")?
    } else {
        metadata
    };
    let mut evidence = FileEvidence::default();
    let mut index = HashMap::<&str, u32>::new();
    let mut peers = Vec::new();
    for (key, value) in instances.into_iter().flatten() {
        let key = key
            .as_str()
            .ok_or_else(|| structure(file_path, "entry key"))?;
        let (key_name, key_version) =
            pnpm_key(key).ok_or_else(|| structure(file_path, format!("entry {key}")))?;
        let meta = if v9 {
            metadata.and_then(|m| m.get(format!("{key_name}@{key_version}").as_str()))
        } else {
            Some(value)
        };
        let field = |name: &str| meta.and_then(|m| m.get(name)).and_then(yaml_text);
        let name = field("name").unwrap_or_else(|| key_name.into());
        let version = field("version").unwrap_or_else(|| key_version.into());
        let flag = |name: &str| value.get(name).and_then(|v| v.as_bool());
        let kind = if flag("optional") == Some(true) {
            Some(DepKind::Optional)
        } else if v9 {
            None
        } else if flag("dev") == Some(true) {
            Some(DepKind::Dev)
        } else {
            Some(DepKind::Runtime)
        };
        let peer_names: HashSet<String> = meta
            .map(|m| yaml_map(file_path, m, "peerDependencies"))
            .transpose()?
            .flatten()
            .into_iter()
            .flatten()
            .filter_map(|(n, _)| n.as_str().map(str::to_string))
            .collect();
        let provenance = pnpm_resolution(key_version, meta.and_then(|m| m.get("resolution")))
            .ok_or_else(|| invalid(file_path))?;
        index.insert(key, evidence.packages.len() as u32);
        push_package(&mut evidence, name, version, key.into(), kind, provenance);
        peers.push((key, value, peer_names));
    }
    let entry = |name: &str, reference: &str| {
        let key = if v9 {
            format!("{name}@{reference}")
        } else {
            format!("/{name}@{reference}")
        };
        index
            .get(key.as_str())
            .or_else(|| index.get(reference))
            .copied()
    };
    let sections = [
        ("dependencies", DepKind::Runtime),
        ("devDependencies", DepKind::Dev),
        ("optionalDependencies", DepKind::Optional),
    ];
    let importers: Vec<(Option<&str>, &serde_yml::Value)> =
        match yaml_map(file_path, &data, "importers")? {
            Some(importers) => importers
                .iter()
                .map(|(id, importer)| {
                    let id = id
                        .as_str()
                        .ok_or_else(|| structure(file_path, "importer"))?;
                    Ok((Some(id).filter(|id| *id != "."), importer))
                })
                .collect::<Result<_, DepParseError>>()?,
            None if v9 => Vec::new(),
            None => vec![(None, &data)],
        };
    let mut projects = vec![false; evidence.packages.len()];
    // Every importer's package exists before any requirement, so that a link can name a later importer.
    let mut directories = HashMap::<String, u32>::new();
    let mut owners = Vec::with_capacity(importers.len());
    for (id, _) in &importers {
        owners.push(id.map(|id| {
            let index = evidence.packages.len() as u32;
            let name = crate::checkout::join(crate::checkout::parent(file_path), id)
                .and_then(|dir| workspace_name(checkout, &dir));
            push_package(
                &mut evidence,
                name.unwrap_or_else(|| id.into()),
                String::new(),
                id.into(),
                None,
                local(id),
            );
            projects.push(true);
            if let Some(directory) = crate::checkout::join("", id) {
                directories.insert(directory, index);
            }
            index
        }));
    }
    let resolve = |name: &str, reference: &str, base: &str| match reference.strip_prefix("link:") {
        Some(path) => crate::checkout::join(base, path)
            .and_then(|directory| directories.get(&directory))
            .copied(),
        None => entry(name, reference),
    };
    for ((id, importer), from) in importers.into_iter().zip(owners) {
        let base = id.unwrap_or("");
        for (section, kind) in sections {
            for (name, dependency) in yaml_map(file_path, importer, section)?
                .into_iter()
                .flatten()
            {
                let name = name.as_str().ok_or_else(|| structure(file_path, section))?;
                let (Some(specifier), Some(reference)) = (
                    dependency.get("specifier").and_then(yaml_text),
                    dependency.get("version").and_then(yaml_text),
                ) else {
                    return Err(structure(file_path, format!("importer dependency {name}")));
                };
                let provenance = npm_spec(&specifier).ok_or_else(|| invalid(file_path))?;
                evidence.requirements.push(requirement(
                    from,
                    name,
                    specifier,
                    provenance,
                    Some(kind),
                    resolve(name, &reference, base),
                    Resolution::LockfileEntry,
                ));
            }
        }
    }
    for (i, (_, value, peer_names)) in peers.iter().enumerate() {
        for (section, kind) in [
            ("dependencies", DepKind::Runtime),
            ("optionalDependencies", DepKind::Optional),
        ] {
            for (name, reference) in yaml_map(file_path, value, section)?.into_iter().flatten() {
                let (Some(name), Some(reference)) = (name.as_str(), yaml_text(reference)) else {
                    return Err(structure(file_path, section));
                };
                let kind = if kind == DepKind::Runtime && peer_names.contains(name) {
                    DepKind::Peer
                } else {
                    kind
                };
                let target = resolve(name, &reference, "");
                let provenance = pnpm_reference(&reference);
                // An alias's reference names the package it installs before its version.
                let package = descriptor_name(reference.split('(').next().unwrap_or(&reference))
                    .filter(|_| !reference.starts_with("link:"))
                    .unwrap_or(name)
                    .to_string();
                evidence.requirements.push(requirement(
                    Some(i as u32),
                    &package,
                    reference,
                    provenance,
                    Some(kind),
                    target,
                    Resolution::LockfileEntry,
                ));
            }
        }
    }
    mark_direct(&mut evidence, &projects);
    locate(&mut evidence, file_path);
    name_aliases(&mut evidence);
    Ok(Lockfile {
        version: Some(if v9 { "v9" } else { "v6" }.into()),
        evidence,
    })
}

/// The project lockfile of a pnpm-lock.yaml, as pnpm reads it. A file that also locks pnpm itself or config
/// dependencies leads with that env document and holds the project lockfile in the second document. pnpm drops an
/// empty project lockfile together with the separator, leaving one document that opens with `---` and whose root
/// importer has `configDependencies`; its project lockfile is empty, in the env document's format version.
fn pnpm_main_document(file_path: &str, content: &str) -> Result<serde_yml::Value, DepParseError> {
    let mut documents = serde_yml::Deserializer::from_str(content)
        .map(|document| serde_yml::Value::deserialize(document).map_err(|e| syntax(file_path, e)));
    let first = documents.next().transpose()?.unwrap_or_default();
    let main = documents.next().transpose()?;
    if documents.next().is_some() {
        return Err(structure(file_path, "more than two documents"));
    }
    if let Some(main) = main {
        return Ok(main);
    }
    let env_only = content.trim_start_matches('\u{feff}').starts_with("---")
        && first
            .get("importers")
            .and_then(|importers| importers.get("."))
            .and_then(|root| root.get("configDependencies"))
            .is_some();
    if !env_only {
        return Ok(first);
    }
    let mut empty = serde_yml::Mapping::new();
    if let Some(version) = first.get("lockfileVersion") {
        empty.insert("lockfileVersion".into(), version.clone());
    }
    Ok(serde_yml::Value::Mapping(empty))
}

/// The name and version of a pnpm entry key (`/name@version(peers)` in v6, `name@version(peers)` in v9).
fn pnpm_key(key: &str) -> Option<(&str, &str)> {
    let key = key.strip_prefix('/').unwrap_or(key);
    let name = descriptor_name(key)?;
    let version = &key[name.len() + 1..];
    Some((name, version.split('(').next().unwrap_or(version)))
}

/// A pnpm entry's source: a git or directory `resolution`, an `http(s)` key reference with a tarball, a `link:` or
/// `file:` key reference, or a key reference that is a SemVer version, which pnpm's dependency paths reserve for
/// registry packages. A `directory` is relative to the lockfile's directory; pnpm writes that directory itself as an
/// empty string.
fn pnpm_resolution(key_version: &str, resolution: Option<&serde_yml::Value>) -> Option<Provenance> {
    let field = |name: &str| resolution.and_then(|r| r.get(name)).and_then(yaml_text);
    let mut p = match field("type").as_deref() {
        Some("git") => git(&field("repo")?, field("commit").as_deref())?,
        Some("directory") => match field("directory")?.as_str() {
            "" => local("."),
            directory => local(directory),
        },
        _ if (key_version.starts_with("http://") || key_version.starts_with("https://"))
            && field("tarball").is_some() =>
        {
            url(&field("tarball")?)?
        }
        _ if key_version.starts_with("link:") || key_version.starts_with("file:") => {
            local(key_version)
        }
        _ if semver(key_version) => provenance(Some(SourceKind::Registry), None, None, None),
        _ => Provenance::default(),
    };
    if let Some(value) = field("integrity") {
        p.hashes.extend(integrity(&value).collect::<Vec<_>>());
    }
    Some(p)
}

/// A dependency reference of a pnpm package: a locked version (with peer suffixes), an alias naming another
/// package's locked version (`name@version`), or a `link:` path.
fn pnpm_reference(reference: &str) -> Provenance {
    let locked = reference.split('(').next().unwrap_or(reference);
    let version = descriptor_name(locked).map_or(locked, |name| &locked[name.len() + 1..]);
    if reference.starts_with("link:") {
        local(reference)
    } else if semver(version) {
        provenance(None, None, Some(ReferenceKind::Version), None)
    } else {
        Provenance::default()
    }
}

/// The `name` of the `package.json` in workspace directory `dir`; `None` when the manifest is unreadable or names no
/// valid package.
fn workspace_name(checkout: &dyn Checkout, dir: &str) -> Option<String> {
    let path = if dir.is_empty() {
        "package.json".to_string()
    } else {
        format!("{dir}/package.json")
    };
    let manifest: serde_json::Value = serde_json::from_str(&checkout.read(&path)?).ok()?;
    let name = manifest.get("name")?.as_str()?;
    package_name(name).then(|| name.to_string())
}
