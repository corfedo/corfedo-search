//! A leaf's matcher run over bytes: the first match of a leaf in a file or metadata text, the
//! occurrence cursors that capture a file's ranges in the whole file or its candidate units, and
//! the settlement of their charges to the bytes their searches can have read.
use super::{
    Leaf, Matcher, UnitRule,
    literal::{LiteralMatcher, LiteralOccurrences},
};
use crate::content::canonical_kind;
use corfedo_model::{ByteRange, WorkMeter};
use corfedo_shard::{
    SymbolView,
    grams::{UNIT_BYTES, UNIT_TEXT_BYTES, unit_count, unit_range},
};

// Cursors live in reused per-shard scratch; boxing would allocate per matching file.
#[allow(clippy::large_enum_variant)]
pub(super) enum Occurrences<'a> {
    Literal(LiteralOccurrences<'a>),
    /// A literal's occurrences in the candidate units of a file with several units. Each unit
    /// gives the occurrences that start in it, before the next unit's start, continuing after
    /// the previous unit's last occurrence: the whole file's occurrences.
    Units {
        matcher: &'a LiteralMatcher,
        content: &'a [u8],
        /// Candidate units, counted from the file's first unit, not yet scanned.
        units: std::vec::IntoIter<u32>,
        /// The unit being scanned and the end of the starts it gives.
        current: Option<(LiteralOccurrences<'a>, usize)>,
        /// Where the next occurrence may start.
        from: usize,
    },
    /// A regex's occurrences in the whole file. The bytes from `start` are charged when the
    /// first search starts, and settled by `rule` to the last match found.
    Regex {
        regex: &'a regex::bytes::Regex,
        rule: UnitRule,
        text: &'a [u8],
        start: usize,
        at: usize,
        /// Units charged and not yet settled, `None` before the first search.
        charged: Option<u64>,
        /// The last match found.
        last: Option<(usize, usize)>,
    },
    RegexUnits(RegexUnits<'a, std::vec::IntoIter<u32>>),
}

/// A regex's occurrences in the candidate units of a file with several units, under
/// [`UnitRule::Bounded`] or [`UnitRule::Lines`]: the whole file's occurrences. Each unit gives
/// a region, scanned from where the next occurrence may start:
/// - bounded: the occurrences that start in the unit, before the next unit's start;
/// - lines: the occurrences on the lines that intersect the unit.
///
/// `find_at` reads the bytes before a region for look-behind. A region's haystack ends after
/// its last line's `\n`, or, bounded, one character (4 bytes) past the unit, so look-ahead
/// after a match sees the bytes it sees in the whole file.
pub(super) struct RegexUnits<'a, I> {
    regex: &'a regex::bytes::Regex,
    rule: UnitRule,
    content: &'a [u8],
    /// Candidate units, ascending, counted from the file's first unit, not yet scanned.
    units: I,
    /// The region being scanned: its start, the next search position, the haystack end and
    /// the end of the starts it gives.
    current: Option<(usize, usize, usize, usize)>,
    /// The last match found in the region being scanned.
    last: Option<(usize, usize)>,
    /// Where the next occurrence may start. Regions end at a line start under
    /// [`UnitRule::Lines`].
    from: usize,
}

impl<'a, I: Iterator<Item = u32>> RegexUnits<'a, I> {
    pub(super) fn new(
        regex: &'a regex::bytes::Regex,
        rule: UnitRule,
        content: &'a [u8],
        units: I,
        from: usize,
    ) -> Self {
        Self {
            regex,
            rule,
            content,
            units,
            current: None,
            last: None,
            from,
        }
    }

    fn next(&mut self, meter: &mut WorkMeter) -> Option<Option<(usize, usize)>> {
        loop {
            if !meter.spend(1) {
                return None;
            }
            let (_, at, end, limit) = match &mut self.current {
                Some(region) => region,
                None => {
                    let Some(k) = self.units.next() else {
                        return Some(None);
                    };
                    match self.region(k, meter)? {
                        Some((start, end, limit)) => {
                            self.last = None;
                            self.current.insert((start, start, end, limit))
                        }
                        None => continue,
                    }
                }
            };
            let found = (*at <= *end)
                .then(|| self.regex.find_at(&self.content[..*end], *at))
                .flatten()
                .filter(|m| m.start() < *limit);
            if let Some(m) = &found {
                self.last = Some((m.start(), m.end()));
            }
            match found {
                Some(m) if m.is_empty() => *at = m.end() + 1,
                Some(m) => {
                    *at = m.end();
                    self.from = m.end();
                    return Some(Some((m.start(), m.end())));
                }
                None => {
                    self.from = self.from.max(*limit);
                    self.current = None;
                }
            }
        }
    }

    /// The first occurrence. Its region is charged as [`settle_probe`] bounds what the search
    /// read; regions without an occurrence are charged in full.
    pub(super) fn first(mut self, meter: &mut WorkMeter) -> Option<Option<(usize, usize)>> {
        let found = self.next(meter)?;
        if found.is_some() {
            self.settle(meter);
        }
        Some(found)
    }

    /// Settles the charge of the region being scanned, as [`settle_probe`] bounds what its
    /// search read up to the last match found, and ends it. A region being scanned has a
    /// match: its search runs as soon as it is charged, and a search without one ends it.
    fn settle(&mut self, meter: &mut WorkMeter) {
        if let (Some((start, _, end, _)), Some(m)) = (self.current.take(), self.last.take()) {
            let charged = (end - start) as u64;
            settle_probe(self.rule, &self.content[..end], start, m, charged, meter);
        }
    }

    /// The region of unit `k` not yet scanned, charged: its start, haystack end and the end of
    /// the starts it gives.
    fn region(&self, k: u32, meter: &mut WorkMeter) -> Option<Option<(usize, usize, usize)>> {
        let (content, from) = (self.content, self.from);
        let len = content.len();
        let range = unit_range(k, len);
        let (start, end, limit) = match self.rule {
            UnitRule::Bounded => {
                let limit = if k + 1 == unit_count(len) {
                    len
                } else {
                    range.start + UNIT_BYTES
                };
                (range.start.max(from), (range.end + 4).min(len), limit)
            }
            UnitRule::Lines => {
                // A previous region ended at a line start at or after the unit's end, past
                // every line that intersects the unit.
                if from >= range.end && content[from - 1] == b'\n' {
                    return Some(None);
                }
                let start = if from >= range.start {
                    from
                } else {
                    memchr::memrchr(b'\n', &content[from..range.start])
                        .map_or(from, |p| from + p + 1)
                };
                let scan = (range.end - 1).max(start);
                let end = memchr::memchr(b'\n', &content[scan..]).map_or(len, |p| scan + p + 1);
                if !meter.spend((range.start.saturating_sub(start) + end - scan) as u64) {
                    return None;
                }
                (start, end, end)
            }
            UnitRule::Whole => unreachable!("a regex verified in units"),
        };
        if start >= limit {
            return Some(None);
        }
        if !meter.spend((end - start) as u64) {
            return None;
        }

        #[cfg(feature = "allocation-profile")]
        crate::measurements::submitted(end - start);
        Some(Some((start, end, limit)))
    }
}

impl<'a> Occurrences<'a> {
    pub(super) fn new(leaf: &'a Leaf, text: &'a [u8], from: usize) -> Self {
        match &leaf.matcher {
            Matcher::Bytes { ci, .. } => Self::Literal(
                ci.as_ref()
                    .expect("prepared literal")
                    .occurrences_from(text, from),
            ),
            Matcher::Regex(regex) => Self::Regex {
                regex,
                rule: leaf.rule,
                text,
                start: from,
                at: from,
                charged: None,
                last: None,
            },
            _ => unreachable!("content matcher"),
        }
    }

    /// Settles the cursor's charge to the bytes its search can have read: a literal's window
    /// up to the end of the last occurrence it gave, a regex's text or region as
    /// [`settle_probe`] bounds it after the last match found. A search that ran to its end
    /// read everything it was charged.
    pub(super) fn settle(self, meter: &mut WorkMeter) {
        match self {
            Self::Literal(cursor)
            | Self::Units {
                current: Some((cursor, _)),
                ..
            } => cursor.settle(meter),
            Self::Units { .. } => {}
            Self::Regex {
                rule,
                text,
                start,
                charged: Some(charged),
                last,
                ..
            } if charged > 0 => match last {
                Some(m) => settle_probe(rule, text, start, m, charged, meter),
                // Stopped before its first search.
                None => meter.refund(charged),
            },
            Self::Regex { .. } => {}
            Self::RegexUnits(mut cursor) => cursor.settle(meter),
        }
    }

    pub(super) fn units(
        matcher: &'a Matcher,
        content: &'a [u8],
        units: Vec<u32>,
        from: usize,
    ) -> Self {
        let Matcher::Bytes { ci, .. } = matcher else {
            unreachable!("unit-verified literal")
        };
        Self::Units {
            matcher: ci.as_ref().expect("prepared literal"),
            content,
            units: units.into_iter(),
            current: None,
            from,
        }
    }

    pub(super) fn next(&mut self, meter: &mut WorkMeter) -> Option<Option<ByteRange>> {
        let span = match self {
            Self::Units {
                matcher,
                content,
                units,
                current,
                from,
            } => loop {
                if current.is_none() {
                    let Some(k) = units.next() else {
                        break None;
                    };
                    let range = unit_range(k, content.len());
                    let end = if k + 1 == unit_count(content.len()) {
                        content.len()
                    } else {
                        range.start + UNIT_BYTES
                    };
                    let start = range.start.max(*from);
                    if start >= end {
                        continue;
                    }
                    *current = Some((matcher.occurrences_from(&content[..range.end], start), end));
                }
                let (cursor, end) = current.as_mut().expect("scanned unit");
                match cursor.next(meter)? {
                    Some((s, e)) if s < *end => {
                        *from = e;
                        break Some((s, e));
                    }
                    _ => current.take().expect("scanned unit").0.settle(meter),
                }
            },
            Self::Regex {
                regex,
                text,
                start,
                at,
                charged,
                last,
                ..
            } => loop {
                if charged.is_none() {
                    let units = (text.len() - *start) as u64;
                    if !meter.spend(units) {
                        return None;
                    }

                    #[cfg(feature = "allocation-profile")]
                    crate::measurements::submitted(units as usize);
                    *charged = Some(units);
                }
                if !meter.spend(1) {
                    return None;
                }
                let found = (*at <= text.len())
                    .then(|| regex.find_at(text, *at))
                    .flatten();
                let Some(m) = found else {
                    // The search read the rest of the text.
                    *charged = Some(0);
                    break None;
                };
                *last = Some((m.start(), m.end()));
                *at = m.end();
                if m.is_empty() {
                    *at += 1;
                    continue;
                }
                break Some((m.start(), m.end()));
            },
            Self::Literal(cursor) => cursor.next(meter)?,
            Self::RegexUnits(cursor) => cursor.next(meter)?,
        };
        meter
            .spend(0)
            .then(|| span.map(|(s, e)| ByteRange::new(s as u64, e as u64).expect("occurrence")))
    }
}

pub(super) fn symbol_matches(
    leaf: &Leaf,
    symbol: SymbolView<'_>,
    meter: &mut WorkMeter,
) -> Option<bool> {
    let Some(kind) = canonical_kind(symbol.kind()) else {
        return Some(false);
    };
    Some(match &leaf.matcher {
        Matcher::Kind(wanted) => kind == *wanted,
        matcher => {
            leaf.kinds.contains(kind)
                && match_bytes(matcher, symbol.name_bytes(), 0, meter)?.is_some()
        }
    })
}

pub(super) fn match_bytes(
    matcher: &Matcher,
    text: &[u8],
    from: usize,
    meter: &mut WorkMeter,
) -> Option<Option<(usize, usize)>> {
    let result = match matcher {
        Matcher::Bytes {
            needle,
            case,
            exact,
            ci,
        } => {
            if *exact {
                if !meter.spend(text.len() as u64) {
                    return None;
                }
                (if *case {
                    text == needle.as_bytes()
                } else {
                    text.eq_ignore_ascii_case(needle.as_bytes())
                })
                .then_some((0, text.len()))
            } else {
                ci.as_ref()
                    .expect("prepared literal")
                    .find_from(text, from, meter)?
            }
        }
        Matcher::Regex(r) => {
            if !meter.spend(text.len() as u64) {
                return None;
            }

            #[cfg(feature = "allocation-profile")]
            crate::measurements::submitted(text.len());
            r.find_at(text, from).map(|m| (m.start(), m.end()))
        }
        Matcher::Glob(g) => {
            if !meter.spend(text.len() as u64) {
                return None;
            }
            g.is_match(std::str::from_utf8(text).expect("validated metadata"))
                .then_some((0, text.len()))
        }
        Matcher::Words { words, phrase } => {
            if !meter.spend((text.len() * words.len()) as u64) {
                return None;
            }
            let mut compared = 0;
            let matched = corfedo_query::name_words(text, words, *phrase, &mut compared);
            if !meter.spend(compared) {
                return None;
            }
            matched.then_some((0, text.len()))
        }
        Matcher::Kind(_) => unreachable!(),
    };
    meter.spend(0).then_some(result)
}

/// The first match of a content leaf at or after `from`. A literal's window holding the match
/// is charged from its start to the match end; a regex is charged as [`settle_probe`] bounds
/// what its search read. A probe without a match is charged as by [`match_bytes`].
pub(super) fn probe_bytes(
    matcher: &Matcher,
    rule: UnitRule,
    text: &[u8],
    from: usize,
    meter: &mut WorkMeter,
) -> Option<Option<(usize, usize)>> {
    match matcher {
        Matcher::Bytes {
            exact: false, ci, ..
        } => ci
            .as_ref()
            .expect("prepared literal")
            .probe_from(text, from, meter),
        Matcher::Regex(r) => {
            if !meter.spend(text.len() as u64) {
                return None;
            }

            #[cfg(feature = "allocation-profile")]
            crate::measurements::submitted(text.len());
            let found = r.find_at(text, from).map(|m| (m.start(), m.end()));
            if let Some(m) = found {
                settle_probe(rule, text, from, m, text.len() as u64, meter);
            }
            meter.spend(0).then_some(found)
        }
        _ => match_bytes(matcher, text, from, meter),
    }
}

/// Settles the charge of a regex search over `haystack` from `start` that was charged
/// `charged` units, at least the haystack from `start`, and whose last match is `(s, e)`, to
/// the bytes the search may have read. Under leftmost-first semantics the search reads on after
/// the match while a preferred longer match is possible:
/// - bounded: a match is at most [`UNIT_TEXT_BYTES`] long, so the search reads no further than
///   that past the start of the match (past its end for a nonempty match), and it is charged up
///   to there;
/// - lines: no match contains `\n`, so the search ends at the line holding the match end; it is
///   charged up to the end of that line and for the newline search;
/// - whole: the charge stays.
///
/// The search cannot read past the haystack, so the settled charge is at most `charged`: the
/// settlement only refunds.
fn settle_probe(
    rule: UnitRule,
    haystack: &[u8],
    start: usize,
    (s, e): (usize, usize),
    charged: u64,
    meter: &mut WorkMeter,
) {
    let read = match rule {
        UnitRule::Whole => return,
        UnitRule::Bounded => (e.max(s + 1) + UNIT_TEXT_BYTES).min(haystack.len()) - start,
        UnitRule::Lines => {
            let end = memchr::memchr(b'\n', &haystack[e..]).map_or(haystack.len(), |p| e + p + 1);
            end - start + end - e
        }
    } as u64;
    meter.refund(charged - read.min(charged));
}

/// Boolean metadata matching; regexes and globs stop at the first accepting state.
pub(super) fn matches_bytes(matcher: &Matcher, text: &[u8], meter: &mut WorkMeter) -> Option<bool> {
    match matcher {
        Matcher::Regex(r) => {
            if !meter.spend(text.len() as u64) {
                return None;
            }
            let matched = r.is_match(text);
            meter.spend(0).then_some(matched)
        }
        _ => Some(match_bytes(matcher, text, 0, meter)?.is_some()),
    }
}
