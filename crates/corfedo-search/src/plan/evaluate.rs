//! Evaluation of the plan's tree for one file of a shard: the value of each node, true, false or
//! unknown, with leaves cached per file, and the capture of a matching file's ranges from its
//! positive content and symbol-name leaves.
use super::{
    Expr, Leaf, Matcher, QueryPlan, ShardContext, Truth,
    candidates::leaf_postings,
    matching::{Occurrences, RegexUnits, matches_bytes, probe_bytes, symbol_matches},
    postings::Postings,
    tokens::TermForms,
};
use corfedo_model::{ByteRange, PartialReason, WorkMeter};
use corfedo_query::Field;
use corfedo_shard::{
    FileView,
    grams::{unit_count, unit_range},
};

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Evaluation {
    matched: bool,
    unknown: bool,
    first: Option<(usize, usize)>,
}

impl QueryPlan {
    pub(crate) fn file_evaluator<'a, 'c>(
        &'a self,
        context: &'c mut ShardContext<'a>,
        ordinal: u32,
        max_file_bytes: usize,
        capture: bool,
    ) -> FileEvaluator<'a, 'c> {
        context.cache.fill(None);
        FileEvaluator {
            plan: self,
            file: context.reader.file(ordinal),
            context,
            max_file_bytes,
            capture,
            #[cfg(feature = "allocation-profile")]
            source_touched: false,
        }
    }

    /// The ranking terms of `terms`, bit `t` for term `t`, whose token-start occurrences in a
    /// hit are among the ranges its capture holds ([`FileEvaluator::capture`]): when the tree's
    /// only content or symbol-name leaf is a content literal in its root conjunction, the terms
    /// with one content form that is the literal's whole text, ASCII case aside when the literal
    /// matches case-insensitively and as written when it matches case-sensitively, and no two
    /// occurrences of the literal can overlap. Every hit matches that literal, its capture holds
    /// exactly the literal's occurrences, since no other leaf's ranges merge with them, and a
    /// form occurrence at a token start is one of them with the same range. The hit's distinct
    /// ranges are then the same with or without the term's occurrences.
    pub(crate) fn captured_terms(&self, terms: &[TermForms]) -> u128 {
        let capturing = self
            .leaves
            .iter()
            .filter(|l| matches!(l.field, Field::Content | Field::SymbolName))
            .count();
        if capturing != 1 {
            return 0;
        }
        let mut literals = Vec::new();
        self.root_literals(&self.expression, &mut literals);
        let mut captured = 0u128;
        for (t, term) in terms.iter().enumerate().take(u128::BITS as usize) {
            let [form] = term.content() else {
                continue;
            };
            if literals.iter().any(|(needle, case)| {
                let same = if *case {
                    term.case_sensitive() && form == needle
                } else {
                    form.eq_ignore_ascii_case(needle)
                };
                same && !self_overlapping(needle.as_bytes(), *case)
            }) {
                captured |= 1 << t;
            }
        }
        captured
    }

    /// The content literals of the root conjunction of `expr` as (text, case-sensitive).
    fn root_literals<'p>(&'p self, expr: &Expr, out: &mut Vec<(&'p str, bool)>) {
        match expr {
            Expr::And(children) => {
                for child in children {
                    self.root_literals(child, out);
                }
            }
            Expr::Leaf(i) => {
                let leaf = &self.leaves[*i];
                if let Matcher::Bytes {
                    needle,
                    case,
                    exact: false,
                    ..
                } = &leaf.matcher
                    && leaf.field == Field::Content
                {
                    out.push((needle, *case));
                }
            }
            _ => {}
        }
    }
}

/// Whether two occurrences of `needle` can overlap: a proper prefix of it equals its suffix of
/// the same length, compared as written when `case` and ASCII case-insensitively otherwise.
fn self_overlapping(needle: &[u8], case: bool) -> bool {
    let fold = |b: u8| if case { b } else { b.to_ascii_lowercase() };
    (1..needle.len()).any(|len| {
        needle[..len]
            .iter()
            .zip(&needle[needle.len() - len..])
            .all(|(a, b)| fold(*a) == fold(*b))
    })
}

pub(crate) struct FileEvaluator<'a, 'c> {
    plan: &'a QueryPlan,
    file: FileView<'a>,
    context: &'c mut ShardContext<'a>,
    max_file_bytes: usize,
    capture: bool,
    #[cfg(feature = "allocation-profile")]
    source_touched: bool,
}

impl FileEvaluator<'_, '_> {
    /// Whether the tree is true for the file; `None` when the work stopped.
    /// False and unknown are both "not true" here, so an `AND` outside a negation stops at its
    /// first child that is not true.
    pub fn evaluate(&mut self, meter: &mut WorkMeter) -> Option<bool> {
        self.eval(&self.plan.expression, false, meter)
            .map(|v| v.matched)
    }

    /// The truth of the tree for the file: a content leaf of a file whose stored content is
    /// larger than `max_file_bytes` is unknown, a text leaf is membership in the shard's
    /// text-node set from token postings, `AND` is false when a child is false, `OR` true when
    /// a child is true, and `NOT` of unknown is unknown; `None` when the work stopped.
    #[allow(
        dead_code,
        reason = "no engine path reads the three-valued truth; the planner tests do"
    )]
    pub fn truth(&mut self, meter: &mut WorkMeter) -> Option<Truth> {
        let v = self.eval(&self.plan.expression, true, meter)?;
        Some(if v.matched {
            Truth::True
        } else if v.unknown {
            Truth::Unknown
        } else {
            Truth::False
        })
    }

    /// The value of `e`. With `decide`, a value that is not true is false or unknown as 1.4
    /// defines; without it, it is only not true, and an `AND` stops at its first child that is
    /// not true. A negation decides its child.
    fn eval(&mut self, e: &Expr, decide: bool, meter: &mut WorkMeter) -> Option<Evaluation> {
        if !meter.spend(1) {
            return None;
        }
        match e {
            Expr::All => Some(Evaluation {
                matched: true,
                ..Evaluation::default()
            }),
            Expr::Not(child) => {
                let v = self.eval(child, true, meter)?;
                Some(Evaluation {
                    matched: !v.matched && !v.unknown,
                    unknown: v.unknown,
                    first: None,
                })
            }
            // When deciding, an unknown child does not end an `AND`: a later false child makes
            // it false.
            Expr::And(children) => {
                let mut unknown = false;
                for child in children {
                    let v = self.eval(child, decide, meter)?;
                    if !decide && !v.matched {
                        return Some(v);
                    }
                    if v.unknown {
                        unknown = true;
                    } else if !v.matched {
                        return Some(Evaluation::default());
                    }
                }
                Some(Evaluation {
                    matched: !unknown,
                    unknown,
                    first: None,
                })
            }
            // A validated tree has no negation directly under `OR`.
            Expr::Or(children) => {
                let (mut matched, mut unknown) = (false, false);
                for child in children {
                    let v = self.eval(child, decide, meter)?;
                    unknown |= v.unknown;
                    if v.matched {
                        matched = true;
                        if !self.capture {
                            break;
                        }
                    }
                }
                Some(Evaluation {
                    matched,
                    unknown: unknown && !matched,
                    first: None,
                })
            }
            Expr::Text(i) => {
                let ordinal = self.file.ordinal();
                let files = self.plan.text_files(*i, self.context, meter)?;
                Some(Evaluation {
                    matched: files.contains(ordinal),
                    ..Evaluation::default()
                })
            }
            Expr::Leaf(i) => {
                if let Some(v) = self.context.cache[*i] {
                    return Some(v);
                }
                let leaf = &self.plan.leaves[*i];
                let mut v = Evaluation::default();
                if leaf.field == Field::SymbolName {
                    if self.context.symbols[*i].is_none() {
                        self.context.symbols[*i] = Some(leaf_postings(
                            leaf,
                            Postings::trigrams(self.context.reader.symbol_postings()),
                            &mut self.context.postings,
                            meter,
                        )?);
                    }
                    for ordinal in self.context.symbols[*i]
                        .as_ref()
                        .expect("symbol candidates")
                        .iter_range(self.file.symbols())
                    {
                        if !meter.spend(1) {
                            return None;
                        }
                        if symbol_matches(leaf, self.context.reader.symbol(ordinal), meter)? {
                            v.matched = true;
                            break;
                        }
                    }
                } else if leaf.field == Field::Content {
                    if self.file.content_len() as usize > self.max_file_bytes {
                        meter.summary_mut().mark(PartialReason::FilePolicySkip);
                        v.unknown = true;
                    } else {
                        #[cfg(feature = "allocation-profile")]
                        let _source = crate::measurements::SourceGuard::new();
                        #[cfg(feature = "allocation-profile")]
                        if !self.source_touched {
                            self.source_touched = true;
                            crate::measurements::update(|c| c.source_files_touched += 1);
                        }
                        let content = self.file.searchable_content();
                        v.first = match (self.candidate_units(*i), &leaf.matcher) {
                            (Some(units), Matcher::Regex(regex)) => {
                                RegexUnits::new(regex, leaf.rule, content, units, 0).first(meter)?
                            }
                            // An occurrence lies in the unit where it starts, and that unit
                            // holds every quadgram of the literal.
                            (Some(units), _) => {
                                let mut first = None;
                                for k in units {
                                    let range = unit_range(k, content.len());
                                    first = probe_bytes(
                                        &leaf.matcher,
                                        leaf.rule,
                                        &content[..range.end],
                                        range.start,
                                        meter,
                                    )?;
                                    if first.is_some() {
                                        break;
                                    }
                                }
                                first
                            }
                            (None, _) => probe_bytes(&leaf.matcher, leaf.rule, content, 0, meter)?,
                        };
                        v.matched = v.first.is_some();
                    }
                } else {
                    v.matched = self.metadata_leaf(leaf, meter)?;
                }
                self.context.cache[*i] = Some(v);
                Some(v)
            }
        }
    }

    /// The indexes of the candidate units of leaf `i` among the file's units, ascending; `None`
    /// when the whole file is read.
    fn candidate_units(&self, i: usize) -> Option<impl Iterator<Item = u32> + use<'_>> {
        let units = self.context.units[i].as_ref()?;
        if unit_count(self.file.searchable_content().len()) == 1 {
            return None;
        }
        let further = self.file.further_units();
        let first = units.contains(self.file.ordinal());
        Some(
            first.then_some(0).into_iter().chain(
                units
                    .iter_range(further.clone())
                    .map(move |u| u - further.start + 1),
            ),
        )
    }

    fn metadata_leaf(&self, leaf: &Leaf, meter: &mut WorkMeter) -> Option<bool> {
        let text = match leaf.field {
            Field::Path => self.file.path(),
            Field::Filename => self.file.path().rsplit('/').next().expect("filename"),
            Field::Extension => self
                .file
                .path()
                .rsplit('/')
                .next()
                .expect("filename")
                .rsplit_once('.')
                .map_or("", |(_, ext)| ext),
            Field::Language => self.file.language(),
            _ => unreachable!(),
        };
        matches_bytes(&leaf.matcher, text.as_bytes(), meter)
    }

    /// The value of `e` from the leaves evaluated so far; `None` when it is unknown or rests on
    /// a leaf not evaluated.
    fn known(&self, e: &Expr) -> Option<bool> {
        match e {
            Expr::All => Some(true),
            Expr::Leaf(i) => self.context.cache[*i]
                .filter(|v| !v.unknown)
                .map(|v| v.matched),
            Expr::Text(i) => self.context.texts[*i]
                .as_ref()
                .map(|files| files.contains(self.file.ordinal())),
            Expr::Not(c) => self.known(c).map(|v| !v),
            Expr::And(c) => {
                if c.iter().any(|c| self.known(c) == Some(false)) {
                    Some(false)
                } else if c.iter().all(|c| self.known(c) == Some(true)) {
                    Some(true)
                } else {
                    None
                }
            }
            Expr::Or(c) => {
                if c.iter().any(|c| self.known(c) == Some(true)) {
                    Some(true)
                } else if c.iter().all(|c| self.known(c) == Some(false)) {
                    Some(false)
                } else {
                    None
                }
            }
        }
    }

    fn contributing(&self, e: &Expr, out: &mut Vec<usize>) -> bool {
        if self.known(e) != Some(true) {
            return false;
        }
        match e {
            // A text leaf gives no ranges of its own.
            Expr::All | Expr::Text(_) => true,
            Expr::Leaf(i) => {
                let matched = self.context.cache[*i].is_some_and(|v| v.matched);
                let leaf = &self.plan.leaves[*i];
                if matched
                    && (leaf.field == Field::Content
                        || leaf.field == Field::SymbolName
                            && !matches!(leaf.matcher, Matcher::Kind(_)))
                {
                    out.push(*i);
                }
                matched
            }
            Expr::Not(_) => true,
            Expr::And(c) => {
                let base = out.len();
                for child in c {
                    if !self.contributing(child, out) {
                        out.truncate(base);
                        return false;
                    }
                }
                true
            }
            Expr::Or(c) => {
                let mut matched = false;
                for child in c {
                    matched |= self.contributing(child, out);
                }
                matched
            }
        }
    }

    /// Adds to `ranges` the first `limit` ranges of a matching file, in file order, and the
    /// start of the next one when it has more: the occurrences of its positive content leaves
    /// merged with the names of the declarations that its positive symbol-name leaves match,
    /// where overlapping ranges merge. The range after the first `limit` begins where the next
    /// range begins and ends where its merge stood when the capture stopped. `Some(false)` when
    /// no positive leaf gives ranges and `None` when the work stopped. Called once the file is
    /// known to match, so stopping early leaves its truth as it is.
    pub(crate) fn capture(
        &mut self,
        limit: usize,
        ranges: &mut Vec<ByteRange>,
        meter: &mut WorkMeter,
    ) -> Option<bool> {
        let base = ranges.len();
        let mut pending: Option<ByteRange> = None;
        let captured = self.merge(meter, |range| match pending {
            Some(p) if range.start() < p.end() => {
                pending = Some(
                    ByteRange::new(p.start(), p.end().max(range.end())).expect("merged range"),
                );
                true
            }
            _ => {
                ranges.extend(pending.replace(range));
                ranges.len() - base < limit
            }
        })?;
        ranges.extend(pending);
        Some(captured)
    }

    /// Merges one lookahead cursor per positive content leaf, each resuming at the leaf's cached
    /// first match, with the names of the declarations that positive symbol-name leaves match,
    /// and passes each range in ascending order to `visit` until it returns false.
    /// `Some(false)` when no positive leaf gives ranges.
    /// On every exit the cursors' charges are settled to the bytes their searches can have
    /// read; `None` when the work stopped.
    fn merge(
        &mut self,
        meter: &mut WorkMeter,
        mut visit: impl FnMut(ByteRange) -> bool,
    ) -> Option<bool> {
        let mut positive = std::mem::take(&mut self.context.positive);
        positive.clear();
        // One unit per leaf and text leaf selects the positive leaves; the cursors and their
        // scratch are reused per shard.
        let result = if meter.spend((self.plan.leaves.len() + self.plan.texts.len()) as u64) {
            self.contributing(&self.plan.expression, &mut positive);
            // Content leaves first, each group in leaf order.
            let leaves = &self.plan.leaves;
            positive.sort_unstable_by_key(|i| (leaves[*i].field != Field::Content, *i));
            positive.dedup();
            self.merge_positive(&positive, meter, &mut visit)
        } else {
            None
        };
        for cursor in self.context.cursors.drain(..) {
            cursor.settle(meter);
        }
        self.context.positive = positive;
        result
    }

    fn merge_positive(
        &mut self,
        positive: &[usize],
        meter: &mut WorkMeter,
        visit: &mut impl FnMut(ByteRange) -> bool,
    ) -> Option<bool> {
        if positive.is_empty() {
            return Some(false);
        }

        #[cfg(feature = "allocation-profile")]
        let _source = crate::measurements::SourceGuard::new();
        let content = self.file.searchable_content();
        let plan = self.plan;
        let (content_leaves, symbol_leaves) = positive
            .split_at(positive.partition_point(|i| plan.leaves[*i].field == Field::Content));
        let declarations = &mut self.context.declarations;
        declarations.clear();
        for i in symbol_leaves {
            let leaf = &plan.leaves[*i];
            for ordinal in self.context.symbols[*i]
                .as_ref()
                .expect("symbol candidates")
                .iter_range(self.file.symbols())
            {
                if !meter.spend(1) {
                    return None;
                }
                let symbol = self.context.reader.symbol(ordinal);
                if symbol_matches(leaf, symbol, meter)? {
                    declarations.push(symbol.name_range());
                }
            }
        }
        declarations.sort_unstable();
        declarations.dedup();
        if content_leaves.is_empty() && declarations.is_empty() {
            return Some(false);
        }
        for i in content_leaves {
            let from = self.context.cache[*i]
                .and_then(|v| v.first)
                .map_or(0, |(s, _)| s);
            let leaf = &plan.leaves[*i];
            let cursor = match self.candidate_units(*i) {
                Some(units) => {
                    let units: Vec<u32> = units.collect();
                    if !meter.spend(units.len() as u64 * 4) {
                        return None;
                    }
                    match &leaf.matcher {
                        Matcher::Regex(regex) => Occurrences::RegexUnits(RegexUnits::new(
                            regex,
                            leaf.rule,
                            content,
                            units.into_iter(),
                            from,
                        )),
                        matcher => Occurrences::units(matcher, content, units, from),
                    }
                }
                None => Occurrences::new(leaf, content, from),
            };
            self.context.cursors.push(cursor);
        }
        let declarations = &self.context.declarations;
        let cursors = &mut self.context.cursors;
        let next = &mut self.context.next;
        next.clear();
        for cursor in cursors.iter_mut() {
            next.push(cursor.next(meter)?);
        }
        let mut declaration = 0;
        loop {
            // One unit per cursor compared and one for the range passed on.
            if !meter.spend(next.len() as u64 + 1) {
                return None;
            }
            let occurrence = next
                .iter()
                .enumerate()
                .filter_map(|(i, r)| r.map(|r| (i, r)))
                .min_by_key(|(_, r)| *r);
            let named = declarations.get(declaration).copied();
            match (occurrence, named) {
                (Some((index, range)), named) if named.is_none_or(|name| range <= name) => {
                    if !visit(range) {
                        break;
                    }
                    next[index] = cursors[index].next(meter)?;
                }
                (_, Some(name)) => {
                    declaration += 1;
                    if !visit(name) {
                        break;
                    }
                }
                (_, None) => break,
            }
        }
        Some(true)
    }
}
