pub use crate::score::MODULE_DEPTH;
use crate::{
    content::{locate_position, normalize_symbol},
    plan::QueryPlan,
    registry::{LoadedShard, SearchSnapshot, ShardRegistry},
    workers::Items,
    *,
};
use corfedo_discovery::{ModuleKey, index::DiscoverySnapshot};
use corfedo_model::*;
use corfedo_scoring::*;
use std::{
    collections::{BTreeMap, BTreeSet, BinaryHeap},
    sync::Arc,
    time::Instant,
};
mod check;
mod render;
mod search;
pub use search::{ModuleRank, ModuleSource};
mod select;
mod symbols;
mod tally;
mod usages;
mod walk;
#[derive(Default)]
pub struct SearchEngine {
    registry: Arc<ShardRegistry>,
}

impl SearchEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_registry(registry: Arc<ShardRegistry>) -> Self {
        Self { registry }
    }

    pub fn registry(&self) -> &Arc<ShardRegistry> {
        &self.registry
    }

    /// Runs a search within the request's deadline; see [`Self::search_until`].
    pub fn search(
        &self,
        modules: Option<&DiscoverySnapshot>,
        request: SearchRequest,
        cancellation: Cancellation,
    ) -> Result<SearchPage, SearchError> {
        let deadline =
            Instant::now() + std::time::Duration::from_millis(request.budget.deadline_ms.into());
        self.search_until(modules, request, cancellation, deadline)
    }

    pub fn hydrate(
        &self,
        scope: &ReadScope,
        builds: &[BuildPin],
        targets: &[HydrateTarget],
        snippet_bytes: usize,
        budget: ExecutionBudget,
        cancellation: Cancellation,
    ) -> Result<HydrateResponse, SearchError> {
        validate_scope(scope)?;
        budget.validate()?;
        if targets.len() > MAX_PAGE_SIZE || snippet_bytes > MAX_SNIPPET_BYTES {
            return Err(SearchError::Invalid("hydration bounds"));
        }
        let snapshot = self.registry.snapshot(scope.tenant_id());
        let mut meter = WorkMeter::new(budget, cancellation)?;
        validate_builds(scope, builds)?;
        let builds: BTreeMap<_, _> = builds.iter().map(|b| (b.repository_id, *b)).collect();
        if targets
            .iter()
            .any(|t| !builds.contains_key(&t.file.repository_id))
        {
            return Err(SearchError::Invalid("target build"));
        }
        let mut matches = Vec::with_capacity(targets.len());
        let mut response_remaining = MAX_RESPONSE_BYTES - targets.len() * HIT_OVERHEAD_BYTES;
        meter.spend(0);
        for target in targets {
            let mut result = HydratedMatch {
                status: ReadStatus::InvalidReference,
                target: target.clone(),
                path: None,
                language: None,
                snippet: None,
                symbol: None,
            };
            let build = builds[&target.file.repository_id];
            if !meter.spend(HIT_OVERHEAD_BYTES as u64) {
                result.status = ReadStatus::Unavailable;
                matches.push(result);
                continue;
            }
            match locate_position(&snapshot, scope, &build, target.file) {
                Err(status) => result.status = status,
                Ok((shard, file, bytes)) => {
                    let range = target.range;
                    let symbol = target
                        .symbol_ordinal
                        .filter(|i| *i < file.symbols().len() as u32)
                        .map(|i| shard.reader.symbol(file.symbols().start + i));
                    let valid = range.end() <= bytes.len() as u64
                        && source_boundary(bytes, range.start() as usize)
                        && source_boundary(bytes, range.end() as usize)
                        && target.symbol_ordinal.is_none_or(|_| {
                            symbol.is_some_and(|s| {
                                range.start() == s.byte_range().start()
                                    && range.end() == s.byte_range().end()
                            })
                        });
                    if valid {
                        let (_, preview) = bounded_snippet(bytes, range, snippet_bytes);
                        let row_bytes = preview.len()
                            + file.path().len()
                            + file.language().len()
                            + symbol.map_or(0, |s| s.name_bytes().len() + SYMBOL_OVERHEAD_BYTES);
                        if row_bytes > response_remaining {
                            meter.summary_mut().mark(PartialReason::OutputTruncated);
                            result.status = ReadStatus::Unavailable;
                        } else if !meter.spend(row_bytes as u64) {
                            result.status = ReadStatus::Unavailable;
                        } else {
                            response_remaining -= row_bytes;
                            result.status = ReadStatus::Found;
                            result.path = Some(file.path().into());
                            result.language = Some(file.language().into());
                            result.snippet = Some(preview.into());
                            result.symbol = target.symbol_ordinal.map(|i| {
                                normalize_symbol(i, shard.reader.symbol(file.symbols().start + i))
                            });
                        }
                    }
                }
            }
            matches.push(result);
        }
        Ok(HydrateResponse {
            matches,
            execution: meter.finish(),
        })
    }
}

/// The requested pins in repository order. The request is rejected at its first pin outside the
/// scope or repeating an earlier pin's repository, as when checking the pins in request order.
pub(crate) fn validate_builds<'r>(
    scope: &ReadScope,
    requested: &'r [BuildPin],
) -> Result<Vec<&'r BuildPin>, SearchError> {
    if requested.is_empty() || requested.len() > MAX_SCOPE_REPOSITORIES {
        return Err(SearchError::Invalid("build count"));
    }
    let mut order: Vec<(RepositoryId, usize)> = requested
        .iter()
        .enumerate()
        .map(|(index, build)| (build.repository_id, index))
        .collect();
    order.sort_unstable();
    let (mut outside, mut repeated) = (usize::MAX, usize::MAX);
    let mut allowed = scope.repositories();
    for (k, &(repository, index)) in order.iter().enumerate() {
        if k > 0 && order[k - 1].0 == repository {
            repeated = repeated.min(index);
            continue;
        }
        allowed = &allowed[lower_bound(allowed, repository)..];
        if allowed.first() != Some(&repository) {
            outside = outside.min(index);
        }
    }
    if repeated < outside {
        return Err(SearchError::Invalid("duplicate build repository"));
    }
    if outside != usize::MAX {
        return Err(SearchError::OutOfScope);
    }
    Ok(order
        .into_iter()
        .map(|(_, index)| &requested[index])
        .collect())
}

/// The first index of `sorted` not below `repository`, searched from the front so that a walk
/// over ascending repositories stays linear in the scope.
fn lower_bound(sorted: &[RepositoryId], repository: RepositoryId) -> usize {
    let mut end = 1;
    while end < sorted.len() && sorted[end - 1] < repository {
        end *= 2;
    }
    let start = end / 2;
    let end = end.min(sorted.len());
    start + sorted[start..end].partition_point(|r| *r < repository)
}

/// The pinned builds' shards in position order, borrowed from `snapshot`.
pub(crate) fn select<'s>(
    snapshot: &'s SearchSnapshot,
    scope: &ReadScope,
    requested: &[BuildPin],
) -> Result<Vec<&'s LoadedShard>, SearchError> {
    select_builds(snapshot, &validate_builds(scope, requested)?)
}

/// The shards of `builds`, pins that [`validate_builds`] returned, in position order, borrowed
/// from `snapshot`.
pub(crate) fn select_builds<'s>(
    snapshot: &'s SearchSnapshot,
    builds: &[&BuildPin],
) -> Result<Vec<&'s LoadedShard>, SearchError> {
    let mut selected = Vec::with_capacity(builds.len());
    // Builds in repository order with their shards in partition order give position order.
    for build in builds {
        let shards = snapshot
            .active_build(build)
            .ok_or(SearchError::MissingBuilds)?;
        selected.extend(shards);
    }
    debug_assert!(selected.is_sorted_by_key(|shard| shard_position(shard)));
    Ok(selected)
}

pub(crate) fn shard_position(shard: &LoadedShard) -> (RepositoryId, u32) {
    (
        shard.reference().content().repository_id,
        shard.reference().partition().expect("partition").ordinal(),
    )
}

/// The selected `shards` the superindex admits for `plan`, in position order, and the number of
/// those it pruned, after charging the request's preparation; `None` when the budget, the
/// deadline or cancellation stopped it.
pub(crate) fn candidate_shards<'s>(
    plan: &QueryPlan,
    snapshot: &SearchSnapshot,
    shards: &[&'s LoadedShard],
    meter: &mut WorkMeter,
) -> Option<(Vec<&'s LoadedShard>, u64)> {
    if !meter.spend(plan.preparation_units() + (shards.len() * 64) as u64) {
        return None;
    }
    let set = plan.candidate_shards(snapshot.superindex(), meter)?;
    let (mut selected, mut pruned) = (Vec::new(), 0);
    for &shard in shards {
        if set.contains(shard.ordinal) {
            selected.push(shard);
        } else {
            pruned += 1;
        }
    }
    Some((selected, pruned))
}

/// The result of a search or a step that cannot continue after its position, with the reason
/// `NoSearchProgress.reason` in `query.proto` defines.
pub(crate) fn no_progress(execution: ExecutionSummary, pruned: u64) -> SearchError {
    let reasons = &execution.partial_reasons;
    let reason = [
        PartialReason::Cancelled,
        PartialReason::Deadline,
        PartialReason::WorkLimit,
        PartialReason::OutputTruncated,
    ]
    .into_iter()
    .find(|r| reasons.contains(r))
    .unwrap_or(PartialReason::WorkLimit);
    SearchError::NoProgress(NoProgress {
        reason,
        execution,
        shards_pruned: pruned,
    })
}

/// The result row of a file in a selected shard.
pub(crate) fn file_hit(
    position: FilePosition,
    shard: &LoadedShard,
    file: corfedo_shard::FileView<'_>,
    content_match: Option<ContentMatch>,
) -> FileHit {
    FileHit {
        position,
        file: FileReference {
            build: BuildPin::from(shard.reference().content()),
            path: RepositoryPath::new(file.path().into()).expect("admitted path"),
        },
        file_length: file.size_bytes(),
        language: file.language().into(),
        content_match,
    }
}

/// The response bytes of a file hit's row.
pub(crate) fn row_bytes(hit: &FileHit) -> usize {
    hit.file.path.as_str().len()
        + hit.language.len()
        + HIT_OVERHEAD_BYTES
        + hit.content_match.as_ref().map_or(0, content_bytes)
}

/// The response bytes of a hit's content match.
pub(crate) fn content_bytes(content: &ContentMatch) -> usize {
    content.ranges.len() * 24
        + 32
        + content
            .chunks
            .iter()
            .map(|ch| ch.content.len() + ch.highlights.len() * 24 + 64)
            .sum::<usize>()
}

/// The response bytes of a query's unsearched texts.
pub(crate) fn unsearched_bytes(texts: &[String]) -> usize {
    texts
        .iter()
        .map(|text| text.len() + UNSEARCHED_TEXT_OVERHEAD_BYTES)
        .sum()
}

/// The response bytes of the largest list of unsearched texts: the query's text bytes, in at most
/// one text node per node of the tree.
pub(crate) const MAX_UNSEARCHED_BYTES: usize = corfedo_query::MAX_QUERY_TEXT_BYTES
    + corfedo_query::MAX_AST_NODES * UNSEARCHED_TEXT_OVERHEAD_BYTES;
/// The response bytes left for file hit rows.
pub(crate) struct ResponseRoom(usize);
impl ResponseRoom {
    pub(crate) fn new() -> Self {
        Self(MAX_RESPONSE_BYTES)
    }

    /// The room left beside `reserved` bytes, at most [`MAX_UNSEARCHED_BYTES`], of the response.
    pub(crate) fn beside(reserved: usize) -> Self {
        Self(MAX_RESPONSE_BYTES - reserved)
    }

    /// Charges a hit's row bytes against the response and the budget; false when either is
    /// exhausted, a full response marking the execution output-truncated.
    pub(crate) fn admit(&mut self, hit: &FileHit, meter: &mut WorkMeter) -> bool {
        self.admit_row(row_bytes(hit), meter)
    }

    /// Charges `row_bytes` of a row against the response and the budget, as [`Self::admit`].
    pub(crate) fn admit_row(&mut self, row_bytes: usize, meter: &mut WorkMeter) -> bool {
        if row_bytes > self.0 {
            meter.summary_mut().mark(PartialReason::OutputTruncated);
            return false;
        }
        if !meter.spend(row_bytes as u64) {
            return false;
        }
        self.0 -= row_bytes;
        true
    }
}

/// Chunks of one hit's excerpt.
pub(crate) const PAGE_CHUNKS: usize = 10;
/// Requires reader-owned source whose UTF-8 validity was established on opening.
fn source_boundary(bytes: &[u8], offset: usize) -> bool {
    offset == bytes.len() || bytes.get(offset).is_some_and(|b| b & 0xc0 != 0x80)
}

/// Reader-owned source is validated on opening. Only the returned window needs a safe str conversion.
fn bounded_snippet(bytes: &[u8], range: ByteRange, limit: usize) -> (ByteRange, &str) {
    let anchor = (range.start() as usize).min(bytes.len());
    let mut start = anchor.saturating_sub(limit / 4);
    while !source_boundary(bytes, start) {
        start += 1;
    }
    let mut end = start.saturating_add(limit).min(bytes.len());
    while !source_boundary(bytes, end) {
        end -= 1;
    }
    (
        ByteRange::new(start as u64, end as u64).expect("window"),
        std::str::from_utf8(&bytes[start..end]).expect("immutable validated source window"),
    )
}

/// The directory that directly contains the file at `path`: `.` for the repository root.
pub(crate) fn directory(path: &str) -> &str {
    path.rsplit_once('/').map_or(".", |(d, _)| d)
}
