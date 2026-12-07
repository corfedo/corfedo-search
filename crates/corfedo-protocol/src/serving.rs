//! Validated adapters between engine transport and pure serving models.
use crate::{
    engine as p,
    mapping::{MappingError, query_from_wire},
};
use corfedo_discovery as d;
use corfedo_model as m;
use corfedo_search as s;
use sha2::Digest;
fn required<'a, T>(v: &'a Option<T>, name: &'static str) -> Result<&'a T, MappingError> {
    v.as_ref().ok_or(MappingError::Invalid(name))
}
fn bound(n: usize, max: usize, name: &'static str) -> Result<(), MappingError> {
    if n > max {
        Err(MappingError::Invalid(name))
    } else {
        Ok(())
    }
}
fn cursor(v: &Option<Vec<u8>>) -> Result<Option<Vec<u8>>, MappingError> {
    if let Some(c) = v {
        bound(c.len(), m::MAX_CURSOR_BYTES, "cursor length")?;
    }
    Ok(v.clone())
}
impl TryFrom<&p::ExecutionBudget> for m::ExecutionBudget {
    type Error = MappingError;
    fn try_from(v: &p::ExecutionBudget) -> Result<Self, Self::Error> {
        let b = Self {
            deadline_ms: v.deadline_ms,
            max_work_units: v.max_work_units,
        };
        b.validate()?;
        Ok(b)
    }
}
impl From<m::ExecutionBudget> for p::ExecutionBudget {
    fn from(v: m::ExecutionBudget) -> Self {
        Self {
            deadline_ms: v.deadline_ms,
            max_work_units: v.max_work_units,
        }
    }
}
impl From<&m::ReadScope> for p::ReadScope {
    fn from(v: &m::ReadScope) -> Self {
        Self {
            tenant_id: v.tenant_id().as_uuid().as_bytes().to_vec(),
            repository_ids: v.repositories().iter().map(|r| r.get()).collect(),
        }
    }
}
impl From<m::ByteRange> for p::ByteRange {
    fn from(v: m::ByteRange) -> Self {
        Self {
            start: v.start(),
            end: v.end(),
        }
    }
}
impl From<m::ReadStatus> for p::ReadStatus {
    fn from(v: m::ReadStatus) -> Self {
        match v {
            m::ReadStatus::Found => Self::Found,
            m::ReadStatus::NotFound => Self::NotFound,
            m::ReadStatus::StalePin => Self::StalePin,
            m::ReadStatus::Unavailable => Self::Unavailable,
            m::ReadStatus::OutOfScope => Self::OutOfScope,
            m::ReadStatus::InvalidReference => Self::InvalidReference,
        }
    }
}
impl From<&m::ExecutionSummary> for p::ExecutionSummary {
    fn from(v: &m::ExecutionSummary) -> Self {
        Self {
            work_units: v.work_units,
            artifacts_examined: v.artifacts_examined,
            retained_results: v.retained_results as u64,
            partial_reasons: v
                .partial_reasons
                .iter()
                .map(|&r| p::PartialReason::from(r) as i32)
                .collect(),
            ..Default::default()
        }
    }
}
impl From<m::PartialReason> for p::PartialReason {
    fn from(v: m::PartialReason) -> Self {
        match v {
            m::PartialReason::Deadline => Self::Deadline,
            m::PartialReason::WorkLimit => Self::WorkLimit,
            m::PartialReason::Cancelled => Self::Cancelled,
            m::PartialReason::UnavailableArtifact => Self::UnavailableArtifact,
            m::PartialReason::FilePolicySkip => Self::FilePolicySkip,
            m::PartialReason::OutputTruncated => Self::OutputTruncated,
        }
    }
}
impl TryFrom<&p::FileReference> for s::FileReference {
    type Error = MappingError;
    fn try_from(v: &p::FileReference) -> Result<Self, Self::Error> {
        Ok(Self {
            build: required(&v.build, "file build")?.try_into()?,
            path: m::RepositoryPath::new(v.path.clone())?,
        })
    }
}
impl From<&s::FileReference> for p::FileReference {
    fn from(v: &s::FileReference) -> Self {
        Self {
            build: Some((&v.build).into()),
            path: v.path.as_str().into(),
        }
    }
}
/// The search position an `after` order key names for a request of `result_type`: a ranked key
/// of the file-match or file-name projection, or a repository key; none when empty.
fn search_after(
    result_type: s::ResultType,
    after: &[u8],
) -> Result<Option<s::SearchPosition>, MappingError> {
    if after.is_empty() {
        return Ok(None);
    }
    let invalid = MappingError::Invalid("after");
    Ok(Some(match result_type {
        s::ResultType::FileMatch => s::SearchPosition::FileMatch(
            s::order::parse_ranked(s::order::FILE_MATCH, after).ok_or(invalid)?,
        ),
        s::ResultType::FileName => s::SearchPosition::FileName(
            s::order::parse_ranked(s::order::FILE_NAME, after).ok_or(invalid)?,
        ),
        s::ResultType::Repository => {
            s::SearchPosition::Repository(s::order::parse_repository(after).ok_or(invalid)?)
        }
    }))
}
/// The order key of a search position.
fn position_key(position: &s::SearchPosition) -> Vec<u8> {
    match position {
        s::SearchPosition::FileMatch(rank) => s::order::ranked(s::order::FILE_MATCH, rank),
        s::SearchPosition::FileName(rank) => s::order::ranked(s::order::FILE_NAME, rank),
        s::SearchPosition::Repository(rank) => s::order::repository(rank),
    }
}
impl TryFrom<&p::HydrateTarget> for s::HydrateTarget {
    type Error = MappingError;
    fn try_from(v: &p::HydrateTarget) -> Result<Self, Self::Error> {
        let result = Self {
            file: required(&v.file, "file reference")?.try_into()?,
            range: required(&v.range, "match range")?.try_into()?,
            symbol_ordinal: v.symbol_ordinal,
        };
        Ok(result)
    }
}
impl From<&s::HydrateTarget> for p::HydrateTarget {
    fn from(v: &s::HydrateTarget) -> Self {
        Self {
            file: Some((&v.file).into()),
            range: Some(v.range.into()),
            symbol_ordinal: v.symbol_ordinal,
        }
    }
}
impl TryFrom<&p::SearchRequest> for s::SearchRequest {
    type Error = MappingError;
    fn try_from(v: &p::SearchRequest) -> Result<Self, Self::Error> {
        bound(
            crate::mapping::pin_count(v.builds.as_ref()),
            10000,
            "builds",
        )?;
        let scope: m::ReadScope = required(&v.scope, "scope")?.try_into()?;
        let options = required(&v.options, "options")?;
        let options = s::SearchOptions {
            result_type: options
                .result_type
                .map(result_type)
                .transpose()?
                .unwrap_or_default(),
            max_ranges_per_hit: options.max_ranges_per_hit.unwrap_or(32) as usize,
            page_size: options.page_size as usize,
            snippet_bytes: options.snippet_bytes as usize,
            max_file_bytes: options.max_file_bytes as usize,
        };
        options
            .validate()
            .map_err(|_| MappingError::Invalid("search options"))?;
        Ok(Self {
            scope,
            query: query_from_wire(required(&v.query, "query")?)?.into(),
            options,
            budget: required(&v.budget, "budget")?.try_into()?,
            builds: crate::mapping::build_pins(v.builds.as_ref())?,
            after: search_after(options.result_type, &v.after)?,
        })
    }
}
impl TryFrom<&p::TallyRequest> for s::TallyRequest {
    type Error = MappingError;
    fn try_from(v: &p::TallyRequest) -> Result<Self, Self::Error> {
        bound(
            crate::mapping::pin_count(v.builds.as_ref()),
            s::MAX_SCOPE_REPOSITORIES,
            "builds",
        )?;
        let scope: m::ReadScope = required(&v.scope, "scope")?.try_into()?;
        Ok(Self {
            scope,
            query: query_from_wire(required(&v.query, "query")?)?.into(),
            builds: crate::mapping::build_pins(v.builds.as_ref())?,
            max_file_bytes: v.max_file_bytes as usize,
            budget: required(&v.budget, "budget")?.try_into()?,
            after: (!v.after.is_empty())
                .then(|| {
                    s::order::parse_tally(&v.after).ok_or(MappingError::Invalid("tally after"))
                })
                .transpose()?,
        })
    }
}
impl TryFrom<&p::HydrateRequest> for s::HydrateRequest {
    type Error = MappingError;
    fn try_from(v: &p::HydrateRequest) -> Result<Self, Self::Error> {
        bound(
            crate::mapping::pin_count(v.builds.as_ref()),
            s::MAX_SCOPE_REPOSITORIES,
            "build count",
        )?;
        bound(v.targets.len(), s::MAX_PAGE_SIZE, "hydration count")?;
        bound(v.snippet_bytes as usize, s::MAX_SNIPPET_BYTES, "snippet")?;
        Ok(Self {
            scope: required(&v.scope, "scope")?.try_into()?,
            builds: crate::mapping::build_pins(v.builds.as_ref())?,
            targets: v
                .targets
                .iter()
                .map(TryInto::try_into)
                .collect::<Result<_, _>>()?,
            snippet_bytes: v.snippet_bytes as usize,
            budget: required(&v.budget, "budget")?.try_into()?,
        })
    }
}
/// The wire page of a search of `result_type`, the request's result type: the results with
/// their order keys of that projection, `next` and the module ranking the search used.
pub fn search_page(
    v: &s::SearchPage,
    result_type: s::ResultType,
    ranking: p::ModuleRankingSource,
) -> p::SearchPage {
    p::SearchPage {
        module_ranking: ranking as i32,
        result_type: wire_result_type(result_type),
        results: v
            .results
            .iter()
            .map(|result| p::SearchResult {
                result: Some(match result {
                    s::SearchResult::File(hit) => p::search_result::Result::File(Box::new(
                        search_hit(hit, position_key(&result.position(result_type))),
                    )),
                    s::SearchResult::Repository(rank) => {
                        p::search_result::Result::Repository(p::RepositoryResult {
                            repository_id: rank.identity.get(),
                            order: s::order::repository(rank),
                        })
                    }
                }),
            })
            .collect(),
        execution: Some((&v.execution).into()),
        next: v.next.as_ref().map(position_key).unwrap_or_default(),
        unsearched_texts: v.unsearched_texts.clone(),
    }
}
/// The response of a search of `result_type` that returned a page, with the module ranking it
/// used.
pub fn search_response(
    v: &s::SearchPage,
    result_type: s::ResultType,
    ranking: p::ModuleRankingSource,
) -> p::SearchResponse {
    p::SearchResponse {
        result: Some(p::search_response::Result::Page(Box::new(search_page(
            v,
            result_type,
            ranking,
        )))),
    }
}
/// A file hit of a search.
fn search_hit(f: &s::SearchHit, order: Vec<u8>) -> p::FileSearchResult {
    p::FileSearchResult {
        order,
        position: Some((&f.rank.identity.file).into()),
        file: Some((&f.file).into()),
        file_length: f.file_length,
        language: f.language.clone(),
        content_match: f.content_match.as_ref().map(content_match),
    }
}
/// A file hit of a usage request.
fn file_result(f: &s::FileHit, order: Vec<u8>) -> p::FileSearchResult {
    p::FileSearchResult {
        order,
        position: Some((&f.position).into()),
        file: Some((&f.file).into()),
        file_length: f.file_length,
        language: f.language.clone(),
        content_match: f.content_match.as_ref().map(content_match),
    }
}
fn content_match(c: &s::ContentMatch) -> p::SearchContentMatch {
    p::SearchContentMatch {
        ranges: c.ranges.iter().copied().map(Into::into).collect(),
        ranges_truncated: c.ranges_truncated,
        chunks: c.chunks.iter().map(chunk_to_wire).collect(),
        chunks_truncated: c.chunks_truncated,
    }
}
impl From<&s::SymbolRecord> for p::SymbolRecord {
    fn from(v: &s::SymbolRecord) -> Self {
        Self {
            ordinal: v.ordinal,
            name: v.name.clone(),
            kind: p::SymbolKind::from_str_name(&format!(
                "SYMBOL_KIND_{}",
                v.kind.as_token().to_ascii_uppercase()
            ))
            .expect("canonical kind") as i32,
            range: Some(v.range.into()),
            parent_ordinal: v.parent_ordinal,
            start_line: v.start_line,
            end_line: v.end_line,
        }
    }
}
impl TryFrom<&p::SymbolRecord> for s::SymbolRecord {
    type Error = MappingError;
    fn try_from(v: &p::SymbolRecord) -> Result<Self, Self::Error> {
        bound(v.name.len(), 1024 * 1024, "symbol name")?;
        if v.name.is_empty()
            || v.start_line == 0
            || v.end_line < v.start_line
            || v.parent_ordinal == Some(v.ordinal)
        {
            return Err(MappingError::Invalid("symbol geometry"));
        }
        let kind = p::SymbolKind::try_from(v.kind)
            .ok()
            .and_then(|k| {
                s::SymbolRecordKind::from_token(
                    k.as_str_name()
                        .strip_prefix("SYMBOL_KIND_")?
                        .to_ascii_lowercase()
                        .as_str(),
                )
            })
            .ok_or(MappingError::Invalid("symbol kind"))?;
        Ok(Self {
            ordinal: v.ordinal,
            name: v.name.clone(),
            kind,
            range: required(&v.range, "symbol range")?.try_into()?,
            parent_ordinal: v.parent_ordinal,
            start_line: v.start_line,
            end_line: v.end_line,
        })
    }
}
impl From<&s::HydrateResponse> for p::HydrateResponse {
    fn from(v: &s::HydrateResponse) -> Self {
        Self {
            matches: v
                .matches
                .iter()
                .map(|m| p::HydratedMatch {
                    status: p::ReadStatus::from(m.status) as i32,
                    target: Some((&m.target).into()),
                    path: m.path.clone().unwrap_or_default(),
                    language: m.language.clone().unwrap_or_default(),
                    snippet: m.snippet.clone().unwrap_or_default(),
                    symbol: m.symbol.as_ref().map(Into::into),
                })
                .collect(),
            execution: Some((&v.execution).into()),
        }
    }
}
impl TryFrom<&p::ReadFileRequest> for s::content::ReadFileRequest {
    type Error = MappingError;
    fn try_from(v: &p::ReadFileRequest) -> Result<Self, Self::Error> {
        if v.max_bytes == 0 || v.max_bytes as usize > s::content::MAX_CONTENT_BYTES {
            return Err(MappingError::Invalid("file bound"));
        }
        Ok(Self {
            scope: required(&v.scope, "scope")?.try_into()?,
            file: required(&v.file, "file")?.try_into()?,
            range: match &v.range {
                None => None,
                Some(p::read_file_request::Range::Bytes(r)) => {
                    Some(s::content::ReadRange::Bytes(r.try_into()?))
                }
                Some(p::read_file_request::Range::Lines(r)) => Some(s::content::ReadRange::Lines(
                    s::content::LineRange::new(r.start, r.end)
                        .map_err(|_| MappingError::Invalid("line range"))?,
                )),
            },
            max_bytes: v.max_bytes as usize,
        })
    }
}
impl From<&s::content::FileResponse> for p::ReadFileResponse {
    fn from(v: &s::content::FileResponse) -> Self {
        Self {
            status: p::ReadStatus::from(v.status) as i32,
            file: Some((&v.file).into()),
            path: v.path.clone().unwrap_or_default(),
            language: v.language.clone().unwrap_or_default(),
            content: v.content.clone(),
            returned_range: v.returned_range.map(Into::into),
            file_size_bytes: v.file_size_bytes,
            truncated: v.truncated,
            start_line: v.start_line,
            end_line: v.end_line,
            line_count: v.line_count,
            last_line_partial: v.last_line_partial,
            content_omitted: v.content_omitted,
        }
    }
}
impl TryFrom<&p::ListSymbolsRequest> for s::content::ListSymbolsRequest {
    type Error = MappingError;
    fn try_from(v: &p::ListSymbolsRequest) -> Result<Self, Self::Error> {
        if v.page_size == 0 || v.page_size as usize > s::MAX_PAGE_SIZE {
            return Err(MappingError::Invalid("symbol page"));
        }
        Ok(Self {
            scope: required(&v.scope, "scope")?.try_into()?,
            file: required(&v.file, "file")?.try_into()?,
            page_size: v.page_size as usize,
            continuation: cursor(&v.continuation)?,
            budget: required(&v.budget, "budget")?.try_into()?,
        })
    }
}
impl From<&s::content::SymbolPage> for p::ListSymbolsResponse {
    fn from(v: &s::content::SymbolPage) -> Self {
        Self {
            status: p::ReadStatus::from(v.status) as i32,
            symbols: v.symbols.iter().map(Into::into).collect(),
            continuation: v.continuation.clone(),
            execution: Some((&v.execution).into()),
        }
    }
}
impl TryFrom<&p::ListTreeRequest> for s::content::ListTreeRequest {
    type Error = MappingError;
    fn try_from(v: &p::ListTreeRequest) -> Result<Self, Self::Error> {
        if v.page_size == 0 || v.page_size as usize > s::MAX_PAGE_SIZE {
            return Err(MappingError::Invalid("tree page"));
        }
        if !v.directory.is_empty() {
            m::RepositoryPath::new(v.directory.clone())?;
        }
        Ok(Self {
            scope: required(&v.scope, "scope")?.try_into()?,
            build: required(&v.build, "tree build")?.try_into()?,
            directory: v.directory.clone(),
            page_size: v.page_size as usize,
            continuation: cursor(&v.continuation)?,
            budget: required(&v.budget, "budget")?.try_into()?,
        })
    }
}
impl From<&s::content::TreePage> for p::ListTreeResponse {
    fn from(v: &s::content::TreePage) -> Self {
        Self {
            status: p::ReadStatus::from(v.status) as i32,
            entries: v
                .entries
                .iter()
                .map(|e| p::TreeEntry {
                    path: e.path.clone(),
                    directory: e.directory,
                    size_bytes: e.size_bytes,
                })
                .collect(),
            continuation: v.continuation.clone(),
            execution: Some((&v.execution).into()),
        }
    }
}
impl TryFrom<&p::ReadChunksRequest> for s::content::ReadChunksRequest {
    type Error = MappingError;
    fn try_from(v: &p::ReadChunksRequest) -> Result<Self, Self::Error> {
        bound(v.spans.len(), 1000, "chunk spans")?;
        let o = required(&v.options, "chunk options")?;
        if o.max_bytes == 0
            || o.max_bytes as usize > s::content::MAX_CONTENT_BYTES
            || o.max_chunks == 0
            || o.max_chunks > 100
            || o.context_lines > 1000
        {
            return Err(MappingError::Invalid("chunk bounds"));
        }
        Ok(Self {
            scope: required(&v.scope, "scope")?.try_into()?,
            file: required(&v.file, "file")?.try_into()?,
            spans: v
                .spans
                .iter()
                .map(TryInto::try_into)
                .collect::<Result<_, _>>()?,
            options: s::chunks::ChunkOptions {
                context_lines: o.context_lines as usize,
                max_chunks: o.max_chunks as usize,
                max_bytes: o.max_bytes as usize,
            },
            budget: required(&v.budget, "budget")?.try_into()?,
        })
    }
}
impl From<&s::content::ChunkResponse> for p::ReadChunksResponse {
    fn from(v: &s::content::ChunkResponse) -> Self {
        Self {
            status: p::ReadStatus::from(v.status) as i32,
            chunks: v.page.as_ref().map_or_else(Vec::new, |p| {
                p.chunks
                    .iter()
                    .map(|c| p::SourceChunk {
                        range: Some(c.range.into()),
                        start_line: c.start_line,
                        end_line: c.end_line,
                        content: c.content.clone(),
                        highlights: c.highlights.iter().copied().map(Into::into).collect(),
                        cut_before: c.cut_before,
                        cut_after: c.cut_after,
                    })
                    .collect()
            }),
            truncated: v.page.as_ref().is_some_and(|p| p.truncated),
            execution: Some((&v.execution).into()),
        }
    }
}
impl From<&s::NoProgress> for p::NoSearchProgress {
    fn from(v: &s::NoProgress) -> Self {
        Self {
            reason: p::PartialReason::from(v.reason) as i32,
            execution: Some((&v.execution).into()),
        }
    }
}
impl From<&s::NoProgress> for p::SearchResponse {
    fn from(v: &s::NoProgress) -> Self {
        Self {
            result: Some(p::search_response::Result::NoProgress(v.into())),
        }
    }
}
/// The reason a query the engine does not run is reported as in `invalid_query`.
impl From<&corfedo_query::ValidateError> for p::QueryError {
    fn from(v: &corfedo_query::ValidateError) -> Self {
        use corfedo_query::ValidateError as E;
        match v {
            E::TooDeep => Self::TooDeep,
            E::TooManyNodes => Self::TooManyNodes,
            E::TooManyPatterns => Self::TooManyPatterns,
            E::TooMuchText => Self::TooMuchText,
            E::EmptyGroup => Self::EmptyGroup,
            E::UnanchoredNot => Self::UnanchoredNot,
            E::EmptyLeaf => Self::EmptyLeaf,
            E::TooLong => Self::TooLong,
            E::InvalidRegex => Self::InvalidRegex,
            E::InvalidGlob => Self::InvalidGlob,
            E::UnsupportedField => Self::UnsupportedField,
            E::TooManyWords => Self::NameWordCount,
            E::NoTerms => Self::NoTerms,
            E::TooManyTerms => Self::TooManyTerms,
        }
    }
}
impl From<&s::TallyStep> for p::TallyStep {
    fn from(v: &s::TallyStep) -> Self {
        Self {
            files: v.files,
            repositories: v
                .repositories
                .iter()
                .map(|(repository, files)| p::RepositoryTally {
                    repository_id: repository.get(),
                    files: *files,
                })
                .collect(),
            languages: v
                .languages
                .iter()
                .map(|(language, files)| p::LanguageTally {
                    language: language.clone(),
                    files: *files,
                })
                .collect(),
            next: v.next.as_ref().map(s::order::tally).unwrap_or_default(),
            execution: Some((&v.execution).into()),
            next_repository_id: v.next.map_or(0, |next| next.repository_id.get()),
            unsearched_texts: v.unsearched_texts.clone(),
        }
    }
}
impl From<&s::TallyStep> for p::TallyResponse {
    fn from(v: &s::TallyStep) -> Self {
        Self {
            result: Some(p::tally_response::Result::Step(v.into())),
        }
    }
}
impl From<&s::NoProgress> for p::TallyResponse {
    fn from(v: &s::NoProgress) -> Self {
        Self {
            result: Some(p::tally_response::Result::NoProgress(v.into())),
        }
    }
}

fn result_type(v: i32) -> Result<s::ResultType, MappingError> {
    match p::SearchResultType::try_from(v) {
        Ok(p::SearchResultType::FileMatch) => Ok(s::ResultType::FileMatch),
        Ok(p::SearchResultType::FileName) => Ok(s::ResultType::FileName),
        Ok(p::SearchResultType::Repository) => Ok(s::ResultType::Repository),
        _ => Err(MappingError::Invalid("search result type")),
    }
}
fn wire_result_type(v: s::ResultType) -> i32 {
    (match v {
        s::ResultType::FileMatch => p::SearchResultType::FileMatch,
        s::ResultType::FileName => p::SearchResultType::FileName,
        s::ResultType::Repository => p::SearchResultType::Repository,
    }) as i32
}
fn chunk_to_wire(c: &s::chunks::Chunk) -> p::SourceChunk {
    p::SourceChunk {
        range: Some(c.range.into()),
        start_line: c.start_line,
        end_line: c.end_line,
        content: c.content.clone(),
        highlights: c.highlights.iter().copied().map(Into::into).collect(),
        cut_before: c.cut_before,
        cut_after: c.cut_after,
    }
}

impl TryFrom<&p::SymbolLookupRequest> for s::SymbolLookupRequest {
    type Error = MappingError;
    fn try_from(v: &p::SymbolLookupRequest) -> Result<Self, Self::Error> {
        bound(
            crate::mapping::pin_count(v.builds.as_ref()),
            s::MAX_SCOPE_REPOSITORIES,
            "builds",
        )?;
        let name = query_from_wire(&p::SearchAst {
            node: Some(p::search_ast::Node::Filter(p::FilterNode {
                kind: Some(p::filter_node::Kind::SymbolName(
                    required(&v.name, "symbol name")?.clone(),
                )),
            })),
        })?;
        let path = v
            .path_regex
            .as_ref()
            .map(|pattern| {
                query_from_wire(&p::SearchAst {
                    node: Some(p::search_ast::Node::Regex(p::RegexNode {
                        pattern: pattern.clone(),
                        field: Some(p::QueryField::Path as i32),
                        case_mode: p::CaseMode::Yes as i32,
                    })),
                })
            })
            .transpose()?;
        if v.page_size == 0
            || v.page_size as usize > s::MAX_PAGE_SIZE
            || v.max_file_bytes == 0
            || v.max_file_bytes as usize > s::SearchOptions::default().max_file_bytes
        {
            return Err(MappingError::Invalid("symbol lookup bounds"));
        }
        Ok(Self {
            scope: required(&v.scope, "scope")?.try_into()?,
            builds: crate::mapping::build_pins(v.builds.as_ref())?,
            name,
            kind: v.kind.map(crate::mapping::symbol_kind).transpose()?,
            path,
            language: v
                .language
                .as_ref()
                .map(|l| {
                    if l.is_empty() || l.len() > corfedo_query::MAX_TEXT_BYTES {
                        Err(MappingError::Invalid("symbol lookup language"))
                    } else {
                        Ok(l.clone())
                    }
                })
                .transpose()?,
            page_size: v.page_size as usize,
            max_file_bytes: v.max_file_bytes as usize,
            budget: required(&v.budget, "budget")?.try_into()?,
            after: (!v.after.is_empty())
                .then(|| {
                    s::order::parse_symbol(&v.after)
                        .ok_or(MappingError::Invalid("symbol lookup after"))
                })
                .transpose()?,
        })
    }
}
impl From<&s::DeclarationTotals> for p::DeclarationTotals {
    fn from(v: &s::DeclarationTotals) -> Self {
        Self {
            declarations: v.declarations,
            repositories: v
                .repositories
                .iter()
                .map(|(repository, &declarations)| p::RepositoryDeclarations {
                    repository_id: repository.get(),
                    declarations,
                })
                .collect(),
            languages: v
                .languages
                .iter()
                .map(|(language, &declarations)| p::LanguageDeclarations {
                    language: language.clone(),
                    declarations,
                })
                .collect(),
        }
    }
}
impl From<&s::SymbolLookupPage> for p::SymbolLookupResponse {
    fn from(v: &s::SymbolLookupPage) -> Self {
        Self {
            result: Some(p::symbol_lookup_response::Result::Page(
                p::SymbolLookupPage {
                    hits: v
                        .hits
                        .iter()
                        .map(|hit| p::SymbolLookupHit {
                            target: Some((&hit.target).into()),
                            order: s::order::symbol(&hit.rank),
                        })
                        .collect(),
                    totals: Some((&v.totals).into()),
                    execution: Some((&v.execution).into()),
                    has_more: v.has_more,
                },
            )),
        }
    }
}
impl TryFrom<&p::FindUsagesRequest> for s::UsageRequest {
    type Error = MappingError;
    fn try_from(v: &p::FindUsagesRequest) -> Result<Self, Self::Error> {
        bound(
            crate::mapping::pin_count(v.builds.as_ref()),
            s::MAX_SCOPE_REPOSITORIES,
            "builds",
        )?;
        let options = s::SearchOptions {
            max_ranges_per_hit: v.max_ranges_per_hit.unwrap_or(32) as usize,
            page_size: v.page_size as usize,
            snippet_bytes: v.snippet_bytes as usize,
            max_file_bytes: v.max_file_bytes as usize,
            ..Default::default()
        };
        options
            .validate()
            .map_err(|_| MappingError::Invalid("usage options"))?;
        Ok(Self {
            scope: required(&v.scope, "scope")?.try_into()?,
            builds: crate::mapping::build_pins(v.builds.as_ref())?,
            name: v.name.clone(),
            path: v.path_regex.clone(),
            language: v.language.clone(),
            options,
            budget: required(&v.budget, "budget")?.try_into()?,
            after: (!v.after.is_empty())
                .then(|| {
                    s::order::parse_usage(&v.after).ok_or(MappingError::Invalid("usage after"))
                })
                .transpose()?,
        })
    }
}
impl From<&s::UsagePage> for p::FindUsagesResponse {
    fn from(v: &s::UsagePage) -> Self {
        Self {
            result: Some(p::find_usages_response::Result::Page(p::FindUsagesPage {
                results: v
                    .results
                    .iter()
                    .map(|f| file_result(f, s::order::usage(&f.position)))
                    .collect(),
                execution: Some((&v.execution).into()),
                next: v.next.as_ref().map(s::order::usage).unwrap_or_default(),
            })),
        }
    }
}

/// A search request's supplied module ranking, when it has one: at most
/// [`crate::MAX_RANKED_MODULES`] modules, each of a valid repository ID. The engine checks the
/// rest: ranks below the depth and strictly ascending, each module once, and each of a pinned
/// repository.
pub fn module_ranking(v: &p::SearchRequest) -> Result<Option<Vec<s::ModuleRank>>, MappingError> {
    let Some(ranking) = &v.module_ranking else {
        return Ok(None);
    };
    bound(
        ranking.modules.len(),
        crate::MAX_RANKED_MODULES,
        "module ranking",
    )?;
    (ranking.modules.iter())
        .map(|m| {
            Ok(s::ModuleRank {
                key: d::ModuleKey {
                    repository_id: m::RepositoryId::new(m.repository_id)?,
                    directory: m.directory.clone(),
                },
                rank: m.rank,
            })
        })
        .collect::<Result<_, MappingError>>()
        .map(Some)
}

/// The search a module ranking round ranks for, with default options, and its module text
/// prepared for ranking.
fn module_round(
    scope: &Option<p::ReadScope>,
    query: &Option<p::SearchAst>,
    budget: &Option<p::ExecutionBudget>,
    builds: &Option<p::BuildPins>,
) -> Result<(s::SearchRequest, d::ModuleQuery), MappingError> {
    bound(
        crate::mapping::pin_count(builds.as_ref()),
        s::MAX_SCOPE_REPOSITORIES,
        "builds",
    )?;
    let scope = required(scope, "scope")?.try_into()?;
    let prepared = query_from_wire(required(query, "query")?)?;
    let module_query =
        d::ModuleQuery::new(prepared.module_text(), prepared.trait_preference().tests);
    let request = s::SearchRequest {
        scope,
        query: prepared.into(),
        options: s::SearchOptions::default(),
        budget: required(budget, "budget")?.try_into()?,
        builds: crate::mapping::build_pins(builds.as_ref())?,
        after: None,
    };
    Ok((request, module_query))
}

/// The search a `ModuleStatistics` call ranks for and its module text prepared for ranking.
pub fn module_statistics_request(
    v: &p::ModuleStatisticsRequest,
) -> Result<(s::SearchRequest, d::ModuleQuery), MappingError> {
    module_round(&v.scope, &v.query, &v.budget, &v.builds)
}

/// The search a `RankModules` call ranks for, its module text prepared for ranking and the sum
/// of its statistics parts: at most [`s::MAX_SCOPE_REPOSITORIES`] parts, the most groups of a
/// search, which has at most one group per pinned repository, that together hold at most
/// [`s::MAX_SCOPE_REPOSITORIES`] name matches, the most repositories a search pins over all its
/// groups, each a part of the request's module text ([`statistics_from_part`]), added with the
/// checks of [`d::ModuleStatistics::add`] to the statistics of no builds
/// ([`d::ModuleStatistics::sum`]): a repository named in two parts is invalid.
pub fn rank_modules_request(
    v: &p::RankModulesRequest,
) -> Result<(s::SearchRequest, d::ModuleQuery, d::ModuleStatistics), MappingError> {
    bound(
        v.statistics.len(),
        s::MAX_SCOPE_REPOSITORIES,
        "module statistics parts",
    )?;
    bound(
        v.statistics.iter().map(|part| part.names.len()).sum(),
        s::MAX_SCOPE_REPOSITORIES,
        "module name matches",
    )?;
    let (request, query) = module_round(&v.scope, &v.query, &v.budget, &v.builds)?;
    let digest = terms_digest(&query);
    // The sum reads the parts up to the first that is not a valid wire part and checks each as
    // `add` does; its error is of an earlier part, so it comes first.
    let mut unread = None;
    let parts = (v.statistics.iter()).map_while(|part| {
        statistics_unchecked(part, &query, &digest)
            .map_err(|error| unread = Some(error))
            .ok()
    });
    let sum = d::ModuleStatistics::sum(&query, parts).map_err(discovery_error)?;
    unread.map_or(Ok((request, query, sum)), Err)
}

/// The digest that names the terms of `query`: the SHA-256 of its terms in order, each as its
/// length in bytes (4 bytes, big-endian) followed by its UTF-8 bytes. SHA-256 is fixed by its
/// standard, so every node and release computes the same digest for the same terms.
pub fn terms_digest(query: &d::ModuleQuery) -> Vec<u8> {
    let mut hasher = sha2::Sha256::new();
    for term in query.terms() {
        let length = u32::try_from(term.len()).expect("a module term is shorter than 4 GiB");
        hasher.update(length.to_be_bytes());
        hasher.update(term.as_bytes());
    }
    hasher.finalize().to_vec()
}

/// The wire part of a node's `statistics` for `query`, with the node's ranking revision and the
/// query's terms digest.
pub fn statistics_part(
    statistics: &d::ModuleStatistics,
    query: &d::ModuleQuery,
) -> p::ModuleStatisticsPart {
    p::ModuleStatisticsPart {
        revision: crate::MODULE_RANKING_REVISION,
        terms_digest: terms_digest(query),
        modules: statistics.modules,
        field_tokens: statistics.field_tokens.to_vec(),
        document_frequencies: (statistics.document_frequencies.iter())
            .flatten()
            .copied()
            .collect(),
        names: (statistics.names.iter())
            .map(|n| p::RepositoryNameMatch {
                repository_id: n.repository_id.get(),
                namespace: n.namespace.to_string(),
                leaf: n.leaf,
                covered: n.covered,
            })
            .collect(),
    }
}

/// The statistics of a wire part of `query`. A part of another ranking revision or terms digest,
/// with other than four field token sums or four document frequencies per term of `query`, with
/// more name matches than [`s::MAX_SCOPE_REPOSITORIES`], a namespace longer than a repository
/// name, a repository ID that is not valid or statistics the library does not take
/// ([`d::ModuleStatistics::validate`]: a document frequency over the module count or its
/// field's token sum, name matches out of repository order, a `covered` outside 1 to the term
/// count) is invalid.
pub fn statistics_from_part(
    v: &p::ModuleStatisticsPart,
    query: &d::ModuleQuery,
) -> Result<d::ModuleStatistics, MappingError> {
    statistics_of(v, query, &terms_digest(query))
}

fn statistics_of(
    v: &p::ModuleStatisticsPart,
    query: &d::ModuleQuery,
    digest: &[u8],
) -> Result<d::ModuleStatistics, MappingError> {
    let statistics = statistics_unchecked(v, query, digest)?;
    statistics
        .validate(query.terms().len())
        .map_err(discovery_error)?;
    Ok(statistics)
}

/// The statistics of a wire part of `query` with the checks of [`statistics_from_part`] except
/// [`d::ModuleStatistics::validate`].
fn statistics_unchecked(
    v: &p::ModuleStatisticsPart,
    query: &d::ModuleQuery,
    digest: &[u8],
) -> Result<d::ModuleStatistics, MappingError> {
    const FIELDS: usize = corfedo_shard::MODULE_FIELDS;
    if v.revision != crate::MODULE_RANKING_REVISION {
        return Err(MappingError::Invalid("module ranking revision"));
    }
    if v.terms_digest != digest {
        return Err(MappingError::Invalid("module terms digest"));
    }
    let field_tokens: [u64; FIELDS] = (v.field_tokens.as_slice())
        .try_into()
        .map_err(|_| MappingError::Invalid("module field tokens"))?;
    let (frequencies, rest) = v.document_frequencies.as_chunks::<FIELDS>();
    if !rest.is_empty() || frequencies.len() != query.terms().len() {
        return Err(MappingError::Invalid("module document frequencies"));
    }
    bound(
        v.names.len(),
        s::MAX_SCOPE_REPOSITORIES,
        "module name matches",
    )?;
    Ok(d::ModuleStatistics {
        modules: v.modules,
        field_tokens,
        document_frequencies: frequencies.to_vec(),
        names: (v.names.iter())
            .map(|n| {
                bound(
                    n.namespace.len(),
                    d::index::MAX_REPOSITORY_NAME_BYTES,
                    "module name match namespace",
                )?;
                Ok(d::NameMatch {
                    repository_id: m::RepositoryId::new(n.repository_id)?,
                    namespace: n.namespace.as_str().into(),
                    leaf: n.leaf,
                    covered: n.covered,
                })
            })
            .collect::<Result<_, MappingError>>()?,
    })
}

fn discovery_error(error: d::DiscoveryError) -> MappingError {
    match error {
        d::DiscoveryError::Invalid(field) => MappingError::Invalid(field),
        _ => MappingError::Invalid("module statistics"),
    }
}

/// The response of a `ModuleStatistics` call that returned the node's `statistics` for `query`.
pub fn module_statistics_response(
    statistics: &d::ModuleStatistics,
    query: &d::ModuleQuery,
    execution: &m::ExecutionSummary,
) -> p::ModuleStatisticsResponse {
    p::ModuleStatisticsResponse {
        result: Some(p::module_statistics_response::Result::Statistics(
            p::ModuleStatisticsResult {
                statistics: Some(statistics_part(statistics, query)),
                execution: Some(execution.into()),
            },
        )),
    }
}

/// The response of a `RankModules` call that returned the node's `candidates` in rank order,
/// each as its module order key.
pub fn rank_modules_response(
    candidates: &[d::RankedModule],
    execution: &m::ExecutionSummary,
) -> p::RankModulesResponse {
    p::RankModulesResponse {
        result: Some(p::rank_modules_response::Result::Candidates(
            p::ModuleCandidates {
                modules: (candidates.iter())
                    .map(|c| p::RankedModule {
                        order: s::order::module(c),
                    })
                    .collect(),
                execution: Some(execution.into()),
            },
        )),
    }
}

impl From<&s::NoProgress> for p::ModuleStatisticsResponse {
    fn from(v: &s::NoProgress) -> Self {
        Self {
            result: Some(p::module_statistics_response::Result::NoProgress(v.into())),
        }
    }
}

impl From<&s::NoProgress> for p::RankModulesResponse {
    fn from(v: &s::NoProgress) -> Self {
        Self {
            result: Some(p::rank_modules_response::Result::NoProgress(v.into())),
        }
    }
}
