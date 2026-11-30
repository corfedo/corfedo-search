use serde::{Deserialize, Serialize};

use crate::payload::{HashKind, ReferenceKind, SourceKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Ecosystem {
    Npm,
    Cargo,
    Pypi,
    Maven,
    Nuget,
    Go,
    Rubygems,
    Packagist,
    Pub,
    Hex,
    Hackage,
    Swift,
    Vcpkg,
    Conan,
    Docker,
    Gradle,
    Terraform,
    #[serde(rename = "github-actions")]
    GithubActions,
    Pulumi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackageSource {
    ExplicitId,
    AssemblyName,
    FilenameStem,
    ManifestName,
    /// A `setup.py` name that is the only value its setup call can take: a literal, or a variable bound once to one.
    SetupLiteral,
    /// A `setup.py` name that is one of several values: a branch of a conditional binding or expression, or the
    /// default of an environment lookup.
    SetupConditional,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DepKind {
    Runtime,
    Dev,
    Build,
    Peer,
    Optional,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResolutionKind {
    Pinned,
    Declared,
}

/// Source distinguishes declarations, installed packages and transitive requirements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DependencyEvidenceKind {
    ManifestDeclared,
    LockfileResolved,
    LockfileTransitive,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PackageId {
    pub ecosystem: Ecosystem,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub namespace: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedEdge {
    pub from: PackageId,
    pub to: PackageId,
    pub dep_kind: DepKind,
    pub resolution_kind: ResolutionKind,
    pub evidence_kind: DependencyEvidenceKind,
    /// Only meaningful when `evidence_kind == LockfileResolved`. Indicates whether
    /// the lockfile entry is a top-level dependency (true) or a transitive one (false).
    /// None means directness is unknown or inapplicable.
    #[serde(default)]
    pub is_direct: Option<bool>,
    pub source_path: String,
    #[serde(default)]
    pub provenance: Provenance,
    /// The named context in which a manifest states the edge (a workflow job, a Dockerfile stage).
    #[serde(default)]
    pub context: Option<String>,
}

/// What a file states about where an edge's target comes from and which hashes cover it. Hashes of a
/// `LockfileResolved` edge belong to its package, those of any other edge to its requirement.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    pub source_kind: Option<SourceKind>,
    pub source: Option<String>,
    pub reference_kind: Option<ReferenceKind>,
    pub reference: Option<String>,
    pub hashes: Vec<(HashKind, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedPackage {
    pub name: String,
    pub source_path: String,
    pub ecosystem: Ecosystem,
    pub source: PackageSource,
    #[serde(default)]
    pub namespace: Option<String>,
}
