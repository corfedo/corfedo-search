//! Per-tenant Tantivy module index snapshots built from the module records of builds, and the
//! checks and memory rules of module records.
use crate::{
    directory::BuildDirectory,
    schema::{self, EvidenceField, Fields, FrequencyTokenizer},
    *,
};
use corfedo_model::*;
use corfedo_module_extract::{ModuleMetadata, limits};
use corfedo_tokenizer::{analyze, build_stemmed_code_analyzer};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};
use tantivy::{
    Index, IndexSettings, IndexWriter, ReloadPolicy, Searcher, TantivyDocument,
    indexer::NoMergePolicy, tokenizer::TextAnalyzer,
};

/// UTF-8 bytes of a repository display name, at most. `EngineLimits.MaxRepositoryNameBytes` in the
/// protocol package ships this value.
pub const MAX_REPOSITORY_NAME_BYTES: usize = 256;
/// Checks a repository display name: 1 to 256 bytes without control characters.
pub fn check_repository_name(name: &str) -> Result<(), DiscoveryError> {
    if name.is_empty()
        || name.len() > MAX_REPOSITORY_NAME_BYTES
        || name.chars().any(char::is_control)
    {
        return Err(DiscoveryError::Artifact);
    }
    Ok(())
}

/// Checks a repository's name and module records: a name of 1 to 256 bytes without control
/// characters; per module the repository, a distinct directory, quality and concept confidences
/// of at most 1000, and the evidence within the extraction limits.
fn check_modules(
    repository_id: RepositoryId,
    repository_name: &str,
    modules: &[ModuleMetadata],
) -> Result<(), DiscoveryError> {
    check_repository_name(repository_name)?;
    let mut paths = BTreeSet::new();
    for m in modules {
        if m.identity.repository_id != repository_id
            || !paths.insert(m.identity.path.clone())
            || m.quality_millis > 1000
            || m.concepts.iter().any(|c| c.confidence_millis > 1000)
        {
            return Err(DiscoveryError::Artifact);
        }
        if m.identity.path != "." {
            RepositoryPath::new(m.identity.path.clone())?;
        }
        if m.filenames.len() > limits::FILENAMES
            || m.identifiers.len() > limits::IDENTIFIERS
            || m.imports.len() > limits::IMPORTS
            || m.import_terms.len() > limits::IMPORT_TERMS
            || m.concepts.len() > limits::CONCEPTS
            || m.diagnostics.len() > limits::DIAGNOSTICS
        {
            return Err(DiscoveryError::Artifact);
        }
        if m.filenames
            .iter()
            .any(|f| f.contains('/') || RepositoryPath::new(f.clone()).is_err())
            || m.identifiers
                .iter()
                .any(|(s, count)| s.is_empty() || s.len() > limits::IDENTIFIER_BYTES || *count == 0)
            || m.imports
                .iter()
                .chain(&m.import_terms)
                .any(|s| s.len() > limits::IMPORT_BYTES)
            || m.concepts
                .iter()
                .any(|s| s.name.is_empty() || s.name.len() > limits::CONCEPT_NAME_BYTES)
        {
            return Err(DiscoveryError::Artifact);
        }
    }
    Ok(())
}

/// The checked module records of a build of a repository, as section 12 of its partition 0
/// holds them: the repository's name and its modules.
#[derive(Debug, Clone)]
pub struct ModuleRecords {
    repository_id: RepositoryId,
    repository_name: String,
    modules: Vec<ModuleMetadata>,
}

/// The JSON object of section 12 before its checks.
#[derive(serde::Deserialize)]
struct RecordsObject {
    repository_name: String,
    modules: Vec<ModuleMetadata>,
}

impl ModuleRecords {
    /// Decodes the JSON object `{ "repository_name": …, "modules": [ … ] }` of a build of
    /// `repository_id`, checking the name and every module.
    pub fn decode(bytes: &[u8], repository_id: RepositoryId) -> Result<Self, DiscoveryError> {
        let RecordsObject {
            repository_name,
            modules,
        } = Self::parse(bytes)?;
        check_modules(repository_id, &repository_name, &modules)?;
        Ok(Self {
            repository_id,
            repository_name,
            modules,
        })
    }

    /// The decoded module records of a build's partition 0; none for another partition, whose
    /// section shard admission checks is empty.
    pub fn from_shard(reader: &corfedo_shard::ShardReader) -> Result<Option<Self>, DiscoveryError> {
        if reader.header().partition.is_none_or(|p| p.ordinal() != 0) {
            return Ok(None);
        }
        Self::decode(
            reader.module_records(),
            reader.reference().content().repository_id,
        )
        .map(Some)
    }

    /// Parses records of at most `MAX_METADATA_BYTES` that are a JSON object; the derived
    /// deserializer alone would also take a positional array.
    fn parse(bytes: &[u8]) -> Result<RecordsObject, DiscoveryError> {
        if bytes.len() > corfedo_shard::MAX_METADATA_BYTES
            || bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{')
        {
            return Err(DiscoveryError::Artifact);
        }
        serde_json::from_slice(bytes).map_err(|_| DiscoveryError::Artifact)
    }

    /// The repository the records were decoded for.
    pub fn repository_id(&self) -> RepositoryId {
        self.repository_id
    }

    pub fn repository_name(&self) -> &str {
        &self.repository_name
    }

    pub fn modules(&self) -> &[ModuleMetadata] {
        &self.modules
    }

    /// The module share of the records, by the rule of [`module_records_resident_bytes`].
    pub fn resident_bytes(&self) -> u64 {
        resident_share(&self.modules)
    }
}

/// Heap and inline bytes of decoded module records, by capacity.
fn modules_bytes(modules: &Vec<ModuleMetadata>) -> usize {
    modules.capacity() * size_of::<ModuleMetadata>() + modules.iter().map(heap_bytes).sum::<usize>()
}

/// The module share per decoded byte of a build's module records, as a fraction. A build indexed
/// alone retained at most 0.30 of its decoded bytes plus 8 KiB on a 480-repository corpus.
const RESIDENT_PER_DECODED_BYTE: (u64, u64) = (3, 8);
/// The module share of a build besides its share of decoded bytes.
const RESIDENT_PER_BUILD_BYTES: u64 = 8 * 1024;
/// Memory a module index may retain besides the module shares of its builds: slack for the
/// estimate, since an empty index retains nothing.
pub const MODULE_INDEX_BASE_BYTES: u64 = 1024 * 1024;
/// The module share of a build's module records, from the JSON object of section 12 of its
/// partition 0: a share of the bytes the records decode to, with a repository name of the
/// longest allowed length.
pub fn module_records_resident_bytes(records: &[u8]) -> Result<u64, DiscoveryError> {
    Ok(resident_share(&ModuleRecords::parse(records)?.modules))
}

/// A share of the bytes `modules` decode to, with a repository name of the longest allowed
/// length, and a constant.
fn resident_share(modules: &Vec<ModuleMetadata>) -> u64 {
    let decoded = (MAX_REPOSITORY_NAME_BYTES + modules_bytes(modules)) as u64;
    let (numerator, denominator) = RESIDENT_PER_DECODED_BYTE;
    (decoded * numerator).div_ceil(denominator) + RESIDENT_PER_BUILD_BYTES
}

/// The memory a snapshot built from module records may retain: the module shares of its builds
/// ([`module_records_resident_bytes`]) and [`MODULE_INDEX_BASE_BYTES`]. As the builder's
/// `max_index_bytes` it fails a build that would retain more.
pub fn module_index_budget(shares: impl IntoIterator<Item = u64>) -> u64 {
    shares
        .into_iter()
        .fold(MODULE_INDEX_BASE_BYTES, u64::saturating_add)
}

/// The transient memory of building a snapshot from module records, beside what it retains:
/// [`MODULE_INDEX_BUILD_BYTES`], [`MODULE_INDEX_BASE_BYTES`], and the largest build's records
/// payload with the records it decodes to, at most [`DECODED_PER_SHARE_BYTE`] times its module
/// share.
/// `builds` yields per build the bytes of its records payload and its module share. The envelope
/// holds while the caller decodes and adds one build's records at a time.
pub fn module_index_envelope(builds: impl IntoIterator<Item = (u64, u64)>) -> u64 {
    builds
        .into_iter()
        .map(|(payload, share)| {
            payload.saturating_add(share.saturating_mul(DECODED_PER_SHARE_BYTE))
        })
        .max()
        .unwrap_or(0)
        .saturating_add(MODULE_INDEX_BUILD_BYTES)
        .saturating_add(MODULE_INDEX_BASE_BYTES)
}

/// Transient arena of the index writer during a build; a full arena flushes a segment.
pub const WRITER_ARENA_BYTES: usize = 32 * 1024 * 1024;
/// Transient memory of a module index build besides what it retains and the records it adds:
/// the writer arena, index files in flight (at most one arena of written bytes, counted twice
/// while open), segment serialization and the documents queued for the writer.
pub const MODULE_INDEX_BUILD_BYTES: u64 = 3 * WRITER_ARENA_BYTES as u64 + 8 * 1024 * 1024;
/// Decoded bytes of module records per byte of their module share, at most: the share is 3/8 of
/// the decoded bytes plus a constant. A build's envelope covers its largest records payload and
/// this multiple of its module share.
pub const DECODED_PER_SHARE_BYTE: u64 = 3;
/// Entry slots a B-tree map occupies per entry. A node has 11 slots and holds at least 5
/// entries outside the root, so an entry takes at most 2.2 slots plus its share of the
/// internal nodes.
const MAP_SLOTS_PER_ENTRY: usize = 3;
/// Slots of a map's root node, which may hold a single entry.
const MAP_ROOT_SLOTS: usize = 11;

/// Bytes a B-tree map of `K` to `V` holds for an entry added to `map`, by
/// [`MAP_SLOTS_PER_ENTRY`], with the root node for the first entry.
fn map_entry<K, V>(map: &BTreeMap<K, V>) -> usize {
    let root = if map.is_empty() { MAP_ROOT_SLOTS } else { 0 };
    (root + MAP_SLOTS_PER_ENTRY) * size_of::<(K, V)>()
}

/// Heap bytes of a list of terms, by capacity.
fn terms_heap_bytes(terms: &[String], capacity: usize) -> usize {
    capacity * size_of::<String>() + terms.iter().map(String::capacity).sum::<usize>()
}

/// The module categories ranking distinguishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Category {
    Source,
    Tests,
    Other,
}

impl Category {
    fn of(category: &str) -> Self {
        match category {
            "source" => Self::Source,
            "tests" => Self::Tests,
            _ => Self::Other,
        }
    }
}

/// Ranking attributes of one module.
#[derive(Debug)]
pub(crate) struct Module {
    pub repository_id: RepositoryId,
    pub path: Box<str>,
    pub quality_millis: u16,
    pub category: Category,
}

impl Module {
    pub fn key(&self) -> ModuleKey {
        ModuleKey {
            repository_id: self.repository_id,
            directory: self.path.to_string(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Repository {
    pub name: String,
    /// Distinct analyzed terms of the name's last segment.
    pub leaf: Vec<String>,
    /// The name before the leaf; repositories with the same namespace share an organization.
    /// Empty for a name of one segment.
    pub namespace: String,
    /// Distinct analyzed terms of the organization: the segment before the leaf (the owner or
    /// the group the repository is directly in). A host or a parent group is not a name part.
    pub organization: Vec<String>,
}

/// A per-tenant in-RAM Tantivy index of the modules of one build per repository, built from the
/// module records of builds. Modules are numbered in (repository id, path) order; that ordinal
/// breaks score ties.
pub struct DiscoverySnapshot {
    tenant: TenantId,
    /// One build per repository, in ascending repository id.
    pub(crate) builds: Vec<BuildPin>,
    pub(crate) modules: Vec<Module>,
    pub(crate) repositories: BTreeMap<RepositoryId, Repository>,
    /// The repositories whose leaf or organization has the term.
    pub(crate) names: BTreeMap<String, Vec<RepositoryId>>,
    pub(crate) searcher: Searcher,
    pub(crate) fields: Fields,
    /// Module ordinal of each document, per segment.
    pub(crate) ordinals: Vec<Vec<u32>>,
    charge_bytes: u64,
}

impl std::fmt::Debug for DiscoverySnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiscoverySnapshot")
            .field("tenant", &self.tenant)
            .field("builds", &self.builds.len())
            .field("modules", &self.modules.len())
            .field("charge_bytes", &self.charge_bytes)
            .finish_non_exhaustive()
    }
}

/// Builds a snapshot from the module records of builds, one repository at a time in ascending
/// repository id. [`Self::retained_bytes`] reports what the snapshot holds so far;
/// `max_index_bytes` optionally bounds it.
pub struct SnapshotBuilder {
    tenant: TenantId,
    max_index_bytes: Option<usize>,
    cancellation: Cancellation,
    directory: BuildDirectory,
    index: Index,
    writer: IndexWriter,
    fields: Fields,
    analyzer: TextAnalyzer,
    builds: Vec<BuildPin>,
    modules: Vec<Module>,
    repositories: BTreeMap<RepositoryId, Repository>,
    names: BTreeMap<String, Vec<RepositoryId>>,
    /// Heap bytes of the module paths, repositories and name terms.
    heap_bytes: usize,
}

impl SnapshotBuilder {
    /// A builder of a snapshot from the module records of builds.
    pub fn for_records(
        tenant: TenantId,
        max_index_bytes: Option<usize>,
        cancellation: &Cancellation,
    ) -> Result<Self, DiscoveryError> {
        if max_index_bytes == Some(0) {
            return Err(DiscoveryError::Invalid("index bounds"));
        }
        let (schema, fields) = schema::schema();
        let directory = BuildDirectory::default();
        let index = Index::create(directory.clone(), schema, IndexSettings::default())?;
        index.tokenizers().register(
            schema::TOKENIZER,
            TextAnalyzer::from(FrequencyTokenizer::default()),
        );
        let writer: IndexWriter = index.writer_with_num_threads(1, WRITER_ARENA_BYTES)?;
        writer.set_merge_policy(Box::new(NoMergePolicy));
        Ok(Self {
            tenant,
            max_index_bytes,
            cancellation: cancellation.clone(),
            directory,
            index,
            writer,
            fields,
            analyzer: build_stemmed_code_analyzer(),
            builds: vec![],
            modules: vec![],
            repositories: BTreeMap::new(),
            names: BTreeMap::new(),
            heap_bytes: 0,
        })
    }

    /// Indexes every module and evidence term of the next repository's build from its module
    /// records: records without modules record the build without contributing any. Records
    /// decoded for another repository than the build's are rejected. A cancelled build stops
    /// between modules. After a failed add the builder cannot be used.
    pub fn add_records(
        &mut self,
        build: BuildPin,
        records: ModuleRecords,
    ) -> Result<(), DiscoveryError> {
        self.check_next(build.repository_id)?;
        if records.repository_id != build.repository_id {
            return Err(DiscoveryError::Artifact);
        }
        self.index_repository(build, records.repository_name, records.modules)
    }

    /// Checks that a snapshot may take one more repository and that it follows the last one. A
    /// snapshot holds a build of each repository a node can have placed, at most
    /// [`MAX_NODE_ASSIGNMENTS`].
    fn check_next(&self, repository_id: RepositoryId) -> Result<(), DiscoveryError> {
        if self.builds.len() >= MAX_NODE_ASSIGNMENTS {
            return Err(DiscoveryError::Invalid("index bounds"));
        }
        if self
            .repositories
            .last_key_value()
            .is_some_and(|(last, _)| *last >= repository_id)
        {
            return Err(DiscoveryError::Invalid("artifact order"));
        }
        Ok(())
    }

    /// Indexes a repository's checked modules under its name and records its build.
    fn index_repository(
        &mut self,
        build: BuildPin,
        repository_name: String,
        mut evidence: Vec<ModuleMetadata>,
    ) -> Result<(), DiscoveryError> {
        let repository_id = build.repository_id;
        self.builds.push(build);
        evidence.sort_by(|a, b| a.identity.path.cmp(&b.identity.path));
        u32::try_from(self.modules.len() + evidence.len())
            .map_err(|_| DiscoveryError::IndexLimit)?;
        for module in evidence {
            if self.cancellation.is_cancelled() {
                return Err(DiscoveryError::Cancelled);
            }
            let quality_millis =
                u16::try_from(module.quality_millis).map_err(|_| DiscoveryError::Artifact)?;
            let category = Category::of(&module.category);
            let mut document = TantivyDocument::default();
            for (field, text) in
                self.fields
                    .text
                    .iter()
                    .zip(texts(&mut self.analyzer, &repository_name, &module))
            {
                document.add_text(*field, text);
            }
            document.add_u64(self.fields.ordinal, self.modules.len() as u64);
            self.writer.add_document(document)?;
            // Index files grow in open files until their segment is written, which a full writer
            // arena alone does not bound: a commit writes the segment once the open files hold an
            // arena of written bytes.
            if self.directory.open_written_bytes() >= WRITER_ARENA_BYTES {
                self.writer.commit()?;
            }
            let path = module.identity.path.into_boxed_str();
            self.heap_bytes += path.len();
            self.modules.push(Module {
                repository_id,
                path,
                quality_millis,
                category,
            });
        }
        let (namespace, leaf) = repository_name
            .rsplit_once('/')
            .unwrap_or(("", &repository_name));
        let leaf = name_terms(&mut self.analyzer, leaf);
        let organization = name_terms(
            &mut self.analyzer,
            namespace.rsplit('/').next().unwrap_or_default(),
        );
        let namespace = namespace.to_owned();
        for term in leaf.iter().chain(&organization) {
            let ids = match self.names.get_mut(term) {
                Some(ids) => ids,
                None => {
                    self.heap_bytes += term.len() + map_entry(&self.names);
                    self.names.entry(term.clone()).or_default()
                }
            };
            if ids.last() != Some(&repository_id) {
                let capacity = ids.capacity();
                ids.push(repository_id);
                self.heap_bytes += (ids.capacity() - capacity) * size_of::<RepositoryId>();
            }
        }
        self.heap_bytes += terms_heap_bytes(&leaf, leaf.capacity())
            + terms_heap_bytes(&organization, organization.capacity())
            + namespace.capacity()
            + repository_name.capacity()
            + map_entry(&self.repositories);
        self.repositories.insert(
            repository_id,
            Repository {
                name: repository_name,
                leaf,
                namespace,
                organization,
            },
        );
        self.check_limit()
    }

    /// Bytes the snapshot holds so far: module records and builds by capacity, repositories and
    /// name terms, and the index files, with the files still being written.
    pub fn retained_bytes(&self) -> u64 {
        self.held_bytes() + self.directory.bytes() as u64
    }

    /// What [`Self::retained_bytes`] counts besides the index files.
    fn held_bytes(&self) -> u64 {
        (self.modules.capacity() * size_of::<Module>()
            + self.builds.capacity() * size_of::<BuildPin>()
            + self.heap_bytes) as u64
    }

    /// Checks the optional limit against what the snapshot would retain if the files being
    /// written were flushed, as the finished snapshot is charged. The index files are measured
    /// once, since the writer's threads write them meanwhile.
    fn check_limit(&self) -> Result<(), DiscoveryError> {
        let Some(max) = self.max_index_bytes else {
            return Ok(());
        };
        let bytes = self.held_bytes() + self.directory.written_bytes() as u64;
        if bytes > max as u64 {
            return Err(DiscoveryError::IndexLimit);
        }
        Ok(())
    }

    /// Commits the index. The snapshot's charge is its module records and builds, repositories
    /// and name terms, the index space usage and the ordinal map.
    pub fn finish(self) -> Result<DiscoverySnapshot, DiscoveryError> {
        if self.cancellation.is_cancelled() {
            return Err(DiscoveryError::Cancelled);
        }
        let Self {
            tenant,
            max_index_bytes,
            index,
            mut writer,
            fields,
            mut builds,
            mut modules,
            repositories,
            names,
            heap_bytes,
            ..
        } = self;
        writer.commit()?;
        drop(writer);
        let searcher = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            // Hits decompress their block; cached blocks would hold the decompressed store.
            .doc_store_cache_num_blocks(0)
            .try_into()?
            .searcher();
        let mut ordinals = vec![];
        for reader in searcher.segment_readers() {
            let column = reader.fast_fields().u64("ordinal")?;
            let column = column.first_or_default_col(0);
            ordinals.push(
                (0..reader.max_doc())
                    .map(|doc| column.get_val(doc) as u32)
                    .collect::<Vec<u32>>(),
            );
        }
        let index_bytes = searcher
            .space_usage()
            .map_err(tantivy::TantivyError::from)?
            .total()
            .get_bytes() as usize;
        modules.shrink_to_fit();
        builds.shrink_to_fit();
        let charge = (modules.capacity() * size_of::<Module>()
            + builds.capacity() * size_of::<BuildPin>()
            + heap_bytes
            + index_bytes
            + modules.len() * size_of::<u32>()) as u64;
        if max_index_bytes.is_some_and(|max| charge > max as u64) {
            return Err(DiscoveryError::IndexLimit);
        }
        Ok(DiscoverySnapshot {
            tenant,
            builds,
            modules,
            repositories,
            names,
            searcher,
            fields,
            ordinals,
            charge_bytes: charge,
        })
    }
}

impl DiscoverySnapshot {
    /// The module records and builds, repositories and name terms, the index and the ordinal
    /// map: what the snapshot retains.
    pub fn memory_charge_bytes(&self) -> u64 {
        self.charge_bytes
    }

    pub fn tenant_id(&self) -> TenantId {
        self.tenant
    }

    /// The builds the snapshot was built from, one per repository in ascending repository id.
    pub fn builds(&self) -> &[BuildPin] {
        &self.builds
    }

    pub fn module_count(&self) -> usize {
        self.modules.len()
    }

    pub fn repository_count(&self) -> usize {
        self.repositories.len()
    }

    pub fn catalog(&self) -> BTreeMap<RepositoryId, String> {
        self.repositories
            .iter()
            .map(|(id, r)| (*id, r.name.clone()))
            .collect()
    }
}

/// The distinct analyzed terms of a repository name segment, as the query's terms are analyzed.
fn name_terms(analyzer: &mut TextAnalyzer, segment: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    analyze(analyzer, segment)
        .into_iter()
        .filter(|t| seen.insert(t.clone()))
        .collect()
}

/// The text of each evidence field for [`FrequencyTokenizer`]: each distinct analyzed term once
/// with its term frequency (concepts once).
fn texts(analyzer: &mut TextAnalyzer, repository_name: &str, m: &ModuleMetadata) -> [String; 4] {
    let mut frequencies: [BTreeMap<String, u32>; 4] = Default::default();
    let mut add = |field: EvidenceField, text: &str, count: u32| {
        for term in analyze(analyzer, text) {
            let f = frequencies[field as usize].entry(term).or_default();
            *f = f.saturating_add(count);
        }
    };
    add(EvidenceField::Surface, repository_name, 1);
    add(EvidenceField::Surface, &m.identity.path, 1);
    for name in &m.filenames {
        add(EvidenceField::Surface, name, 1);
    }
    for c in &m.concepts {
        add(EvidenceField::Concepts, &c.name, 1);
    }
    for (name, count) in &m.identifiers {
        add(EvidenceField::Identifiers, name, *count);
    }
    for import in m.imports.iter().chain(&m.import_terms) {
        add(EvidenceField::Imports, import, 1);
    }
    frequencies[EvidenceField::Concepts as usize]
        .values_mut()
        .for_each(|f| *f = 1);
    frequencies.map(|terms| {
        let mut text = String::new();
        for (term, frequency) in terms {
            // Writing to a string does not fail.
            let _ = write!(text, "{frequency} {term} ");
        }
        text
    })
}

/// Heap bytes of a decoded module record, by capacity.
fn heap_bytes(m: &ModuleMetadata) -> usize {
    let strings = |values: &Vec<String>| {
        values.capacity() * size_of::<String>() + values.iter().map(String::capacity).sum::<usize>()
    };
    m.identity.path.capacity()
        + m.category.capacity()
        + strings(&m.filenames)
        + strings(&m.imports)
        + strings(&m.import_terms)
        + m.identifiers.capacity() * size_of::<(String, u32)>()
        + m.identifiers
            .iter()
            .map(|(s, _)| s.capacity())
            .sum::<usize>()
        + m.concepts.capacity() * size_of::<corfedo_module_extract::Concept>()
        + m.concepts.iter().map(|c| c.name.capacity()).sum::<usize>()
        + m.diagnostics.capacity() * size_of::<Diagnostic>()
        + m.diagnostics
            .iter()
            .map(|d| {
                d.code.capacity()
                    + d.message.capacity()
                    + d.path.as_ref().map_or(0, |p| p.as_str().len())
            })
            .sum::<usize>()
}
