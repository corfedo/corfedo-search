//! Cancellable local builds over one inventory, reusable language evidence and bounded partition spools.
pub mod credentials;
mod inventory;
mod inventory_spool;
mod memory;
mod module_spool;
use anyhow::{Context, Result, ensure};
use corfedo_deps::{Checkout, DepRegistry, DependencyFile, FileEvidence, FileKind, FileOutcome};
use corfedo_extract::{ExtractedSymbol, ExtractionError, LanguageRegistry};
use corfedo_model::*;
use corfedo_module_extract::EvidenceBudget;
use corfedo_shard::*;
pub use inventory::*;
pub use memory::{BuildMemoryEstimate, INVENTORY_MEMORY_BYTES};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Maximum configured per-file source and per-partition input budgets.
pub const MAX_BUILD_FILE_BYTES: usize = corfedo_extract::MAX_SOURCE_BYTES;
pub const MAX_PARTITION_BYTES: usize = 128 * 1024 * 1024;
/// Revision of the build output: incremented with every change that builds the same commit and inputs to different
/// artifacts (extraction, the credential catalogue, the path trait rules of `corfedo_scoring::file_traits`, which file
/// records store, the file-name stems of `corfedo_scoring::path_stem` and the names symbols declare
/// (`corfedo_shard::SymbolView::declares_name`), whose token postings a shard holds, an artifact kind or format), and
/// with no other change. The
/// platform rebuilds every repository when its target revision changes. `tests/output_revision.rs` fails when the
/// output of its corpus changes without an increment.
pub const OUTPUT_REVISION: u32 = 1;
/// The oldest output revision whose artifacts this release's search nodes load. It rises when a release stops reading
/// older output; search nodes report it at registration, and Control serves no build below it.
/// `corfedo-host/tests/search_min_read_output.rs` loads a committed build at this revision.
pub const MIN_READ_OUTPUT_REVISION: u32 = 1;
const _: () = assert!(MIN_READ_OUTPUT_REVISION <= OUTPUT_REVISION);

#[derive(Clone, Default)]
pub struct Cancellation(corfedo_model::WorkCancellation);
impl Cancellation {
    pub fn transfer_cancellation(&self) -> corfedo_model::WorkCancellation {
        self.0.clone()
    }

    pub fn cancel(&self) {
        self.0.cancel();
    }

    pub fn check(&self) -> Result<()> {
        ensure!(!self.0.is_cancelled(), "build cancelled");
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildPhase {
    Inventory,
    WaitingMemory,
    Extract,
    Encode,
    Complete,
}

#[derive(Debug, Clone)]
pub struct Progress {
    pub phase: BuildPhase,
    pub files_total: u64,
    pub inventory_entries: u64,
    pub inventory_spool_bytes: u64,
    pub files_read: u64,
    pub bytes_read: u64,
    pub symbols: u64,
    pub artifacts_encoded: u64,
    pub memory_estimate_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct BuildOptions {
    pub content: ContentIdentity,
    /// Committer date of the content's revision, in Unix seconds.
    pub committed_at: i64,
    pub output: PathBuf,
    pub backend: String,
    pub key_prefix: StorageKey,
    pub exclusions: ExclusionPolicy,
    pub partition_bytes: usize,
    /// The repository's display name (`BuildAssignment.repository_name`), held by the module records
    /// of partition 0.
    pub repository_name: String,
    pub evidence_budget: EvidenceBudget,
    pub dependencies: bool,
    pub credentials: credentials::CredentialPolicy,
}

#[derive(Debug)]
pub struct BuildOutput {
    pub manifest: BuildManifest,
    pub manifest_reference: ArtifactReference,
    pub manifest_path: PathBuf,
    pub artifacts: Vec<(ArtifactReference, PathBuf)>,
    pub memory_estimate: Option<BuildMemoryEstimate>,
    memory_charge: Option<MemoryCharge>,
}

impl BuildOutput {
    /// The publication result owns only its manifest/references/paths, not extraction scratch.
    pub fn memory_charge_bytes(&self) -> u64 {
        self.manifest_reference
            .size_bytes()
            .saturating_mul(8)
            .saturating_add(
                self.artifacts
                    .iter()
                    .map(|(_, p)| p.capacity() as u64 * 2)
                    .sum::<u64>(),
            )
            .saturating_add(64 * 1024)
    }
}
pub use corfedo_deps::{Dependencies, MAX_DEPENDENCY_FILE_BYTES};
/// Accounted evidence bytes per repository. Manifests are admitted first, then the other dependency files shallowest
/// path first, then by path. A file's evidence is added whole or the file is `budget_exceeded`.
pub const MAX_DEPENDENCY_EVIDENCE_BYTES: usize = 16 * 1024 * 1024;
#[derive(Serialize, Deserialize)]
struct SpooledFile {
    path: RepositoryPath,
    language: String,
    symbols: Vec<ExtractedSymbol>,
    imports: Vec<String>,
    class: FileClass,
}

/// The serialized form of `SpooledFile`, written from the borrowed input.
#[derive(Serialize)]
struct SpooledFileRef<'a> {
    path: &'a RepositoryPath,
    language: &'a str,
    symbols: &'a [ExtractedSymbol],
    imports: &'a [String],
    class: FileClass,
}

/// A build failure with the stable code, message and path the indexer reports for it. It is attached to the error
/// chain; errors without one are reported generically.
#[derive(Debug)]
pub struct BuildError(pub Diagnostic);
impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0.path {
            Some(path) => write!(f, "{}: {}", self.0.message, path.as_str()),
            None => f.write_str(&self.0.message),
        }
    }
}

impl std::error::Error for BuildError {}
fn file_failure(code: &str, message: String, path: &RepositoryPath) -> anyhow::Error {
    BuildError(Diagnostic {
        code: code.into(),
        message,
        path: Some(path.clone()),
    })
    .into()
}

struct Spool {
    files: Vec<(PathBuf, PathBuf)>,
    estimated: usize,
}

/// The inventory's recognized dependency files, listed on the first workspace lookup and read on demand, with the
/// parsed forms extraction reuses across files. A read failure is kept and fails the build after the extraction that
/// caused it.
struct InventoryCheckout<'a> {
    inventory: &'a Inventory,
    credentials: &'a credentials::CredentialPolicy,
    files: std::cell::OnceCell<Vec<InventoryFile>>,
    error: std::cell::RefCell<Option<anyhow::Error>>,
    parsed: corfedo_deps::ParsedFiles,
}

impl<'a> InventoryCheckout<'a> {
    fn new(inventory: &'a Inventory, credentials: &'a credentials::CredentialPolicy) -> Self {
        Self {
            inventory,
            credentials,
            files: std::cell::OnceCell::new(),
            error: std::cell::RefCell::new(None),
            parsed: corfedo_deps::ParsedFiles::default(),
        }
    }

    fn files(&self) -> &[InventoryFile] {
        self.files.get_or_init(|| {
            let files = self.inventory.files().and_then(|files| {
                let mut files = files
                    .filter(|f| {
                        f.as_ref()
                            .map_or(true, |f| f.dependencies != DependencyInput::None)
                    })
                    .collect::<Result<Vec<_>>>()?;
                files.sort_by(|a, b| a.path.as_str().cmp(b.path.as_str()));
                Ok(files)
            });
            files.unwrap_or_else(|e| {
                self.fail(e);
                Vec::new()
            })
        })
    }

    fn fail(&self, e: anyhow::Error) {
        self.error.borrow_mut().get_or_insert(e);
    }

    fn check(&self) -> Result<()> {
        self.error.borrow_mut().take().map_or(Ok(()), Err)
    }
}

impl Checkout for InventoryCheckout<'_> {
    fn parsed(&self) -> Option<&corfedo_deps::ParsedFiles> {
        Some(&self.parsed)
    }

    fn files_named(&self, dir: &str, name: &str) -> Vec<String> {
        self.files()
            .iter()
            .map(|f| f.path.as_str())
            .filter(|p| {
                let (parent, file) = p.rsplit_once('/').unwrap_or(("", p));
                file == name
                    && (dir.is_empty()
                        || parent == dir
                        || parent.strip_prefix(dir).is_some_and(|r| r.starts_with('/')))
            })
            .map(Into::into)
            .collect()
    }

    fn files_in(&self, dir: &str) -> Vec<String> {
        self.files()
            .iter()
            .map(|f| f.path.as_str())
            .filter(|p| p.rsplit_once('/').map_or("", |(parent, _)| parent) == dir)
            .map(Into::into)
            .collect()
    }

    fn read(&self, path: &str) -> Option<String> {
        let files = self.files();
        let file = &files[files.binary_search_by(|f| f.path.as_str().cmp(path)).ok()?];
        if file.dependencies != DependencyInput::Parse {
            return None;
        }
        match self.inventory.read(file) {
            Ok(mut bytes) => {
                // Detections are recorded where the build reads the file itself.
                if self.credentials.mask {
                    credentials::Credentials::get().scan(
                        &mut bytes,
                        true,
                        &self.credentials.fingerprint_key,
                        &mut Vec::new(),
                    );
                }
                String::from_utf8(bytes).ok()
            }
            Err(e) => {
                self.fail(e);
                None
            }
        }
    }
}

fn artifact_id(content: &ContentIdentity, label: &str) -> ArtifactId {
    let value = format!(
        "corfedo-artifact-v1/{}/{}/{}/{}/{}/{label}",
        content.tenant_id,
        content.repository_id.get(),
        content.build.build_id,
        content.build.attempt.get(),
        content.revision.as_str()
    );
    uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, value.as_bytes())
        .to_string()
        .parse()
        .expect("nonzero deterministic UUID")
}

fn reference(o: &BuildOptions, header: &ArtifactHeader, bytes: &[u8]) -> Result<ArtifactReference> {
    let key = StorageKey::new(format!(
        "{}/{}.corfedo",
        o.key_prefix.as_str(),
        header.artifact_id
    ))?;
    Ok(ArtifactReference::new(
        header.artifact_id,
        header.content.clone(),
        header.kind,
        ArtifactFormatVersion::new(FORMAT_VERSION)?,
        header.partition,
        Sha256::digest(bytes).into(),
        bytes.len() as u64,
        StorageLocation::new(o.backend.clone(), key)?,
        resident_bytes(header.kind, bytes)?,
    )?)
}

/// What a search node retains for a loaded artifact of `kind`; zero for kinds it does not load. A build's partition 0
/// declares, beside its reader's bytes, twice the module share of its module records: the index in service and its
/// replacement during a rebuild.
pub fn resident_bytes(kind: ArtifactKind, bytes: &[u8]) -> Result<u64> {
    Ok(match kind {
        ArtifactKind::Shard => {
            let (header, sections) = decode_sections(bytes)?;
            let modules = if header.partition.is_some_and(|p| p.ordinal() == 0) {
                corfedo_discovery::index::module_records_resident_bytes(
                    &bytes[sections[layout::SECTION_MODULE_RECORDS as usize - 1].clone()],
                )?
                .checked_mul(2)
                .context("module records resident bytes")?
            } else {
                0
            };
            corfedo_shard::shard_resident_bytes(bytes)?
                .checked_add(modules)
                .context("shard resident bytes")?
        }
        _ => 0,
    })
}

fn save(
    o: &BuildOptions,
    header: &ArtifactHeader,
    bytes: &[u8],
) -> Result<(ArtifactReference, PathBuf)> {
    let r = reference(o, header, bytes)?;
    let path = o.output.join(format!("{}.corfedo", r.id()));
    write_artifact(&path, bytes)?;
    Ok((r, path))
}

/// Content identities refer to a trusted exact checkout supplied by the caller.
/// Inventory files are read once. Partition content and symbols are spooled to private disk.
pub fn build(
    root: &Path,
    o: &BuildOptions,
    cancel: &Cancellation,
    report: impl FnMut(&Progress),
) -> Result<BuildOutput> {
    build_inner(root, o, cancel, report, None)
}

/// Shares a process-local working-memory budget across builds. Waiting retains only
/// the disk-backed inventory and checks cancellation without consuming build attempts.
pub fn build_with_memory(
    root: &Path,
    o: &BuildOptions,
    cancel: &Cancellation,
    report: impl FnMut(&Progress),
    budget: &MemoryBudget,
) -> Result<BuildOutput> {
    build_inner(root, o, cancel, report, Some(budget))
}

fn build_inner(
    root: &Path,
    o: &BuildOptions,
    cancel: &Cancellation,
    mut report: impl FnMut(&Progress),
    budget: Option<&MemoryBudget>,
) -> Result<BuildOutput> {
    cancel.check()?;
    // Partition 0's module records hold the name; their decoder applies the same rule.
    corfedo_discovery::index::check_repository_name(&o.repository_name)
        .context("repository name")?;
    let source_root = root.canonicalize()?;
    std::fs::create_dir_all(&o.output)?;
    let output_root = o.output.canonicalize()?;
    ensure!(
        !output_root.starts_with(&source_root),
        "artifact output must be outside the source root"
    );
    ensure!(
        (1..=MAX_PARTITION_BYTES).contains(&o.partition_bytes),
        "partition budget must be 1 byte..128 MiB"
    );
    ensure!(
        o.exclusions.max_file_bytes as usize <= o.partition_bytes,
        "file limit must fit partition budget"
    );
    StorageLocation::new(o.backend.clone(), o.key_prefix.clone())?;
    let mut progress = Progress {
        phase: BuildPhase::Inventory,
        files_total: 0,
        inventory_entries: 0,
        inventory_spool_bytes: 0,
        files_read: 0,
        bytes_read: 0,
        symbols: 0,
        artifacts_encoded: 0,
        memory_estimate_bytes: 0,
    };
    report(&progress);
    let bootstrap = budget
        .map(|b| {
            b.wait_reserve(
                INVENTORY_MEMORY_BYTES,
                MemoryClass::Building,
                &cancel.transfer_cancellation(),
            )
        })
        .transpose()?;
    let deps = DepRegistry::new();
    let inventory = Inventory::scan(root, &o.exclusions, &deps, cancel)?;
    drop(deps);
    let estimate = BuildMemoryEstimate::measure(&inventory, o, cancel)?;
    let working_bytes = estimate.parsing_bytes.max(estimate.encoding_bytes);
    let estimate = budget.map(|_| estimate);
    drop(bootstrap);
    progress.phase = BuildPhase::WaitingMemory;
    progress.files_total = inventory.file_count;
    progress.inventory_entries = inventory.visited_entries;
    progress.inventory_spool_bytes = inventory.spool_bytes()?;
    progress.memory_estimate_bytes = estimate.as_ref().map_or(0, |e| e.peak_bytes);
    report(&progress);
    let mut memory_charge = budget
        .map(|b| {
            b.wait_reserve(
                progress.memory_estimate_bytes,
                MemoryClass::Building,
                &cancel.transfer_cancellation(),
            )
        })
        .transpose()?;
    let mut output = build_inventory(o, cancel, &mut report, progress, inventory, working_bytes)?;
    cancel.check()?;
    output.memory_estimate = estimate;
    if let Some(charge) = &mut memory_charge {
        charge.shrink(output.memory_charge_bytes())?;
    }
    output.memory_charge = memory_charge;
    Ok(output)
}

/// Whether a text file is dense: at least `dense_min_file_bytes` long, and either its long lines or its encoded runs
/// make up enough of its bytes. Lines are the bytes between `\n` (the `\n` not counted, the last segment included);
/// lines of at least `dense_long_line_bytes` bytes are long, and the long-line signal holds when they make up at least
/// `dense_long_line_percent` percent of the file. The encoded signal holds when runs of at least 100 base64 characters
/// (`[A-Za-z0-9+/=]`) make up at least `dense_encoded_percent` percent. A dense file is stored, not searched. A zero
/// threshold turns its signal off.
fn dense(bytes: &[u8], policy: &ExclusionPolicy) -> bool {
    const ENCODED_RUN: usize = 100;
    let len = bytes.len() as u64;
    let line = policy.dense_long_line_bytes;
    let line_percent = if line == 0 {
        0
    } else {
        u64::from(policy.dense_long_line_percent)
    };
    let percent = u64::from(policy.dense_encoded_percent);
    if policy.dense_min_file_bytes == 0
        || len < policy.dense_min_file_bytes
        || line_percent == 0 && percent == 0
    {
        return false;
    }
    let (mut long, mut current, mut run, mut encoded) = (0u64, 0u64, 0usize, 0usize);
    for &b in bytes {
        if b == b'\n' {
            if current >= line {
                long += current;
            }
            current = 0;
        } else {
            current += 1;
        }
        if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=') {
            run += 1;
        } else {
            if run >= ENCODED_RUN {
                encoded += run;
            }
            run = 0;
        }
    }
    if current >= line {
        long += current;
    }
    if run >= ENCODED_RUN {
        encoded += run;
    }
    line_percent > 0 && long * 100 >= line_percent * len
        || percent > 0 && encoded as u64 * 100 >= percent * len
}

/// Diagnostic code of a text candidate left out because its content is binary or not UTF-8.
const BINARY_POLICY: &str = "binary-policy";
/// The build's diagnostics counted per code for its manifest. Counting keeps the manifest's size independent of the
/// number of files.
#[derive(Default)]
struct DiagnosticCounts(std::collections::BTreeMap<String, u64>);
impl DiagnosticCounts {
    fn add(&mut self, code: &str) {
        match self.0.get_mut(code) {
            Some(count) => *count += 1,
            None => {
                self.0.insert(code.to_owned(), 1);
            }
        }
    }

    fn into_counts(self) -> Vec<DiagnosticCount> {
        self.0
            .into_iter()
            .map(|(code, count)| DiagnosticCount { code, count })
            .collect()
    }
}

/// A text file admitted to a partition, or its content left out.
enum Admission {
    File {
        resources: FileResources,
        metadata: Vec<u8>,
        estimate: usize,
    },
    Omitted,
}

/// Admits a text file whole, else as text without symbols and imports (recorded in `symbols_omitted`), else not at
/// all. A file whose input or token entries exceed a partition's gets a partition of its own when its encoding
/// ([`memory::encoding_bytes`]) fits the build's admitted working memory (`working_bytes`) and the shard limits.
fn admit(
    input: &mut FileInput,
    imports: &mut Vec<String>,
    partition_bytes: usize,
    working_bytes: u64,
    scratch: &mut Vec<u32>,
    symbols_omitted: &mut bool,
) -> Result<Admission> {
    loop {
        let content_limit = match FileResources::measure(input, scratch) {
            Ok(resources) => {
                let metadata = serde_json::to_vec(&SpooledFileRef {
                    path: &input.path,
                    language: &input.language,
                    symbols: &input.symbols,
                    imports,
                    class: input.class,
                })?;
                let estimate = input
                    .content
                    .len()
                    .checked_add(metadata.len())
                    .context("partition memory")?;
                let alone = estimate > partition_bytes
                    || resources.token_entries()
                        > partition_bytes as u64 / PARTITION_BYTES_PER_TOKEN_ENTRY;
                if (alone
                    && memory::encoding_bytes(estimate as u64, resources.token_entries())
                        > working_bytes)
                    || !PartitionResources::new(partition_bytes).try_add(&resources)
                {
                    false
                } else {
                    return Ok(Admission::File {
                        resources,
                        metadata,
                        estimate,
                    });
                }
            }
            Err(e) => match e.downcast_ref::<FileLimit>() {
                Some(limit) => matches!(limit, FileLimit::Content | FileLimit::Lines),
                None => {
                    return Err(file_failure(
                        "invalid-file-input",
                        format!("{e:#}"),
                        &input.path,
                    ));
                }
            },
        };
        if content_limit || (input.symbols.is_empty() && imports.is_empty()) {
            return Ok(Admission::Omitted);
        }
        input.symbols.clear();
        imports.clear();
        *symbols_omitted = true;
    }
}

fn build_inventory(
    o: &BuildOptions,
    cancel: &Cancellation,
    report: &mut impl FnMut(&Progress),
    mut progress: Progress,
    inventory: Inventory,
    working_bytes: u64,
) -> Result<BuildOutput> {
    let deps = DepRegistry::new();
    let languages = LanguageRegistry::new();
    progress.phase = BuildPhase::Extract;
    report(&progress);

    let mut diagnostics = DiagnosticCounts::default();
    for diagnostic in inventory.diagnostics()? {
        let diagnostic = diagnostic?;
        // The manifest only counts these entries, and their names cannot be repository paths, so the log names them.
        if diagnostic.code == UNREPRESENTABLE_PATH {
            tracing::warn!(name: "corfedo_build_path_unrepresentable", detail = %diagnostic.message, "repository entry left out of the build");
        }
        diagnostics.add(&diagnostic.code);
    }

    let mut modules = inventory_spool::Sorter::<module_spool::ModuleFile>::new()?;
    // Dependency files in inventory order, with the evidence admitted to the budget. Manifests are admitted as they
    // are read; the other kinds are admitted after the loop from `deferred` (entry index, accounted bytes).
    let mut dependency_files: Vec<(DependencyFile, Option<FileEvidence>)> = Vec::new();
    let mut deferred: Vec<(usize, usize)> = Vec::new();
    let mut evidence_bytes = 0usize;
    let checkout = InventoryCheckout::new(&inventory, &o.credentials);
    let detector = credentials::Credentials::get();
    let mut credentials = credentials::CredentialsPayload::default();
    let spool = tempfile::tempdir()?;
    let mut resources = PartitionResources::first(o.partition_bytes);
    let mut gram_scratch = Vec::new();
    let mut partitions = vec![Spool {
        files: vec![],
        estimated: 0,
    }];

    // Per file: record its dependency outcome, mask credentials, extract symbols and spool the
    // admitted file into the current partition.
    for (i, f) in inventory.files()?.enumerate() {
        cancel.check()?;
        let f = f?;
        if o.dependencies
            && let Some(outcome) = match f.dependencies {
                DependencyInput::Excluded => Some(FileOutcome::Excluded),
                DependencyInput::Oversized => Some(FileOutcome::Oversized),
                DependencyInput::None | DependencyInput::Parse => None,
            }
        {
            let recognized = deps
                .recognize(f.path.as_str())
                .context("inventory dependency file is recognized")?;
            dependency_files.push((
                DependencyFile {
                    path: f.path.as_str().into(),
                    ecosystem: recognized.ecosystem,
                    kind: recognized.kind,
                    format: recognized.format.into(),
                    bytes: f.size,
                    outcome,
                    code: None,
                },
                None,
            ));
        }

        if !f.read_for(o.dependencies) && !f.content_omitted() {
            continue;
        }
        // Text-only candidates stop at a binary prefix; dependency files are read whole for their outcome.
        let (mut bytes, prefix_text) = if o.dependencies && f.dependencies == DependencyInput::Parse
        {
            (inventory.read(&f)?, true)
        } else if f.content_omitted() {
            (Vec::new(), true)
        } else {
            inventory.read_text(&f)?
        };
        progress.files_read += 1;
        progress.bytes_read += bytes.len() as u64;
        if !prefix_text {
            diagnostics.add(BINARY_POLICY);
            continue;
        }

        // Credentials are masked before any extraction reads the bytes.
        let mut found = Vec::new();
        detector.scan(
            &mut bytes,
            o.credentials.mask,
            &o.credentials.fingerprint_key,
            &mut found,
        );
        credentials.push(f.path.as_str(), found);
        let utf8 = std::str::from_utf8(&bytes).ok();

        if o.dependencies && f.dependencies == DependencyInput::Parse {
            let (file, evidence) = match utf8 {
                Some(content) => {
                    let extraction = deps
                        .extract_file(f.path.as_str(), content, &checkout)
                        .context("inventory dependency file is recognized")?;
                    checkout.check()?;
                    for code in &extraction.diagnostics {
                        diagnostics.add(code);
                    }
                    let (outcome, code, evidence) = match extraction.result {
                        Ok(evidence) if extraction.kind != FileKind::Manifest => {
                            // Admitted after the loop; until then the file holds no evidence.
                            deferred.push((dependency_files.len(), evidence.accounted_bytes()));
                            (FileOutcome::BudgetExceeded, None, None)
                        }
                        Ok(evidence) => {
                            let total = evidence_bytes
                                .checked_add(evidence.accounted_bytes())
                                .context("dependency evidence memory")?;
                            if total <= MAX_DEPENDENCY_EVIDENCE_BYTES {
                                evidence_bytes = total;
                                (FileOutcome::Parsed, None, Some(evidence))
                            } else {
                                (FileOutcome::BudgetExceeded, None, None)
                            }
                        }
                        Err(failure) => (failure.outcome, failure.code, None),
                    };
                    let file = DependencyFile {
                        path: f.path.as_str().into(),
                        ecosystem: extraction.ecosystem,
                        kind: extraction.kind,
                        format: extraction.format,
                        bytes: f.size,
                        outcome,
                        code: code.map(Into::into),
                    };
                    (file, evidence)
                }
                None => {
                    let recognized = deps
                        .recognize(f.path.as_str())
                        .context("inventory dependency file is recognized")?;
                    let file = DependencyFile {
                        path: f.path.as_str().into(),
                        ecosystem: recognized.ecosystem,
                        kind: recognized.kind,
                        format: recognized.format.into(),
                        bytes: f.size,
                        outcome: FileOutcome::NotUtf8,
                        code: None,
                    };
                    (file, None)
                }
            };
            dependency_files.push((file, evidence));
        }

        if f.text && (utf8.is_none() || bytes.contains(&0)) {
            diagnostics.add(BINARY_POLICY);
        } else if f.text || f.content_omitted() {
            let stored = f.stored || f.text && !f.include_override && dense(&bytes, &o.exclusions);
            let (symbols, mut imports, language, mut symbols_omitted) = if stored {
                let language = corfedo_extract::classification::detect_language(f.path.as_str());
                (vec![], vec![], language.into(), false)
            } else {
                match languages.extract(f.path.as_str(), &bytes) {
                    Ok(extraction) => {
                        for code in extraction.diagnostics.iter().filter(|c| {
                            c.as_str() != "unsupported-language"
                                || corfedo_extract::classification::is_source_path(f.path.as_str())
                        }) {
                            diagnostics.add(code);
                        }
                        let language = extraction.language.unwrap_or_else(|| {
                            corfedo_extract::classification::detect_language(f.path.as_str()).into()
                        });
                        (extraction.symbols, extraction.imports, language, false)
                    }
                    Err(ExtractionError::Limit) => (
                        vec![],
                        vec![],
                        corfedo_extract::classification::detect_language(f.path.as_str()).into(),
                        true,
                    ),
                    Err(e) => {
                        return Err(file_failure(
                            "symbol-extraction-failed",
                            e.to_string(),
                            &f.path,
                        ));
                    }
                }
            };

            let mut input = FileInput {
                path: f.path.clone(),
                language,
                content: if f.text { bytes } else { Vec::new() },
                symbols,
                class: match (stored, f.text) {
                    (false, _) => FileClass::Searched,
                    (true, true) => FileClass::Stored,
                    (true, false) => FileClass::Omitted { size_bytes: f.size },
                },
            };
            let mut admission = admit(
                &mut input,
                &mut imports,
                o.partition_bytes,
                working_bytes,
                &mut gram_scratch,
                &mut symbols_omitted,
            )?;
            // A stored file whose content does not fit keeps its record without content.
            if stored && f.size > 0 && matches!(admission, Admission::Omitted) {
                input.content = Vec::new();
                input.class = FileClass::Omitted { size_bytes: f.size };
                admission = admit(
                    &mut input,
                    &mut imports,
                    o.partition_bytes,
                    working_bytes,
                    &mut gram_scratch,
                    &mut symbols_omitted,
                )?;
            }
            if symbols_omitted {
                diagnostics.add("symbols-omitted");
            }

            let (file_resources, encoded, estimate) = match admission {
                Admission::File {
                    resources,
                    metadata,
                    estimate,
                } => (resources, metadata, estimate),
                Admission::Omitted => {
                    diagnostics.add("file-omitted");
                    report(&progress);
                    continue;
                }
            };

            progress.symbols += input.symbols.len() as u64;
            let part = partitions.last().expect("initial partition");
            let fits = part.estimated + estimate <= o.partition_bytes
                && resources.try_add(&file_resources);
            // A file that does not fit starts the next partition, or is the first file of an empty one. A partition is
            // empty here only while it is partition 0, with the module records' reserve: a file that fits only a
            // partition without that reserve starts partition 1 and leaves partition 0 without files.
            if !fits && (!part.files.is_empty() || !resources.try_add(&file_resources)) {
                partitions.push(Spool {
                    files: vec![],
                    estimated: 0,
                });
                resources = PartitionResources::new(o.partition_bytes);
                ensure!(
                    resources.try_add(&file_resources),
                    "admitted file fits an empty partition"
                );
            }

            // The admitted file waits on disk until its partition is encoded.
            let content_path = spool.path().join(format!("{i}.content"));
            let meta_path = spool.path().join(format!("{i}.json"));
            std::fs::write(&content_path, &input.content)?;
            std::fs::write(&meta_path, encoded)?;
            let part = partitions.last_mut().expect("partition");
            part.estimated += estimate;
            if !stored {
                modules.push(
                    module_spool::ModuleFile {
                        path: f.path.clone(),
                        content: content_path.clone(),
                        metadata: meta_path.clone(),
                    },
                    cancel,
                )?;
            }
            part.files.push((content_path, meta_path));
        }
        report(&progress);
    }

    // Module records are extracted from the spooled source files once every file is read.
    cancel.check()?;
    let modules = module_spool::extract(modules.finish(cancel)?, o, cancel)?;
    for diagnostic in &modules.diagnostics {
        diagnostics.add(&diagnostic.code);
    }

    // Lockfiles and the other non-manifest files take the budget left by the manifests, shallowest path first, then
    // by path. An admitted file is read and extracted again, so only admitted evidence is held.
    deferred.sort_by(|&(a, _), &(b, _)| {
        let (a, b) = (&dependency_files[a].0.path, &dependency_files[b].0.path);
        (a.matches('/').count(), a).cmp(&(b.matches('/').count(), b))
    });
    for (i, accounted) in deferred {
        cancel.check()?;
        let total = evidence_bytes
            .checked_add(accounted)
            .context("dependency evidence memory")?;
        if total > MAX_DEPENDENCY_EVIDENCE_BYTES {
            continue;
        }
        let (file, evidence) = &mut dependency_files[i];
        let content = checkout.read(&file.path);
        checkout.check()?;
        let content = content.context("admitted dependency file is readable")?;
        let extraction = deps
            .extract_file(&file.path, &content, &checkout)
            .context("inventory dependency file is recognized")?;
        checkout.check()?;
        let extracted = extraction
            .result
            .ok()
            .filter(|e| e.accounted_bytes() == accounted)
            .context("admitted dependency file extracts the same evidence")?;
        evidence_bytes = total;
        file.outcome = FileOutcome::Parsed;
        *evidence = Some(extracted);
    }

    let mut dependencies = Dependencies::default();
    for (file, evidence) in dependency_files {
        dependencies
            .push(file, evidence)
            .map_err(anyhow::Error::msg)?;
    }

    // Each partition is encoded into one shard artifact.
    progress.phase = BuildPhase::Encode;
    report(&progress);
    let count = u32::try_from(partitions.len())?;
    let mut artifacts = Vec::new();
    // Partition 0 holds the module records.
    let mut module_records = Some(modules.records);
    for (ordinal, p) in partitions.into_iter().enumerate() {
        cancel.check()?;
        let mut inputs = Vec::new();
        for (content, meta) in p.files {
            cancel.check()?;
            let f: SpooledFile = serde_json::from_slice(&std::fs::read(meta)?)?;
            inputs.push(FileInput {
                path: f.path,
                language: f.language,
                content: std::fs::read(content)?,
                symbols: f.symbols,
                class: f.class,
            });
        }

        let header = ArtifactHeader {
            content: o.content.clone(),
            artifact_id: artifact_id(&o.content, &format!("shard/{ordinal}/{count}")),
            kind: ArtifactKind::Shard,
            partition: Some(Partition::new(ordinal as u32, count)?),
        };
        let bytes = encode_shard(&header, inputs, module_records.take().unwrap_or_default())?;
        cancel.check()?;
        let saved = save(o, &header, &bytes)?;
        let reader = ShardReader::admit(&saved.1, &saved.0)?;
        corfedo_discovery::index::ModuleRecords::from_shard(&reader)?;
        artifacts.push(saved);
        progress.artifacts_encoded += 1;
        report(&progress);
    }

    // The dependency and credential datasets are artifacts of their own.
    let dependencies_state = if !o.dependencies {
        DatasetStatus::Disabled
    } else if dependencies.files.is_empty() {
        DatasetStatus::Empty
    } else {
        DatasetStatus::Complete
    };
    dependencies.validate().map_err(anyhow::Error::msg)?;
    let credentials_state = if credentials.is_empty() {
        DatasetStatus::Empty
    } else {
        DatasetStatus::Complete
    };

    for (kind, payload, enabled, label) in [
        (
            ArtifactKind::Dependencies,
            serde_json::to_vec(&dependencies)?,
            o.dependencies,
            "dependencies",
        ),
        (
            ArtifactKind::Credentials,
            serde_json::to_vec(&credentials)?,
            true,
            "credentials",
        ),
    ] {
        if !enabled {
            continue;
        }
        cancel.check()?;
        ensure!(
            payload.len() <= MAX_METADATA_BYTES,
            "dataset metadata budget"
        );
        let h = ArtifactHeader {
            content: o.content.clone(),
            artifact_id: artifact_id(&o.content, label),
            kind,
            partition: None,
        };
        let bytes = encode_sections(&h, &[payload])?;
        artifacts.push(save(o, &h, &bytes)?);
        progress.artifacts_encoded += 1;
        report(&progress);
    }

    // The manifest lists every artifact, so it is written last.
    cancel.check()?;
    let manifest = BuildManifest::new(
        o.content.clone(),
        o.committed_at,
        artifacts.iter().map(|(r, _)| r.clone()).collect(),
        dependencies_state,
        credentials_state,
        diagnostics.into_counts(),
        OUTPUT_REVISION,
    )?;
    let h = ArtifactHeader {
        content: o.content.clone(),
        artifact_id: artifact_id(&o.content, "manifest"),
        kind: ArtifactKind::BuildManifest,
        partition: None,
    };
    let bytes = encode_dataset(&h, &manifest)?;
    let (manifest_reference, manifest_path) = save(o, &h, &bytes)?;
    progress.artifacts_encoded += 1;
    progress.phase = BuildPhase::Complete;
    report(&progress);
    Ok(BuildOutput {
        manifest,
        manifest_reference,
        manifest_path,
        artifacts,
        memory_estimate: None,
        memory_charge: None,
    })
}
