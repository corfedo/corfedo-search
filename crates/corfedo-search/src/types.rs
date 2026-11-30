use corfedo_model::*;
use corfedo_query::{SearchAst, SymbolKind};
use corfedo_scoring::StableRank;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
/// Maximum protobuf fixed fields and string framing, including nested message framing.
pub const HIT_OVERHEAD_BYTES: usize = 96;
pub const SYMBOL_OVERHEAD_BYTES: usize = 64;
pub const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_PAGE_SIZE: usize = 1000;
pub const MAX_SNIPPET_BYTES: usize = 16 * 1024;
pub const MAX_SCOPE_REPOSITORIES: usize = 10_000;
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultType {
    #[default]
    FileMatch,
    FileName,
    Repository,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchOptions {
    pub result_type: ResultType,
    pub max_ranges_per_hit: usize,
    pub page_size: usize,
    pub snippet_bytes: usize,
    pub max_file_bytes: usize,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            result_type: ResultType::FileMatch,
            max_ranges_per_hit: 32,
            page_size: 20,
            snippet_bytes: 512,
            max_file_bytes: corfedo_shard::MAX_FILE_CONTENT_BYTES,
        }
    }
}

impl SearchOptions {
    pub fn validate(self) -> Result<(), SearchError> {
        if self.max_ranges_per_hit == 0
            || self.max_ranges_per_hit > 256
            || self.page_size == 0
            || self.page_size > MAX_PAGE_SIZE
            || self.snippet_bytes > MAX_SNIPPET_BYTES
            || self.max_file_bytes == 0
            || self.max_file_bytes > corfedo_shard::MAX_FILE_CONTENT_BYTES
        {
            return Err(SearchError::Invalid("search options"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HitIdentity {
    pub file: FilePosition,
}

/// Ranked file order: relevance descending, `module_rank` ascending, then file identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RankKey {
    pub relevance: i64,
    pub module_rank: u32,
    pub identity: HitIdentity,
}

impl RankKey {
    pub fn new(relevance: i64, module_rank: u32, identity: HitIdentity) -> Self {
        Self {
            relevance,
            module_rank,
            identity,
        }
    }
}

impl Ord for RankKey {
    fn cmp(&self, rhs: &Self) -> std::cmp::Ordering {
        rhs.relevance
            .cmp(&self.relevance)
            .then(self.module_rank.cmp(&rhs.module_rank))
            .then(self.identity.cmp(&rhs.identity))
    }
}

impl PartialOrd for RankKey {
    fn partial_cmp(&self, rhs: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(rhs))
    }
}

/// A file of an exact build, addressed by its repository-relative path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileReference {
    pub build: BuildPin,
    pub path: RepositoryPath,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HydrateTarget {
    pub file: FilePosition,
    pub range: ByteRange,
    pub symbol_ordinal: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentMatch {
    /// In file order.
    pub ranges: Vec<ByteRange>,
    pub ranges_truncated: bool,
    /// Search: best match first (a declaration's first line with its name, then inside a
    /// declaration, then elsewhere), file order within each. Usages: file order.
    pub chunks: Vec<crate::chunks::Chunk>,
    pub chunks_truncated: bool,
}

/// A file hit of a usage request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHit {
    pub position: FilePosition,
    pub file: FileReference,
    pub file_length: u64,
    /// The file's language label from indexing.
    pub language: String,
    pub content_match: Option<ContentMatch>,
}
pub type RepositoryRank = StableRank<RepositoryId>;
/// A search: the files for which the query's tree is true, as file or file-name results in the
/// order of their rank keys, or the repositories with such a file in repository order, each
/// strictly after `after`.
#[derive(Debug, Clone)]
pub struct SearchRequest {
    pub scope: ReadScope,
    pub query: QueryInput,
    /// The result type selects file, file-name or repository results; for files, the
    /// projection of their order keys.
    pub options: SearchOptions,
    pub budget: ExecutionBudget,
    pub builds: Vec<BuildPin>,
    /// A position of the request's result type.
    pub after: Option<SearchPosition>,
}

impl SearchRequest {
    pub fn new(scope: ReadScope, query: SearchAst) -> Self {
        Self {
            scope,
            query: query.into(),
            options: SearchOptions::default(),
            budget: ExecutionBudget::default(),
            builds: vec![],
            after: None,
        }
    }
}

/// A place in a search's order, naming its result type: the rank key of a file-match or a
/// file-name result, or a repository, whose rank has relevance 0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchPosition {
    FileMatch(RankKey),
    FileName(RankKey),
    Repository(RepositoryRank),
}

/// A file or file-name hit of a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub rank: RankKey,
    pub file: FileReference,
    pub file_length: u64,
    /// The file's language label from indexing.
    pub language: String,
    /// The ranges and excerpt of a file-match hit; `None` for a hit without ranges, for a file
    /// whose stored content is larger than the request's `max_file_bytes` and for file-name
    /// results.
    pub content_match: Option<ContentMatch>,
}

/// A result of a search.
// Pages hold file results; boxing them would allocate per hit.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchResult {
    File(SearchHit),
    /// A repository with a hit; its rank has relevance 0.
    Repository(RepositoryRank),
}

impl SearchResult {
    /// The place of a result of a search of `result_type` in its order.
    pub fn position(&self, result_type: ResultType) -> SearchPosition {
        match self {
            Self::File(hit) => match result_type {
                ResultType::FileName => SearchPosition::FileName(hit.rank.clone()),
                _ => SearchPosition::FileMatch(hit.rank.clone()),
            },
            Self::Repository(rank) => SearchPosition::Repository(rank.clone()),
        }
    }
}

/// A page of a search: results in order, the first after the request's position. Counts and
/// facets come from a tally.
#[derive(Debug, Clone)]
pub struct SearchPage {
    pub results: Vec<SearchResult>,
    pub execution: ExecutionSummary,
    /// The position of the last candidate the search committed: for files, a rejection when it
    /// was evaluated and a hit when it was rendered and added to the page; for repositories, a
    /// repository when its result was added or its candidates ended. `None` when the search
    /// learned that no result follows the page.
    pub next: Option<SearchPosition>,
    pub shards_pruned: u64,
    /// The query's [unsearched texts](corfedo_query::PreparedQuery::unsearched_texts), the same on
    /// every page.
    pub unsearched_texts: Vec<String>,
}

/// The kind of a listed symbol: a declaration's kind, or an impl block, which holds declarations
/// for the type it names without declaring that type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolRecordKind {
    Declaration(SymbolKind),
    Impl,
}

impl SymbolRecordKind {
    pub fn as_token(self) -> &'static str {
        match self {
            Self::Declaration(kind) => kind.as_token(),
            Self::Impl => "impl",
        }
    }

    pub fn from_token(value: &str) -> Option<Self> {
        match value {
            "impl" => Some(Self::Impl),
            _ => SymbolKind::from_token(value).map(Self::Declaration),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolRecord {
    pub ordinal: u32,
    pub name: String,
    pub kind: SymbolRecordKind,
    pub range: ByteRange,
    pub parent_ordinal: Option<u32>,
    pub start_line: u32,
    pub end_line: u32,
}

#[derive(Debug, Clone)]
pub struct HydratedMatch {
    pub status: ReadStatus,
    pub target: HydrateTarget,
    pub path: Option<String>,
    /// The file's language label, set with `path`.
    pub language: Option<String>,
    pub snippet: Option<String>,
    pub symbol: Option<SymbolRecord>,
}

#[derive(Debug, Clone)]
pub struct HydrateResponse {
    pub matches: Vec<HydratedMatch>,
    pub execution: ExecutionSummary,
}

#[derive(Debug, Clone)]
pub struct SymbolLookupRequest {
    pub scope: ReadScope,
    pub builds: Vec<BuildPin>,
    pub name: corfedo_query::PreparedQuery,
    pub kind: Option<SymbolKind>,
    pub path: Option<corfedo_query::PreparedQuery>,
    /// Declarations in files of this language label only, compared ASCII case-insensitively.
    pub language: Option<String>,
    pub page_size: usize,
    pub max_file_bytes: usize,
    pub budget: ExecutionBudget,
    /// The rank of a hit of an earlier page: the page holds the hits strictly after it.
    pub after: Option<SymbolRank>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SymbolIdentity {
    pub file: FilePosition,
    pub ordinal: u32,
}
pub type SymbolRank = StableRank<SymbolIdentity>;
#[derive(Debug, Clone)]
pub struct SymbolLookupHit {
    pub rank: SymbolRank,
    pub target: HydrateTarget,
}

/// The declarations a symbol lookup matches in its whole scope, independent of its `after`. Exact
/// when the lookup's execution is complete, lower bounds otherwise.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeclarationTotals {
    pub declarations: u64,
    /// Per repository with a matching declaration.
    pub repositories: BTreeMap<RepositoryId, u64>,
    /// Per file language label, the label a search hit carries.
    pub languages: BTreeMap<String, u64>,
}

/// A page of a symbol lookup: the first `page_size` hits in rank order strictly after the
/// request's `after`.
#[derive(Debug, Clone)]
pub struct SymbolLookupPage {
    pub hits: Vec<SymbolLookupHit>,
    pub totals: DeclarationTotals,
    pub execution: ExecutionSummary,
    /// Hits follow the page's last hit, and the execution is complete.
    pub has_more: bool,
}

/// The longest identifier a usage request names.
pub const MAX_IDENTIFIER_BYTES: usize = 256;
/// Uses of one identifier: whole identifier tokens of `name` in code, outside comments and
/// strings and other than a declaration's name, in files of a language the engine parses.
#[derive(Debug, Clone)]
pub struct UsageRequest {
    pub scope: ReadScope,
    pub builds: Vec<BuildPin>,
    /// Compared case-sensitively; letters, digits, `_` and `$`.
    pub name: String,
    /// A path regex the file must match.
    pub path: Option<String>,
    /// Files of this language label only, compared ASCII case-insensitively.
    pub language: Option<String>,
    /// Page size, snippet bytes, ranges per hit and file size limit; the result type is not
    /// used.
    pub options: SearchOptions,
    pub budget: ExecutionBudget,
    /// Files strictly after this position.
    pub after: Option<FilePosition>,
}

/// Files with uses in position order (repository, partition, file), each with its use ranges.
#[derive(Debug, Clone)]
pub struct UsagePage {
    pub results: Vec<FileHit>,
    pub execution: ExecutionSummary,
    /// The last file examined when the scan stopped before the end of the scope (a full page or
    /// an exhausted budget), or the request's `after` when it stopped before examining a file. The
    /// next page continues after it.
    pub next: Option<FilePosition>,
}

/// Work units a tally charges per counted file.
pub const TALLY_FILE_UNITS: u64 = 1;
/// Work units a tally or a symbol lookup's totals charge per repository or language entry a shard
/// creates, which pays for the entry and its merge into the result; a language entry adds its
/// label's bytes.
pub const TALLY_ENTRY_UNITS: u64 = 16;
/// Response bytes of a tally step's fixed fields and execution summary.
pub const TALLY_OVERHEAD_BYTES: usize = HIT_OVERHEAD_BYTES;
/// Response bytes of a repository or language entry of a tally step or of a symbol lookup's
/// totals; a language entry adds its label's bytes.
pub const TALLY_ENTRY_BYTES: usize = 32;
/// Response bytes of an unsearched text of a search page or a tally step beside the text's own
/// bytes: its field tag and a length of at most three bytes, for a text node of at most 16 KiB.
pub const UNSEARCHED_TEXT_OVERHEAD_BYTES: usize = 4;
/// Counts the files a file-match search of the same scope, build pins, query and file policy
/// returns, from a position on.
#[derive(Debug, Clone)]
pub struct TallyRequest {
    pub scope: ReadScope,
    pub query: QueryInput,
    pub builds: Vec<BuildPin>,
    /// A file whose content is larger is not read, as in [`SearchOptions::max_file_bytes`].
    pub max_file_bytes: usize,
    pub budget: ExecutionBudget,
    /// Files strictly after this position.
    pub after: Option<FilePosition>,
}

impl TallyRequest {
    /// A tally of `query` over `scope` with the default file policy and budget, from the start.
    pub fn new(scope: ReadScope, query: impl Into<QueryInput>) -> Self {
        Self {
            scope,
            query: query.into(),
            builds: vec![],
            max_file_bytes: SearchOptions::default().max_file_bytes,
            budget: ExecutionBudget::default(),
            after: None,
        }
    }
}

/// One step of a tally: the files counted at positions after the request's `after` up to and
/// including `next`. The steps followed through `next` add up to the tally of the
/// request's scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TallyStep {
    pub files: u64,
    /// The step's files per repository, for every repository with one.
    pub repositories: BTreeMap<RepositoryId, u64>,
    /// The step's files per file language label, the label a search hit carries.
    pub languages: BTreeMap<String, u64>,
    /// The position up to which every file is counted; `None` when the step reached the end of
    /// the scope, so the tally is complete.
    pub next: Option<FilePosition>,
    pub execution: ExecutionSummary,
    pub shards_pruned: u64,
    /// The query's [unsearched texts](corfedo_query::PreparedQuery::unsearched_texts), the same in
    /// every step.
    pub unsearched_texts: Vec<String>,
}

/// A search or a tally step that stopped before it passed its starting position; a search passes
/// it when it commits a candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoProgress {
    /// The stop, chosen from the partial reasons as `NoSearchProgress.reason` in `query.proto`
    /// defines.
    pub reason: PartialReason,
    /// Its work, including every partial reason it reached.
    pub execution: ExecutionSummary,
    /// Selected shards the superindex excluded before the stop.
    pub shards_pruned: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error("invalid {0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Query(#[from] corfedo_query::ValidateError),
    #[error(transparent)]
    Model(#[from] ModelError),
    #[error(transparent)]
    Continuation(#[from] ContinuationError),
    #[error("requested content is outside authorized scope")]
    OutOfScope,
    #[error("requested builds are not loaded")]
    MissingBuilds,
    /// The budget, the deadline, cancellation or the response size stopped a search or a step
    /// before it passed its starting position, so no continuation can advance.
    #[error("stopped before progress: {:?}", .0.reason)]
    NoProgress(NoProgress),
    #[error(transparent)]
    Discovery(corfedo_discovery::DiscoveryError),
}

pub fn validate_scope(scope: &ReadScope) -> Result<(), SearchError> {
    if scope.repositories().len() > MAX_SCOPE_REPOSITORIES {
        return Err(SearchError::Invalid("scope size"));
    }
    Ok(())
}

/// Prepared inputs retain validated pattern programs across transport adaptation.
#[derive(Debug, Clone)]
pub enum QueryInput {
    Raw(SearchAst),
    Prepared(corfedo_query::PreparedQuery),
}

impl From<SearchAst> for QueryInput {
    fn from(v: SearchAst) -> Self {
        Self::Raw(v)
    }
}

impl From<corfedo_query::PreparedQuery> for QueryInput {
    fn from(v: corfedo_query::PreparedQuery) -> Self {
        Self::Prepared(v)
    }
}

#[derive(Debug, Clone)]
pub struct HydrateRequest {
    pub scope: ReadScope,
    pub builds: Vec<BuildPin>,
    pub targets: Vec<HydrateTarget>,
    pub snippet_bytes: usize,
    pub budget: ExecutionBudget,
}
