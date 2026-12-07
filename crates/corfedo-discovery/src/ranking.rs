//! The module ranking of a search over its pinned builds.
//!
//! The module text is ranked as given: its stemmed code-analyzer tokens are the terms. A module's
//! raw score sums over the distinct terms the best of the term's boosted BM25 field scores plus
//! 0.1 times the others (a disjunction max), with BM25's k1 1.2 and b 0.75, Lucene's field norms
//! and the statistics of the pinned builds: their module count, each field's mean length and
//! each term's document frequency per field. A module scores
//! `raw / (raw + 15) × (1 + quality / 4)`, × 2 when it is a test module and the step prefers
//! tests, otherwise × 0.7 when it is not source.
//!
//! The terms name a pinned build's repository when they contain every term of its leaf (the
//! name's last segment) or of its organization (the segment before it); a leaf match leaves out
//! the organization-only matches of the same namespace. A named repository's modules score
//! × `1 + 0.2 × c`, where `c` is the share of the text's distinct terms its matched name parts
//! cover: a misread name is bounded by the rest of the text instead of overriding it. Ties are
//! broken by repository id and directory.
//!
//! The ranking is a function of the pinned builds and the text alone: builds a node holds that
//! the search does not pin change none of its statistics, name matches and cut. A node that
//! holds every pinned build ranks them in one call ([`PinnedBuilds::rank`]). Across nodes, each
//! node returns the statistics part of its pinned builds ([`PinnedBuilds::statistics`]), the
//! parts are summed ([`ModuleStatistics::add`]), each node scores the modules of its pinned
//! builds with the sum ([`PinnedBuilds::candidates`]), and the first [`MODULE_DEPTH`] of all
//! candidates are the ranking ([`cut_modules`]): the modules and their scores of one node that
//! holds every pinned build.
use crate::{
    index::{Build, DiscoverySnapshot},
    segment::Segment,
    *,
};
use corfedo_model::*;
use corfedo_shard::{
    ModuleCategory, ModuleField, ModuleList, ModulePostings, ModuleRecords, ModuleTerms, field_norm,
};
use corfedo_tokenizer::{analyze_spans, build_stemmed_code_analyzer};
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

/// The revision of the module ranking's analysis and scoring. Statistics parts and candidates of
/// nodes with the same revision sum and merge into the ranking of one node; a part of another
/// revision is not summed. It changes with every change that gives the same module text other
/// terms or the same builds other statistics, name matches or scores: the module text's analyzer
/// and its limits, the statistics, the name rule, the scoring formula and its constants.
pub const RANKING_REVISION: u32 = 1;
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

/// A scored module; smaller ranks first: score descending, then pinned build and module, which
/// is the order of repository id and directory.
#[derive(Debug, Clone, Copy)]
struct Ranked {
    score: f32,
    /// The pinned build and its module.
    build: usize,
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
            .then((self.build, self.module).cmp(&(rhs.build, rhs.module)))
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

/// A search step's module text prepared for ranking: its distinct analyzed terms in text order
/// and the test preference. A text over the limits is ranked as its longest prefix that ends at
/// the end of an analyzed term and holds at most [`MAX_QUERY_TERMS`] terms and
/// [`MAX_QUERY_BYTES`] bytes. Every node derives the same terms from the same text, so
/// statistics parts index their document frequencies by term position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleQuery {
    terms: Vec<String>,
    /// Bytes of the ranked text.
    text_bytes: usize,
    prefer_tests: bool,
}

impl ModuleQuery {
    pub fn new(text: &str, prefer_tests: bool) -> Self {
        let mut tokens = analyze_spans(&mut build_stemmed_code_analyzer(), text);
        let mut text_bytes = text.len();
        if tokens.len() > MAX_QUERY_TERMS || text.len() > MAX_QUERY_BYTES {
            tokens.truncate(MAX_QUERY_TERMS);
            tokens.retain(|(_, span)| span.end <= MAX_QUERY_BYTES);
            text_bytes = tokens.last().map_or(0, |(_, span)| span.end);
        }
        let mut seen = BTreeSet::new();
        let terms = tokens
            .into_iter()
            .map(|(term, _)| term)
            .filter(|t| seen.insert(t.clone()))
            .collect();
        Self {
            terms,
            text_bytes,
            prefer_tests,
        }
    }

    pub fn terms(&self) -> &[String] {
        &self.terms
    }

    pub fn prefer_tests(&self) -> bool {
        self.prefer_tests
    }
}

/// A repository whose name parts the module text's terms contain.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct NameMatch {
    pub repository_id: RepositoryId,
    /// The name before its leaf.
    pub namespace: std::sync::Arc<str>,
    /// Whether the leaf matched; otherwise only the organization did.
    pub leaf: bool,
    /// Distinct terms of the matched name parts: at least one and at most the query's terms.
    pub covered: u32,
}

/// The ranking statistics of a set of pinned builds for a module query: what a node returns for
/// its pinned builds, and their sum over the nodes of a search.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModuleStatistics {
    pub modules: u64,
    /// Per field, the sum of its frequencies.
    pub field_tokens: [u64; corfedo_shard::MODULE_FIELDS],
    /// Per query term, in term order, its document frequency per field.
    pub document_frequencies: Vec<[u64; corfedo_shard::MODULE_FIELDS]>,
    /// The builds' repositories the query names, each once, in repository order.
    pub names: Vec<NameMatch>,
}

impl ModuleStatistics {
    /// The statistics of no builds for `query`: the sum its parts are added to.
    pub fn empty(query: &ModuleQuery) -> Self {
        Self {
            document_frequencies: vec![[0; corfedo_shard::MODULE_FIELDS]; query.terms().len()],
            ..Self::default()
        }
    }

    /// Checks statistics of builds for a query of `terms` terms, a node's part or a sum of parts,
    /// as the builds' index gives them: a document frequency per term and field, each at most the
    /// module count and at most its field's token sum (a module holds a term in a field at least
    /// once); name matches in strictly ascending repository order, each covering at least one
    /// and at most `terms` terms. Other statistics are invalid.
    pub fn validate(&self, terms: usize) -> Result<(), DiscoveryError> {
        if self.document_frequencies.len() != terms {
            return Err(DiscoveryError::Invalid("module statistics terms"));
        }
        let df = || self.document_frequencies.iter();
        if df().flatten().any(|d| *d > self.modules) {
            return Err(DiscoveryError::Invalid("module statistics"));
        }
        if df().any(|df| {
            df.iter()
                .zip(self.field_tokens)
                .any(|(d, tokens)| *d > tokens)
        }) {
            return Err(DiscoveryError::Invalid("module statistics field tokens"));
        }
        if (self.names.windows(2)).any(|w| w[0].repository_id >= w[1].repository_id)
            || (self.names.iter()).any(|m| m.covered == 0 || m.covered as usize > terms)
        {
            return Err(DiscoveryError::Invalid("module statistics names"));
        }
        Ok(())
    }

    /// Adds `part`, the statistics of other builds for the query of this sum. A part that is not
    /// [valid](Self::validate) for the sum's term count, a part that names a repository the sum
    /// names and a part whose addition overflows a count of the sum are invalid and leave the
    /// sum unchanged.
    pub fn add(&mut self, part: &ModuleStatistics) -> Result<(), DiscoveryError> {
        part.validate(self.document_frequencies.len())?;
        if (part.names.iter()).any(|m| {
            (self.names)
                .binary_search_by_key(&m.repository_id, |n| n.repository_id)
                .is_ok()
        }) {
            return Err(DiscoveryError::Invalid("module statistics names"));
        }
        let overflow = || DiscoveryError::Invalid("module statistics sum");
        let modules = (self.modules.checked_add(part.modules)).ok_or_else(overflow)?;
        let mut field_tokens = self.field_tokens;
        for (total, tokens) in field_tokens.iter_mut().zip(part.field_tokens) {
            *total = total.checked_add(tokens).ok_or_else(overflow)?;
        }
        let frequencies = || {
            self.document_frequencies
                .iter()
                .zip(&part.document_frequencies)
        };
        if frequencies().any(|(total, df)| {
            total
                .iter()
                .zip(df)
                .any(|(t, d)| t.checked_add(*d).is_none())
        }) {
            return Err(overflow());
        }
        self.modules = modules;
        self.field_tokens = field_tokens;
        for (total, df) in self
            .document_frequencies
            .iter_mut()
            .zip(&part.document_frequencies)
        {
            for (t, d) in total.iter_mut().zip(df) {
                *t += d;
            }
        }
        self.merge_names(&part.names);
        Ok(())
    }

    /// Merges `names`, in repository order and none of a repository the sum names, into the
    /// sum's names.
    fn merge_names(&mut self, names: &[NameMatch]) {
        let Some(first) = names.first() else {
            return;
        };
        let from = (self.names).partition_point(|n| n.repository_id < first.repository_id);
        self.names.extend_from_slice(names);
        if from < self.names.len() - names.len() {
            // Two ascending runs, which the stable sort merges in linear time.
            self.names[from..].sort();
        }
    }

    /// The sum of `parts` added in order to the [statistics of no builds](Self::empty) for
    /// `query` as [`Self::add`] adds them, or the error of the first part `add` rejects. It
    /// takes time linear in the parts apart from one sort of their name matches. Parts after a
    /// rejected part may be read.
    pub fn sum(
        query: &ModuleQuery,
        parts: impl IntoIterator<Item = ModuleStatistics>,
    ) -> Result<Self, DiscoveryError> {
        let terms = query.terms().len();
        let mut sum = Self::empty(query);
        let mut rejected = None;
        for part in parts {
            if let Err(error) = part.validate(terms) {
                rejected = Some(error);
                break;
            }
            let added = sum.add_counts(&part);
            // A part that names a repository an earlier part names is found once all names are
            // sorted: such a part comes no later than this one, and `add` checks a part's names
            // before its counts.
            sum.names.extend(part.names);
            if added.is_none() {
                rejected = Some(DiscoveryError::Invalid("module statistics sum"));
                break;
            }
        }
        sum.names.sort_unstable_by_key(|m| m.repository_id);
        if (sum.names.windows(2)).any(|w| w[0].repository_id == w[1].repository_id) {
            return Err(DiscoveryError::Invalid("module statistics names"));
        }
        rejected.map_or(Ok(sum), Err)
    }

    /// Adds the counts of `part`, of the same term count; `None`, with the counts partly added,
    /// when a count overflows.
    fn add_counts(&mut self, part: &ModuleStatistics) -> Option<()> {
        self.modules = self.modules.checked_add(part.modules)?;
        for (total, tokens) in self.field_tokens.iter_mut().zip(part.field_tokens) {
            *total = total.checked_add(tokens)?;
        }
        for (total, df) in self
            .document_frequencies
            .iter_mut()
            .zip(&part.document_frequencies)
        {
            for (t, d) in total.iter_mut().zip(df) {
                *t = t.checked_add(*d)?;
            }
        }
        Some(())
    }

    /// The named repositories with the share of the distinct terms their matched name parts
    /// cover: a leaf match leaves out the organization-only matches of the same namespace.
    fn named(&self, terms: usize) -> BTreeMap<RepositoryId, f32> {
        let leaf_namespaces: BTreeSet<&str> = (self.names.iter())
            .filter(|m| m.leaf)
            .map(|m| &*m.namespace)
            .collect();
        (self.names.iter())
            .filter(|m| m.leaf || !leaf_namespaces.contains(&*m.namespace))
            .map(|m| (m.repository_id, m.covered as f32 / terms as f32))
            .collect()
    }
}

/// A ranked module with its score. Modules order by score descending, then repository id, then
/// directory, on every node.
#[derive(Debug, Clone, PartialEq)]
pub struct RankedModule {
    pub key: ModuleKey,
    pub score: f32,
}

impl RankedModule {
    pub fn rank_order(&self, rhs: &Self) -> std::cmp::Ordering {
        rhs.score
            .total_cmp(&self.score)
            .then_with(|| self.key.cmp(&rhs.key))
    }
}

/// The first [`MODULE_DEPTH`] modules of the nodes' candidates in rank order.
pub fn cut_modules(candidates: impl IntoIterator<Item = RankedModule>) -> Vec<RankedModule> {
    let mut all: Vec<RankedModule> = candidates.into_iter().collect();
    all.sort_by(RankedModule::rank_order);
    all.truncate(MODULE_DEPTH);
    all
}

/// The loaded builds a search pins, in repository order: what its module ranking on this node
/// reads ([`DiscoverySnapshot::pinned`]).
pub struct PinnedBuilds<'s> {
    snapshot: &'s DiscoverySnapshot,
    builds: Vec<&'s Build>,
    /// Per loaded build of the snapshot, in its order, the build's position in `builds`, or
    /// [`NOT_PINNED`].
    positions: Vec<u32>,
}

/// The position of a loaded build that is not pinned.
const NOT_PINNED: u32 = u32::MAX;

impl DiscoverySnapshot {
    /// The loaded builds of `pins`, the pinned builds of a search of `tenant`, in any order.
    /// Fails with [`DiscoveryError::MissingBuilds`] when the partition 0 of a pinned build is not
    /// loaded. Pins of another tenant's search and two pins of one repository are invalid. Pins
    /// in repository order are read as given, others are sorted first.
    pub fn pinned<P: std::borrow::Borrow<BuildPin>>(
        &self,
        tenant: TenantId,
        pins: &[P],
    ) -> Result<PinnedBuilds<'_>, DiscoveryError> {
        if tenant != self.tenant_id() {
            return Err(DiscoveryError::Invalid("module ranking scope"));
        }
        let id = |p: &P| p.borrow().repository_id;
        if (pins.windows(2)).all(|w| id(&w[0]) < id(&w[1])) {
            return self.pinned_in_order(pins);
        }
        let mut sorted: Vec<&BuildPin> = pins.iter().map(P::borrow).collect();
        sorted.sort_unstable();
        if (sorted.windows(2)).any(|w| w[0].repository_id == w[1].repository_id) {
            return Err(DiscoveryError::Invalid("duplicate build repository"));
        }
        self.pinned_in_order(&sorted)
    }

    /// The loaded builds of `pins`, in strictly ascending repository order.
    fn pinned_in_order<P: std::borrow::Borrow<BuildPin>>(
        &self,
        pins: &[P],
    ) -> Result<PinnedBuilds<'_>, DiscoveryError> {
        let mut builds = Vec::with_capacity(pins.len());
        let mut positions = vec![NOT_PINNED; self.builds.len()];
        // The pins ascend, so each is searched after the previous one's build, galloping from it.
        let mut rest = &self.view.pinned[..];
        for pin in pins.iter().map(P::borrow) {
            let id = pin.repository_id;
            let mut bound = 1;
            while bound < rest.len() && rest[bound].0.repository_id < id {
                bound *= 2;
            }
            let start = bound / 2;
            let end = rest.len().min(bound + 1);
            let at = start + rest[start..end].partition_point(|(p, _)| p.repository_id < id);
            let found = (rest[at..].iter())
                .take_while(|(p, _)| p.repository_id == id)
                .position(|(p, _)| p == pin);
            let Some(found) = found.map(|i| at + i) else {
                return Err(DiscoveryError::MissingBuilds);
            };
            let build = rest[found].1;
            rest = &rest[found + 1..];
            positions[build as usize] = builds.len() as u32;
            builds.push(&self.builds[build as usize]);
        }
        Ok(PinnedBuilds {
            snapshot: self,
            builds,
            positions,
        })
    }
}

/// A segment part and its pinned build, if it is one.
#[derive(Clone, Copy)]
struct PartView {
    base: u32,
    count: u32,
    pinned: Option<usize>,
}

/// A term's list in one field.
type TermList<'a> = (usize, ModuleField, ModuleList<'a>);

/// The postings of a term's list in one field that scoring reads: those of a list, or those of
/// a list's pinned parts, decoded when their document frequency was counted.
enum Postings<'a> {
    List(ModuleList<'a>),
    Decoded(Vec<(u32, u32)>),
}

impl<'a> Postings<'a> {
    fn count(&self) -> u64 {
        match self {
            Self::List(list) => u64::from(list.count()),
            Self::Decoded(postings) => postings.len() as u64,
        }
    }

    fn reader(self) -> PostingReader<'a> {
        match self {
            Self::List(list) => PostingReader::List(list.postings()),
            Self::Decoded(postings) => PostingReader::Decoded(postings.into_iter()),
        }
    }
}

enum PostingReader<'a> {
    List(ModulePostings<'a>),
    Decoded(std::vec::IntoIter<(u32, u32)>),
}

impl Iterator for PostingReader<'_> {
    type Item = (u32, u32);

    #[inline]
    fn next(&mut self) -> Option<(u32, u32)> {
        match self {
            Self::List(postings) => postings.next(),
            Self::Decoded(postings) => postings.next(),
        }
    }
}

/// A term's postings in one field that scoring reads.
type ScoredList<'a> = (usize, ModuleField, Postings<'a>);

fn listed(lists: Vec<TermList<'_>>) -> Vec<ScoredList<'_>> {
    (lists.into_iter())
        .map(|(t, field, list)| (t, field, Postings::List(list)))
        .collect()
}

/// Postings a segment, or a pinned build's own index, gives scoring, over its parts.
struct Found<'a> {
    parts: Vec<PartView>,
    lists: Vec<ScoredList<'a>>,
}

/// The lists in `index` of the terms at `positions`, in term order and field order within a
/// term, spending each lookup's cost; `None` when the meter stops.
fn lookup<'a>(
    index: ModuleTerms<'a>,
    terms: &[String],
    positions: impl IntoIterator<Item = usize>,
    meter: &mut WorkMeter,
) -> Option<Vec<TermList<'a>>> {
    let mut lists = vec![];
    for t in positions {
        if !meter.spend(index.lookup_cost()) {
            return None;
        }
        if let Some(entry) = index.lookup(terms[t].as_bytes()) {
            for field in ModuleField::ALL {
                if let Some(list) = entry.lists[field.index()] {
                    lists.push((t, field, list));
                }
            }
        }
    }
    Some(lists)
}

/// The positions of the terms that have lists in `lists`, ascending.
fn matched_terms(lists: &[TermList<'_>]) -> Vec<usize> {
    let mut matched: Vec<usize> = lists.iter().map(|(t, _, _)| *t).collect();
    matched.dedup();
    matched
}

/// Whether the pinned builds of a segment's `parts`, not all pinned, are read from their own
/// indexes instead of the segment's lists of the `matched` terms, which hold `merged` postings:
/// when a lookup of each matched term in every pinned build takes fewer units than the postings,
/// with, given `pinned_share`, the pinned share of the postings, estimated by the pinned builds'
/// share of modules, added to the lookups.
fn reads_own(
    builds: &[&Build],
    parts: &[PartView],
    matched: usize,
    merged: u64,
    pinned_share: bool,
) -> bool {
    let (mut modules, mut pinned, mut lookups) = (0u64, 0u64, 0u64);
    for p in parts {
        modules += u64::from(p.count);
        if let Some(b) = p.pinned {
            pinned += u64::from(p.count);
            lookups += matched as u64 * builds[b].index().terms().lookup_cost();
        }
    }
    let share = if pinned_share {
        u128::from(merged) * u128::from(pinned) / u128::from(modules.max(1))
    } else {
        0
    };
    u128::from(merged) > u128::from(lookups) + share
}

/// The postings of `list` in the pinned parts of `parts`, counted and, given `decoded`, added to
/// it, spending one unit per posting of the list; `None` when the meter stops.
fn pinned_postings(
    list: ModuleList<'_>,
    parts: &[PartView],
    mut decoded: Option<&mut Vec<(u32, u32)>>,
    meter: &mut WorkMeter,
) -> Option<u64> {
    if !meter.spend(u64::from(list.count())) {
        return None;
    }
    let mut part = 0;
    let mut count = 0;
    for (module, frequency) in list.postings() {
        while part < parts.len() && parts[part].base + parts[part].count <= module {
            part += 1;
        }
        if parts.get(part).is_some_and(|p| p.pinned.is_some()) {
            count += 1;
            if let Some(decoded) = decoded.as_deref_mut() {
                decoded.push((module, frequency));
            }
        }
    }
    Some(count)
}

impl PinnedBuilds<'_> {
    /// The position in the pinned builds of the build in `slot`, if it is loaded and pinned.
    fn pinned_at(&self, slot: u32) -> Option<usize> {
        (self.positions.get(slot as usize))
            .filter(|&&p| p != NOT_PINNED)
            .map(|&p| p as usize)
    }

    /// The parts of `segment`, whose parts' slots are `slots`, with their pinned builds.
    fn parts(&self, segment: &Segment, slots: &[u32]) -> Vec<PartView> {
        (segment.each_part().zip(slots))
            .map(|(p, &slot)| PartView {
                base: p.base,
                count: p.count,
                pinned: self.pinned_at(slot),
            })
            .collect()
    }

    /// The statistics of the pinned builds for `query`, spending its work from `meter`; `None`
    /// when the meter stops. A text without terms has empty statistics. Otherwise the text's
    /// bytes and one unit are spent, a unit per pinned build for its counts, and per term a unit
    /// and one per loaded build whose name has it. In each segment that holds pinned builds each
    /// term is looked up at the lookup's cost ([`ModuleTerms::lookup_cost`]); a term's document
    /// frequency in a segment whose builds are all pinned is its lists' lengths; in another
    /// segment it counts the pinned builds' postings of the segment's lists, one unit per
    /// posting, or, when fewer units, looks the segment's terms up in each pinned build's own
    /// index.
    pub fn statistics(
        &self,
        query: &ModuleQuery,
        meter: &mut WorkMeter,
    ) -> Option<ModuleStatistics> {
        if query.terms().is_empty() {
            return Some(ModuleStatistics::default());
        }
        let mut statistics = self.counts(query, meter)?;
        self.frequencies(
            query.terms(),
            &mut statistics.document_frequencies,
            false,
            meter,
        )?;
        Some(statistics)
    }

    /// The first [`MODULE_DEPTH`] modules of the pinned builds for `query` with their scores,
    /// scored with `statistics`, the sum of the statistics of every build the search pins (these
    /// builds included); `None` when the meter stops. Statistics of another query and statistics
    /// that are not otherwise [valid](ModuleStatistics::validate) are invalid. Scoring spends one
    /// unit per name match, then looks each term up in each segment that holds pinned builds and
    /// reads the segment's lists or, when fewer units, the pinned builds' own lists; it spends
    /// each lookup's cost and one unit per posting it reads.
    pub fn candidates(
        &self,
        query: &ModuleQuery,
        statistics: &ModuleStatistics,
        meter: &mut WorkMeter,
    ) -> Result<Option<Vec<RankedModule>>, DiscoveryError> {
        let terms = query.terms();
        statistics.validate(terms.len())?;
        let df = &statistics.document_frequencies;
        if terms.is_empty() || statistics.modules == 0 {
            return Ok(Some(vec![]));
        }
        if !meter.spend(statistics.names.len() as u64) {
            return Ok(None);
        }
        let mut scoring = Scoring::new(&self.builds, query, statistics);
        for (segment, slots) in self.snapshot.segment_slots() {
            let parts = self.parts(segment, slots);
            if parts.iter().all(|p| p.pinned.is_none()) {
                continue;
            }
            let Some(mut lists) = lookup(segment.terms(), terms, 0..terms.len(), meter) else {
                return Ok(None);
            };
            // A list of a pinned build counts in its document frequency.
            lists.retain(|(t, field, _)| df[*t][field.index()] > 0);
            if !lists.is_empty() && scoring.score_found(&parts, lists, terms, meter).is_none() {
                return Ok(None);
            }
        }
        Ok(Some(scoring.modules()))
    }

    /// The module ranking of `query` over the pinned builds alone: the first [`MODULE_DEPTH`]
    /// modules of [`Self::candidates`] scored with [`Self::statistics`], in one pass that looks
    /// each term up in each segment once. It spends the work of the statistics, one unit per
    /// name match and, per list it scores, one unit per posting, except that in a segment whose
    /// builds are not all pinned it counts the pinned builds' postings of the segment's lists or
    /// looks the terms up in the pinned builds' own indexes by the candidates' rule, which it
    /// applies to all of the segment's lists of the query's terms and the candidates to the lists
    /// that have a document frequency: the own indexes only when their lookups and the pinned
    /// share of the postings take fewer units than the postings. Where every build of a segment
    /// is pinned, this is the work of the statistics and the candidates less the candidates'
    /// lookups. `Stopped` when the meter stops it. A text without terms ranks nothing.
    pub fn rank(&self, query: &ModuleQuery, meter: &mut WorkMeter) -> ModuleRanking {
        let terms = query.terms();
        if terms.is_empty() {
            return ModuleRanking::Ranked(vec![]);
        }
        let Some(mut statistics) = self.counts(query, meter) else {
            return ModuleRanking::Stopped;
        };
        let Some(found) =
            self.frequencies(terms, &mut statistics.document_frequencies, true, meter)
        else {
            return ModuleRanking::Stopped;
        };
        if statistics.modules == 0 {
            return ModuleRanking::Ranked(vec![]);
        }
        if !meter.spend(statistics.names.len() as u64) {
            return ModuleRanking::Stopped;
        }
        if found.is_empty() {
            return ModuleRanking::Ranked(vec![]);
        }
        let mut scoring = Scoring::new(&self.builds, query, &statistics);
        for Found { parts, lists } in found {
            if scoring.score(&parts, lists, meter).is_none() {
                return ModuleRanking::Stopped;
            }
        }
        ModuleRanking::Ranked(scoring.modules())
    }

    /// The statistics of a query with terms without their document frequencies: the module
    /// count, field tokens and names of the pinned builds; `None` when the meter stops.
    fn counts(&self, query: &ModuleQuery, meter: &mut WorkMeter) -> Option<ModuleStatistics> {
        let terms = query.terms();
        if !meter.spend(query.text_bytes as u64 + 1) {
            return None;
        }
        let mut statistics = ModuleStatistics {
            document_frequencies: vec![[0; corfedo_shard::MODULE_FIELDS]; terms.len()],
            ..ModuleStatistics::default()
        };
        for build in &self.builds {
            statistics.modules += u64::from(build.modules);
            for (total, tokens) in statistics.field_tokens.iter_mut().zip(build.field_tokens) {
                *total += tokens;
            }
        }
        if !meter.spend(self.builds.len() as u64) {
            return None;
        }
        statistics.names = self.name_matches(terms, meter)?;
        Some(statistics)
    }

    /// Adds the document frequencies of the pinned builds to `df`, as [`Self::statistics`]
    /// describes, and, when `keep`, as [`Self::rank`] describes and returns per segment with
    /// lists of pinned builds the lists they came from: the segment's lists, the postings of its
    /// pinned builds that were counted, or the pinned builds' own lists. `None` when the meter
    /// stops.
    fn frequencies<'a>(
        &'a self,
        terms: &[String],
        df: &mut [[u64; corfedo_shard::MODULE_FIELDS]],
        keep: bool,
        meter: &mut WorkMeter,
    ) -> Option<Vec<Found<'a>>> {
        let mut found = vec![];
        for (segment, slots) in self.snapshot.segment_slots() {
            let parts = self.parts(segment, slots);
            if parts.iter().all(|p| p.pinned.is_none()) {
                continue;
            }
            let lists = lookup(segment.terms(), terms, 0..terms.len(), meter)?;
            if lists.is_empty() {
                continue;
            }
            if parts.iter().all(|p| p.pinned.is_some()) {
                for (t, field, list) in &lists {
                    df[*t][field.index()] += u64::from(list.count());
                }
                if keep {
                    found.push(Found {
                        parts,
                        lists: listed(lists),
                    });
                }
                continue;
            }
            let matched = matched_terms(&lists);
            let merged: u64 = lists.iter().map(|(_, _, l)| u64::from(l.count())).sum();
            // The ranking scores the pinned postings on either path; like the candidates, it adds
            // them to the lookups because a lookup in each of many builds' own indexes takes
            // longer than its units against the postings of one segment. It counts all of the
            // segment's lists of the terms, the candidates only those with a document frequency.
            if !reads_own(&self.builds, &parts, matched.len(), merged, keep) {
                let mut decoded = vec![];
                for (t, field, list) in lists {
                    let mut postings =
                        Vec::with_capacity(if keep { list.count() as usize } else { 0 });
                    df[t][field.index()] +=
                        pinned_postings(list, &parts, keep.then_some(&mut postings), meter)?;
                    if !postings.is_empty() {
                        decoded.push((t, field, Postings::Decoded(postings)));
                    }
                }
                if !decoded.is_empty() {
                    found.push(Found {
                        parts,
                        lists: decoded,
                    });
                }
                continue;
            }
            for p in parts.iter().filter(|p| p.pinned.is_some()) {
                let index = self.builds[p.pinned.expect("pinned")].index().terms();
                let lists = lookup(index, terms, matched.iter().copied(), meter)?;
                for (t, field, list) in &lists {
                    df[*t][field.index()] += u64::from(list.count());
                }
                if keep && !lists.is_empty() {
                    found.push(Found {
                        parts: vec![PartView { base: 0, ..*p }],
                        lists: listed(lists),
                    });
                }
            }
        }
        Some(found)
    }

    /// The pinned builds' repositories whose leaf or organization the terms contain, in
    /// repository order, spending per term a unit and one per loaded build whose name has it;
    /// `None` when the meter stops.
    fn name_matches(&self, terms: &[String], meter: &mut WorkMeter) -> Option<Vec<NameMatch>> {
        let view = &self.snapshot.view;
        let present: BTreeSet<&str> = terms.iter().map(String::as_str).collect();
        let mut candidates: Vec<usize> = vec![];
        for term in terms {
            let named = view.names.get(term).map_or(&[][..], Vec::as_slice);
            if !meter.spend(named.len() as u64 + 1) {
                return None;
            }
            candidates.extend(named.iter().filter_map(|&b| self.pinned_at(b)));
        }
        candidates.sort_unstable();
        candidates.dedup();
        let covers =
            |part: &[String]| !part.is_empty() && part.iter().all(|t| present.contains(t.as_str()));
        let mut matches = vec![];
        for b in candidates {
            let build = self.builds[b];
            let name = &build.name;
            let (leaf, organization) = (covers(&name.leaf), covers(&name.organization));
            if !leaf && !organization {
                continue;
            }
            // The leaf's and the organization's terms are each distinct.
            let mut covered = if leaf { name.leaf.len() } else { 0 };
            if organization {
                covered += (name.organization.iter())
                    .filter(|t| !leaf || !name.leaf.contains(t))
                    .count();
            }
            matches.push(NameMatch {
                repository_id: build.pin.repository_id,
                namespace: name.namespace.clone(),
                leaf,
                covered: covered as u32,
            });
        }
        Some(matches)
    }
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
    postings: PostingReader<'a>,
    part: usize,
}

/// What scoring reads besides the lists: the pinned builds, the step, the named repositories and
/// each term's field weights, and the best modules it fills.
struct Scoring<'b, 's> {
    builds: &'b [&'s Build],
    prefer_tests: bool,
    named: BTreeMap<RepositoryId, f32>,
    weights: Vec<[Option<Weight>; corfedo_shard::MODULE_FIELDS]>,
    top: Top,
    /// Per window module: the current term's best field score and sum of field scores, and the
    /// raw score of the terms folded so far; allocated by the first scoring that reads a list.
    /// A scoring that completes leaves every raw score zero.
    best: Vec<f32>,
    sum: Vec<f32>,
    raw: Vec<f32>,
}

impl<'b, 's> Scoring<'b, 's> {
    /// Scoring of the pinned `builds` for `query` with `statistics`, which hold a document
    /// frequency of at most their module count and their field's token sum, so a field with a
    /// document frequency has a positive mean length.
    fn new(builds: &'b [&'s Build], query: &ModuleQuery, statistics: &ModuleStatistics) -> Self {
        let means: [f32; corfedo_shard::MODULE_FIELDS] =
            std::array::from_fn(|f| statistics.field_tokens[f] as f32 / statistics.modules as f32);
        Self {
            builds,
            prefer_tests: query.prefer_tests(),
            named: statistics.named(query.terms().len()),
            weights: (statistics.document_frequencies.iter())
                .map(|df| {
                    std::array::from_fn(|f| {
                        (df[f] > 0).then(|| {
                            Weight::new(
                                df[f],
                                statistics.modules,
                                means[f],
                                boost(ModuleField::ALL[f]),
                            )
                        })
                    })
                })
                .collect(),
            top: Top::new(MODULE_DEPTH),
            best: vec![],
            sum: vec![],
            raw: vec![],
        }
    }

    /// The best modules scored, in rank order.
    fn modules(self) -> Vec<RankedModule> {
        (self.top.into_sorted_vec().into_iter())
            .map(|r| {
                let build = self.builds[r.build];
                RankedModule {
                    key: ModuleKey {
                        repository_id: build.pin.repository_id,
                        directory: build.index().module(r.module).path.to_owned(),
                    },
                    score: r.score,
                }
            })
            .collect()
    }

    /// Scores the modules of the pinned `parts` in `lists`, whose modules are numbered from the
    /// parts' bases, spending one unit per posting, reserved [`RESERVED_POSTINGS`] at a time
    /// before they are scored (each list decodes one posting ahead); `None` when the meter
    /// stops. Lists of a term and field without document frequency are not read. The lists are
    /// read a window of [`WINDOW`] modules at a time, term by term: a term's field scores are
    /// added in field order and the terms' scores in term order, the order of a module-at-a-time
    /// union, so a module's score does not depend on the window or on where its postings are
    /// read from.
    fn score(
        &mut self,
        parts: &[PartView],
        mut lists: Vec<ScoredList<'_>>,
        meter: &mut WorkMeter,
    ) -> Option<()> {
        lists.retain(|(term, field, _)| self.weights[*term][field.index()].is_some());
        if lists.is_empty() {
            return Some(());
        }
        let mut unreserved: u64 = lists.iter().map(|(_, _, p)| p.count()).sum();
        let mut reserved = 0u64;
        lists.sort_by_key(|(term, field, _)| (*term, field.index()));
        let builds = self.builds;
        // The module records of each pinned part; the postings of other parts are read and
        // skipped.
        let records: Vec<Option<ModuleRecords<'_>>> = (parts.iter())
            .map(|p| p.pinned.map(|b| builds[b].index().records()))
            .collect();
        let mut runs: Vec<Run<'_>> = lists
            .into_iter()
            .map(|(term, field, postings)| {
                let mut postings = postings.reader();
                Run {
                    term,
                    field,
                    current: postings.next(),
                    postings,
                    part: 0,
                }
            })
            .collect();
        if self.raw.is_empty() {
            self.best = vec![0.0; WINDOW];
            self.sum = vec![0.0; WINDOW];
            self.raw = vec![0.0; WINDOW];
        }
        let (best, sum, raw) = (&mut self.best[..], &mut self.sum[..], &mut self.raw[..]);
        // Bits of the modules the term and the window's terms matched.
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
                            let weight = self.weights[term][run.field.index()]
                                .as_ref()
                                .expect("a scored list has a document frequency");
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
                    let part_records = records[part].expect("a matched module's part is pinned");
                    let build = p.pinned.expect("pinned part");
                    let local = module - p.base;
                    let module_raw = std::mem::take(&mut raw[k]);
                    let (quality_millis, category) = part_records.attributes(local);
                    let quality = (f64::from(quality_millis) / 1000.0) as f32;
                    let mut score = module_raw / (module_raw + SATURATION) * (1.0 + quality * 0.25);
                    if self.prefer_tests && category == ModuleCategory::Tests {
                        score *= TEST_PREFERENCE;
                    } else if category != ModuleCategory::Source {
                        score *= NON_SOURCE;
                    }
                    if let Some(coverage) = self.named.get(&builds[build].pin.repository_id) {
                        score *= 1.0 + NAME_LIFT * coverage;
                    }
                    self.top.push(Ranked {
                        score,
                        build,
                        module: local,
                    });
                }
            }
        }
        Some(())
    }

    /// Scores the modules of the pinned builds of a segment's `parts` from the segment's `lists`
    /// or, when fewer units, from the term lists of each pinned build's own index: the segment's
    /// postings against a lookup of each matched term in every pinned build and the pinned share
    /// of the postings, estimated by the builds' share of modules. `None` when the meter stops.
    fn score_found(
        &mut self,
        parts: &[PartView],
        lists: Vec<TermList<'_>>,
        terms: &[String],
        meter: &mut WorkMeter,
    ) -> Option<()> {
        if parts.iter().all(|p| p.pinned.is_some()) {
            return self.score(parts, listed(lists), meter);
        }
        let builds = self.builds;
        // Only terms with lists in the segment can be in its builds' own term lists.
        let matched = matched_terms(&lists);
        let merged: u64 = lists.iter().map(|(_, _, l)| u64::from(l.count())).sum();
        if !reads_own(builds, parts, matched.len(), merged, true) {
            return self.score(parts, listed(lists), meter);
        }
        for &p in parts.iter().filter(|p| p.pinned.is_some()) {
            let index = builds[p.pinned.expect("pinned")].index().terms();
            let lists = lookup(index, terms, matched.iter().copied(), meter)?;
            self.score(&[PartView { base: 0, ..p }], listed(lists), meter)?;
        }
        Some(())
    }
}
