use super::*;
use crate::registry::LoadedShard;
use corfedo_query::{Field, FilterAst, SearchAst, SymbolKind};

#[derive(Clone)]
struct RetainedSymbol(SymbolLookupHit);
impl PartialEq for RetainedSymbol {
    fn eq(&self, other: &Self) -> bool {
        self.0.rank == other.0.rank
    }
}

impl Eq for RetainedSymbol {}
impl PartialOrd for RetainedSymbol {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RetainedSymbol {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.rank.cmp(&other.0.rank)
    }
}
// The repository entries of a full scope and the entries of one shard (at most 1,024 language
// labels of at most 128 bytes, the shard format's bounds) fit beside a full page, so only the
// language labels of many shards can stop a lookup for the response size.
const _: () = assert!(
    TALLY_ENTRY_BYTES * (MAX_SCOPE_REPOSITORIES + 1024) + 1024 * 128 <= entry_room(MAX_PAGE_SIZE)
);
/// The response bytes the totals' entries of a page of `page_size` hits may take: the page's
/// fixed fields and execution summary count as one more hit.
const fn entry_room(page_size: usize) -> usize {
    MAX_RESPONSE_BYTES - (page_size + 1) * HIT_OVERHEAD_BYTES
}

impl SearchEngine {
    pub fn lookup_symbols(
        &self,
        request: SymbolLookupRequest,
        cancellation: Cancellation,
    ) -> Result<SymbolLookupPage, SearchError> {
        let deadline =
            Instant::now() + std::time::Duration::from_millis(request.budget.deadline_ms.into());
        self.lookup_symbols_until(request, cancellation, deadline)
    }

    pub fn lookup_symbols_until(
        &self,
        request: SymbolLookupRequest,
        cancellation: Cancellation,
        deadline: Instant,
    ) -> Result<SymbolLookupPage, SearchError> {
        self.lookup_symbols_with_workers(request, cancellation, deadline, None)
    }

    /// Scans candidate shards on the calling thread and on extra workers from `workers`
    /// when their estimated candidates call for them, counting every matching declaration and
    /// retaining the best hits after the request's `after`. Pages and totals of complete
    /// lookups do not depend on the worker count.
    pub fn lookup_symbols_with_workers(
        &self,
        request: SymbolLookupRequest,
        cancellation: Cancellation,
        deadline: Instant,
        workers: Option<&WorkerPool>,
    ) -> Result<SymbolLookupPage, SearchError> {
        validate_scope(&request.scope)?;
        request.budget.validate()?;
        if request.page_size == 0
            || request.page_size > MAX_PAGE_SIZE
            || request.max_file_bytes == 0
            || request.max_file_bytes > corfedo_shard::MAX_FILE_CONTENT_BYTES
            || !matches!(
                request.name.ast(),
                SearchAst::Filter(FilterAst::SymbolName(_))
            )
            || request
                .language
                .as_ref()
                .is_some_and(|l| l.is_empty() || l.len() > corfedo_query::MAX_TEXT_BYTES)
            || request.path.as_ref().is_some_and(|q| {
                !matches!(
                    q.ast(),
                    SearchAst::Regex {
                        field: Some(Field::Path),
                        ..
                    }
                )
            })
        {
            return Err(SearchError::Invalid("symbol lookup"));
        }
        let name = QueryPlan::from_prepared(request.name)?;
        let path = request.path.map(QueryPlan::from_prepared).transpose()?;
        let snapshot = self.registry.snapshot(request.scope.tenant_id());
        let shards = select(&snapshot, &request.scope, &request.builds)?;
        let mut meter = WorkMeter::with_deadline(request.budget, cancellation, deadline)?;
        // The units that write a full page's hits are held from the scan and its worker forks,
        // and released to complete the page: a page a stop cuts short keeps the hits it
        // retained, also after the deadline.
        let page_units = (request.page_size * HIT_OVERHEAD_BYTES) as u64;
        // A request already cancelled reports that, not the hold it could not take.
        let held = meter.spend(0) && meter.hold(page_units);
        let mut partials = Vec::new();
        if held
            && meter.spend(
                name.preparation_units()
                    + path.as_ref().map_or(0, QueryPlan::preparation_units)
                    + (shards.len() * 64 + (request.page_size + 1) * HIT_OVERHEAD_BYTES) as u64,
            )
            && let Some(set) = name.candidate_shards(snapshot.superindex(), &mut meter)
        {
            let shards: Vec<_> = shards
                .iter()
                .copied()
                .filter(|s| set.contains(s.ordinal))
                .collect();
            let scan = SymbolScan {
                name: &name,
                path: path.as_ref(),
                kind: request.kind,
                language: request.language.as_deref(),
                max_file_bytes: request.max_file_bytes,
                page_size: request.page_size,
                after: request.after.as_ref(),
                room: entry_room(request.page_size),
            };
            partials = crate::workers::scan(
                workers,
                request.scope.tenant_id(),
                shards.len(),
                &mut meter,
                |items, meter| scan.shards(&shards, items, meter),
            );
        }
        let mut heap = BinaryHeap::new();
        let mut totals = DeclarationTotals::default();
        let mut bytes = 0;
        for partial in partials {
            if !partial
                .totals
                .merge_into(&mut totals, &mut bytes, entry_room(request.page_size))
            {
                meter.summary_mut().mark(PartialReason::OutputTruncated);
            }
            for hit in partial.heap {
                retain(&mut heap, hit, request.page_size + 1);
            }
        }
        let mut retained = heap.into_sorted_vec();
        let mut has_more = retained.len() > request.page_size;
        retained.truncate(request.page_size);
        if held {
            meter.release_to_complete(page_units);
        }
        let mut hits = Vec::with_capacity(retained.len());
        for hit in retained {
            if !meter.spend(HIT_OVERHEAD_BYTES as u64) {
                break;
            }
            hits.push(hit.0);
        }
        // A skipped file or an unavailable artifact leaves the order of the other hits final, so
        // the pages continue past it; a stop does not.
        has_more &= !meter.summary().partial_reasons.iter().any(|r| {
            matches!(
                r,
                PartialReason::Deadline
                    | PartialReason::WorkLimit
                    | PartialReason::Cancelled
                    | PartialReason::OutputTruncated
            )
        });
        Ok(SymbolLookupPage {
            hits,
            totals,
            execution: meter.finish(),
            has_more,
        })
    }
}

/// Estimated scan bytes per candidate symbol for the fan-out gate: name verification,
/// path filtering and scoring of one symbol cost about as much as scanning this many
/// content bytes.
const SYMBOL_CANDIDATE_BYTES: u64 = 1024;
/// The request fields symbol scanning reads.
struct SymbolScan<'a> {
    name: &'a QueryPlan,
    path: Option<&'a QueryPlan>,
    kind: Option<SymbolKind>,
    language: Option<&'a str>,
    max_file_bytes: usize,
    page_size: usize,
    /// Hits at or before it are counted but not retained.
    after: Option<&'a SymbolRank>,
    /// The response bytes the totals' entries may take.
    room: usize,
}

/// Matches of the shards one thread scanned.
#[derive(Default)]
struct SymbolPartial<'s> {
    heap: BinaryHeap<RetainedSymbol>,
    totals: ThreadTotals<'s>,
}

/// The declarations one thread counted, in the shards it finished or stopped in.
#[derive(Default)]
struct ThreadTotals<'s> {
    declarations: u64,
    repositories: BTreeMap<RepositoryId, u64>,
    languages: BTreeMap<&'s str, u64>,
    /// The response bytes of the entries, which the merged totals hold at least.
    bytes: usize,
}

impl<'s> ThreadTotals<'s> {
    /// Adds the declarations counted in `shard`.
    fn add(&mut self, shard: &'s LoadedShard, counts: ShardCounts) {
        if counts.declarations == 0 {
            return;
        }
        self.declarations += counts.declarations;
        *self
            .repositories
            .entry(shard.reference().content().repository_id)
            .or_default() += counts.declarations;
        for (id, n) in counts.languages.into_iter().enumerate() {
            if n > 0 {
                *self
                    .languages
                    .entry(shard.reader.language_label(id as u16))
                    .or_default() += n;
            }
        }
    }

    /// Adds these totals to `totals`, whose entries take `bytes`, unless their new entries would
    /// take it over `room`; returns whether it added them.
    fn merge_into(self, totals: &mut DeclarationTotals, bytes: &mut usize, room: usize) -> bool {
        let added = self
            .repositories
            .keys()
            .filter(|r| !totals.repositories.contains_key(r))
            .count()
            * TALLY_ENTRY_BYTES
            + self
                .languages
                .keys()
                .filter(|l| !totals.languages.contains_key(**l))
                .map(|l| TALLY_ENTRY_BYTES + l.len())
                .sum::<usize>();
        if *bytes + added > room {
            return false;
        }
        *bytes += added;
        totals.declarations += self.declarations;
        for (repository, n) in self.repositories {
            *totals.repositories.entry(repository).or_default() += n;
        }
        for (language, n) in self.languages {
            match totals.languages.get_mut(language) {
                Some(total) => *total += n,
                None => {
                    totals.languages.insert(language.to_owned(), n);
                }
            }
        }
        true
    }
}

/// The declarations counted in one shard, in total and per entry of its language table.
struct ShardCounts {
    declarations: u64,
    languages: Vec<u64>,
}

impl SymbolScan<'_> {
    /// Scans the shards whose indices `items` yields until it returns `None` or the scan
    /// stops, preparing each shard's candidates when it takes the shard.
    fn shards<'s>(
        &self,
        shards: &[&'s LoadedShard],
        items: &mut dyn Items,
        meter: &mut WorkMeter,
    ) -> SymbolPartial<'s> {
        let mut partial = SymbolPartial::default();
        while let Some(i) = items.next() {
            let shard = shards[i];
            let mut counts = ShardCounts {
                declarations: 0,
                languages: vec![0; usize::from(shard.reader.language_count())],
            };
            let complete = self.shard(shard, &mut counts, &mut partial, items, meter);
            partial.totals.add(shard, counts);
            if !complete {
                break;
            }
        }
        partial
    }

    /// Scans the candidates of one shard, counting its matching declarations in `counts`;
    /// returns false when the scan stopped: `meter` stopped, or the thread's totals would not fit
    /// the response.
    fn shard<'s>(
        &self,
        shard: &'s LoadedShard,
        counts: &mut ShardCounts,
        partial: &mut SymbolPartial<'s>,
        items: &mut dyn Items,
        meter: &mut WorkMeter,
    ) -> bool {
        meter.summary_mut().artifacts_examined += 1;
        #[cfg(feature = "allocation-profile")]
        crate::measurements::update(|c| c.shard_files_touched += 1);
        let Some(candidates) = self.name.symbol_candidates(&shard.reader, meter) else {
            return false;
        };
        items.prepared(
            &|| u64::from(candidates.len()) * SYMBOL_CANDIDATE_BYTES,
            meter,
        );
        // Charge bitmap traversal, including words that emit no ordinals.
        if !meter.spend(u64::from(shard.reader.symbol_count()).div_ceil(64)) {
            return false;
        }

        let repository_id = shard.reference().content().repository_id;
        let mut current: Option<(u32, bool)> = None;
        // Traits and filename stem of the current file, computed at its first hit.
        let mut priors: Option<(FileTraits, &str)> = None;
        for symbol_ordinal in candidates.iter() {
            if !meter.spend(1) {
                return false;
            }

            let symbol = shard.reader.symbol(symbol_ordinal);
            let ordinal = symbol.file();
            let file = shard.reader.file(ordinal);

            // The path, language and size filters run once per file, at its first candidate.
            if current.is_none_or(|(previous, ..)| previous != ordinal) {
                let path_matches = if let Some(path) = self.path {
                    let Some(matched) = path.match_single_text(file.path().as_bytes(), meter)
                    else {
                        return false;
                    };
                    matched.is_some()
                } else {
                    true
                };
                let language = self
                    .language
                    .is_none_or(|language| file.language().eq_ignore_ascii_case(language));
                let accepted = if !path_matches || !language {
                    false
                } else if file.content_len() as usize > self.max_file_bytes {
                    meter.summary_mut().mark(PartialReason::FilePolicySkip);
                    false
                } else {
                    true
                };
                current = Some((ordinal, accepted));
                priors = None;
            }

            if !current.expect("candidate file checked").1 {
                continue;
            }
            let local = symbol.local_index();
            let Some(kind) = crate::content::canonical_kind(symbol.kind()) else {
                continue;
            };
            if self.kind.is_some_and(|requested| requested != kind) {
                continue;
            }

            let text = symbol.name_bytes();
            #[cfg(feature = "allocation-profile")]
            crate::measurements::update(|c| c.symbols_verified += 1);
            let Some(matched) = self.name.match_single_text(text, meter) else {
                return false;
            };
            let Some(((start, end), exact)) = matched else {
                continue;
            };

            // Charge the declaration's work: its file path plus 16 units, and a tally entry for the
            // shard's first declaration and for each language's first. Response bytes grow only for
            // tally entries the thread's totals do not hold yet.
            let id = file.language_id();
            let mut units = (file.path().len() + 16) as u64;
            let mut bytes = 0;
            if counts.declarations == 0 {
                units += TALLY_ENTRY_UNITS;
                if !partial.totals.repositories.contains_key(&repository_id) {
                    bytes += TALLY_ENTRY_BYTES;
                }
            }
            let label =
                (counts.languages[usize::from(id)] == 0).then(|| shard.reader.language_label(id));
            if let Some(label) = label {
                units += TALLY_ENTRY_UNITS + label.len() as u64;
                if !partial.totals.languages.contains_key(label) {
                    bytes += TALLY_ENTRY_BYTES + label.len();
                }
            }
            // The thread's totals would not fit the response: the scan stops before this
            // declaration.
            if partial.totals.bytes + bytes > self.room {
                meter.summary_mut().mark(PartialReason::OutputTruncated);
                return false;
            }
            if !meter.spend(units) {
                return false;
            }

            partial.totals.bytes += bytes;
            counts.declarations += 1;
            counts.languages[usize::from(id)] += 1;

            // The declaration is ranked as one definition chunk of its file.
            let (traits, stem) = *priors.get_or_insert_with(|| {
                let path = file.path();
                let stem = path
                    .rsplit('/')
                    .next()
                    .unwrap_or("")
                    .split('.')
                    .next()
                    .unwrap_or("");
                (file_traits(path), stem)
            });
            let (left, right) = crate::chunks::boundaries(text, start, end);
            let scores = [ChunkScore {
                score: 1000.0,
                start_byte: start as u32,
                end_byte: end as u32,
                is_definition: true,
                has_word_boundary: left && right,
                has_partial_boundary: left != right,
                has_case_exact: exact,
                symbol_kind_multiplier: symbol_kind_factor(kind),
            }];
            let relevance = quantize(
                StructuralScorer::new(ScoringConfig::default())
                    .score_file(
                        &scores,
                        &FilePriors {
                            traits,
                            filename_base_matches: stem.as_bytes().eq_ignore_ascii_case(text),
                            occurrence_count: 1,
                        },
                    )
                    .score,
            );

            let identity = SymbolIdentity {
                file: FilePosition {
                    repository_id,
                    partition: shard.reference().partition().expect("partition").ordinal(),
                    file_ordinal: ordinal,
                },
                ordinal: local,
            };
            let rank = SymbolRank {
                relevance,
                identity,
            };

            // Hits at or before `after` belong to an earlier page.
            if self.after.is_some_and(|after| rank <= *after) {
                continue;
            }
            let target = HydrateTarget {
                file: rank.identity.file,
                symbol_ordinal: Some(rank.identity.ordinal),
                range: symbol.byte_range(),
            };
            retain(
                &mut partial.heap,
                RetainedSymbol(SymbolLookupHit { rank, target }),
                self.page_size + 1,
            );
            meter.summary_mut().retained_results =
                meter.summary().retained_results.max(partial.heap.len());
        }
        true
    }
}

/// Adds `candidate` to `heap`, which keeps the `cap` least candidates.
fn retain<T: Ord>(heap: &mut BinaryHeap<T>, candidate: T, cap: usize) {
    if heap.len() < cap {
        heap.push(candidate);
    } else if heap.peek().is_some_and(|worst| candidate < *worst) {
        heap.pop();
        heap.push(candidate);
    }
}
