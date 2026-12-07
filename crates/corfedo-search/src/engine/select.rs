//! Selection: the term factors of each repository's build, the rank of each candidate, and the
//! best ranks of the scope strictly after a position.
//!
//! A repository's factors come from the statistics of its pinned build over every shard of the
//! build, also shards the superindex excludes. A candidate's evidence comes from token postings
//! ([`tokens::each_evidence`]), its definition factor from the symbol table ([`declarations`]),
//! its prior from its file record and its module factor from the module ranking; the score and
//! the rank are [`crate::score`]'s. A shard's candidates are scored a term at a time: each
//! term's postings and declarations in the shard are read and charged, and those of the shard's
//! candidates are added to their sums ([`score::add_term`]) in term order, the order
//! [`score::score`] adds them in, so the sums are the same; a term adds nothing to a candidate
//! without its evidence.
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
use corfedo_shard::{ShardReader, SymbolView, TokenField};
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

/// A thread's buffers for scoring one shard's candidates at a time, one slot per candidate
/// ([`Candidates::slot`]). Every slot is zero between shards: a shard's scoring clears the
/// slots it wrote before the next shard is scored. The buffers grow, zeroed, to a shard's
/// number of candidates when a candidate of it first has evidence of a term and they are
/// shorter, at most once per shard whatever its number of candidates, and a shard without
/// evidence allocates nothing. They are dropped when the thread's part of the pass ends.
#[derive(Default)]
struct Scratch {
    /// The candidates before each word of the candidate bitmap.
    prefix: Vec<u32>,
    slots: Slots,
}

/// The per-candidate buffers of a [`Scratch`].
#[derive(Default)]
struct Slots {
    /// Per slot, the score's sum over the ranking terms added so far.
    sums: Vec<f64>,
    /// Per slot, the ranking terms with a content count above zero in it, bit `t` for term `t`.
    contents: Vec<u128>,
    /// Per slot, the content count of the term being added.
    counts: Vec<u32>,
    /// Per slot, the declared, path and file evidence of the term being added, bits
    /// [`DECLARED`], [`PATH`] and [`FILE`].
    flags: Vec<u8>,
    /// Per slot, the greatest kind factor of the declarations of the term being added, 0
    /// without one: every kind factor is at least 1 and an `f32` ([`score::definition_factor`]).
    definitions: Vec<f32>,
    /// The slots with evidence or a declaration of the term being added: slot `s` is bit
    /// `s % 64` of word `s / 64`.
    touched: Vec<u64>,
    /// The slots the shard being scored wrote, as `touched`.
    written: Vec<u64>,
    /// The words of `touched` and `written` that hold a slot of the shard being scored.
    words: usize,
}

/// The bits of [`Slots::flags`].
const DECLARED: u8 = 1;
const PATH: u8 = 2;
const FILE: u8 = 4;

impl Slots {
    /// Zeroes the slots the last shard wrote, for a shard of `candidates` candidates.
    fn start(&mut self, candidates: u32) {
        let words = self.words.min(self.written.len());
        for (w, word) in self.written[..words].iter_mut().enumerate() {
            let mut bits = std::mem::take(word);
            if bits != 0 {
                self.touched[w] = 0;
            }
            while bits != 0 {
                let s = w * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                self.sums[s] = 0.0;
                self.contents[s] = 0;
                self.counts[s] = 0;
                self.flags[s] = 0;
                self.definitions[s] = 0.0;
            }
        }
        self.words = (candidates as usize).div_ceil(64);
    }

    /// Slot `s` of a shard of `candidates` candidates, marked touched by the term being added
    /// and written by the shard; the buffers grow to `candidates` slots first when they are
    /// shorter.
    fn touch(&mut self, s: u32, candidates: u32) -> usize {
        let slots = candidates as usize;
        if self.sums.len() < slots {
            // Every slot of a shorter buffer is zero: the shard wrote nothing yet, since a write
            // would have grown the buffers, and the last shard's slots are cleared.
            let words = slots.div_ceil(64);
            *self = Self {
                sums: vec![0.0; slots],
                contents: vec![0; slots],
                counts: vec![0; slots],
                flags: vec![0; slots],
                definitions: vec![0.0; slots],
                touched: vec![0; words],
                written: vec![0; words],
                words,
            };
        }
        let s = s as usize;
        self.touched[s / 64] |= 1 << (s % 64);
        self.written[s / 64] |= 1 << (s % 64);
        s
    }

    /// Adds the evidence of term `t` with `factor` to the sums and content bits of the slots it
    /// touched, and clears its evidence; with no factor it only clears.
    fn add_term(&mut self, t: usize, factor: Option<f64>) {
        for w in 0..self.words.min(self.touched.len()) {
            let mut bits = std::mem::take(&mut self.touched[w]);
            while bits != 0 {
                let s = w * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let flags = std::mem::take(&mut self.flags[s]);
                let tokens = TokenEvidence {
                    count: std::mem::take(&mut self.counts[s]),
                    declared: flags & DECLARED != 0,
                    path: flags & PATH != 0,
                    file: flags & FILE != 0,
                };
                let definition = f64::from(std::mem::take(&mut self.definitions[s]));
                if let Some(factor) = factor {
                    let evidence = score::evidence(tokens, definition);
                    self.sums[s] = score::add_term(self.sums[s], factor, evidence);
                    if tokens.count > 0 {
                        self.contents[s] |= 1 << t;
                    }
                }
            }
        }
    }

    /// The sum of slot `s`: zero for a slot no term wrote.
    fn sum(&self, s: usize) -> f64 {
        self.sums.get(s).copied().unwrap_or(0.0)
    }

    /// The content bits of slot `s`: zero for a slot no term wrote.
    fn contents(&self, s: usize) -> u128 {
        self.contents.get(s).copied().unwrap_or(0)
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
    /// The module rank of each module of the module ranking, below [`MODULE_DEPTH`].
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
        modules: &'a [ModuleRank],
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
        for module in modules {
            debug_assert!((module.rank as usize) < MODULE_DEPTH);
            ranks
                .entry((module.key.repository_id, module.key.directory.as_str()))
                .or_insert(module.rank);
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
                // A thread's kept candidates take their capacity when it starts and its scratch
                // grows at most once per shard, so its allocations do not depend on the number
                // of candidates.
                let mut part = Part {
                    kept: BinaryHeap::with_capacity(bound),
                    more: false,
                    shards: Vec::new(),
                };
                let mut scratch = Scratch::default();
                while let Some(s) = items.next() {
                    if stopped.load(Ordering::Acquire)
                        || self
                            .score(
                                s,
                                after,
                                bound,
                                contexts,
                                &mut part,
                                &mut scratch,
                                items,
                                meter,
                            )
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
        scratch: &mut Scratch,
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
        let candidates = files.slots(&mut scratch.prefix);
        let (repository_id, partition) = shard_position(shard);
        let factors = self.factors(repository_id);
        self.add_terms(reader, &files, candidates, factors, scratch, meter)?;
        let preparation = meter.summary().work_units - spent;
        items.prepared(
            &|| fan_out_size(shard, 0, preparation + u64::from(candidates)),
            meter,
        );
        part.shards.push((s, 0, None));
        for (slot, ordinal) in files.iter().enumerate() {
            if !meter.spend(1) {
                return None;
            }
            let file = reader.file(ordinal);
            let module_rank = if self.modules.is_empty() {
                None
            } else {
                self.modules
                    .get(&(repository_id, directory(file.path())))
                    .copied()
            };
            // As [`score::score`]: the sum is 1 without factors.
            let sum = if factors.is_empty() {
                1.0
            } else {
                scratch.slots.sum(slot)
            };
            let value = score::combine(
                score::prior(file.traits(), self.preference),
                score::module_factor(module_rank),
                sum,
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
            // As [`score::score`]: without factors no term counts.
            let contents = if factors.is_empty() {
                0
            } else {
                scratch.slots.contents(slot)
            };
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

    /// Reads the evidence of each ranking term in the shard of `reader`, and adds that of its
    /// candidates `files` to their sums and content bits in `scratch`, term by term with the
    /// term's factor in `factors`; `None` when the work stopped. A term without a factor adds
    /// nothing, as in [`score::score`].
    fn add_terms(
        &self,
        reader: &ShardReader,
        files: &Candidates,
        candidates: u32,
        factors: &[f64],
        scratch: &mut Scratch,
        meter: &mut WorkMeter,
    ) -> Option<()> {
        let Scratch { prefix, slots } = scratch;
        slots.start(candidates);
        if self.terms.is_empty() {
            return Some(());
        }
        let postings = reader.token_postings();
        for (t, (term, forms)) in self.terms.iter().zip(&self.forms).enumerate() {
            tokens::each_evidence(postings, forms, meter, |file, field, count| {
                if let Some(s) = files.slot(prefix, file) {
                    let s = slots.touch(s, candidates);
                    match field {
                        TokenField::Content => {
                            slots.counts[s] = slots.counts[s].saturating_add(count);
                        }
                        TokenField::Declared => slots.flags[s] |= DECLARED,
                        TokenField::Path => slots.flags[s] |= PATH,
                        TokenField::File => slots.flags[s] |= FILE,
                    }
                }
            })?;
            if term.kind == TermKind::Symbol {
                declarations(
                    reader,
                    &term.text,
                    forms.case_sensitive(),
                    meter,
                    |symbol| {
                        let kind = crate::content::canonical_kind(symbol.kind());
                        if let (Some(kind), Some(s)) = (kind, files.slot(prefix, symbol.file())) {
                            let s = slots.touch(s, candidates);
                            // Exact: the factor is an `f32` widened.
                            let factor = score::definition_factor(kind) as f32;
                            slots.definitions[s] = slots.definitions[s].max(factor);
                        }
                    },
                )?;
            }
            slots.add_term(t, factors.get(t).copied());
        }
        Some(())
    }
}
