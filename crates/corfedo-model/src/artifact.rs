use crate::*;
use std::collections::BTreeSet;

/// The most shard placements a search node holds; also bounds one tenant's shard placements on
/// a node.
pub const MAX_NODE_ASSIGNMENTS: usize = 16_384;

#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct ContentIdentity {
    pub tenant_id: TenantId,
    pub repository_id: RepositoryId,
    pub build: BuildAttemptIdentity,
    pub revision: SourceRevision,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(try_from = "PartitionData")]
pub struct Partition {
    ordinal: u32,
    count: u32,
}

impl Partition {
    pub fn new(ordinal: u32, count: u32) -> Result<Self, ModelError> {
        if count == 0 || ordinal >= count {
            return Err(ModelError("Partition"));
        }
        Ok(Self { ordinal, count })
    }

    pub fn ordinal(self) -> u32 {
        self.ordinal
    }

    pub fn count(self) -> u32 {
        self.count
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum ArtifactKind {
    Shard,
    Dependencies,
    BuildManifest,
    Credentials,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "StorageLocationData")]
pub struct StorageLocation {
    backend: String,
    key: StorageKey,
}

impl StorageLocation {
    pub fn new(backend: String, key: StorageKey) -> Result<Self, ModelError> {
        if backend.is_empty()
            || backend.len() > 128
            || !backend
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        {
            return Err(ModelError("storage backend"));
        }
        Ok(Self { backend, key })
    }

    pub fn backend(&self) -> &str {
        &self.backend
    }

    pub fn key(&self) -> &StorageKey {
        &self.key
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "ArtifactReferenceData")]
pub struct ArtifactReference {
    id: ArtifactId,
    content: ContentIdentity,
    kind: ArtifactKind,
    format: ArtifactFormatVersion,
    partition: Option<Partition>,
    sha256: [u8; 32],
    size_bytes: u64,
    location: StorageLocation,
    resident_bytes: u64,
}

impl ArtifactReference {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: ArtifactId,
        content: ContentIdentity,
        kind: ArtifactKind,
        format: ArtifactFormatVersion,
        partition: Option<Partition>,
        sha256: [u8; 32],
        size_bytes: u64,
        location: StorageLocation,
        resident_bytes: u64,
    ) -> Result<Self, ModelError> {
        if (kind == ArtifactKind::Shard) != partition.is_some() {
            return Err(ModelError("artifact partition"));
        }
        if size_bytes == 0 {
            return Err(ModelError("artifact size"));
        }
        // Shards are loaded by search nodes and declare what they retain.
        if (kind == ArtifactKind::Shard) != (resident_bytes > 0) {
            return Err(ModelError("artifact resident bytes"));
        }
        Ok(Self {
            id,
            content,
            kind,
            format,
            partition,
            sha256,
            size_bytes,
            location,
            resident_bytes,
        })
    }

    pub fn id(&self) -> ArtifactId {
        self.id
    }

    pub fn content(&self) -> &ContentIdentity {
        &self.content
    }

    pub fn kind(&self) -> ArtifactKind {
        self.kind
    }

    pub fn format(&self) -> ArtifactFormatVersion {
        self.format
    }

    pub fn partition(&self) -> Option<Partition> {
        self.partition
    }

    pub fn sha256(&self) -> &[u8; 32] {
        &self.sha256
    }

    pub fn size_bytes(&self) -> u64 {
        self.size_bytes
    }

    pub fn location(&self) -> &StorageLocation {
        &self.location
    }

    /// Managed memory a search node retains for the loaded artifact.
    pub fn resident_bytes(&self) -> u64 {
        self.resident_bytes
    }
}

/// Empty is a successfully encoded empty dataset, distinct from disabled output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DatasetStatus {
    Disabled,
    Complete,
    Empty,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Diagnostic {
    pub code: String,
    pub message: String,
    pub path: Option<RepositoryPath>,
}

/// How many diagnostics with one code a build produced.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticCount {
    pub code: String,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "BuildManifestData")]
pub struct BuildManifest {
    content: ContentIdentity,
    /// Committer date of the source revision, in Unix seconds.
    committed_at: i64,
    artifacts: Vec<ArtifactReference>,
    dependencies: DatasetStatus,
    credentials: DatasetStatus,
    /// The build's diagnostics counted per code, in code order. The manifest lists no per-file diagnostics, so its size
    /// does not grow with the repository.
    diagnostic_counts: Vec<DiagnosticCount>,
    /// Revision of the output that produced the build; 0 for builds made before revisions were recorded.
    output_revision: u32,
}

impl BuildManifest {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        content: ContentIdentity,
        committed_at: i64,
        artifacts: Vec<ArtifactReference>,
        dependencies: DatasetStatus,
        credentials: DatasetStatus,
        diagnostic_counts: Vec<DiagnosticCount>,
        output_revision: u32,
    ) -> Result<Self, ModelError> {
        let mut ids = BTreeSet::new();
        let mut locations = BTreeSet::new();
        let mut partitions = BTreeSet::new();
        let mut count = None;
        for a in &artifacts {
            if a.content() != &content
                || a.kind() == ArtifactKind::BuildManifest
                || !ids.insert(a.id())
                || !locations.insert((a.location().backend(), a.location().key()))
            {
                return Err(ModelError("manifest artifact identity"));
            }
            if let Some(p) = a.partition() {
                if count.is_some_and(|n| n != p.count()) || !partitions.insert(p.ordinal()) {
                    return Err(ModelError("manifest partitions"));
                }
                count = Some(p.count());
            }
        }
        if count.is_none_or(|n| partitions.len() != n as usize) {
            return Err(ModelError("incomplete shard partitions"));
        }
        for (kind, state) in [
            (ArtifactKind::Dependencies, dependencies),
            (ArtifactKind::Credentials, credentials),
        ] {
            let n = artifacts.iter().filter(|a| a.kind() == kind).count();
            if n != usize::from(state != DatasetStatus::Disabled) {
                return Err(ModelError("manifest dataset state"));
            }
        }
        // Every build detects credentials, whether or not it masks them.
        if credentials == DatasetStatus::Disabled {
            return Err(ModelError("manifest dataset state"));
        }
        if diagnostic_counts
            .iter()
            .any(|c| c.code.is_empty() || c.count == 0)
            || diagnostic_counts.windows(2).any(|w| w[0].code >= w[1].code)
        {
            return Err(ModelError("manifest diagnostic counts"));
        }
        Ok(Self {
            content,
            committed_at,
            artifacts,
            dependencies,
            credentials,
            diagnostic_counts,
            output_revision,
        })
    }

    pub fn content(&self) -> &ContentIdentity {
        &self.content
    }

    pub fn committed_at(&self) -> i64 {
        self.committed_at
    }

    pub fn artifacts(&self) -> &[ArtifactReference] {
        &self.artifacts
    }

    pub fn dependencies(&self) -> DatasetStatus {
        self.dependencies
    }

    pub fn credentials(&self) -> DatasetStatus {
        self.credentials
    }

    pub fn diagnostic_counts(&self) -> &[DiagnosticCount] {
        &self.diagnostic_counts
    }

    pub fn output_revision(&self) -> u32 {
        self.output_revision
    }
}

/// Immutable repository build pin, without assignment or routing authority.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct BuildPin {
    pub repository_id: RepositoryId,
    pub build: BuildAttemptIdentity,
}

impl BuildPin {
    pub fn matches(&self, content: &ContentIdentity) -> bool {
        self.repository_id == content.repository_id && self.build == content.build
    }
}

impl From<&ContentIdentity> for BuildPin {
    fn from(content: &ContentIdentity) -> Self {
        Self {
            repository_id: content.repository_id,
            build: content.build,
        }
    }
}

/// File coordinates relative to the repository's requested build.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct FilePosition {
    pub repository_id: RepositoryId,
    pub partition: u32,
    pub file_ordinal: u32,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PartitionData {
    ordinal: u32,
    count: u32,
}

impl TryFrom<PartitionData> for Partition {
    type Error = ModelError;
    fn try_from(v: PartitionData) -> Result<Self, Self::Error> {
        Self::new(v.ordinal, v.count)
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct StorageLocationData {
    backend: String,
    key: StorageKey,
}

impl TryFrom<StorageLocationData> for StorageLocation {
    type Error = ModelError;
    fn try_from(v: StorageLocationData) -> Result<Self, Self::Error> {
        Self::new(v.backend, v.key)
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ArtifactReferenceData {
    id: ArtifactId,
    content: ContentIdentity,
    kind: ArtifactKind,
    format: ArtifactFormatVersion,
    partition: Option<Partition>,
    sha256: [u8; 32],
    size_bytes: u64,
    location: StorageLocation,
    resident_bytes: u64,
}

impl TryFrom<ArtifactReferenceData> for ArtifactReference {
    type Error = ModelError;
    fn try_from(v: ArtifactReferenceData) -> Result<Self, Self::Error> {
        Self::new(
            v.id,
            v.content,
            v.kind,
            v.format,
            v.partition,
            v.sha256,
            v.size_bytes,
            v.location,
            v.resident_bytes,
        )
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BuildManifestData {
    content: ContentIdentity,
    committed_at: i64,
    artifacts: Vec<ArtifactReference>,
    dependencies: DatasetStatus,
    credentials: DatasetStatus,
    diagnostic_counts: Vec<DiagnosticCount>,
    #[serde(default)]
    output_revision: u32,
}

impl TryFrom<BuildManifestData> for BuildManifest {
    type Error = ModelError;
    fn try_from(v: BuildManifestData) -> Result<Self, Self::Error> {
        Self::new(
            v.content,
            v.committed_at,
            v.artifacts,
            v.dependencies,
            v.credentials,
            v.diagnostic_counts,
            v.output_revision,
        )
    }
}
