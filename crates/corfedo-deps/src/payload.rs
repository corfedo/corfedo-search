//! The `Dependencies` artifact payload: recognized files with their outcomes, installed packages, requirements and
//! published packages, serialized as one JSON object with the fields of [`Dependencies`].
//!
//! - A file is a recognized manifest or lockfile in a visited directory with exactly one outcome; only `parsed` files
//!   have evidence. A package is an installed instance from a lockfile with its exact version; a declared-only
//!   dependency is never a package. A requirement is a constraint stated by the file's own project (`from: null`) or
//!   by an installed package. A resolution links a requirement to the package that satisfies it only when the
//!   lockfile establishes it. Hashes are recorded evidence; nothing verifies them.
//! - Arrays are in file path order; a file's packages, requirements, hashes, published packages and contexts follow
//!   its position, and its contexts are in the order the file first names them.
//! - `file`, `from`, `resolved_to`, `package`, `requirement`, `contexts`, `context` and `refines` are indexes into
//!   `files`, `packages`, `requirements` and `contexts`; every index other than `file` refers to a row of the same
//!   file.
//! - [`SCHEMA_VERSION`] increments when a field of a released schema is removed or changes meaning; consumers read only
//!   the current version.
use serde::{Deserialize, Serialize};

use crate::types::{DepKind, Ecosystem, PackageSource};

/// Incremented when a field is removed or changes meaning.
pub const SCHEMA_VERSION: u32 = 1;

pub const MAX_PATH_BYTES: usize = 4096;
pub const MAX_NAMESPACE_BYTES: usize = 512;
pub const MAX_NAME_BYTES: usize = 512;
pub const MAX_VERSION_BYTES: usize = 256;
pub const MAX_CONSTRAINT_BYTES: usize = 1024;
pub const MAX_LOCATION_BYTES: usize = 4096;
pub const MAX_FORMAT_BYTES: usize = 64;
pub const MAX_CODE_BYTES: usize = 64;
pub const MAX_SOURCE_BYTES: usize = 2048;
pub const MAX_REFERENCE_BYTES: usize = 1024;
pub const MAX_HASH_BYTES: usize = 256;
pub const MAX_CONTEXT_BYTES: usize = 256;
pub const MAX_EXPRESSION_BYTES: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    Manifest,
    Lockfile,
    /// A checksum list (`go.sum`): hashes only, never packages or requirements.
    Checksums,
    /// A file that states versions for other files' declarations and declares no dependencies itself (a Gradle
    /// version catalog): an outcome, never evidence.
    Versions,
}

/// Exactly one outcome per recognized file. Only `Parsed` files have evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileOutcome {
    Parsed,
    Oversized,
    Malformed,
    NotUtf8,
    UnsupportedFormat,
    Excluded,
    BudgetExceeded,
}

/// The lockfile rule that links a requirement to the package satisfying it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    /// npm: Node's `node_modules` lookup from the requiring package's location.
    LockfilePath,
    /// The dependency entry identifies one package by name and any stated version or source qualifiers.
    LockfileName,
    /// Yarn and pnpm: the requirement names one lockfile entry.
    LockfileEntry,
}

/// Where the file says a dependency's content comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Registry,
    Git,
    Oci,
    Url,
    Local,
}

/// What identifies a dependency's content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceKind {
    /// Exactly one version.
    Version,
    /// Several versions, including an empty or `*` constraint.
    Range,
    /// A movable name: a branch, tag, dist-tag, abbreviated commit or a default branch.
    Symbolic,
    /// A full VCS commit id.
    Commit,
    /// A content digest of the artifact.
    Digest,
    /// Only a URL or a path identifies the content.
    Location,
}

/// How firmly a `version` or `range` declaration binds the resolver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Strength {
    /// The resolver picks a version inside the declared set.
    Strict,
    /// A lower bound the resolver may exceed.
    Minimum,
    /// A suggestion that dependency mediation may replace.
    Preferred,
}

/// The constraint another declaration of the same checkout supplies for a requirement. The path and property identify
/// where it is stated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Supplied {
    /// The constraint, with properties substituted.
    pub value: String,
    /// The checkout-relative path of the file that states the value.
    pub path: String,
    /// The property that supplies the value, when the declaration names exactly one.
    pub property: Option<String>,
}

/// Why a requirement's constraint is not classified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GapKind {
    /// No constraint is written and none is supplied.
    Empty,
    /// The constraint names a property the checkout does not define.
    UnresolvedProperty,
    /// The constraint names a version catalog alias the checkout does not define.
    CatalogAlias,
    /// The version is managed by a parent or bill of materials outside the checkout.
    ManagedOutsideCheckout,
    /// The parser does not classify the constraint's form.
    UnsupportedForm,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gap {
    pub kind: GapKind,
    /// The property or alias the gap is about.
    pub detail: Option<String>,
}

impl Gap {
    pub fn of(kind: GapKind) -> Self {
        Self { kind, detail: None }
    }

    pub fn about(kind: GapKind, detail: &str) -> Self {
        Self {
            kind,
            detail: (!detail.is_empty()).then(|| detail.to_string()),
        }
    }
}

/// What a recorded hash covers and how it was computed. Different kinds are not comparable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HashKind {
    NpmIntegrity,
    YarnTarballSha1,
    YarnCacheChecksum,
    CargoCrate,
    NugetContent,
    PythonDistribution,
    ComposerDist,
    PubArchive,
    HexInner,
    HexOuter,
    GemFile,
    StackCabalFile,
    StackPantryTree,
    GoModuleH1,
    GoModH1,
    TerraformH1,
    TerraformZip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HashAlgorithm {
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

impl HashKind {
    /// The algorithm a token of this kind uses: fixed by the kind, or named by the token's prefix. `None` when the
    /// token names another algorithm.
    pub fn algorithm(self, value: &str) -> Option<HashAlgorithm> {
        use HashAlgorithm::*;
        match self {
            Self::YarnTarballSha1 | Self::ComposerDist => Some(Sha1),
            Self::YarnCacheChecksum | Self::NugetContent => Some(Sha512),
            Self::CargoCrate
            | Self::PubArchive
            | Self::HexInner
            | Self::HexOuter
            | Self::StackCabalFile
            | Self::StackPantryTree
            | Self::GoModuleH1
            | Self::GoModH1
            | Self::TerraformH1
            | Self::TerraformZip => Some(Sha256),
            Self::NpmIntegrity | Self::PythonDistribution | Self::GemFile => {
                let name = value
                    .split(['-', ':', '='])
                    .next()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                match name.as_str() {
                    "sha1" => Some(Sha1),
                    "sha256" => Some(Sha256),
                    "sha384" => Some(Sha384),
                    "sha512" => Some(Sha512),
                    _ => None,
                }
            }
        }
    }
}

/// One hash token a file states. Its owner is a package, a requirement, or a name and version in a `checksums` file.
/// A recorded hash is evidence the file states; nothing verifies it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hash {
    pub file: u32,
    pub package: Option<u32>,
    pub requirement: Option<u32>,
    pub name: Option<String>,
    pub version: Option<String>,
    pub kind: HashKind,
    pub algorithm: Option<HashAlgorithm>,
    /// The token exactly as written, including its prefix.
    pub value: String,
}

impl Hash {
    /// A hash owned by a package or a requirement of the same file, by its file-local index.
    pub fn of_package(package: u32, kind: HashKind, value: String) -> Self {
        Self::new(Some(package), None, None, kind, value)
    }

    pub fn of_requirement(requirement: u32, kind: HashKind, value: String) -> Self {
        Self::new(None, Some(requirement), None, kind, value)
    }

    /// A `checksums` file row owned by a name and version.
    pub fn of_version(name: String, version: String, kind: HashKind, value: String) -> Self {
        Self::new(None, None, Some((name, version)), kind, value)
    }

    fn new(
        package: Option<u32>,
        requirement: Option<u32>,
        owner: Option<(String, String)>,
        kind: HashKind,
        value: String,
    ) -> Self {
        let (name, version) = owner.unzip();
        Self {
            file: 0,
            package,
            requirement,
            name,
            version,
            kind,
            algorithm: kind.algorithm(&value),
            value,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DependencyFile {
    pub path: String,
    pub ecosystem: Ecosystem,
    pub kind: FileKind,
    /// The file format, with its version when the parser identified it (for example `npm-lock-v3`).
    pub format: String,
    pub bytes: u64,
    pub outcome: FileOutcome,
    pub code: Option<String>,
}

/// An installed instance from a lockfile. Two versions, or two copies of one version, are distinct packages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Package {
    pub file: u32,
    pub ecosystem: Ecosystem,
    pub namespace: Option<String>,
    pub name: String,
    /// The exact version; empty when the lockfile records none.
    pub version: String,
    /// The lockfile-local identity where the format has one.
    pub location: Option<String>,
    /// The repository directory a `local` package's project lives in, normalized and relative to the repository root
    /// (empty for the root): a workspace member's directory, or the directory a link or local path dependency names.
    /// Null for other packages, archives, paths outside the repository and formats that record no path.
    pub directory: Option<String>,
    /// Null when the format does not state the kind.
    pub dep_kind: Option<DepKind>,
    /// Null when the lockfile does not state directness.
    pub is_direct: Option<bool>,
    /// Null when the file does not say where the content comes from.
    pub source_kind: Option<SourceKind>,
    /// The sanitized locator: a git or archive URL, a local path, or a registry identity the entry states.
    pub source: Option<String>,
    pub reference_kind: Option<ReferenceKind>,
    /// A git revision, branch or tag, or an OCI digest stated apart from the version or constraint.
    pub reference: Option<String>,
    /// The contexts of the file that list this instance (NuGet target sections, Gradle configurations), by index in
    /// ascending order; empty when the format has a single context.
    pub contexts: Vec<u32>,
}

/// A dependency constraint declared by a file's own project (`from: None`) or by an installed package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Requirement {
    pub file: u32,
    pub from: Option<u32>,
    pub ecosystem: Ecosystem,
    pub namespace: Option<String>,
    pub name: String,
    /// The constraint as written, possibly empty.
    pub constraint: String,
    pub dep_kind: Option<DepKind>,
    pub resolved_to: Option<u32>,
    pub resolution: Option<Resolution>,
    /// Null when the file does not say where the content comes from.
    pub source_kind: Option<SourceKind>,
    /// The sanitized locator: a git or archive URL, a local path, or a registry identity the entry states.
    pub source: Option<String>,
    /// Classifies `supplied.value`, or `constraint` when nothing is supplied; null exactly when `gap` says why.
    pub reference_kind: Option<ReferenceKind>,
    /// A git revision, branch or tag, or an OCI digest stated apart from the version or constraint.
    pub reference: Option<String>,
    /// The context in which the file states the requirement (a NuGet target section, a workflow job, a Dockerfile
    /// stage), by index; null when the format has a single context.
    pub context: Option<u32>,
    /// Set exactly for `version` and `range` kinds.
    pub strength: Option<Strength>,
    /// The single version the declaration names: the version of a one-version form, or the lower bound a bare
    /// minimum names.
    pub version: Option<String>,
    /// The constraint another declaration supplies when the requirement's own is empty or a property reference.
    pub supplied: Option<Supplied>,
    /// The condition as written when the file makes the declaration conditional (an MSBuild `Condition`, a Maven
    /// profile id, a PEP 508 environment marker); null when the file states none. It is read, never evaluated.
    pub condition: Option<String>,
    pub gap: Option<Gap>,
}

impl Requirement {
    /// The constraint `reference_kind` classifies.
    pub fn effective_constraint(&self) -> &str {
        self.supplied
            .as_ref()
            .map_or(&self.constraint, |s| &s.value)
    }
}

/// A named part of one file that the format resolves or declares on its own. A context that refines another resolves
/// over that context's graph and adds its own edges, as a NuGet framework and runtime section (`net8.0/win-x64`) does
/// over its framework section (`net8.0`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Context {
    pub file: u32,
    pub name: String,
    /// The context of the same file this one refines, by index; that context refines none.
    pub refines: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Published {
    pub file: u32,
    pub ecosystem: Ecosystem,
    pub namespace: Option<String>,
    pub name: String,
    pub source: PackageSource,
}

/// The evidence of one parsed file. File indexes are zero and package, requirement and context indexes are local to
/// the file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileEvidence {
    pub packages: Vec<Package>,
    pub requirements: Vec<Requirement>,
    pub hashes: Vec<Hash>,
    pub published: Vec<Published>,
    pub contexts: Vec<Context>,
}

impl FileEvidence {
    /// The index of the context named `name`, added in the order the file first names it.
    pub fn context(&mut self, name: &str) -> u32 {
        if let Some(i) = self.contexts.iter().position(|c| c.name == name) {
            return i as u32;
        }
        self.contexts.push(Context {
            file: 0,
            name: name.into(),
            refines: None,
        });
        (self.contexts.len() - 1) as u32
    }

    /// Rejects empty names, oversized values, control characters and provenance or hash rows that break their
    /// invariants, which no consumer can store faithfully.
    pub fn check_values(&self) -> bool {
        values_ok(&self.packages, &self.requirements, &self.published)
            && contexts_ok(&self.contexts)
            && self.packages.iter().all(|p| {
                p.contexts
                    .iter()
                    .all(|&c| (c as usize) < self.contexts.len())
            })
            && self
                .requirements
                .iter()
                .all(|r| r.context.is_none_or(|c| (c as usize) < self.contexts.len()))
            && self.hashes.iter().all(|h| {
                hash_ok(h)
                    && h.package.is_none_or(|i| (i as usize) < self.packages.len())
                    && h.requirement
                        .is_none_or(|i| (i as usize) < self.requirements.len())
            })
    }

    /// Serialized bytes charged to the repository's evidence budget.
    pub fn accounted_bytes(&self) -> usize {
        let size = |v: Result<Vec<u8>, serde_json::Error>| v.map_or(usize::MAX, |b| b.len());
        size(serde_json::to_vec(&self.packages))
            .saturating_add(size(serde_json::to_vec(&self.requirements)))
            .saturating_add(size(serde_json::to_vec(&self.hashes)))
            .saturating_add(size(serde_json::to_vec(&self.published)))
            .saturating_add(size(serde_json::to_vec(&self.contexts)))
    }
}

fn values_ok(packages: &[Package], requirements: &[Requirement], published: &[Published]) -> bool {
    packages.iter().all(|p| {
        name(&p.name)
            && optional(&p.namespace, MAX_NAMESPACE_BYTES)
            && text(&p.version, MAX_VERSION_BYTES)
            && optional(&p.location, MAX_LOCATION_BYTES)
            && p.directory
                .as_ref()
                .is_none_or(|d| p.source_kind == Some(SourceKind::Local) && directory_ok(d))
            && p.contexts.windows(2).all(|w| w[0] < w[1])
            && provenance_ok(p.source_kind, &p.source, p.reference_kind, &p.reference)
    }) && requirements.iter().all(|r| {
        name(&r.name)
            && optional(&r.namespace, MAX_NAMESPACE_BYTES)
            && text(&r.constraint, MAX_CONSTRAINT_BYTES)
            && provenance_ok(r.source_kind, &r.source, r.reference_kind, &r.reference)
            && spec_ok(r)
    }) && published
        .iter()
        .all(|p| name(&p.name) && optional(&p.namespace, MAX_NAMESPACE_BYTES))
}

/// A normalized repository-relative directory: bounded, without control characters, and made of nonempty segments other
/// than `.` and `..` (empty for the root).
fn directory_ok(d: &str) -> bool {
    d.len() <= MAX_PATH_BYTES
        && !d.chars().any(char::is_control)
        && !d.contains('\\')
        && (d.is_empty() || d.split('/').all(|s| !matches!(s, "" | "." | "..")))
}

/// Context names are nonempty, bounded and unique within their file; a context refines another context of its file
/// that refines none.
fn contexts_ok(contexts: &[Context]) -> bool {
    let mut names = std::collections::HashSet::new();
    contexts.iter().enumerate().all(|(i, c)| {
        !c.name.is_empty()
            && text(&c.name, MAX_CONTEXT_BYTES)
            && names.insert((c.file, c.name.as_str()))
            && c.refines.is_none_or(|r| {
                r as usize != i
                    && contexts
                        .get(r as usize)
                        .is_some_and(|parent| parent.file == c.file && parent.refines.is_none())
            })
    })
}

/// `gap` is set exactly when `reference_kind` is not, `strength` exactly for `version` and `range` kinds, and
/// `version` for every `version` kind and otherwise only for a `minimum` range.
fn spec_ok(r: &Requirement) -> bool {
    use ReferenceKind::{Range, Version};
    let versioned = matches!(r.reference_kind, Some(Version | Range));
    r.gap.is_some() == r.reference_kind.is_none()
        && r.strength.is_some() == versioned
        && match (&r.version, r.reference_kind) {
            (None, Some(Version)) => false,
            (None, _) => true,
            (Some(_), Some(Version)) => true,
            (Some(_), Some(Range)) => r.strength == Some(Strength::Minimum),
            _ => false,
        }
        && r.version
            .as_deref()
            .is_none_or(|v| !v.is_empty() && text(v, MAX_VERSION_BYTES))
        && r.supplied.as_ref().is_none_or(|s| {
            !s.path.is_empty()
                && text(&s.path, MAX_PATH_BYTES)
                && s.property
                    .as_deref()
                    .is_none_or(|p| !p.is_empty() && text(p, MAX_NAME_BYTES))
                && !s.value.is_empty()
                && text(&s.value, MAX_CONSTRAINT_BYTES)
        })
        && r.condition
            .as_deref()
            .is_none_or(|c| !c.is_empty() && text(c, MAX_EXPRESSION_BYTES))
        && r.gap.as_ref().is_none_or(|g| {
            g.detail
                .as_deref()
                .is_none_or(|d| !d.is_empty() && text(d, MAX_EXPRESSION_BYTES))
        })
}

/// A source needs its kind; a reference is a symbolic name, a commit (40 or 64 hexadecimal characters) or a digest
/// (`<algorithm>:<hex>`); `location` identifies only URL and local sources.
fn provenance_ok(
    source_kind: Option<SourceKind>,
    source: &Option<String>,
    reference_kind: Option<ReferenceKind>,
    reference: &Option<String>,
) -> bool {
    optional(source, MAX_SOURCE_BYTES)
        && optional(reference, MAX_REFERENCE_BYTES)
        && (source.is_none() || source_kind.is_some())
        && (reference_kind != Some(ReferenceKind::Location)
            || matches!(source_kind, Some(SourceKind::Url | SourceKind::Local)))
        && reference.as_deref().is_none_or(|r| match reference_kind {
            Some(ReferenceKind::Symbolic) => true,
            Some(ReferenceKind::Commit) => is_commit(r),
            Some(ReferenceKind::Digest) => is_digest(r),
            _ => false,
        })
}

fn hash_ok(h: &Hash) -> bool {
    let owners = usize::from(h.package.is_some())
        + usize::from(h.requirement.is_some())
        + usize::from(h.name.is_some());
    owners == 1
        && h.name.is_some() == h.version.is_some()
        && h.name.as_deref().is_none_or(name)
        && h.version
            .as_deref()
            .is_none_or(|v| !v.is_empty() && text(v, MAX_VERSION_BYTES))
        && !h.value.is_empty()
        && text(&h.value, MAX_HASH_BYTES)
}

/// A full VCS commit id: 40 (SHA-1) or 64 (SHA-256) hexadecimal characters.
pub fn is_commit(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_digest(value: &str) -> bool {
    value.split_once(':').is_some_and(|(algorithm, hex)| {
        !algorithm.is_empty()
            && algorithm
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'_' | b'-'))
            && !hex.is_empty()
            && hex.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

fn text(value: &str, max: usize) -> bool {
    value.len() <= max && !value.chars().any(char::is_control)
}

fn name(value: &str) -> bool {
    !value.is_empty() && text(value, MAX_NAME_BYTES)
}

fn optional(value: &Option<String>, max: usize) -> bool {
    value
        .as_deref()
        .is_none_or(|v| !v.is_empty() && text(v, max))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dependencies {
    pub schema_version: u32,
    pub files: Vec<DependencyFile>,
    pub packages: Vec<Package>,
    pub requirements: Vec<Requirement>,
    pub hashes: Vec<Hash>,
    pub published: Vec<Published>,
    pub contexts: Vec<Context>,
}

impl Default for Dependencies {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            files: Vec::new(),
            packages: Vec::new(),
            requirements: Vec::new(),
            hashes: Vec::new(),
            published: Vec::new(),
            contexts: Vec::new(),
        }
    }
}

impl Dependencies {
    /// Appends a file and, for a parsed file, its evidence with indexes rebased onto this payload.
    pub fn push(
        &mut self,
        file: DependencyFile,
        evidence: Option<FileEvidence>,
    ) -> Result<(), String> {
        if (file.outcome == FileOutcome::Parsed) != evidence.is_some() {
            return Err(format!("evidence without a parsed outcome: {}", file.path));
        }
        let index = u32::try_from(self.files.len()).map_err(|_| "file count".to_string())?;
        let rebase = |base: usize, what: &str| {
            let base = u32::try_from(base).map_err(|_| format!("{what} count"))?;
            let what = what.to_string();
            Ok::<_, String>(move |i: u32| {
                i.checked_add(base).ok_or_else(|| format!("{what} count"))
            })
        };
        let package = rebase(self.packages.len(), "package")?;
        let requirement = rebase(self.requirements.len(), "requirement")?;
        let context = rebase(self.contexts.len(), "context")?;
        self.files.push(file);
        let Some(evidence) = evidence else {
            return Ok(());
        };
        for mut c in evidence.contexts {
            c.file = index;
            c.refines = c.refines.map(&context).transpose()?;
            self.contexts.push(c);
        }
        for mut p in evidence.packages {
            p.file = index;
            p.contexts = p
                .contexts
                .into_iter()
                .map(&context)
                .collect::<Result<_, _>>()?;
            self.packages.push(p);
        }
        for mut r in evidence.requirements {
            r.file = index;
            r.context = r.context.map(&context).transpose()?;
            r.from = r.from.map(&package).transpose()?;
            r.resolved_to = r.resolved_to.map(&package).transpose()?;
            self.requirements.push(r);
        }
        for mut h in evidence.hashes {
            h.file = index;
            h.package = h.package.map(&package).transpose()?;
            h.requirement = h.requirement.map(&requirement).transpose()?;
            self.hashes.push(h);
        }
        for mut p in evidence.published {
            p.file = index;
            self.published.push(p);
        }
        Ok(())
    }

    /// Checks the payload invariants: indexes in range and within the row's own file, evidence only for parsed files,
    /// resolution fields set together, contexts of parsed files in file order with unique names and one level of
    /// refinement, requirement contexts among their packages' contexts, provenance, specification and hash invariants,
    /// `checksums` files with hashes only, `versions` files without evidence, and every string within its bound.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(format!("schema_version {}", self.schema_version));
        }
        for f in &self.files {
            if f.path.is_empty()
                || !text(&f.path, MAX_PATH_BYTES)
                || f.format.is_empty()
                || !text(&f.format, MAX_FORMAT_BYTES)
                || !optional(&f.code, MAX_CODE_BYTES)
            {
                return Err(format!("file values: {}", f.path));
            }
        }
        let parsed = |file: u32, checksums: bool| {
            self.files.get(file as usize).is_some_and(|f| {
                f.outcome == FileOutcome::Parsed
                    && f.kind != FileKind::Versions
                    && (f.kind == FileKind::Checksums) == checksums
            })
        };
        let package_in = |index: Option<u32>, file: u32| {
            index.is_none_or(|i| {
                self.packages
                    .get(i as usize)
                    .is_some_and(|p| p.file == file)
            })
        };
        let context_in = |index: u32, file: u32| {
            self.contexts
                .get(index as usize)
                .is_some_and(|c| c.file == file)
        };
        // A requirement's context is one of the contexts of the packages it links, so no link crosses contexts.
        let in_context = |index: Option<u32>, context: Option<u32>| {
            index.zip(context).is_none_or(|(i, c)| {
                self.packages
                    .get(i as usize)
                    .is_none_or(|p| p.contexts.is_empty() || p.contexts.contains(&c))
            })
        };
        if !values_ok(&self.packages, &self.requirements, &self.published)
            || !contexts_ok(&self.contexts)
        {
            return Err("evidence values".into());
        }
        if let Some(c) = self.contexts.iter().find(|c| !parsed(c.file, false)) {
            return Err(format!("context outside a parsed file: {}", c.name));
        }
        if self.contexts.windows(2).any(|w| w[0].file > w[1].file) {
            return Err("contexts out of file order".into());
        }
        if let Some(p) = self
            .packages
            .iter()
            .find(|p| p.contexts.iter().any(|&c| !context_in(c, p.file)))
        {
            return Err(format!("package context: {}", p.name));
        }
        if let Some(p) = self.packages.iter().find(|p| !parsed(p.file, false)) {
            return Err(format!("package outside a parsed file: {}", p.name));
        }
        if let Some(p) = self.published.iter().find(|p| !parsed(p.file, false)) {
            return Err(format!(
                "published package outside a parsed file: {}",
                p.name
            ));
        }
        for r in &self.requirements {
            if !parsed(r.file, false)
                || !package_in(r.from, r.file)
                || !package_in(r.resolved_to, r.file)
                || r.resolved_to.is_some() != r.resolution.is_some()
                || r.context.is_some_and(|c| !context_in(c, r.file))
                || !in_context(r.from, r.context)
                || !in_context(r.resolved_to, r.context)
            {
                return Err(format!("requirement: {}", r.name));
            }
        }
        for h in &self.hashes {
            if !hash_ok(h)
                || !parsed(h.file, h.name.is_some())
                || !package_in(h.package, h.file)
                || h.requirement.is_some_and(|i| {
                    self.requirements
                        .get(i as usize)
                        .is_none_or(|r| r.file != h.file)
                })
            {
                return Err(format!("hash: {}", h.value));
            }
        }
        Ok(())
    }
}
