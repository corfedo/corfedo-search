//! The module ranking of a search step over a tenant's module index.
//!
//! The module text is ranked as given: its stemmed code-analyzer tokens are the terms. Per
//! distinct term a `DisjunctionMaxQuery` (tie breaker 0.1) of the boosted field term queries,
//! `Should` across tokens; BM25 with the index's statistics. A module scores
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
    index::{Category, DiscoverySnapshot, Repository},
    schema::EvidenceField,
    *,
};
use corfedo_model::*;
use corfedo_tokenizer::{analyze_spans, build_stemmed_code_analyzer};
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use tantivy::{
    DocSet, TERMINATED, Term,
    query::{
        BooleanQuery, BoostQuery, DisjunctionMaxQuery, EnableScoring, Occur, Query, TermQuery,
    },
    schema::IndexRecordOption,
};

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
    ordinal: u32,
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
        let Some(ranked) = rank_text(self, &rank, &terms, &named, meter)? else {
            return Ok(ModuleRanking::Stopped);
        };
        Ok(ModuleRanking::Ranked(
            ranked
                .iter()
                .map(|c| self.modules[c.ordinal as usize].key())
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

/// The query of the distinct terms.
fn text_query(snapshot: &DiscoverySnapshot, terms: &[String]) -> BooleanQuery {
    BooleanQuery::new(
        terms
            .iter()
            .map(|token| {
                let disjuncts = EvidenceField::ALL
                    .iter()
                    .map(|f| {
                        Box::new(BoostQuery::new(
                            Box::new(TermQuery::new(
                                Term::from_field_text(snapshot.fields.text[*f as usize], token),
                                IndexRecordOption::WithFreqs,
                            )),
                            f.boost(),
                        )) as Box<dyn Query>
                    })
                    .collect();
                (
                    Occur::Should,
                    Box::new(DisjunctionMaxQuery::with_tie_breaker(
                        disjuncts,
                        TIE_BREAKER,
                    )) as Box<dyn Query>,
                )
            })
            .collect(),
    )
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
        let ids = snapshot.names.get(term).map_or(&[][..], Vec::as_slice);
        if !meter.spend(ids.len() as u64 + 1) {
            return None;
        }
        candidates.extend(ids);
    }
    let covers =
        |part: &[String]| !part.is_empty() && part.iter().all(|t| present.contains(t.as_str()));
    let matched: Vec<(RepositoryId, &Repository, bool, bool)> = candidates
        .into_iter()
        .filter(|id| rank.scope.contains_repository(**id))
        .map(|id| {
            let r = &snapshot.repositories[id];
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

/// Ranks the in-scope modules matching any term; one work unit per scored module. Returns at
/// most [`MODULE_DEPTH`] modules, or `None` when the meter stops the ranking.
fn rank_text(
    snapshot: &DiscoverySnapshot,
    rank: &RankScope,
    terms: &[String],
    named: &BTreeMap<RepositoryId, f32>,
    meter: &mut WorkMeter,
) -> Result<Option<Vec<Ranked>>, DiscoveryError> {
    let mut top = Top::new(MODULE_DEPTH);
    let weight = text_query(snapshot, terms)
        .weight(EnableScoring::enabled_from_searcher(&snapshot.searcher))?;
    for (segment, reader) in snapshot.searcher.segment_readers().iter().enumerate() {
        let ordinals = &snapshot.ordinals[segment];
        let mut scorer = weight.scorer(reader, 1.0)?;
        let mut doc = scorer.doc();
        while doc != TERMINATED {
            if !meter.spend(1) {
                return Ok(None);
            }
            let ordinal = ordinals[doc as usize];
            let module = &snapshot.modules[ordinal as usize];
            if rank.scope.contains_repository(module.repository_id) {
                let quality = (f64::from(module.quality_millis) / 1000.0) as f32;
                let raw = scorer.score();
                let mut score = raw / (raw + SATURATION) * (1.0 + quality * 0.25);
                if rank.prefer_tests && module.category == Category::Tests {
                    score *= TEST_PREFERENCE;
                } else if module.category != Category::Source {
                    score *= NON_SOURCE;
                }
                if let Some(coverage) = named.get(&module.repository_id) {
                    score *= 1.0 + NAME_LIFT * coverage;
                }
                top.push(Ranked { score, ordinal });
            }
            doc = scorer.advance();
        }
    }
    Ok(Some(top.into_sorted_vec()))
}
