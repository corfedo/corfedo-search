//! The module ranking of a search step over a tenant's module index.
//!
//! The module text is ranked as given: its stemmed code-analyzer tokens are the terms. A module's
//! raw score sums over the distinct terms the best of the term's boosted BM25 field scores plus
//! 0.1 times the others (a disjunction max), with BM25's k1 1.2 and b 0.75, Lucene's field norms
//! and the statistics of the chosen builds: their module count, each field's mean length and
//! each term's document frequency per field. A module scores
//! `raw / (raw + 15) × (1 + quality / 4)`, × 2 when it is a test module and the step prefers
//! tests, otherwise × 0.7 when it is not source.
//!
//! The terms name a repository when they contain every term of its leaf (the name's last
//! segment) or of its organization (the segment before it); a leaf match leaves out the
//! organization-only matches of the same namespace. A named repository's modules score
//! × `1 + 0.2 × c`, where `c` is the share of the text's distinct terms its matched name parts
//! cover: a misread name is bounded by the rest of the text instead of overriding it. The read
//! scope filters candidates and does not change the statistics. Ties are broken by repository id
//! and path. Scores never leave this module.
use crate::{
    index::{self, DiscoverySnapshot},
    segment::Segment,
    *,
};
use corfedo_model::*;
use corfedo_shard::{
    ModuleCategory, ModuleField, ModuleList, ModulePostings, ModuleRecords, field_norm,
};
use corfedo_tokenizer::{analyze_spans, build_stemmed_code_analyzer};
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

const K1: f32 = 1.2;
const B: f32 = 0.75;
const TIE_BREAKER: f32 = 0.1;
const SATURATION: f32 = 15.0;
const NON_SOURCE: f32 = 0.7;
/// The factor of test modules when the step prefers tests (instead of [`NON_SOURCE`]).
const TEST_PREFERENCE: f32 = 2.0;
/// The factor of a named repository's modules at full coverage is `1 + NAME_LIFT`.
const NAME_LIFT: f32 = 0.2;
/// Terms of the module text that are ranked, at most.
const MAX_QUERY_TERMS: usize = 128;
/// Bytes of the module text that are ranked, at most.
const MAX_QUERY_BYTES: usize = 4096;
/// Modules a search step's module ranking returns, at most; the files of these modules carry a
/// module rank.
pub const MODULE_DEPTH: usize = 100;

/// A scored module; smaller ranks first (score descending, then ordinal).
#[derive(Debug, Clone, Copy)]
struct Ranked {
    score: f32,
    ordinal: u64,
    /// The chosen build and its module.
    chosen: usize,
    module: u32,
}

impl PartialEq for Ranked {
    fn eq(&self, rhs: &Self) -> bool {
        self.cmp(rhs) == std::cmp::Ordering::Equal
    }
}

impl Eq for Ranked {}
impl Ord for Ranked {
    fn cmp(&self, rhs: &Self) -> std::cmp::Ordering {
        rhs.score
            .total_cmp(&self.score)
            .then(self.ordinal.cmp(&rhs.ordinal))
    }
}

impl PartialOrd for Ranked {
    fn partial_cmp(&self, rhs: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(rhs))
    }
}

/// The best `limit` modules seen.
struct Top {
    limit: usize,
    heap: BinaryHeap<Ranked>,
}

impl Top {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            heap: BinaryHeap::new(),
        }
    }

    fn push(&mut self, candidate: Ranked) {
        if self.heap.len() < self.limit {
            self.heap.push(candidate);
        } else if self.heap.peek().is_some_and(|worst| candidate < *worst) {
            self.heap.pop();
            self.heap.push(candidate);
        }
    }

    fn into_sorted_vec(self) -> Vec<Ranked> {
        self.heap.into_sorted_vec()
    }
}

impl DiscoverySnapshot {
    /// The first [`MODULE_DEPTH`] modules of `scope`'s repositories in rank order for the
    /// module text, spending its work from `meter`; `Stopped` when the meter stops the
    /// ranking. A text over the limits is ranked as its
    /// longest prefix that ends at the end of an analyzed term and holds at most
    /// [`MAX_QUERY_TERMS`] terms and [`MAX_QUERY_BYTES`] bytes. A text without terms ranks
    /// nothing. A scope of another tenant is invalid.
    pub fn rank_modules(
        &self,
        scope: &ReadScope,
        text: &str,
        prefer_tests: bool,
        meter: &mut WorkMeter,
    ) -> Result<ModuleRanking, DiscoveryError> {
        if scope.tenant_id() != self.tenant_id() {
            return Err(DiscoveryError::Invalid("module ranking scope"));
        }
        if text.is_empty() {
            return Ok(ModuleRanking::Ranked(vec![]));
        }
        let mut tokens = analyze_spans(&mut build_stemmed_code_analyzer(), text);
        let text = if tokens.len() > MAX_QUERY_TERMS || text.len() > MAX_QUERY_BYTES {
            tokens.truncate(MAX_QUERY_TERMS);
            tokens.retain(|(_, span)| span.end <= MAX_QUERY_BYTES);
            let cut = &text[..tokens.last().map_or(0, |(_, span)| span.end)];
            if cut.is_empty() {
                return Ok(ModuleRanking::Ranked(vec![]));
            }
            cut
        } else {
            text
        };
        let mut seen = BTreeSet::new();
        let terms: Vec<String> = tokens
            .into_iter()
            .map(|(term, _)| term)
            .filter(|t| seen.insert(t.clone()))
            .collect();
        let rank = RankScope {
            scope,
            prefer_tests,
        };
        if !meter.spend(text.len() as u64 + 1) {
            return Ok(ModuleRanking::Stopped);
        }
        let Some(named) = named_repositories(self, &rank, &terms, meter) else {
            return Ok(ModuleRanking::Stopped);
        };
        if terms.is_empty() {
            return Ok(ModuleRanking::Ranked(vec![]));
        }
        let Some(ranked) = rank_text(self, &rank, &terms, &named, meter) else {
            return Ok(ModuleRanking::Stopped);
        };
        Ok(ModuleRanking::Ranked(
            ranked
                .iter()
                .map(|r| {
                    let chosen = &self.view.chosen[r.chosen];
                    ModuleKey {
                        repository_id: chosen.pin.repository_id,
                        directory: chosen.index().module(r.module).path.to_owned(),
                    }
                })
                .collect(),
        ))
    }
}

/// What a ranking takes from its step: the modules it may rank, those of the read scope's
/// repositories, and the test preference.
struct RankScope<'a> {
    scope: &'a ReadScope,
    prefer_tests: bool,
}

/// The in-scope repositories the terms name, with the share of the distinct terms their
/// matched name parts cover; `None` when the budget stops. A name part (the leaf or the
/// organization) matches when the terms contain all its terms; a leaf match leaves out the
/// organization-only matches of the same namespace.
fn named_repositories(
    snapshot: &DiscoverySnapshot,
    rank: &RankScope,
    terms: &[String],
    meter: &mut WorkMeter,
) -> Option<BTreeMap<RepositoryId, f32>> {
    let present: BTreeSet<&str> = terms.iter().map(String::as_str).collect();
    let mut candidates: BTreeSet<&RepositoryId> = BTreeSet::new();
    for term in terms {
        let ids = snapshot.view.names.get(term).map_or(&[][..], Vec::as_slice);
        if !meter.spend(ids.len() as u64 + 1) {
            return None;
        }
        candidates.extend(ids);
    }
    let covers =
        |part: &[String]| !part.is_empty() && part.iter().all(|t| present.contains(t.as_str()));
    let matched: Vec<(RepositoryId, &index::Repository, bool, bool)> = candidates
        .into_iter()
        .filter(|id| rank.scope.contains_repository(**id))
        .map(|id| {
            let r = &snapshot.view.repositories[id];
            (*id, r, covers(&r.leaf), covers(&r.organization))
        })
        .filter(|(_, _, leaf, organization)| *leaf || *organization)
        .collect();
    let leaf_namespaces: BTreeSet<&str> = matched
        .iter()
        .filter(|m| m.2)
        .map(|m| m.1.namespace.as_str())
        .collect();
    let mut named = BTreeMap::new();
    for (id, repository, leaf, organization) in matched {
        if !leaf && leaf_namespaces.contains(repository.namespace.as_str()) {
            continue;
        }
        let mut covered = BTreeSet::new();
        if leaf {
            covered.extend(&repository.leaf);
        }
        if organization {
            covered.extend(&repository.organization);
        }
        named.insert(id, covered.len() as f32 / terms.len() as f32);
    }
    Some(named)
}

/// The BM25 weight of one field of one term, as Lucene's and Tantivy's `Bm25Weight` compute it:
/// `idf × (1 + k1) × boost` and, per field norm, `k1 × (1 − b + b × length / mean length)`.
struct Weight {
    weight: f32,
    cache: [f32; 256],
}

impl Weight {
    fn new(df: u64, modules: u64, mean: f32, boost: f32) -> Self {
        let x = ((modules - df) as f32 + 0.5) / (df as f32 + 0.5);
        let idf = (1.0 + x).ln();
        let weight = idf * (1.0 + K1) * boost;
        let cache =
            std::array::from_fn(|id| K1 * (1.0 - B + B * field_norm(id as u8) as f32 / mean));
        Self { weight, cache }
    }

    #[inline]
    fn score(&self, norm: u8, frequency: u32) -> f32 {
        let frequency = frequency as f32;
        self.weight * (frequency / (frequency + self.cache[norm as usize]))
    }
}

/// Boost of a field's term score within each term's disjunction.
fn boost(field: ModuleField) -> f32 {
    match field {
        ModuleField::Surface => 1.5,
        ModuleField::Concepts => 2.0,
        ModuleField::Identifiers => 1.5,
        ModuleField::Imports => 0.75,
    }
}

/// A segment part's chosen build, if it is one.
#[derive(Clone, Copy)]
struct PartView {
    base: u32,
    count: u32,
    chosen: Option<usize>,
}

/// A term's list in one field.
type TermList<'a> = (usize, ModuleField, ModuleList<'a>);

/// A segment a ranking reads: its parts and the lists of the terms it holds, by term and field.
struct Found<'a> {
    parts: Vec<PartView>,
    lists: Vec<TermList<'a>>,
}

/// Modules a scoring window covers; its accumulators take 48 KiB.
const WINDOW: usize = 4096;
const WINDOW_WORDS: usize = WINDOW / 64;
/// Postings scoring reserves at a time, ahead of scoring them; the meter's cancellation, deadline
/// and limit are checked once per reservation.
const RESERVED_POSTINGS: u64 = 4096;

/// One list's postings during scoring: its term, field, next posting and the part that holds it.
struct Run<'a> {
    term: usize,
    field: ModuleField,
    current: Option<(u32, u32)>,
    postings: ModulePostings<'a>,
    part: usize,
}

/// The modules of `list` in chosen parts, spending one unit per posting; `None` when the meter
/// stops.
fn chosen_postings(list: ModuleList<'_>, parts: &[PartView], meter: &mut WorkMeter) -> Option<u64> {
    if !meter.spend(u64::from(list.count())) {
        return None;
    }
    let mut part = 0;
    let mut count = 0;
    for (module, _) in list.postings() {
        while part < parts.len() && parts[part].base + parts[part].count <= module {
            part += 1;
        }
        if parts.get(part).is_some_and(|p| p.chosen.is_some()) {
            count += 1;
        }
    }
    Some(count)
}

/// What scoring reads besides the lists: the snapshot's view, the step, the named
/// repositories and each term's field weights, and the best modules it fills.
struct Scoring<'s, 'v> {
    view: &'v index::View,
    rank: &'s RankScope<'s>,
    named: &'s BTreeMap<RepositoryId, f32>,
    weights: Vec<[Option<Weight>; corfedo_shard::MODULE_FIELDS]>,
    top: Top,
}

impl Scoring<'_, '_> {
    /// Whether part `p` holds a chosen build of the read scope.
    fn scored(&self, p: &PartView) -> bool {
        p.chosen.is_some_and(|c| {
            self.rank
                .scope
                .contains_repository(self.view.chosen[c].pin.repository_id)
        })
    }

    /// Scores the modules of `parts` in `lists`, whose modules are numbered from the parts'
    /// bases, spending one unit per posting, reserved [`RESERVED_POSTINGS`] at a time before
    /// they are scored (each list decodes one posting ahead); `None` when the meter stops. The lists are read a window of [`WINDOW`] modules at a time, term by term:
    /// a term's field scores are added in field order and the terms' scores in term order, the
    /// order of a module-at-a-time union, so a module's score does not depend on the window.
    fn score(
        &mut self,
        parts: &[PartView],
        mut lists: Vec<TermList<'_>>,
        meter: &mut WorkMeter,
    ) -> Option<()> {
        let mut unreserved: u64 = lists.iter().map(|(_, _, l)| u64::from(l.count())).sum();
        let mut reserved = 0u64;
        lists.sort_by_key(|(term, field, _)| (*term, field.index()));
        let view = self.view;
        // The module records of each scored part; the postings of other parts are read and skipped.
        let records: Vec<Option<ModuleRecords<'_>>> = (parts.iter())
            .map(|p| {
                self.scored(p).then(|| {
                    view.chosen[p.chosen.expect("scored part")]
                        .index()
                        .records()
                })
            })
            .collect();
        let mut runs: Vec<Run<'_>> = lists
            .into_iter()
            .map(|(term, field, list)| {
                let mut postings = list.postings();
                Run {
                    term,
                    field,
                    current: postings.next(),
                    postings,
                    part: 0,
                }
            })
            .collect();
        // Per window module: the current term's best field score and sum of field scores, and
        // the raw score of the terms folded so far; bits of the modules the term and the
        // window's terms matched.
        let mut best = vec![0.0f32; WINDOW];
        let mut sum = vec![0.0f32; WINDOW];
        let mut raw = vec![0.0f32; WINDOW];
        let mut term_bits = [0u64; WINDOW_WORDS];
        let mut matched = [0u64; WINDOW_WORDS];
        let mut part = 0usize;
        while let Some(first) = runs.iter().filter_map(|r| r.current.map(|(m, _)| m)).min() {
            let base = first - first % WINDOW as u32;
            let end = u64::from(base) + WINDOW as u64;
            for term_runs in runs.chunk_by_mut(|a, b| a.term == b.term) {
                let term = term_runs[0].term;
                for run in term_runs {
                    while let Some((module, frequency)) = run.current {
                        if u64::from(module) >= end {
                            break;
                        }
                        if reserved == 0 {
                            reserved = unreserved.min(RESERVED_POSTINGS);
                            unreserved -= reserved;
                            if !meter.spend(reserved) {
                                return None;
                            }
                        }
                        reserved -= 1;
                        while run.part < parts.len()
                            && parts[run.part].base + parts[run.part].count <= module
                        {
                            run.part += 1;
                        }
                        if let Some(Some(records)) = records.get(run.part) {
                            let weight = self.weights[term][run.field.index()].as_ref().expect(
                                "a list of a chosen module counts in its document frequency",
                            );
                            let norm = records.norm(module - parts[run.part].base, run.field);
                            let s = weight.score(norm, frequency);
                            let k = (module - base) as usize;
                            let (word, bit) = (k / 64, 1u64 << (k % 64));
                            if term_bits[word] & bit != 0 {
                                best[k] = best[k].max(s);
                                sum[k] += s;
                            } else {
                                term_bits[word] |= bit;
                                best[k] = s;
                                sum[k] = s;
                            }
                        }
                        run.current = run.postings.next();
                    }
                }
                for (word, bits) in term_bits.iter_mut().enumerate() {
                    let mut x = std::mem::take(bits);
                    matched[word] |= x;
                    while x != 0 {
                        let k = word * 64 + x.trailing_zeros() as usize;
                        x &= x - 1;
                        raw[k] += best[k] + (sum[k] - best[k]) * TIE_BREAKER;
                    }
                }
            }
            for (word, bits) in matched.iter_mut().enumerate() {
                let mut x = std::mem::take(bits);
                while x != 0 {
                    let k = word * 64 + x.trailing_zeros() as usize;
                    x &= x - 1;
                    let module = base + k as u32;
                    while parts[part].base + parts[part].count <= module {
                        part += 1;
                    }
                    let p = parts[part];
                    let part_records = records[part].expect("a matched module's part is scored");
                    let chosen_index = p.chosen.expect("scored part");
                    let chosen = &view.chosen[chosen_index];
                    let local = module - p.base;
                    let module_raw = std::mem::take(&mut raw[k]);
                    let (quality_millis, category) = part_records.attributes(local);
                    let quality = (f64::from(quality_millis) / 1000.0) as f32;
                    let mut score = module_raw / (module_raw + SATURATION) * (1.0 + quality * 0.25);
                    if self.rank.prefer_tests && category == ModuleCategory::Tests {
                        score *= TEST_PREFERENCE;
                    } else if category != ModuleCategory::Source {
                        score *= NON_SOURCE;
                    }
                    if let Some(coverage) = self.named.get(&chosen.pin.repository_id) {
                        score *= 1.0 + NAME_LIFT * coverage;
                    }
                    self.top.push(Ranked {
                        score,
                        ordinal: chosen.base + u64::from(local),
                        chosen: chosen_index,
                        module: local,
                    });
                }
            }
        }
        Some(())
    }
}

/// Ranks the in-scope modules of the chosen builds that match any term. The statistics are
/// those of every chosen build: each term lookup in a segment costs [`corfedo_shard::ModuleTerms::lookup_cost`]
/// units, and counting a term's modules in a segment that also holds builds that are not
/// chosen costs one unit per posting. Scoring reads, per segment with in-scope builds, either
/// the segment's lists or, when fewer units, the term lists of each in-scope build's own index,
/// and spends one unit per posting it reads. Lists without chosen modules are not read. Returns
/// at most [`MODULE_DEPTH`] modules, or `None` when the meter stops the ranking.
fn rank_text(
    snapshot: &DiscoverySnapshot,
    rank: &RankScope,
    terms: &[String],
    named: &BTreeMap<RepositoryId, f32>,
    meter: &mut WorkMeter,
) -> Option<Vec<Ranked>> {
    let view = &snapshot.view;
    if view.modules == 0 {
        return Some(Top::new(MODULE_DEPTH).into_sorted_vec());
    }
    let mut df = vec![[0u64; corfedo_shard::MODULE_FIELDS]; terms.len()];
    let mut found: Vec<Found<'_>> = vec![];
    for segment in &snapshot.segments {
        let parts: Vec<PartView> = (segment.parts().iter())
            .map(|p| PartView {
                base: p.base,
                count: p.count,
                chosen: view.chosen_of.get(&p.build).copied(),
            })
            .collect();
        if parts.iter().all(|p| p.chosen.is_none()) {
            continue;
        }
        let all_chosen = parts.iter().all(|p| p.chosen.is_some());
        let index = Segment::terms(segment);
        let mut lists = vec![];
        for (t, term) in terms.iter().enumerate() {
            if !meter.spend(index.lookup_cost()) {
                return None;
            }
            let Some(entry) = index.lookup(term.as_bytes()) else {
                continue;
            };
            for field in ModuleField::ALL {
                let Some(list) = entry.lists[field.index()] else {
                    continue;
                };
                let chosen = if all_chosen {
                    u64::from(list.count())
                } else {
                    chosen_postings(list, &parts, meter)?
                };
                // A list without chosen modules adds nothing to score.
                if chosen > 0 {
                    df[t][field.index()] += chosen;
                    lists.push((t, field, list));
                }
            }
        }
        if !lists.is_empty() {
            found.push(Found { parts, lists });
        }
    }
    let means: [f32; corfedo_shard::MODULE_FIELDS] =
        std::array::from_fn(|f| view.field_tokens[f] as f32 / view.modules as f32);
    let mut scoring = Scoring {
        view,
        rank,
        named,
        weights: df
            .iter()
            .map(|df| {
                std::array::from_fn(|f| {
                    (df[f] > 0).then(|| {
                        Weight::new(df[f], view.modules, means[f], boost(ModuleField::ALL[f]))
                    })
                })
            })
            .collect(),
        top: Top::new(MODULE_DEPTH),
    };
    for Found { parts, lists } in found {
        let scored: Vec<PartView> = parts
            .iter()
            .copied()
            .filter(|p| scoring.scored(p))
            .collect();
        if scored.is_empty() {
            continue;
        }
        // Only terms with lists in the segment can be in its builds' own term lists.
        let mut matched: Vec<usize> = lists.iter().map(|(t, _, _)| *t).collect();
        matched.dedup();
        // The segment's postings against a lookup of each matched term in every in-scope build
        // and the in-scope share of the postings, estimated by the builds' share of modules.
        let merged: u64 = lists.iter().map(|(_, _, l)| u64::from(l.count())).sum();
        let modules: u64 = parts.iter().map(|p| u64::from(p.count)).sum();
        let in_scope: u64 = scored.iter().map(|p| u64::from(p.count)).sum();
        let lookups: u64 = (scored.iter())
            .map(|p| {
                matched.len() as u64
                    * view.chosen[p.chosen.expect("scored")]
                        .index()
                        .terms()
                        .lookup_cost()
            })
            .sum();
        let own = u128::from(lookups)
            + u128::from(merged) * u128::from(in_scope) / u128::from(modules.max(1));
        if parts.len() == 1 || u128::from(merged) <= own {
            scoring.score(&parts, lists, meter)?;
            continue;
        }
        for p in scored {
            let chosen = &view.chosen[p.chosen.expect("scored part")];
            let index = chosen.index().terms();
            let mut lists = vec![];
            for &t in &matched {
                if !meter.spend(index.lookup_cost()) {
                    return None;
                }
                let Some(entry) = index.lookup(terms[t].as_bytes()) else {
                    continue;
                };
                for field in ModuleField::ALL {
                    if let Some(list) = entry.lists[field.index()] {
                        lists.push((t, field, list));
                    }
                }
            }
            let own = [PartView { base: 0, ..p }];
            scoring.score(&own, lists, meter)?;
        }
    }
    Some(scoring.top.into_sorted_vec())
}
