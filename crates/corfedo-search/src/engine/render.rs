//! The content match of a file-match hit: its first [`RENDER_RANGES`] ranges merged, each
//! range's tier, the ranges kept within the request's `max_ranges_per_hit` by tier, and the
//! excerpt chunks around the kept ranges ([`content_match`]). Search adds the token-start
//! occurrences of the ranking terms' content forms ([`FormTable`]) to the ranges its plan
//! captures. Both come in file order and stop after their first [`RENDER_RANGES`] and one more,
//! so the hit's first [`RENDER_RANGES`] ranges are among them and the one more tells that
//! ranges are left out.
//!
//! Work units: one per content byte up to where the occurrences stop, one per further byte a
//! lookup in the form table reads and the bytes of each comparison with a form as written; two
//! per range found for the sort and merge; for the tiers one per merged range and one per
//! symbol of the file, one per further declaration open at a merged range and the bytes
//! compared with a declaration's name; and the snippet bytes and 32 per kept range for the
//! chunks, each reserved before the work it pays for.
use super::*;
use crate::plan::tokens::TermForms;
use corfedo_query::token_start;

/// The ranges a hit renders at most: its first in file order (by start, then by end), distinct,
/// before overlapping ones merge. Ranges after them are left out and the hit is truncated.
pub(super) const RENDER_RANGES: usize = 1 << 16;

/// The units of the form table's root, one per entry.
const ROOT_UNITS: u64 = 256;

/// The content forms of a query's ranking terms in one trie over their ASCII-lowercased bytes,
/// built once per search, so one pass over a hit's content finds the forms of every term. Terms
/// whose occurrences a hit's capture already holds ([`QueryPlan::captured_terms`]) are left out.
pub(super) struct FormTable {
    /// Per lowercased first byte, the node of that byte; 0 for none.
    root: Box<[u32; 256]>,
    /// The nodes, the root at 0, a node's depth the length of the forms that end at it.
    nodes: Vec<FormNode>,
    /// The terms in the table, bit `t` for term `t`.
    rendered: u128,
}

#[derive(Default)]
struct FormNode {
    /// The nodes of the lowercased next bytes, by byte.
    children: Vec<(u8, u32)>,
    /// The forms that end at the node.
    forms: Vec<FormEnd>,
}

struct FormEnd {
    /// The index of the form's term.
    term: usize,
    /// A form matched as written that has an ASCII letter: its bytes, compared after the
    /// lookup. Every other form matches ASCII case-insensitively, as the lookup does.
    written: Option<Box<[u8]>>,
}

impl FormTable {
    /// The table of the terms of `terms` that are not in `captured`, bit `t` for term `t`.
    pub(super) fn new(terms: &[TermForms], captured: u128) -> Self {
        let mut table = Self {
            root: Box::new([0; 256]),
            nodes: vec![FormNode::default()],
            rendered: 0,
        };
        for (term, forms) in terms.iter().enumerate() {
            if captured >> term & 1 == 1 {
                continue;
            }
            table.rendered |= 1 << term;
            for form in forms.content() {
                let mut at = 0;
                for b in form.bytes() {
                    at = match table.child(at, b) {
                        Some(next) => next,
                        None => table.add_child(at, b),
                    };
                }
                let written = (forms.case_sensitive()
                    && form.bytes().any(|b| b.is_ascii_alphabetic()))
                .then(|| form.as_bytes().into());
                table.nodes[at as usize]
                    .forms
                    .push(FormEnd { term, written });
            }
        }
        table
    }

    /// The preparation units of the table of `terms` without `captured`, known before it is
    /// built: its root and one per byte of each form.
    pub(super) fn preparation_units(terms: &[TermForms], captured: u128) -> u64 {
        ROOT_UNITS
            + terms
                .iter()
                .enumerate()
                .filter(|(t, _)| captured >> t & 1 == 0)
                .flat_map(|(_, forms)| forms.content())
                .map(|f| f.len() as u64)
                .sum::<u64>()
    }

    /// The node after node `at` for the byte `b`, compared lowercased.
    fn child(&self, at: u32, b: u8) -> Option<u32> {
        let b = b.to_ascii_lowercase();
        if at == 0 {
            return Some(self.root[usize::from(b)]).filter(|n| *n != 0);
        }
        let children = &self.nodes[at as usize].children;
        children
            .binary_search_by_key(&b, |(c, _)| *c)
            .ok()
            .map(|i| children[i].1)
    }

    fn add_child(&mut self, at: u32, b: u8) -> u32 {
        let b = b.to_ascii_lowercase();
        let node = u32::try_from(self.nodes.len()).expect("form table nodes");
        self.nodes.push(FormNode::default());
        if at == 0 {
            self.root[usize::from(b)] = node;
        } else {
            let children = &mut self.nodes[at as usize].children;
            let i = children.partition_point(|(c, _)| *c < b);
            children.insert(i, (b, node));
        }
        node
    }

    /// Adds to `found`, which holds a hit's captured ranges in file order, the range of each
    /// content form of a term in `terms` and in the table, bit `t` for term `t`, that begins at
    /// a token start of `content` and is not a captured range, in file order: each range once,
    /// also where forms overlap or one is a prefix of another. One pass over `content` looks up
    /// the bytes at each token start in the table, up to where [`RENDER_RANGES`] distinct
    /// ranges, captured or found, begin before it: a range from there is not among the first
    /// [`RENDER_RANGES`]. Without such a term it reads nothing. `None` when the work stopped.
    pub(super) fn occurrences(
        &self,
        terms: u128,
        content: &[u8],
        meter: &mut WorkMeter,
        found: &mut Vec<ByteRange>,
    ) -> Option<()> {
        let terms = terms & self.rendered;
        if terms == 0 {
            return Some(());
        }
        let base = found.len();
        // Where the ranges are cut after `added` found ones: a range that begins at or after the
        // start of the captured range with RENDER_RANGES - `added` captured ranges before it
        // follows RENDER_RANGES distinct ranges.
        let cutoff = |found: &[ByteRange], added: usize| {
            RENDER_RANGES.checked_sub(added).map_or(0, |k| {
                found[..base]
                    .get(k)
                    .map_or(content.len(), |r| r.start() as usize)
            })
        };
        let mut limit = cutoff(found, 0);
        // One unit per byte up to the cut: its token-start test and the first byte of a lookup
        // from it. The bytes the scan does not reach are refunded.
        if !meter.spend(limit as u64) {
            return None;
        }
        let charged = limit;
        let mut start = 0;
        while start < limit {
            let Some(mut at) = self.child(0, content[start]) else {
                start += 1;
                continue;
            };
            if !token_start(content, start) {
                start += 1;
                continue;
            }
            let mut end = start + 1;
            'forms: loop {
                for form in &self.nodes[at as usize].forms {
                    if (terms >> form.term) & 1 == 0 {
                        continue;
                    }
                    if let Some(written) = &form.written {
                        if !meter.spend(written.len() as u64) {
                            return None;
                        }
                        if content[start..end] != **written {
                            continue;
                        }
                    }
                    let range = ByteRange::new(start as u64, end as u64).expect("occurrence");
                    // Forms of several terms may end at one node; the ranges of a start come by
                    // end, so a repeated range follows the one it repeats.
                    if found.len() > base && found.last() == Some(&range) {
                        continue;
                    }
                    // A captured range counts once; captured ranges do not overlap, so at most
                    // one begins here.
                    if found[..base]
                        .binary_search_by_key(&range.start(), |r| r.start())
                        .is_ok_and(|i| found[i] == range)
                    {
                        continue;
                    }
                    found.push(range);
                    limit = limit.min(cutoff(found, found.len() - base));
                    // Longer forms from this start sort after this range.
                    if limit <= start {
                        break 'forms;
                    }
                }
                if end == content.len() || self.nodes[at as usize].children.is_empty() {
                    break;
                }
                if !meter.spend(1) {
                    return None;
                }
                match self.child(at, content[end]) {
                    Some(next) => (at, end) = (next, end + 1),
                    None => break,
                }
            }
            start += 1;
        }
        meter.refund((charged - start.min(charged)) as u64);
        Some(())
    }
}

/// The content match of `file` of `reader` with the ranges `found`, in any order: the first
/// [`RENDER_RANGES`] distinct ranges in file order, overlapping ones merged, the best tiers'
/// ranges kept first (in file order within a tier) up to `max_ranges_per_hit`, and with snippet
/// bytes the chunks of the kept ranges in order of their best range's tier. The match is
/// truncated when ranges are left out of either cut. `Some(None)` without ranges; `None` when
/// the work stopped.
pub(super) fn content_match(
    reader: &corfedo_shard::ShardReader,
    file: corfedo_shard::FileView<'_>,
    mut found: Vec<ByteRange>,
    options: &SearchOptions,
    meter: &mut WorkMeter,
) -> Result<Option<Option<ContentMatch>>, SearchError> {
    if found.is_empty() {
        return Ok(Some(None));
    }
    if !meter.spend(found.len() as u64 * 2) {
        return Ok(None);
    }
    found.sort_unstable();
    found.dedup();
    let dropped = found.len() > RENDER_RANGES;
    found.truncate(RENDER_RANGES);
    let mut merged: Vec<ByteRange> = Vec::with_capacity(found.len());
    for r in found {
        match merged.last_mut() {
            Some(p) if r.start() < p.end() => {
                *p = ByteRange::new(p.start(), p.end().max(r.end())).expect("merged range");
            }
            _ => merged.push(r),
        }
    }
    let symbols = file.symbols();
    if !meter.spend(merged.len() as u64 + u64::from(symbols.end - symbols.start)) {
        return Ok(None);
    }
    let Some(tiers) = match_tiers(reader, file, &merged, meter) else {
        return Ok(None);
    };
    // The kept ranges are the best tiers' first, in file order within a tier: tiers below
    // `cut` whole and the first `room` ranges of tier `cut`.
    let mut counts = [0usize; 3];
    for t in &tiers {
        counts[*t as usize] += 1;
    }
    let truncated = dropped || merged.len() > options.max_ranges_per_hit;
    let (mut cut, mut room) = (3, 0);
    let mut left = options.max_ranges_per_hit;
    for (t, n) in counts.iter().enumerate() {
        if *n > left {
            (cut, room) = (t, left);
            break;
        }
        left -= n;
    }
    let mut kept_tiers: Vec<(ByteRange, u8)> =
        Vec::with_capacity(options.max_ranges_per_hit.min(merged.len()));
    for (r, t) in merged.iter().zip(&tiers) {
        if (*t as usize) < cut {
            kept_tiers.push((*r, *t));
        } else if *t as usize == cut && room > 0 {
            room -= 1;
            kept_tiers.push((*r, *t));
        }
    }
    let ranges: Vec<ByteRange> = kept_tiers.iter().map(|(r, _)| *r).collect();
    let mut content = ContentMatch {
        ranges,
        ranges_truncated: truncated,
        chunks: vec![],
        chunks_truncated: false,
    };
    if options.snippet_bytes > 0 {
        if !meter.spend((options.snippet_bytes + content.ranges.len() * 32) as u64) {
            return Ok(None);
        }
        let page = crate::chunks::build_mapped_chunks(
            file,
            &content.ranges,
            &[],
            crate::chunks::ChunkOptions {
                context_lines: 2,
                max_chunks: PAGE_CHUNKS,
                max_bytes: options.snippet_bytes,
            },
        )?;
        // Chunks come in order of their best match's tier, in file order within a tier.
        let mut chunks: Vec<(u8, crate::chunks::Chunk)> = page
            .chunks
            .into_iter()
            .map(|c| {
                let tier = kept_tiers
                    .iter()
                    .filter(|(r, _)| r.start() < c.range.end() && r.end() > c.range.start())
                    .map(|(_, t)| *t)
                    .min()
                    .unwrap_or(2);
                (tier, c)
            })
            .collect();
        chunks.sort_by_key(|(tier, _)| *tier);
        content.chunks = chunks.into_iter().map(|(_, c)| c).collect();
        content.chunks_truncated = page.truncated || content.ranges_truncated;
    }
    Ok(Some(Some(content)))
}

/// Each match's evidence tier, for matches in file order: 0 on the first line of a declaration
/// whose name contains it, 1 inside a declaration, 2 elsewhere (imports, module-level code, impl
/// block headers); `None` when the work stopped. A file's declarations are stored by start
/// (enclosing ones first), so one sweep keeps the declarations open at each match. Whether a
/// match lies in a declaration and on its first line are comparisons of offsets the shard
/// stores (its extent and the line offsets); a declaration's name is read only for a match on
/// its first line that is not longer than the name.
///
/// The caller has reserved one unit per match, which pays for the first declaration it
/// examines, and one per declaration of the file, which pays for its sweep. A match reserves one
/// unit per further declaration open at it, and a name comparison its most compared bytes
/// before it reads the name, refunding those it does not compare.
fn match_tiers(
    reader: &corfedo_shard::ShardReader,
    file: corfedo_shard::FileView<'_>,
    matches: &[ByteRange],
    meter: &mut WorkMeter,
) -> Option<Vec<u8>> {
    let (content, lines, symbols) = (file.content(), file.line_offsets(), file.symbols());
    // (end, end of its first line, ordinal) of each declaration open at the match.
    let mut open: Vec<(u64, u64, u32)> = vec![];
    let mut next = symbols.start;
    let mut tiers = Vec::with_capacity(matches.len());
    for r in matches {
        let (s, e) = (r.start(), r.end());
        while next < symbols.end {
            let symbol = reader.symbol(next);
            let declaration = symbol.byte_range();
            if declaration.start() > s {
                break;
            }
            let ordinal = next;
            next += 1;
            if crate::content::canonical_kind(symbol.kind()).is_none() {
                continue;
            }
            // The declaration's start line counts the line starts at or before its start, so
            // it is also the index of the next line's start, one byte after the line's `\n`.
            let first_line_end = lines
                .get(symbol.lines().0 as usize)
                .map_or(content.len() as u64, |next_line| u64::from(next_line) - 1);
            open.push((declaration.end(), first_line_end, ordinal));
        }
        open.retain(|(end, _, _)| *end > s);
        if open.len() > 1 && !meter.spend(open.len() as u64 - 1) {
            return None;
        }
        let text = &content[s as usize..e as usize];
        let mut tier = 2;
        for &(end, first_line_end, ordinal) in open.iter().rev() {
            if e > end {
                continue;
            }
            if e <= first_line_end {
                let name = reader.symbol(ordinal).name_bytes();
                if name_contains(name, text, meter)? {
                    tier = 0;
                    break;
                }
            }
            tier = 1;
        }
        tiers.push(tier);
    }
    Some(tiers)
}

/// Whether `name` contains `text`, compared ASCII case-insensitively; an empty `text` or one
/// longer than `name` is not contained. `None` when the work stopped. The most bytes the
/// comparison may compare are reserved before it reads `name`, and those it does not compare are
/// refunded.
fn name_contains(name: &[u8], text: &[u8], meter: &mut WorkMeter) -> Option<bool> {
    let width = text.len();
    if width == 0 || width > name.len() {
        return Some(false);
    }
    let starts = name.len() - width + 1;
    let most = (starts * width) as u64;
    if !meter.spend(most) {
        return None;
    }
    let mut compared = 0;
    let mut found = false;
    for at in 0..starts {
        let window = &name[at..at + width];
        let same = window
            .iter()
            .zip(text)
            .take_while(|(a, b)| a.eq_ignore_ascii_case(b))
            .count();
        compared += (same + 1).min(width);
        if same == width {
            found = true;
            break;
        }
    }
    meter.refund(most - compared as u64);
    Some(found)
}
