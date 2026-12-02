//! Selection: the term factors of each repository's build, the rank of each candidate, and the
//! best ranks of the scope strictly after a position.
//!
//! A repository's factors come from the statistics of its pinned build over every shard of the
//! build, also shards the superindex excludes. A candidate's evidence comes from token postings
//! ([`tokens::file_evidence`]), its definition factor from the symbol table ([`declarations`]),
//! its prior from its file record and its module factor from the module ranking; the score and
//! the rank are [`crate::score`]'s.
//!
//! The statistics are computed per repository and a pass scores per shard, on the calling thread
//! and, with a [`WorkerPool`], on extra workers that take the following repositories or shards
//! as the pool grants them. Each thread of a pass keeps the best ranks of the shards it takes,
//! and the pass keeps the best of those; the factors and the kept ranks do not depend on which
//! thread took a repository or a shard. A stop in one repository or shard ends the statistics or
//! the pass: no thread takes another.
//!
//! Work units: the token-postings lookups as [`tokens`] charges them, the declaration lookups as
//! [`declarations`] charges them, the candidate sets as the plan charges them, and one unit per
//! candidate scored, reserved before it is scored.
use super::walk::fan_out_size;
use super::*;
use crate::plan::ShardContext;
use crate::plan::postings::conjunction_each;
use crate::plan::sets::Candidates;
use crate::plan::tokens::{self, TermForms, TokenEvidence};
use crate::score;
use corfedo_query::analysis::{Term, TermKind, TraitPreference};
use corfedo_shard::{ShardReader, SymbolView};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

/// Whether `symbol` declares `name` ([`corfedo_shard::SymbolView::declares_name`]), compared
/// ASCII case-insensitively unless `case`. An impl block declares no name.
pub(super) fn declares(symbol: SymbolView<'_>, name: &str, case: bool) -> bool {
    let declared = symbol.name_bytes();
    symbol.declares_name()
        && if case {
            declared == name.as_bytes()
        } else {
            declared.eq_ignore_ascii_case(name.as_bytes())
        }
}

/// Calls `found` with each symbol of `reader` that declares `name` under `case` ([`declares`]),
/// in ascending symbol ordinal; `None` when the work stopped. A name of at least three bytes
/// walks the rarest of its symbol-name trigram lists, seeks the others and compares the names of
/// the symbols on all of them. A shorter name has no trigram, so the name of every symbol of its
/// length is compared. A comparison is charged one unit and the bytes of `name`.
pub(super) fn declarations<'r>(
    reader: &'r ShardReader,
    name: &str,
    case: bool,
    meter: &mut WorkMeter,
    mut found: impl FnMut(SymbolView<'r>),
) -> Option<()> {
    let len = name.len() as u64;
    let mut compare = |ordinal: u32, meter: &mut WorkMeter| {
        let symbol = reader.symbol(ordinal);
        if !meter.spend(1 + len) {
            return None;
        }
        if declares(symbol, name, case) {
            found(symbol);
        }
        Some(())
    };
    if name.len() >= 3 {
        if !meter.spend(len) {
            return None;
        }
        let mut keys: Vec<u32> = corfedo_shard::grams::trigram_keys(name.as_bytes()).collect();
        keys.sort_unstable();
        keys.dedup();
        conjunction_each(reader.symbol_postings(), &keys, meter, compare)
    } else {
        if !meter.spend(u64::from(reader.symbol_count())) {
            return None;
        }
        for ordinal in 0..reader.symbol_count() {
            if reader.symbol(ordinal).name_bytes().len() == name.len() {
                compare(ordinal, meter)?;
            }
        }
        Some(())
    }
}

/// Per file of `reader` that declares `name` under `case` ([`declarations`]), in ordinal order,
/// the greatest kind factor among those declarations: the `definition` of a symbol term with
/// text `name`; `None` when the work stopped.
fn definitions(
    reader: &ShardReader,
    name: &str,
    case: bool,
    meter: &mut WorkMeter,
) -> Option<Vec<(u32, f64)>> {
    let mut found: Vec<(u32, f64)> = Vec::new();
    declarations(reader, name, case, meter, |symbol| {
        if let Some(kind) = crate::content::canonical_kind(symbol.kind()) {
            found.push((symbol.file(), score::definition_factor(kind)));
        }
    })?;
    found.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(b.1.total_cmp(&a.1)));
    found.dedup_by_key(|(file, _)| *file);
    Some(found)
}

/// A term's evidence and definition factors in one shard, read in ascending file ordinal.
struct TermLookup {
    /// The files with evidence, in ordinal order.
    evidence: Vec<(u32, TokenEvidence)>,
    /// The files with a definition factor, in ordinal order.
    definitions: Vec<(u32, f64)>,
    at: (usize, usize),
}

impl TermLookup {
    /// The evidence and the definition factor of file `ordinal`, which follows the files asked
    /// before.
    fn of(&mut self, ordinal: u32) -> (TokenEvidence, f64) {
        fn seek<T: Copy + Default>(list: &[(u32, T)], at: &mut usize, ordinal: u32) -> T {
            while list.get(*at).is_some_and(|(file, _)| *file < ordinal) {
                *at += 1;
            }
            match list.get(*at) {
                Some((file, value)) if *file == ordinal => *value,
                _ => T::default(),
            }
        }
        (
            seek(&self.evidence, &mut self.at.0, ordinal),
            seek(&self.definitions, &mut self.at.1, ordinal),
        )
    }
}

// A query has at most 128 ranking terms, one bit each of [`Kept::contents`].
const _: () = assert!(corfedo_query::analysis::MAX_TERMS <= 128);

/// A candidate a selection pass keeps: its rank, the index of its shard among the admitted
/// shards, and the ranking terms with a content count above zero in it, bit `t` for term `t`.
#[derive(PartialEq, Eq)]
pub(super) struct Kept {
    pub(super) rank: RankKey,
    pub(super) shard: usize,
    pub(super) contents: u128,
}

impl Ord for Kept {
    fn cmp(&self, rhs: &Self) -> std::cmp::Ordering {
        self.rank.cmp(&rhs.rank)
    }
}

impl PartialOrd for Kept {
    fn partial_cmp(&self, rhs: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(rhs))
    }
}

/// The result of a selection pass.
pub(super) struct Selection<'a> {
    /// The kept candidates in rank order.
    pub(super) kept: Vec<Kept>,
    /// Whether a candidate ranked after the position was not kept.
    pub(super) more: bool,
    /// Per admitted shard, its context when the pass kept a candidate of it and was asked for
    /// contexts.
    pub(super) contexts: Vec<Option<ShardContext<'a>>>,
}

/// What one thread of a selection pass keeps of the shards it takes: at most `bound` of their
/// best candidates after the position, whether it left one out, and per shard it took with a
/// kept candidate, in ascending shard index, the candidates kept of it and its context.
struct Part<'a> {
    kept: BinaryHeap<Kept>,
    more: bool,
    shards: Vec<(usize, usize, Option<ShardContext<'a>>)>,
}

impl Part<'_> {
    /// Records that a kept candidate of shard `s` was evicted; a shard without kept candidates
    /// left loses its context.
    fn evicted(&mut self, s: usize) {
        let i = self
            .shards
            .binary_search_by_key(&s, |(shard, ..)| *shard)
            .expect("the shard of a kept candidate");
        let (_, held, context) = &mut self.shards[i];
        *held -= 1;
        if *held == 0 {
            *context = None;
        }
    }
}

/// What a search's selection passes share: the plan, the admitted shards, the ranking terms with
/// their forms, the term factors per repository and the module ranks.
pub(super) struct Selector<'a> {
    pub(super) plan: &'a QueryPlan,
    /// The shards of the scope the superindex admits, in position order.
    pub(super) shards: Vec<&'a LoadedShard>,
    terms: &'a [Term],
    forms: Vec<TermForms>,
    /// Per repository with an admitted shard, in repository order, `w_t · idf_t` of its build
    /// per ranking term.
    factors: Vec<(RepositoryId, Vec<f64>)>,
    /// The module rank of each of the first [`MODULE_DEPTH`] modules of the module ranking.
    modules: HashMap<(RepositoryId, &'a str), u32>,
    preference: TraitPreference,
    /// The pool whose extra workers take repositories, shards and checks, and the tenant whose
    /// cap they count against.
    pub(super) workers: Option<&'a WorkerPool>,
    pub(super) tenant: TenantId,
}

impl<'a> Selector<'a> {
    /// The selector of `plan` over `shards`, the admitted shards of `scope`, which holds every
    /// shard of the pinned builds in position order, with the module ranking `modules`. Computes
    /// the term factors of every repository with an admitted shard, the repositories dealt to
    /// the calling thread and to extra workers of `workers`; `None` when the work stopped. With
    /// one ranking term its idf ratio is 1 in every build, so its factor is its weight and no
    /// build statistics are read.
    pub(super) fn new(
        plan: &'a QueryPlan,
        scope: &[&'a LoadedShard],
        shards: Vec<&'a LoadedShard>,
        modules: &'a [ModuleKey],
        workers: Option<&'a WorkerPool>,
        tenant: TenantId,
        meter: &mut WorkMeter,
    ) -> Option<Self> {
        let terms = plan.query().ranking_terms();
        let forms: Vec<TermForms> = terms.iter().map(TermForms::new).collect();
        let mut factors = Vec::new();
        let mut admitted: Vec<RepositoryId> = shards.iter().map(|s| shard_position(s).0).collect();
        admitted.dedup();
        if let [term] = terms {
            let factor = vec![score::weight(term.role)];
            factors = admitted.iter().map(|r| (*r, factor.clone())).collect();
        } else if !terms.is_empty() {
            let builds: Vec<&[&LoadedShard]> = scope
                .chunk_by(|a, b| shard_position(a).0 == shard_position(b).0)
                .filter(|build| admitted.binary_search(&shard_position(build[0]).0).is_ok())
                .collect();
            let stopped = AtomicBool::new(false);
            let parts =
                crate::workers::scan(workers, tenant, builds.len(), meter, |items, meter| {
                    let mut done = Vec::new();
                    while let Some(i) = items.next() {
                        if stopped.load(Ordering::Acquire) {
                            return None;
                        }
                        let spent = meter.summary().work_units;
                        let Some(statistics) = tokens::statistics(
                            builds[i].iter().map(|s| s.reader.token_postings()),
                            &forms,
                            meter,
                        ) else {
                            stopped.store(true, Ordering::Release);
                            return None;
                        };
                        let units = meter.summary().work_units - spent;
                        done.push((
                            i,
                            score::term_weights(terms, statistics.files, &statistics.df),
                        ));
                        items.prepared(&|| fan_out_size(builds[i][0], 0, units), meter);
                    }
                    Some(done)
                });
            let mut weights: Vec<Option<Vec<f64>>> = (0..builds.len()).map(|_| None).collect();
            for part in parts {
                for (i, w) in part? {
                    weights[i] = Some(w);
                }
            }
            factors = builds
                .iter()
                .zip(weights)
                .map(|(build, w)| (shard_position(build[0]).0, w.expect("every repository")))
                .collect();
        }
        let mut ranks = HashMap::new();
        for (rank, module) in modules.iter().take(MODULE_DEPTH).enumerate() {
            ranks
                .entry((module.repository_id, module.directory.as_str()))
                .or_insert(rank as u32);
        }
        Some(Self {
            plan,
            shards,
            terms,
            forms,
            factors,
            modules: ranks,
            preference: plan.query().trait_preference(),
            workers,
            tenant,
        })
    }

    /// The forms of the ranking terms, in term order.
    pub(super) fn forms(&self) -> &[TermForms] {
        &self.forms
    }

    /// Whether every candidate is a hit: the candidate sets are exact.
    pub(super) fn exact(&self) -> bool {
        self.plan.exact_sets()
    }

    /// The term factors of `repository`'s build; none without ranking terms.
    fn factors(&self, repository: RepositoryId) -> &[f64] {
        match self.factors.binary_search_by_key(&repository, |(r, _)| *r) {
            Ok(i) => &self.factors[i].1,
            Err(_) => &[],
        }
    }

    /// One selection pass over every admitted shard: the best `bound` ranks of the scope
    /// strictly after `after`, and whether a candidate after `after` was not kept. With
    /// `contexts`, the context of each shard with a kept candidate, for its checks; `None` when
    /// the work stopped. The shards are dealt to the calling thread and to extra workers, each
    /// thread keeping the best `bound` ranks of the shards it takes; the pass keeps the best
    /// `bound` of theirs, which are the best of the scope whatever thread took a shard.
    pub(super) fn pass(
        &self,
        after: Option<&RankKey>,
        bound: usize,
        contexts: bool,
        meter: &mut WorkMeter,
    ) -> Option<Selection<'a>> {
        // A stop in one shard ends the pass: no thread takes another shard.
        let stopped = AtomicBool::new(false);
        let parts = crate::workers::scan(
            self.workers,
            self.tenant,
            self.shards.len(),
            meter,
            |items, meter| {
                // A thread's containers take their capacity when it starts, so its allocations
                // do not depend on the number of candidates.
                let mut part = Part {
                    kept: BinaryHeap::with_capacity(bound),
                    more: false,
                    shards: Vec::new(),
                };
                while let Some(s) = items.next() {
                    if stopped.load(Ordering::Acquire)
                        || self
                            .score(s, after, bound, contexts, &mut part, items, meter)
                            .is_none()
                    {
                        stopped.store(true, Ordering::Release);
                        return None;
                    }
                }
                Some(part)
            },
        );
        let mut kept: Vec<Kept> = Vec::new();
        let mut more = false;
        let mut kept_contexts: Vec<Option<ShardContext<'a>>> =
            (0..self.shards.len()).map(|_| None).collect();
        for part in parts {
            let part = part?;
            more |= part.more;
            if kept.is_empty() {
                kept = part.kept.into_vec();
            } else {
                kept.extend(part.kept.into_vec());
            }
            for (s, _, context) in part.shards {
                kept_contexts[s] = context;
            }
        }
        if kept.len() > bound {
            more = true;
            kept.select_nth_unstable(bound - 1);
            kept.truncate(bound);
            let mut held = vec![false; self.shards.len()];
            for k in &kept {
                held[k.shard] = true;
            }
            for (context, held) in kept_contexts.iter_mut().zip(held) {
                if !held {
                    *context = None;
                }
            }
        }
        // Rank keys are distinct, so this is a total order.
        kept.sort_unstable();
        Some(Selection {
            kept,
            more,
            contexts: kept_contexts,
        })
    }

    /// Scores the candidates of admitted shard `s` into `part`, keeping the best `bound` ranks
    /// strictly after `after`, and with `contexts` the shard's context when a candidate of it is
    /// kept. Reports the shard's size to the fan-out once its candidates and term lookups are
    /// read: its lookups and its candidates' scoring in scanned-byte equivalents. `None` when
    /// the work stopped.
    #[allow(clippy::too_many_arguments)]
    fn score(
        &self,
        s: usize,
        after: Option<&RankKey>,
        bound: usize,
        contexts: bool,
        part: &mut Part<'a>,
        items: &mut dyn Items,
        meter: &mut WorkMeter,
    ) -> Option<()> {
        let shard = self.shards[s];
        meter.summary_mut().artifacts_examined += 1;
        let spent = meter.summary().work_units;
        let reader: &'a ShardReader = &shard.reader;
        let mut context = self.plan.shard_context(reader);
        let files = self.plan.candidates(&mut context, meter)?.files;
        if matches!(files, Candidates::Empty(_)) {
            return Some(());
        }
        let postings = reader.token_postings();
        let mut lookups = Vec::with_capacity(self.terms.len());
        for (term, forms) in self.terms.iter().zip(&self.forms) {
            let evidence = tokens::file_evidence(postings, forms, meter)?;
            let definitions = if term.kind == TermKind::Symbol {
                definitions(reader, &term.text, forms.case_sensitive(), meter)?
            } else {
                Vec::new()
            };
            lookups.push(TermLookup {
                evidence,
                definitions,
                at: (0, 0),
            });
        }
        let preparation = meter.summary().work_units - spent;
        items.prepared(
            &|| fan_out_size(shard, 0, preparation + u64::from(files.len())),
            meter,
        );
        let (repository_id, partition) = shard_position(shard);
        let factors = self.factors(repository_id);
        part.shards.push((s, 0, None));
        for ordinal in files.iter() {
            if !meter.spend(1) {
                return None;
            }
            let file = reader.file(ordinal);
            let mut contents = 0u128;
            let module_rank = if self.modules.is_empty() {
                None
            } else {
                self.modules
                    .get(&(repository_id, directory(file.path())))
                    .copied()
            };
            let value = score::score(
                score::prior(file.traits(), self.preference),
                score::module_factor(module_rank),
                factors,
                |t| {
                    let (tokens, definition) = lookups[t].of(ordinal);
                    if tokens.count > 0 {
                        contents |= 1 << t;
                    }
                    score::evidence(tokens, definition)
                },
            );
            let rank = score::rank(
                score::relevance(value),
                module_rank,
                FilePosition {
                    repository_id,
                    partition,
                    file_ordinal: ordinal,
                },
            );
            if after.is_some_and(|a| rank <= *a) {
                continue;
            }
            if part.kept.len() == bound {
                part.more = true;
                if part.kept.peek().is_some_and(|worst| rank >= worst.rank) {
                    continue;
                }
                let evicted = part.kept.pop().expect("a kept candidate");
                part.evicted(evicted.shard);
            }
            part.kept.push(Kept {
                rank,
                shard: s,
                contents,
            });
            part.shards.last_mut().expect("this shard").1 += 1;
        }
        let (_, held, slot) = part.shards.last_mut().expect("this shard");
        if *held == 0 {
            part.shards.pop();
        } else if contexts {
            *slot = Some(context);
        }
        Some(())
    }
}
