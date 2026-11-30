//! A tree's candidate files per shard and whether they are exact, from metered rarest-first
//! intersections and prefix unions over posting lists and from text-node sets.
//!
//! A set is exact when the tree is true for every file of it and false for every other file.
//! A text leaf's set comes from token postings and is exact; a language leaf's set comes from the
//! file records and is exact; match-all is exact. The sets of the other leaves come from gram
//! postings (content, path, file-name, extension and symbol-name leaves) or hold every file
//! (symbol-kind filters, leaves without grams) and may hold files that do not match, so they are
//! not exact. `AND` intersects and `OR` unites, exact
//! when every part is. `NOT` of an exact set removes it and is exact; `NOT` of any other set
//! removes nothing. An exact subtree has no content leaf, so it is never unknown.
use super::{
    Expr, Leaf, QueryPlan, Requirement, ShardContext, UnitRule,
    matching::matches_bytes,
    postings::{Postings, conjunction, decode_cost, prefix_union},
    sets::{Bitmap, Candidates},
    tokens,
};
use corfedo_model::WorkMeter;
use corfedo_query::Field;
use corfedo_shard::{ContentUnits, Cursor, ShardReader};

/// The files of the content units `units`: a file is a candidate when one of its units is.
/// Also returns the units when they differ from the files, that is when a file of the shard
/// has more than one unit. Unit 0 of each file is the file's ordinal, so the files start as a
/// copy of the first units; the further units of multi-unit files add their files.
pub(crate) fn project_units(
    units: Candidates,
    map: &ContentUnits,
    meter: &mut WorkMeter,
) -> Option<(Candidates, Option<Candidates>)> {
    let files = map.file_count();
    let source = match units {
        Candidates::All(_) => return Some((Candidates::All(files), None)),
        Candidates::Empty(_) => return Some((Candidates::Empty(files), None)),
        Candidates::Bits(bits) if map.count() == files => {
            return Some((Candidates::Bits(bits), None));
        }
        Candidates::Bits(bits) => bits,
    };
    let words = (files as usize).div_ceil(64);
    let further = u64::from(map.count() - files).div_ceil(64) + 1;
    if !meter.spend(words as u64 * 8 + further) {
        return None;
    }
    let mut out = Bitmap {
        universe: files,
        words: source.words[..words].to_vec(),
    };
    if !files.is_multiple_of(64) {
        out.words[words - 1] &= (1 << (files % 64)) - 1;
    }
    // Further units ascend with their files: walk the table along the set units.
    let multi = map.multi_unit_files();
    let mut entry = 0;
    for unit in source.iter_range(files..map.count()) {
        if !meter.spend(1) {
            return None;
        }
        while multi
            .get(entry + 1)
            .is_some_and(|(_, first)| *first <= unit)
        {
            entry += 1;
        }
        out.set(multi[entry].0, true);
    }
    Some((
        Candidates::Bits(out).normalize(),
        Some(Candidates::Bits(source)),
    ))
}

/// A shard's candidate files for a tree.
#[derive(Clone, Debug)]
pub(crate) struct CandidateSet {
    /// A superset of the files for which the tree is true.
    pub(crate) files: Candidates,
    /// Whether the tree is true exactly for `files` and false for every other file, as
    /// [`QueryPlan::exact_sets`] says for every shard.
    #[allow(
        dead_code,
        reason = "the engine reads the plan's exactness; the planner tests read the set's"
    )]
    pub(crate) exact: bool,
}

impl QueryPlan {
    pub(crate) fn symbol_candidates(
        &self,
        reader: &ShardReader,
        meter: &mut WorkMeter,
    ) -> Option<Candidates> {
        if !meter.spend(1) {
            return None;
        }
        match self.expression {
            Expr::Leaf(i) if self.leaves[i].field == Field::SymbolName => leaf_postings(
                &self.leaves[i],
                Postings::trigrams(reader.symbol_postings()),
                &mut Vec::new(),
                meter,
            ),
            _ => Some(Candidates::All(reader.symbol_count())),
        }
    }

    /// The candidate files of the shard of `context` and whether they are exact.
    pub(crate) fn candidates(
        &self,
        context: &mut ShardContext<'_>,
        meter: &mut WorkMeter,
    ) -> Option<CandidateSet> {
        Some(CandidateSet {
            files: self.candidate_expr(&self.expression, context, meter)?,
            exact: self.exact_sets(),
        })
    }

    /// Whether the candidate sets of the tree are exact in every shard.
    pub(crate) fn exact_sets(&self) -> bool {
        self.exact(&self.expression)
    }

    /// The files of the shard of `context` for which text leaf `i` is true, from token
    /// postings, computed once per shard.
    pub(super) fn text_files<'c>(
        &self,
        i: usize,
        context: &'c mut ShardContext<'_>,
        meter: &mut WorkMeter,
    ) -> Option<&'c Candidates> {
        if context.texts[i].is_none() {
            let reader = context.reader;
            let universe = reader.file_count();
            // The lookup's bitmap becomes the set.
            if !meter.spend(u64::from(universe).div_ceil(64) * 8) {
                return None;
            }
            let words = tokens::text_node_words(reader.token_postings(), &self.texts[i], meter)?;
            context.texts[i] = Some(Candidates::Bits(Bitmap { universe, words }).normalize());
        }
        context.texts[i].as_ref()
    }

    /// The files of the shard of `context` for which language leaf `i` is true: each entry of
    /// the shard's language table is compared once as the evaluator compares a file's label,
    /// its bytes reserved before, and the files are selected by their entry, one unit per file
    /// record reserved before the reads; computed once per shard.
    fn language_files<'c>(
        &self,
        i: usize,
        context: &'c mut ShardContext<'_>,
        meter: &mut WorkMeter,
    ) -> Option<&'c Candidates> {
        if context.records[i].is_none() {
            let matcher = &self.leaves[i].matcher;
            let reader = context.reader;
            let mut matched = Vec::with_capacity(reader.language_count().into());
            for id in 0..reader.language_count() {
                matched.push(matches_bytes(
                    matcher,
                    reader.language_label(id).as_bytes(),
                    meter,
                )?);
            }
            let count = reader.file_count();
            if !meter.spend(u64::from(count)) {
                return None;
            }
            let mut files = Candidates::bitmap(count, meter)?;
            for ordinal in 0..count {
                if matched[usize::from(reader.file(ordinal).language_id())] {
                    files.insert(ordinal);
                }
            }
            context.records[i] = Some(files.normalize());
        }
        context.records[i].as_ref()
    }

    /// Whether the candidate sets of `expr` are exact in every shard.
    fn exact(&self, expr: &Expr) -> bool {
        match expr {
            Expr::All | Expr::Text(_) => true,
            Expr::Leaf(i) => self.leaves[*i].field == Field::Language,
            Expr::Not(child) => self.exact(child),
            Expr::And(children) | Expr::Or(children) => children.iter().all(|c| self.exact(c)),
        }
    }

    fn candidate_expr(
        &self,
        expr: &Expr,
        context: &mut ShardContext<'_>,
        meter: &mut WorkMeter,
    ) -> Option<Candidates> {
        if !meter.spend(1) {
            return None;
        }
        let files = context.reader.file_count();
        match expr {
            Expr::All => Some(Candidates::All(files)),
            Expr::Not(child) if self.exact(child) => self
                .candidate_expr(child, context, meter)?
                .complement(meter),
            Expr::Not(_) => Some(Candidates::All(files)),
            Expr::Text(i) => self.text_files(*i, context, meter)?.copy(meter),
            Expr::And(children) | Expr::Or(children) => {
                let union = matches!(expr, Expr::Or(_));
                let mut out = if union {
                    Candidates::Empty(files)
                } else {
                    Candidates::All(files)
                };
                for child in children {
                    out = out.combine(self.candidate_expr(child, context, meter)?, union, meter)?;
                    if matches!(
                        (&out, union),
                        (Candidates::All(_), true) | (Candidates::Empty(_), false)
                    ) {
                        break;
                    }
                }
                Some(out)
            }
            Expr::Leaf(i) => match self.leaves[*i].field {
                Field::Content if self.leaves[*i].rule != UnitRule::Whole => {
                    self.regex_candidates(*i, context, meter)
                }
                Field::Content => match &self.leaves[*i].requirement {
                    // Verification reads only the candidate units of a literal that lies
                    // inside the unit where it starts.
                    Requirement::Keys(keys) if self.leaves[*i].unit_verified() => {
                        let postings = Postings::content(context.reader);
                        let units = conjunction(postings.keys, keys, &mut context.postings, meter)?;
                        let (files, units) =
                            project_units(units, context.reader.content_units(), meter)?;
                        context.units[*i] = units;
                        Some(files)
                    }
                    _ => leaf_postings(
                        &self.leaves[*i],
                        Postings::content(context.reader),
                        &mut context.postings,
                        meter,
                    ),
                },
                Field::Path | Field::Filename | Field::Extension => leaf_postings(
                    &self.leaves[*i],
                    Postings::trigrams(context.reader.path_postings()),
                    &mut context.postings,
                    meter,
                ),
                Field::SymbolName => {
                    if context.symbols[*i].is_none() {
                        context.symbols[*i] = Some(leaf_postings(
                            &self.leaves[*i],
                            Postings::trigrams(context.reader.symbol_postings()),
                            &mut context.postings,
                            meter,
                        )?);
                    }
                    map_symbols(
                        context.symbols[*i].as_ref().expect("symbol candidates"),
                        context.reader,
                        meter,
                    )
                }
                Field::Language => self.language_files(*i, context, meter)?.copy(meter),
            },
        }
    }

    /// The candidate files of content regex leaf `i` verified in units, and its candidate units
    /// in `context`. Each part's units are the union of its key sets' units, and its files
    /// their projection; the other conjuncts select files as for any leaf. Bounded regexes take
    /// the units every part shares, and their files; single-line regexes take the units of
    /// the part with the fewest. Without candidates the leaf has no candidate units either, so
    /// a file another leaf selects is not scanned for it.
    fn regex_candidates(
        &self,
        i: usize,
        context: &mut ShardContext<'_>,
        meter: &mut WorkMeter,
    ) -> Option<Candidates> {
        let leaf = &self.leaves[i];
        let postings = Postings::content(context.reader);
        let map = context.reader.content_units();
        let mut files = Candidates::All(map.file_count());
        let mut shared: Option<Candidates> = None;
        let mut fewest: Option<(u32, Option<Candidates>)> = None;
        for conjunct in leaf.requirement.conjuncts() {
            if matches!(files, Candidates::Empty(_)) || matches!(shared, Some(Candidates::Empty(_)))
            {
                break;
            }
            let Some(choices) = conjunct.key_choices() else {
                let more = requirement_postings(conjunct, postings, &mut context.postings, meter)?;
                files = files.combine(more, false, meter)?;
                continue;
            };
            let mut units = Candidates::Empty(postings.keys.universe());
            for choice in choices {
                let Requirement::Keys(keys) = choice else {
                    unreachable!("a key set")
                };
                let more = conjunction(postings.keys, keys, &mut context.postings, meter)?;
                units = units.combine(more, true, meter)?;
            }
            if leaf.rule == UnitRule::Bounded {
                shared = Some(match shared {
                    Some(shared) => shared.combine(units, false, meter)?,
                    None => units,
                });
                continue;
            }
            if !meter.spend(u64::from(units.universe()).div_ceil(64)) {
                return None;
            }
            let count = units.len();
            let (projected, units) = project_units(units, map, meter)?;
            files = files.combine(projected, false, meter)?;
            if fewest.as_ref().is_none_or(|(least, _)| count < *least) {
                fewest = Some((count, units));
            }
        }
        if matches!(files, Candidates::Empty(_)) || matches!(shared, Some(Candidates::Empty(_))) {
            context.units[i] = Some(Candidates::Empty(map.count()));
            return Some(Candidates::Empty(map.file_count()));
        }
        context.units[i] = match shared {
            Some(shared) => {
                let (projected, units) = project_units(shared, map, meter)?;
                files = files.combine(projected, false, meter)?;
                units
            }
            None => fewest.expect("a part").1,
        };
        Some(files)
    }
}

pub(super) fn leaf_postings<'a>(
    leaf: &Leaf,
    postings: Postings<'a>,
    cursors: &mut Vec<Cursor<'a>>,
    meter: &mut WorkMeter,
) -> Option<Candidates> {
    requirement_postings(&leaf.requirement, postings, cursors, meter)
}

fn requirement_postings<'a>(
    requirement: &Requirement,
    postings: Postings<'a>,
    cursors: &mut Vec<Cursor<'a>>,
    meter: &mut WorkMeter,
) -> Option<Candidates> {
    if !meter.spend(1) {
        return None;
    }
    let universe = postings.universe();
    match requirement {
        Requirement::All => Some(Candidates::All(universe)),
        Requirement::Keys(keys) => {
            let candidates = conjunction(postings.keys, keys, cursors, meter)?;
            match postings.units {
                Some(map) => Some(project_units(candidates, map, meter)?.0),
                None => Some(candidates),
            }
        }
        Requirement::Prefix(prefix) => {
            let Some(map) = postings.units else {
                let mut out = Candidates::bitmap(universe, meter)?;
                let Candidates::Bits(bits) = &mut out else {
                    unreachable!()
                };
                prefix_union(postings, *prefix, meter, |ordinal| bits.set(ordinal, true))?;
                return Some(out.normalize());
            };
            // Quadgram lists name units and the tail list names files.
            let mut units = Candidates::bitmap(map.count(), meter)?;
            let Candidates::Bits(bits) = &mut units else {
                unreachable!()
            };
            let keys = Postings {
                tail: None,
                ..postings
            };
            prefix_union(keys, *prefix, meter, |unit| bits.set(unit, true))?;
            let mut files = project_units(units.normalize(), map, meter)?.0;
            if let Some(tail) = postings.tail {
                if !meter.spend(tail.lookup_cost()) {
                    return None;
                }
                if let Some(list) = tail.lookup(*prefix) {
                    if !meter.spend(1 + decode_cost(list)) {
                        return None;
                    }
                    if !matches!(files, Candidates::All(_)) {
                        let mut bits = match files {
                            Candidates::Bits(bits) => bits,
                            _ => {
                                if !meter.spend(u64::from(universe).div_ceil(64) * 8) {
                                    return None;
                                }
                                Bitmap::new(universe)
                            }
                        };
                        list.iter().for_each(|file| bits.set(file, true));
                        files = Candidates::Bits(bits);
                    }
                }
            }
            Some(files)
        }
        Requirement::And(children) | Requirement::Or(children) => {
            let union = matches!(requirement, Requirement::Or(_));
            let mut out = if union {
                Candidates::Empty(universe)
            } else {
                Candidates::All(universe)
            };
            for child in children {
                out = out.combine(
                    requirement_postings(child, postings, cursors, meter)?,
                    union,
                    meter,
                )?;
                if matches!(
                    (&out, union),
                    (Candidates::All(_), true) | (Candidates::Empty(_), false)
                ) {
                    break;
                }
            }
            Some(out)
        }
    }
}

fn map_symbols(
    out: &Candidates,
    reader: &ShardReader,
    meter: &mut WorkMeter,
) -> Option<Candidates> {
    let files = reader.file_count();
    if matches!(out, Candidates::Empty(_)) {
        return Some(Candidates::Empty(files));
    }
    if matches!(out, Candidates::All(_)) {
        return Some(Candidates::All(files));
    }
    let mut mapped = Candidates::bitmap(files, meter)?;
    if !meter.spend(u64::from(out.universe()).div_ceil(64)) {
        return None;
    }
    for symbol in out.iter() {
        if !meter.spend(1) {
            return None;
        }
        mapped.insert(reader.symbol(symbol).file());
    }
    Some(mapped)
}
