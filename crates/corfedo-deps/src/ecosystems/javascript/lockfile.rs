//! What the JavaScript lockfile readers share: the errors they report, YAML field access, the packages and
//! requirements they record, and the directness, directories and alias names they derive from them. The manifest
//! names its aliases the same way.

use crate::convert::package_reference;
use crate::error::DepParseError;
use crate::payload::{
    FileEvidence, Hash, Package, ReferenceKind, Requirement, Resolution, SourceKind,
};
use crate::types::{DepKind, Ecosystem, Provenance};

use super::spec::{alias, npm_namespace, one_version};

pub(super) fn syntax(file_path: &str, error: impl std::fmt::Display) -> DepParseError {
    DepParseError::ParseFailure {
        file_path: file_path.into(),
        message: error.to_string(),
    }
}

pub(super) fn structure(file_path: &str, message: impl Into<String>) -> DepParseError {
    DepParseError::Structure {
        file_path: file_path.into(),
        message: message.into(),
    }
}

pub(super) fn invalid(file_path: &str) -> DepParseError {
    DepParseError::InvalidValue {
        file_path: file_path.into(),
    }
}

pub(super) fn unsupported(file_path: &str, format: &str, version: String) -> DepParseError {
    DepParseError::UnsupportedFormatVersion {
        format: format.into(),
        version,
        file_path: file_path.into(),
    }
}

pub(super) fn yaml_text(value: &serde_yml::Value) -> Option<String> {
    match value {
        serde_yml::Value::String(s) => Some(s.clone()),
        serde_yml::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub(super) fn yaml_map<'a>(
    file_path: &str,
    value: &'a serde_yml::Value,
    field: &str,
) -> Result<Option<&'a serde_yml::Mapping>, DepParseError> {
    match value.get(field) {
        None | Some(serde_yml::Value::Null) => Ok(None),
        Some(v) => v
            .as_mapping()
            .map(Some)
            .ok_or_else(|| structure(file_path, field)),
    }
}

/// Appends a package with its provenance and hashes.
pub(super) fn push_package(
    evidence: &mut FileEvidence,
    name: String,
    version: String,
    location: String,
    dep_kind: Option<DepKind>,
    provenance: Provenance,
) {
    let index = evidence.packages.len() as u32;
    evidence.packages.push(Package {
        file: 0,
        ecosystem: Ecosystem::Npm,
        namespace: npm_namespace(&name),
        reference_kind: package_reference(&provenance, &version),
        name,
        version,
        location: Some(location),
        directory: None,
        dep_kind,
        is_direct: None,
        source_kind: provenance.source_kind,
        source: provenance.source,
        reference: provenance.reference,
        contexts: Vec::new(),
    });
    evidence.hashes.extend(
        provenance
            .hashes
            .into_iter()
            .map(|(kind, value)| Hash::of_package(index, kind, value)),
    );
}

pub(super) fn requirement(
    from: Option<u32>,
    name: &str,
    constraint: String,
    provenance: Provenance,
    dep_kind: Option<DepKind>,
    target: Option<u32>,
    resolution: Resolution,
) -> Requirement {
    let version = (provenance.reference_kind == Some(ReferenceKind::Version))
        .then(|| one_version(&constraint));
    Requirement {
        file: 0,
        from,
        ecosystem: Ecosystem::Npm,
        namespace: npm_namespace(name),
        name: name.into(),
        constraint,
        dep_kind,
        resolved_to: target,
        resolution: target.map(|_| resolution),
        source_kind: provenance.source_kind,
        source: provenance.source,
        version,
        reference_kind: provenance.reference_kind,
        reference: provenance.reference,
        context: None,
        strength: None,
        supplied: None,
        condition: None,
        gap: None,
    }
}

/// A package is direct when a requirement of the lockfile root or of a workspace project resolves to it.
pub(super) fn mark_direct(evidence: &mut FileEvidence, projects: &[bool]) {
    let mut direct = vec![false; evidence.packages.len()];
    for r in &evidence.requirements {
        if let Some(target) = r.resolved_to
            && r.from.is_none_or(|from| projects[from as usize])
        {
            direct[target as usize] = true;
        }
    }
    for (p, direct) in evidence.packages.iter_mut().zip(direct) {
        p.is_direct = Some(direct);
    }
}

/// Names each requirement written as an alias by the package it installs, after resolution has used the key; the
/// constraint stays as written. A manifest's one-version alias names its version as well.
pub(super) fn name_aliases(evidence: &mut FileEvidence) {
    for r in &mut evidence.requirements {
        let Some(name) = alias(&r.constraint) else {
            continue;
        };
        r.namespace = npm_namespace(name);
        r.name = name.into();
        if r.reference_kind == Some(ReferenceKind::Version) {
            r.version = Some(one_version(&r.constraint));
        }
    }
}

/// Sets each local package's directory from the path its source states, relative to the lockfile's directory.
pub(super) fn locate(evidence: &mut FileEvidence, file_path: &str) {
    let base = crate::checkout::parent(file_path);
    for p in &mut evidence.packages {
        if p.source_kind == Some(SourceKind::Local)
            && let Some(source) = &p.source
        {
            p.directory = crate::checkout::local_directory(base, source);
        }
    }
}

pub(super) const NPM_SECTIONS: [(&str, DepKind); 4] = [
    ("dependencies", DepKind::Runtime),
    ("devDependencies", DepKind::Dev),
    ("optionalDependencies", DepKind::Optional),
    ("peerDependencies", DepKind::Peer),
];
