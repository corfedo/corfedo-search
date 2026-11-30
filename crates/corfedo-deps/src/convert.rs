//! Converts parser edges into file evidence for formats without their own resolution rule.
use std::collections::HashMap;

use crate::error::DepParseError;
use crate::payload::{
    FileEvidence, Hash, Package, Published, ReferenceKind, Requirement, SourceKind,
};
use crate::types::{
    DependencyEvidenceKind, PackageId, Provenance, PublishedPackage, ResolutionKind, ResolvedEdge,
};

/// Manifest declarations are requirements of the manifest's own project; their hashes belong to the requirement.
pub(crate) fn manifest(edges: Vec<ResolvedEdge>, published: Vec<PublishedPackage>) -> FileEvidence {
    let mut evidence = FileEvidence::default();
    for e in edges {
        let index = evidence.requirements.len() as u32;
        let (r, hashes) = requirement(&mut evidence, None, e);
        evidence.requirements.push(r);
        evidence.hashes.extend(
            hashes
                .into_iter()
                .map(|(kind, value)| Hash::of_requirement(index, kind, value)),
        );
    }
    evidence.published = published
        .into_iter()
        .map(|p| Published {
            file: 0,
            ecosystem: p.ecosystem,
            namespace: p.namespace,
            name: p.name,
            source: p.source,
        })
        .collect();
    evidence
}

/// Lock entries become packages and their transitive constraints unresolved requirements of the entry that states them.
/// Parsers emit an entry before its constraints, so a constraint belongs to the latest entry with its identity.
pub(crate) fn lockfile(
    file_path: &str,
    edges: Vec<ResolvedEdge>,
) -> Result<FileEvidence, DepParseError> {
    let mut evidence = FileEvidence::default();
    let mut latest = HashMap::<PackageId, u32>::new();
    for e in edges {
        match e.evidence_kind {
            DependencyEvidenceKind::LockfileResolved => {
                let index = u32::try_from(evidence.packages.len()).map_err(|_| limit(file_path))?;
                latest.insert(e.to.clone(), index);
                let p = e.provenance;
                let directory = match (p.source_kind, &p.source) {
                    (Some(SourceKind::Local), Some(path)) => {
                        crate::checkout::local_directory(crate::checkout::parent(file_path), path)
                    }
                    _ => None,
                };
                evidence.packages.push(Package {
                    file: 0,
                    ecosystem: e.to.ecosystem,
                    namespace: e.to.namespace,
                    reference_kind: package_reference(&p, &e.to.version),
                    name: e.to.name,
                    version: e.to.version,
                    location: None,
                    directory,
                    dep_kind: Some(e.dep_kind),
                    is_direct: e.is_direct,
                    source_kind: p.source_kind,
                    source: p.source,
                    reference: p.reference,
                    contexts: Vec::new(),
                });
                evidence.hashes.extend(
                    p.hashes
                        .into_iter()
                        .map(|(kind, value)| Hash::of_package(index, kind, value)),
                );
            }
            DependencyEvidenceKind::LockfileTransitive => {
                let from =
                    latest
                        .get(&e.from)
                        .copied()
                        .ok_or_else(|| DepParseError::Structure {
                            file_path: file_path.into(),
                            message: format!("requirement of an unlisted package {}", e.from.name),
                        })?;
                let index = evidence.requirements.len() as u32;
                let (r, hashes) = requirement(&mut evidence, Some(from), e);
                evidence.requirements.push(r);
                evidence.hashes.extend(
                    hashes
                        .into_iter()
                        .map(|(kind, value)| Hash::of_requirement(index, kind, value)),
                );
            }
            DependencyEvidenceKind::ManifestDeclared => {
                let (r, _) = requirement(&mut evidence, None, e);
                evidence.requirements.push(r)
            }
        }
    }
    Ok(evidence)
}

/// A package from a local or URL source is identified by its location, one with a stated reference by that
/// reference, and any other package with a version by its version.
pub(crate) fn package_reference(p: &Provenance, version: &str) -> Option<ReferenceKind> {
    p.reference_kind.or(match p.source_kind {
        Some(SourceKind::Url | SourceKind::Local) => Some(ReferenceKind::Location),
        _ => (!version.is_empty()).then_some(ReferenceKind::Version),
    })
}

/// A requirement keeps the reference kind its parser classified; otherwise a declaration the parser marks as pinned
/// names one version and anything else is unclassified. The edge's context becomes one of the evidence's contexts.
fn requirement(
    evidence: &mut FileEvidence,
    from: Option<u32>,
    e: ResolvedEdge,
) -> (Requirement, Vec<(crate::HashKind, String)>) {
    let p = e.provenance;
    let reference_kind = p
        .reference_kind
        .or(
            (e.resolution_kind == ResolutionKind::Pinned && !e.to.version.is_empty())
                .then_some(ReferenceKind::Version),
        );
    let r = Requirement {
        file: 0,
        from,
        ecosystem: e.to.ecosystem,
        namespace: e.to.namespace,
        name: e.to.name,
        constraint: e.to.version,
        dep_kind: Some(e.dep_kind),
        resolved_to: None,
        resolution: None,
        source_kind: p.source_kind,
        source: p.source,
        reference_kind,
        reference: p.reference,
        context: e.context.as_deref().map(|c| evidence.context(c)),
        strength: None,
        version: None,
        supplied: None,
        condition: None,
        gap: None,
    };
    (r, p.hashes)
}

fn limit(file_path: &str) -> DepParseError {
    DepParseError::Limit {
        file_path: file_path.into(),
        message: "package count".into(),
    }
}
