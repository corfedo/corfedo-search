//! Yarn Berry `yarn.lock` (metadata versions 4 to 10), whose requirements resolve to the entry keyed by their
//! descriptor, and the provenance and directories its resolution locators state.

use std::collections::{HashMap, HashSet};

use crate::ecosystems::Lockfile;
use crate::error::DepParseError;
use crate::payload::{FileEvidence, HashKind, Resolution, SourceKind};
use crate::types::{DepKind, Provenance};
use crate::yaml::{self, Value};

use super::lockfile::{
    invalid, mark_direct, name_aliases, push_package, requirement, structure, syntax, unsupported,
    yaml_map, yaml_text,
};
use super::spec::{descriptor_name, git, local, npm_spec, provenance, url};

/// Yarn Berry (lockfile metadata versions 4 to 10; 9 and 10 change Yarn's defaults, not the entries): each entry is
/// keyed by the descriptors it satisfies. A dependency range without a protocol uses Yarn's default `npm:` protocol.
/// Workspace entries are the projects.
pub(super) fn yarn_berry(file_path: &str, content: &str) -> Result<Lockfile, DepParseError> {
    let data: Value = yaml::from_str(content).map_err(|e| syntax(file_path, e))?;
    let map = data
        .as_mapping()
        .ok_or_else(|| structure(file_path, "document"))?;
    let version = data
        .get("__metadata")
        .and_then(|m| m.get("version"))
        .and_then(yaml_text)
        .unwrap_or_else(|| "unknown".into());
    if !matches!(version.as_str(), "4" | "5" | "6" | "7" | "8" | "9" | "10") {
        return Err(unsupported(file_path, "yarn.lock", version));
    }
    let mut keys = HashMap::<String, u32>::new();
    let mut evidence = FileEvidence::default();
    let mut projects = Vec::new();
    let mut entries = Vec::new();
    for (key, value) in map {
        let key = key
            .as_str()
            .ok_or_else(|| structure(file_path, "entry key"))?;
        if key == "__metadata" {
            continue;
        }
        let index = entries.len() as u32;
        for descriptor in key.split(", ") {
            if keys.insert(descriptor.trim().to_string(), index).is_some() {
                return Err(structure(file_path, format!("duplicate key {descriptor}")));
            }
        }
        let resolution = value.get("resolution").and_then(|v| v.as_str());
        let identity = resolution.unwrap_or(key.split(", ").next().unwrap_or(key));
        let name = descriptor_name(identity)
            .ok_or_else(|| structure(file_path, format!("entry {key}")))?;
        let version = value.get("version").and_then(yaml_text).unwrap_or_default();
        projects.push(resolution.is_some_and(|r| r.contains("@workspace:")));
        let mut provenance = match resolution {
            Some(r) => berry_locator(&r[name.len() + 1..]).ok_or_else(|| invalid(file_path))?,
            None => Provenance::default(),
        };
        let directory = resolution
            .filter(|_| provenance.source_kind == Some(SourceKind::Local))
            .and_then(|r| berry_directory(file_path, &r[name.len() + 1..]));
        if let Some(checksum) = value.get("checksum").and_then(yaml_text) {
            provenance
                .hashes
                .push((HashKind::YarnCacheChecksum, checksum));
        }
        push_package(
            &mut evidence,
            name.into(),
            version,
            identity.into(),
            None,
            provenance,
        );
        if let Some(package) = evidence.packages.last_mut() {
            package.directory = directory;
        }
        entries.push(value);
    }
    for (i, value) in entries.into_iter().enumerate() {
        let optional: HashSet<&str> = yaml_map(file_path, value, "dependenciesMeta")?
            .into_iter()
            .flatten()
            .filter(|(_, meta)| meta.get("optional").and_then(|v| v.as_bool()) == Some(true))
            .filter_map(|(name, _)| name.as_str())
            .collect();
        for (section, kind) in [
            ("dependencies", DepKind::Runtime),
            ("peerDependencies", DepKind::Peer),
        ] {
            for (name, range) in yaml_map(file_path, value, section)?.into_iter().flatten() {
                let (Some(name), Some(range)) = (name.as_str(), yaml_text(range)) else {
                    return Err(structure(file_path, section));
                };
                let target = if kind == DepKind::Peer {
                    None
                } else {
                    keys.get(&format!("{name}@{range}")).copied().or_else(|| {
                        (!range.contains(':'))
                            .then(|| keys.get(&format!("{name}@npm:{range}")).copied())
                            .flatten()
                    })
                };
                let kind = if optional.contains(name) {
                    DepKind::Optional
                } else {
                    kind
                };
                let provenance = npm_spec(&range).ok_or_else(|| invalid(file_path))?;
                evidence.requirements.push(requirement(
                    Some(i as u32),
                    name,
                    range,
                    provenance,
                    Some(kind),
                    target,
                    Resolution::LockfileEntry,
                ));
            }
        }
    }
    mark_direct(&mut evidence, &projects);
    name_aliases(&mut evidence);
    Ok(Lockfile {
        version: Some(format!("berry-v{version}")),
        evidence,
    })
}

/// A Yarn Berry resolution locator after `name@`: `npm:` is the registry; `#commit=` names a git commit; other
/// `http(s)` URLs are archives; `workspace:`, `portal:`, `link:` and `file:` are local; `patch:` is classified by the
/// locator it patches.
fn berry_locator(reference: &str) -> Option<Provenance> {
    let before =
        |r: &'static str, s: &str| -> String { s.split(r).next().unwrap_or(s).to_string() };
    if reference.starts_with("npm:") {
        return Some(provenance(Some(SourceKind::Registry), None, None, None));
    }
    if let Some(inner) = reference.strip_prefix("patch:") {
        let inner = percent_decode(&before("#", &before("::", inner)))?;
        let name = descriptor_name(&inner)?;
        return berry_locator(&inner[name.len() + 1..]);
    }
    if let Some((base, fragment)) = reference.split_once('#')
        && let Some(commit) = fragment
            .split('&')
            .find_map(|param| param.strip_prefix("commit="))
    {
        return git(base, Some(commit));
    }
    if reference.starts_with("http://") || reference.starts_with("https://") {
        return url(reference);
    }
    if ["workspace:", "portal:", "link:", "file:"]
        .iter()
        .any(|p| reference.starts_with(p))
    {
        return Some(local(&before("#", &before("::", reference))));
    }
    Some(Provenance::default())
}

/// The directory of a Yarn Berry resolution after `name@`: a `workspace:` path is relative to the lockfile's directory;
/// a `portal:`, `link:` or `file:` path to the workspace its `locator` parameter names. `None` for other references
/// and for a path whose declaring workspace is not stated.
fn berry_directory(file_path: &str, reference: &str) -> Option<String> {
    use crate::checkout::{join, local_directory, parent};
    let (path, parameters) = reference
        .split_once("::")
        .map_or((reference, None), |(p, q)| (p, Some(q)));
    let path = path.split('#').next().unwrap_or(path);
    if let Some(workspace) = path.strip_prefix("workspace:") {
        return local_directory(parent(file_path), workspace);
    }
    if !["portal:", "link:", "file:"]
        .iter()
        .any(|p| path.starts_with(p))
    {
        return None;
    }
    let locator = parameters?
        .split('&')
        .find_map(|q| q.strip_prefix("locator="))?;
    let locator = percent_decode(locator)?;
    let name = descriptor_name(&locator)?;
    let workspace = locator[name.len() + 1..].strip_prefix("workspace:")?;
    local_directory(&join(parent(file_path), workspace)?, path)
}

/// Decodes `%XX` escapes; `None` for an invalid escape or non-UTF-8 result.
fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = value.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}
