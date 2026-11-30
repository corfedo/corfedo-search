//! Uses of one identifier: candidates of an exact case-sensitive literal, confirmed by parsing
//! each candidate file. Files are scanned in position order and a page stops once it is full, so
//! only the files up to the page are parsed.
use super::*;
use corfedo_extract::LanguageRegistry;
use corfedo_query::{CaseMode, Field, FilterAst, SearchAst};
use corfedo_shard::{FileView, ShardReader};
use std::sync::LazyLock;

/// Work units charged per parsed byte. Parsing costs far more than a scan per byte; at this rate a
/// file of the largest stored size fits the default budget, and the deadline bounds the time.
const PARSE_UNITS_PER_BYTE: u64 = 8;

static LANGUAGES: LazyLock<LanguageRegistry> = LazyLock::new(LanguageRegistry::new);

impl SearchEngine {
    pub fn find_usages(
        &self,
        request: UsageRequest,
        cancellation: Cancellation,
    ) -> Result<UsagePage, SearchError> {
        let deadline =
            Instant::now() + std::time::Duration::from_millis(request.budget.deadline_ms.into());
        self.find_usages_until(request, cancellation, deadline)
    }

    /// The caller deadline includes queueing and preparation time.
    pub fn find_usages_until(
        &self,
        request: UsageRequest,
        cancellation: Cancellation,
        deadline: Instant,
    ) -> Result<UsagePage, SearchError> {
        validate_scope(&request.scope)?;
        request.options.validate()?;
        request.budget.validate()?;
        if !identifier(&request.name)
            || request
                .language
                .as_ref()
                .is_some_and(|l| l.is_empty() || l.len() > corfedo_query::MAX_TEXT_BYTES)
        {
            return Err(SearchError::Invalid("usage request"));
        }
        let mut terms = vec![SearchAst::Literal {
            text: request.name.clone(),
            field: Some(Field::Content),
            case_mode: CaseMode::Yes,
        }];
        if let Some(pattern) = &request.path {
            terms.push(SearchAst::Regex {
                pattern: pattern.clone(),
                field: Some(Field::Path),
                case_mode: CaseMode::Yes,
            });
        }
        if let Some(language) = &request.language {
            terms.push(SearchAst::Filter(FilterAst::Language(language.clone())));
        }
        let plan = QueryPlan::new(if terms.len() == 1 {
            terms.remove(0)
        } else {
            SearchAst::And(terms)
        })?;
        let snapshot = self.registry.snapshot(request.scope.tenant_id());
        let shards = select(&snapshot, &request.scope, &request.builds)?;
        let mut meter = WorkMeter::with_deadline(request.budget, cancellation, deadline)?;
        let mut scan = UsageScan {
            request: &request,
            plan: &plan,
            results: Vec::new(),
            last: request.after,
            room: ResponseRoom::new(),
        };
        let complete = meter.spend(plan.preparation_units() + (shards.len() * 64) as u64)
            && match plan.candidate_shards(snapshot.superindex(), &mut meter) {
                Some(set) => scan.shards(
                    shards.iter().copied().filter(|s| set.contains(s.ordinal)),
                    &mut meter,
                )?,
                None => false,
            };
        Ok(UsagePage {
            results: scan.results,
            next: if complete { None } else { scan.last },
            execution: meter.finish(),
        })
    }
}

/// Letters, digits, `_` and `$`, not starting with a digit: the identifiers of the parsed languages.
fn identifier(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_IDENTIFIER_BYTES
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

struct UsageScan<'a> {
    request: &'a UsageRequest,
    plan: &'a QueryPlan,
    results: Vec<FileHit>,
    /// The last file examined, starting at the request's `after`.
    last: Option<FilePosition>,
    room: ResponseRoom,
}

impl UsageScan<'_> {
    /// Scans the shards in position order; true when every candidate was examined.
    fn shards<'s>(
        &mut self,
        shards: impl Iterator<Item = &'s LoadedShard>,
        meter: &mut WorkMeter,
    ) -> Result<bool, SearchError> {
        let after = self.request.after;
        for shard in shards {
            let repository_id = shard.reference().content().repository_id;
            let partition = shard.reference().partition().expect("partition").ordinal();
            if after.is_some_and(|a| (repository_id, partition) < (a.repository_id, a.partition)) {
                continue;
            }
            meter.summary_mut().artifacts_examined += 1;
            let mut context = self.plan.shard_context(&shard.reader);
            let Some(candidates) = self
                .plan
                .candidates(&mut context, meter)
                .map(|set| set.files)
            else {
                return Ok(false);
            };
            for file_ordinal in candidates.iter() {
                let position = FilePosition {
                    repository_id,
                    partition,
                    file_ordinal,
                };
                if after.is_some_and(|a| position <= a) {
                    continue;
                }
                // A full page stops before the next candidate.
                if self.results.len() == self.request.options.page_size || !meter.spend(1) {
                    return Ok(false);
                }
                // Files without a walker have no uses and are neither verified nor parsed.
                if LANGUAGES
                    .language_for_path(shard.reader.file(file_ordinal).path())
                    .is_some()
                {
                    let mut evaluator = self.plan.file_evaluator(
                        &mut context,
                        file_ordinal,
                        self.request.options.max_file_bytes,
                        false,
                    );
                    let Some(matched) = evaluator.evaluate(meter) else {
                        return Ok(false);
                    };
                    if matched && !self.file(shard, position, meter)? {
                        return Ok(false);
                    }
                }
                self.last = Some(position);
            }
        }
        Ok(true)
    }

    /// Parses a candidate file and adds its uses as a hit; false when the budget or the response
    /// size stops the scan before the file is complete.
    fn file(
        &mut self,
        shard: &LoadedShard,
        position: FilePosition,
        meter: &mut WorkMeter,
    ) -> Result<bool, SearchError> {
        let file = shard.reader.file(position.file_ordinal);
        if !meter.spend(file.searchable_content().len() as u64 * PARSE_UNITS_PER_BYTE) {
            return Ok(false);
        }
        let Some(mut ranges) = uses(file, &shard.reader, &self.request.name, meter) else {
            return Ok(false);
        };
        if ranges.is_empty() {
            return Ok(true);
        }
        let options = &self.request.options;
        let ranges_truncated = ranges.len() > options.max_ranges_per_hit;
        ranges.truncate(options.max_ranges_per_hit);
        let mut content_match = ContentMatch {
            ranges,
            ranges_truncated,
            chunks: vec![],
            chunks_truncated: false,
        };
        if !excerpt(file, &mut content_match, options.snippet_bytes, meter)? {
            return Ok(false);
        }
        let hit = file_hit(position, shard, file, Some(content_match));
        if !self.room.admit(&hit, meter) {
            return Ok(false);
        }
        self.results.push(hit);
        Ok(true)
    }
}

/// Fills the excerpt chunks of a match's ranges; false when the budget runs out. Without snippet
/// bytes or ranges there is no excerpt.
fn excerpt(
    file: FileView<'_>,
    content: &mut ContentMatch,
    snippet_bytes: usize,
    meter: &mut WorkMeter,
) -> Result<bool, SearchError> {
    if snippet_bytes == 0 || content.ranges.is_empty() {
        return Ok(true);
    }
    if !meter.spend((snippet_bytes + content.ranges.len() * 32) as u64) {
        return Ok(false);
    }
    let page = crate::chunks::build_mapped_chunks(
        file,
        &content.ranges,
        &[],
        crate::chunks::ChunkOptions {
            context_lines: 2,
            max_chunks: PAGE_CHUNKS,
            max_bytes: snippet_bytes,
        },
    )?;
    content.chunks = page.chunks;
    content.chunks_truncated = page.truncated || content.ranges_truncated;
    Ok(true)
}

/// The identifier tokens of `name` in a file other than the names of its declarations, in file
/// order; the type an impl block names is a use. A file without a walker has none; one the
/// parser rejects is skipped and marked.
fn uses(
    file: FileView<'_>,
    reader: &ShardReader,
    name: &str,
    meter: &mut WorkMeter,
) -> Option<Vec<ByteRange>> {
    let content = file.searchable_content();
    let tokens = match LANGUAGES.identifiers(file.path(), content, &[name.as_bytes()]) {
        Ok(Some(tokens)) => tokens,
        Ok(None) => return Some(vec![]),
        Err(_) => {
            meter.summary_mut().mark(PartialReason::FilePolicySkip);
            return Some(vec![]);
        }
    };
    let mut declared = Vec::new();
    for ordinal in file.symbols() {
        if !meter.spend(1) {
            return None;
        }
        let symbol = reader.symbol(ordinal);
        if symbol.name_bytes() == name.as_bytes()
            && crate::content::canonical_kind(symbol.kind()).is_some()
        {
            declared.push(symbol.name_range().start());
        }
    }
    Some(
        tokens
            .into_iter()
            .filter(|(start, _)| !declared.contains(&(*start as u64)))
            .map(|(start, end)| ByteRange::new(start as u64, end as u64).expect("token"))
            .collect(),
    )
}
