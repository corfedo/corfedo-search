#![allow(dead_code)]
use corfedo_extract::*;
use corfedo_model::*;
use corfedo_search::{registry::Placement, *};
use corfedo_shard::*;
use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
#[path = "../support/reference.rs"]
pub mod reference;
pub fn tenant() -> TenantId {
    "11111111-1111-4111-8111-111111111111".parse().unwrap()
}

pub fn other_tenant() -> TenantId {
    "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".parse().unwrap()
}

pub fn repo(id: u64) -> RepositoryId {
    RepositoryId::new(id).unwrap()
}

pub fn scope(ids: &[u64]) -> ReadScope {
    ReadScope::new(tenant(), ids.iter().map(|id| repo(*id)))
}

pub fn identity(repo_id: u64, build: u128) -> ContentIdentity {
    ContentIdentity {
        tenant_id: tenant(),
        repository_id: repo(repo_id),
        build: BuildAttemptIdentity {
            build_id: uuid::Uuid::from_u128(build + 1)
                .to_string()
                .parse()
                .unwrap(),
            attempt: BuildAttemptNumber::new(1).unwrap(),
        },
        revision: SourceRevision::new("0123456789abcdef0123456789abcdef01234567".into()).unwrap(),
    }
}

pub fn file(path: &str, content: &str) -> FileInput {
    FileInput {
        path: RepositoryPath::new(path.into()).unwrap(),
        language: "rust".into(),
        content: content.as_bytes().to_vec(),
        symbols: vec![],
        class: Default::default(),
    }
}

/// A declaration of `name` over `[start, end)` of `input`, for tests that do not read its name
/// range: the name range is the declaration's first character, and the header runs to the end of
/// its first line.
pub fn symbol(
    input: &FileInput,
    name: &str,
    kind: SymbolType,
    start: u32,
    end: u32,
) -> ExtractedSymbol {
    let content = &input.content[start as usize..end as usize];
    let first = std::str::from_utf8(content)
        .ok()
        .and_then(|c| c.chars().next())
        .map_or(1, char::len_utf8) as u32;
    let line = memchr::memchr(b'\n', content).map_or(end, |i| start + i as u32);
    located_symbol(
        input,
        name,
        kind,
        start..end,
        start..start + first,
        line.max(start + first),
    )
}

/// A declaration of `name` over `range` of `input` with the name range `name_range` and the header
/// ending at `header_end`.
pub fn located_symbol(
    input: &FileInput,
    name: &str,
    kind: SymbolType,
    range: std::ops::Range<u32>,
    name_range: std::ops::Range<u32>,
    header_end: u32,
) -> ExtractedSymbol {
    let line = |at: u32| {
        1 + input.content[..at as usize]
            .iter()
            .filter(|b| **b == b'\n')
            .count() as u32
    };
    ExtractedSymbol {
        name: name.into(),
        qualified_name: None,
        symbol_type: kind,
        start_line: line(range.start),
        end_line: line(range.end),
        byte_start: range.start,
        byte_end: range.end,
        name_start: name_range.start,
        name_end: name_range.end,
        header_end,
    }
}

pub fn declarations(path: &str, names: &[(&str, SymbolType)]) -> FileInput {
    let mut f = file(
        path,
        "alpha beta Gamma HTTPClient snake_case café Καλημέρα\n",
    );
    f.symbols = names
        .iter()
        .map(|(name, kind)| symbol(&f, name, *kind, 0, f.content.len() as u32))
        .collect();
    f
}

pub struct Fixture {
    pub reference: ArtifactReference,
    pub reader: Arc<ShardReader>,
}

pub fn fixture(
    content: ContentIdentity,
    ordinal: u32,
    count: u32,
    files: Vec<FileInput>,
) -> Fixture {
    fixture_with_id(
        content,
        ordinal,
        count,
        files,
        uuid::Uuid::new_v4().to_string().parse().unwrap(),
    )
}

pub fn fixture_with_id(
    content: ContentIdentity,
    ordinal: u32,
    count: u32,
    files: Vec<FileInput>,
    artifact_id: ArtifactId,
) -> Fixture {
    // Partition 0 holds a module index without modules.
    static EMPTY: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    let modules = if ordinal == 0 {
        EMPTY
            .get_or_init(|| corfedo_module_extract::encode_module_index("acme/repo", &[]).unwrap())
            .clone()
    } else {
        vec![]
    };
    fixture_with_modules(content, ordinal, count, files, artifact_id, modules)
}

/// A fixture whose partition holds the module index section `modules`: a module index for
/// partition 0, empty for the others.
pub fn fixture_with_modules(
    content: ContentIdentity,
    ordinal: u32,
    count: u32,
    files: Vec<FileInput>,
    artifact_id: ArtifactId,
    modules: Vec<u8>,
) -> Fixture {
    let header = ArtifactHeader {
        content: content.clone(),
        artifact_id,
        kind: ArtifactKind::Shard,
        partition: Some(Partition::new(ordinal, count).unwrap()),
    };
    let bytes = encode_shard(&header, files, modules).unwrap();
    use sha2::{Digest, Sha256};
    let reference = ArtifactReference::new(
        artifact_id,
        content,
        ArtifactKind::Shard,
        ArtifactFormatVersion::new(1).unwrap(),
        header.partition,
        Sha256::digest(&bytes).into(),
        bytes.len() as u64,
        StorageLocation::new(
            "local".into(),
            StorageKey::new(format!("{artifact_id}.corfedo")).unwrap(),
        )
        .unwrap(),
        corfedo_shard::shard_resident_bytes(&bytes).unwrap(),
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.corfedo");
    // Fixtures are disposable: skip `write_artifact`'s durable syncs, keep its read-only mode.
    std::fs::write(&path, &bytes).unwrap();
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o444)).unwrap();
    Fixture {
        reader: Arc::new(ShardReader::admit(&path, &reference).unwrap()),
        reference,
    }
}

pub fn install(engine: &SearchEngine, fixtures: &[Fixture], revision: u64) {
    let tokens = engine
        .registry()
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(revision).unwrap(),
            fixtures
                .iter()
                .map(|f| Placement {
                    artifact: f.reference.clone(),
                    assignment_revision: AssignmentRevision::new(revision).unwrap(),
                })
                .collect(),
        )
        .unwrap();
    let readers: std::collections::BTreeMap<_, _> = fixtures
        .iter()
        .map(|f| (f.reference.id(), f.reader.clone()))
        .collect();
    let shards = tokens
        .into_iter()
        .map(|token| {
            let reader = readers[&token.artifact.id()].clone();
            (token, registry::PreparedShard::new(reader))
        })
        .collect();
    for result in engine.registry().install_batch(tenant(), shards) {
        result.unwrap();
    }
}

pub fn builds(engine: &SearchEngine) -> Vec<BuildPin> {
    engine
        .registry()
        .snapshot(tenant())
        .active()
        .map(|(_, shards)| shards)
        .map(|s| BuildPin::from(s[0].reference().content()))
        .collect()
}

pub fn request(engine: &SearchEngine, query: corfedo_query::SearchAst) -> SearchRequest {
    let mut request = SearchRequest::new(scope(&[1, 2, 3, 4]), query);
    request.builds = builds(engine);
    request
}

pub fn target(hit: &SearchHit) -> HydrateTarget {
    HydrateTarget {
        file: hit.rank.identity.file,
        range: ByteRange::new(
            hit.content_match.as_ref().unwrap().ranges[0].start(),
            hit.content_match.as_ref().unwrap().ranges[0].end(),
        )
        .unwrap(),
        symbol_ordinal: None,
    }
}

pub fn reference(_engine: &SearchEngine, hit: &SearchHit) -> FileReference {
    hit.file.clone()
}

pub fn path_reference(engine: &SearchEngine, repository: u64, path: &str) -> FileReference {
    FileReference {
        build: *engine
            .registry()
            .snapshot(tenant())
            .active()
            .map(|(build, _)| build)
            .find(|b| b.repository_id == repo(repository))
            .unwrap(),
        path: RepositoryPath::new(path.into()).unwrap(),
    }
}

pub fn literal_query(text: &str) -> corfedo_query::SearchAst {
    corfedo_query::SearchAst::Literal {
        text: text.into(),
        field: None,
        case_mode: corfedo_query::CaseMode::Auto,
    }
}

pub fn run(engine: &SearchEngine, query: corfedo_query::SearchAst) -> SearchPage {
    engine
        .search(None, request(engine, query), Cancellation::default())
        .unwrap()
}

pub fn paths(page: &SearchPage) -> BTreeSet<String> {
    files(page)
        .into_iter()
        .map(|h| h.file.path.as_str().to_owned())
        .collect()
}

pub fn small() -> SearchEngine {
    let engine = SearchEngine::new();
    let mut first = declarations(
        "src/HttpClient.rs",
        &[
            ("Alpha", SymbolType::Function),
            ("Beta", SymbolType::Method),
            ("Gamma", SymbolType::Class),
        ],
    );
    first.content = b"Alpha beta Gamma HTTPClient snake_case caf\xc3\xa9 \xce\x9a\xce\xb1\xce\xbb\xce\xb7\xce\xbc\xce\xad\xcf\x81\xce\xb1\n".to_vec();
    let fixtures = [
        fixture(
            identity(1, 1),
            0,
            1,
            vec![
                first,
                file("tests/client.rs", "HTTPClient alpha\n"),
                file("src/other.rs", "nothing\n"),
            ],
        ),
        fixture(
            identity(2, 2),
            0,
            1,
            vec![file("pkg/handler.go", "Alpha HTTPServer gamma\n")],
        ),
    ];
    install(&engine, &fixtures, 1);
    engine
}

/// The file hits of a search page in page order.
pub fn files(page: &SearchPage) -> Vec<&SearchHit> {
    page.results
        .iter()
        .filter_map(|r| match r {
            SearchResult::File(f) => Some(f),
            _ => None,
        })
        .collect()
}

/// The number of results of a page that holds every result of its query.
pub fn matched(page: &SearchPage) -> u64 {
    assert!(page.next.is_none(), "a page with every result");
    page.results.len() as u64
}

/// A file hit's rank key.
pub fn rank(hit: &SearchHit) -> RankKey {
    hit.rank.clone()
}

pub trait Matched {
    /// The number of results of a page that holds every result of its query.
    fn matched(&self) -> u64;
}

impl Matched for SearchPage {
    fn matched(&self) -> u64 {
        matched(self)
    }
}

/// The paths of the reference evaluator's results of `query` over the shards of `fixtures`, in
/// its order, for file or file-name results of `result_type` with the default file policy.
pub fn reference_paths(
    fixtures: &[&Fixture],
    query: corfedo_query::SearchAst,
    result_type: ResultType,
) -> Vec<String> {
    let query = corfedo_query::PreparedQuery::new(query).unwrap();
    let request = reference::Request {
        query: &query,
        shards: fixtures.iter().map(|f| &*f.reader).collect(),
        result_type,
        max_file_bytes: SearchOptions::default().max_file_bytes,
        modules: vec![],
    };
    reference::search(&request)
        .hits()
        .iter()
        .map(|hit| {
            let fixture = fixtures
                .iter()
                .find(|f| {
                    f.reference.content().repository_id == hit.position.repository_id
                        && f.reference.partition().unwrap().ordinal() == hit.position.partition
                })
                .unwrap();
            fixture
                .reader
                .file(hit.position.file_ordinal)
                .path()
                .to_owned()
        })
        .collect()
}

/// The paths of a page's file hits in page order.
pub fn ordered_paths(page: &SearchPage) -> Vec<String> {
    files(page)
        .into_iter()
        .map(|h| h.file.path.as_str().to_owned())
        .collect()
}

/// A deterministic random generator for seeded corpora.
pub struct Seed(pub u64);
impl Seed {
    /// The next number below `n`.
    pub fn next(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 32) as usize % n
    }

    /// One of `items`, drawn with one [`Seed::next`].
    pub fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.next(items.len())]
    }
}

/// A budget that the deadline does not end before the work limit.
pub fn budget(max_work_units: u64) -> ExecutionBudget {
    ExecutionBudget {
        deadline_ms: 60_000,
        max_work_units,
    }
}

pub fn regex(pattern: &str) -> corfedo_query::SearchAst {
    corfedo_query::SearchAst::Regex {
        pattern: pattern.into(),
        field: None,
        case_mode: corfedo_query::CaseMode::Auto,
    }
}

/// A pool of `threads` threads per query, the calling thread and `threads - 1` workers, that
/// fans out every query with more than one candidate shard; `source` grants each worker.
pub fn fan_out_pool(threads: usize, source: PermitSource) -> WorkerPool {
    WorkerPool::new(
        WorkerLimits {
            threads: threads - 1,
            query_threads: threads,
            tenant_workers: threads - 1,
            bytes_per_thread: 1,
        },
        source,
    )
    .unwrap()
}

/// `index` with every segment merged into one on `threads` threads, keeping its ordinals.
pub fn compacted(index: &superindex::Superindex, threads: usize) -> superindex::Superindex {
    if index.segments().is_empty() {
        return index.clone();
    }
    let merged = index
        .merge(
            index.segments(),
            u64::MAX,
            &superindex::Overlap::unlimited(),
            threads,
        )
        .unwrap();
    index
        .replace(index.segments(), merged.into_iter().collect())
        .unwrap()
}

/// Compute permits that count how many were granted and how many are held; `deny` refuses them.
#[derive(Default)]
pub struct Permits {
    pub granted: AtomicUsize,
    pub held: AtomicUsize,
    pub max_held: AtomicUsize,
    pub deny: AtomicBool,
}

struct Permit(Arc<Permits>);
impl Drop for Permit {
    fn drop(&mut self) {
        self.0.held.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Permits {
    pub fn source(self: &Arc<Self>) -> PermitSource {
        let permits = self.clone();
        Box::new(move || {
            if permits.deny.load(Ordering::Acquire) {
                return None;
            }
            permits.granted.fetch_add(1, Ordering::AcqRel);
            let held = permits.held.fetch_add(1, Ordering::AcqRel) + 1;
            permits.max_held.fetch_max(held, Ordering::AcqRel);
            Some(Box::new(Permit(permits.clone())) as Box<dyn Send>)
        })
    }
}
