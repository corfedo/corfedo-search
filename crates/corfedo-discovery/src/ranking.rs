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
use corfedo_shard::{ModuleCategory, ModuleField, ModuleList, ModulePostings, field_norm};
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

/// A segment a ranking reads: its parts and the lists of the terms it holds, by term and field.
struct Found<'a> {
    parts: Vec<PartView>,
    lists: Vec<(usize, ModuleField, ModuleList<'a>)>,
}

/// One list's postings during scoring.
struct Cursor<'a> {
    term: usize,
    field: ModuleField,
    current: Option<(u32, u32)>,
    postings: ModulePostings<'a>,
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

/// Ranks the in-scope modules of the chosen builds that match any term. Each term lookup in a
/// segment costs a work unit, and so does each module the scoring visits in a segment with
/// in-scope builds; counting a term's modules in a segment that also holds builds that are not
/// chosen costs one unit per posting, and lists without chosen modules are not visited.
/// Returns at most [`MODULE_DEPTH`] modules, or `None` when the meter stops the ranking.
fn rank_text(
    snapshot: &DiscoverySnapshot,
    rank: &RankScope,
    terms: &[String],
    named: &BTreeMap<RepositoryId, f32>,
    meter: &mut WorkMeter,
) -> Option<Vec<Ranked>> {
    let view = &snapshot.view;
    let mut top = Top::new(MODULE_DEPTH);
    if view.modules == 0 {
        return Some(top.into_sorted_vec());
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
            if !meter.spend(1) {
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
    let weights: Vec<[Option<Weight>; corfedo_shard::MODULE_FIELDS]> = df
        .iter()
        .map(|df| {
            std::array::from_fn(|f| {
                (df[f] > 0)
                    .then(|| Weight::new(df[f], view.modules, means[f], boost(ModuleField::ALL[f])))
            })
        })
        .collect();
    // Per term, the best field score and the sum of its field scores for the module scored.
    let mut accumulated = vec![(0.0f32, 0.0f32, false); terms.len()];
    for Found { parts, lists } in found {
        let scored = |p: &PartView| {
            p.chosen.is_some_and(|c| {
                rank.scope
                    .contains_repository(view.chosen[c].pin.repository_id)
            })
        };
        if !parts.iter().any(scored) {
            continue;
        }
        let mut cursors: Vec<Cursor<'_>> = lists
            .into_iter()
            .map(|(term, field, list)| {
                let mut postings = list.postings();
                Cursor {
                    term,
                    field,
                    current: postings.next(),
                    postings,
                }
            })
            .collect();
        let mut part = 0usize;
        while let Some(module) = cursors
            .iter()
            .filter_map(|c| c.current.map(|(m, _)| m))
            .min()
        {
            if !meter.spend(1) {
                return None;
            }
            while part < parts.len() && parts[part].base + parts[part].count <= module {
                part += 1;
            }
            let Some(p) = parts.get(part).filter(|p| scored(p)) else {
                for c in cursors
                    .iter_mut()
                    .filter(|c| c.current.is_some_and(|(m, _)| m == module))
                {
                    c.current = c.postings.next();
                }
                continue;
            };
            let chosen_index = p.chosen.expect("scored part");
            let chosen = &view.chosen[chosen_index];
            let local = module - p.base;
            let record = chosen.index().module(local);
            for c in cursors.iter_mut() {
                let Some((m, frequency)) = c.current else {
                    continue;
                };
                if m != module {
                    continue;
                }
                let weight = weights[c.term][c.field.index()]
                    .as_ref()
                    .expect("a list of a chosen module counts in its document frequency");
                let s = weight.score(record.norms[c.field.index()], frequency);
                let a = &mut accumulated[c.term];
                if a.2 {
                    a.0 = a.0.max(s);
                    a.1 += s;
                } else {
                    *a = (s, s, true);
                }
                c.current = c.postings.next();
            }
            let mut raw = 0.0f32;
            for a in accumulated.iter_mut().filter(|a| a.2) {
                raw += a.0 + (a.1 - a.0) * TIE_BREAKER;
                *a = (0.0, 0.0, false);
            }
            let quality = (f64::from(record.quality_millis) / 1000.0) as f32;
            let mut score = raw / (raw + SATURATION) * (1.0 + quality * 0.25);
            if rank.prefer_tests && record.category == ModuleCategory::Tests {
                score *= TEST_PREFERENCE;
            } else if record.category != ModuleCategory::Source {
                score *= NON_SOURCE;
            }
            if let Some(coverage) = named.get(&chosen.pin.repository_id) {
                score *= 1.0 + NAME_LIFT * coverage;
            }
            top.push(Ranked {
                score,
                ordinal: chosen.base + u64::from(local),
                chosen: chosen_index,
                module: local,
            });
        }
    }
    Some(top.into_sorted_vec())
}
