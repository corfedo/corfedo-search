//! `package-lock.json` versions 2 and 3, whose requirements resolve by Node's `node_modules` lookup.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::ecosystems::Lockfile;
use crate::error::DepParseError;
use crate::payload::{FileEvidence, Resolution};
use crate::types::{DepKind, Provenance};

use super::lockfile::{
    NPM_SECTIONS, invalid, locate, mark_direct, name_aliases, push_package, requirement, structure,
    syntax, unsupported,
};
use super::spec::{git, integrity, local, npm_spec};

/// package-lock.json v2/v3: every `packages` entry except the root and links is an installed package at its location.
/// Requirements resolve by Node's lookup; a link resolves to its target entry. A link target inside the lockfile's
/// directory is a workspace project. One outside it (`..`) is a `local` package without requirements: npm installs its
/// dependencies in its own directory, which this lockfile does not record.
pub(super) fn package_lock(file_path: &str, content: &str) -> Result<Lockfile, DepParseError> {
    let data: serde_json::Value =
        serde_json::from_str(content).map_err(|e| syntax(file_path, e))?;
    let version = match data.get("lockfileVersion").and_then(|v| v.as_u64()) {
        Some(v @ (2 | 3)) => v,
        other => {
            return Err(unsupported(
                file_path,
                "package-lock.json",
                other.map_or("unknown".into(), |v| v.to_string()),
            ));
        }
    };
    let entries = data
        .get("packages")
        .and_then(|v| v.as_object())
        .ok_or_else(|| structure(file_path, "packages"))?;
    let mut links = BTreeMap::<&str, &str>::new();
    for (key, value) in entries {
        let entry = value
            .as_object()
            .ok_or_else(|| structure(file_path, format!("entry {key}")))?;
        if entry.get("link").and_then(|v| v.as_bool()) == Some(true) {
            let target = entry
                .get("resolved")
                .and_then(|v| v.as_str())
                .ok_or_else(|| structure(file_path, format!("link {key}")))?;
            links.insert(key, target);
        }
    }
    let targets: HashSet<&str> = links.values().copied().collect();
    let outside = |key: &str| key == ".." || key.starts_with("../");
    let mut evidence = FileEvidence::default();
    let mut index = HashMap::<&str, u32>::new();
    let mut projects = Vec::new();
    for (key, entry) in entries {
        if key.is_empty() || links.contains_key(key.as_str()) {
            continue;
        }
        let name = match entry.get("name").and_then(|v| v.as_str()) {
            Some(name) => name.to_string(),
            None => match key.rfind("node_modules/") {
                Some(pos) => key[pos + "node_modules/".len()..].to_string(),
                None => links
                    .iter()
                    .find(|(_, target)| **target == key)
                    .and_then(|(link, _)| {
                        link.rfind("node_modules/")
                            .map(|pos| link[pos + 13..].to_string())
                    })
                    .ok_or_else(|| structure(file_path, format!("unnamed entry {key}")))?,
            },
        };
        let flag = |name: &str| entry.get(name).and_then(|v| v.as_bool()) == Some(true);
        let kind = if flag("dev") || flag("devOptional") {
            DepKind::Dev
        } else if flag("optional") {
            DepKind::Optional
        } else if flag("peer") {
            DepKind::Peer
        } else {
            DepKind::Runtime
        };
        let version = entry.get("version").and_then(|v| v.as_str()).unwrap_or("");
        let target = targets.contains(key.as_str());
        let project = target && !outside(key);
        let mut provenance = match entry.get("resolved").and_then(|v| v.as_str()) {
            _ if target => local(key),
            Some(r) if r.starts_with("git+") || r.starts_with("git://") => {
                let (base, fragment) = r.split_once('#').map_or((r, None), |(b, f)| (b, Some(f)));
                git(base, fragment).ok_or_else(|| invalid(file_path))?
            }
            Some(r) if r.starts_with("file:") => local(r),
            _ => Provenance::default(),
        };
        if let Some(value) = entry.get("integrity").and_then(|v| v.as_str()) {
            provenance.hashes.extend(integrity(value));
        }
        index.insert(key, evidence.packages.len() as u32);
        projects.push(project);
        push_package(
            &mut evidence,
            name,
            version.into(),
            key.clone(),
            Some(kind),
            provenance,
        );
    }
    for (key, entry) in entries {
        if links.contains_key(key.as_str()) || targets.contains(key.as_str()) && outside(key) {
            continue;
        }
        let from = if key.is_empty() {
            None
        } else {
            Some(index[key.as_str()])
        };
        for (section, kind) in NPM_SECTIONS {
            let Some(dependencies) = entry.get(section) else {
                continue;
            };
            let dependencies = dependencies
                .as_object()
                .ok_or_else(|| structure(file_path, format!("{section} of {key}")))?;
            for (name, constraint) in dependencies {
                let constraint = constraint
                    .as_str()
                    .ok_or_else(|| structure(file_path, format!("{name} in {key}")))?;
                let target = node_lookup(key, name, entries).and_then(|found| {
                    index
                        .get(links.get(found).copied().unwrap_or(found))
                        .copied()
                });
                evidence.requirements.push(requirement(
                    from,
                    name,
                    constraint.into(),
                    npm_spec(constraint).ok_or_else(|| invalid(file_path))?,
                    Some(kind),
                    target,
                    Resolution::LockfilePath,
                ));
            }
        }
    }
    mark_direct(&mut evidence, &projects);
    locate(&mut evidence, file_path);
    name_aliases(&mut evidence);
    Ok(Lockfile {
        version: Some(format!("v{version}")),
        evidence,
    })
}

/// Node's module lookup: `<dir>/node_modules/<name>` for the requiring location and each ancestor directory that is
/// not itself a `node_modules` directory, up to the root. The lockfile's directory is no ancestor of a location outside
/// it (`..`).
fn node_lookup<'a>(
    from: &str,
    name: &str,
    entries: &'a serde_json::Map<String, serde_json::Value>,
) -> Option<&'a str> {
    let segments: Vec<&str> = if from.is_empty() {
        Vec::new()
    } else {
        from.split('/').collect()
    };
    (0..=segments.len()).rev().find_map(|end| {
        if end > 0 && segments[end - 1] == "node_modules"
            || end == 0 && segments.first() == Some(&"..")
        {
            return None;
        }
        let candidate = if end == 0 {
            format!("node_modules/{name}")
        } else {
            format!("{}/node_modules/{name}", segments[..end].join("/"))
        };
        entries.get_key_value(&candidate).map(|(k, _)| k.as_str())
    })
}
