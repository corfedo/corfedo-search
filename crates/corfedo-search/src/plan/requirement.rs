//! Folded gram requirements of a leaf: an AND/OR tree that every file, symbol name or
//! path containing a match satisfies.
//!
//! Content uses quadgrams: a string of at least four bytes requires its quadgrams; a
//! 3-byte string requires the quadgram range of its prefix or its tail gram (`Prefix`);
//! shorter strings require nothing. Symbol names and paths use trigrams.
//!
//! Content quadgram postings list content units, not files. A quadgram `Keys` therefore holds
//! the grams of one text of at most [`UNIT_TEXT_BYTES`], which lies inside the unit where it
//! starts: a longer string requires the keys of overlapping pieces, and the keys of different
//! texts are never joined into one `Keys`.
//!
//! Regex requirements are derived from the whole HIR. Each node yields an optional exact
//! set (every match of the node, ASCII-folded, is one of these strings) and a requirement
//! for its matches. Concatenation multiplies adjacent exact sets while they stay small, so
//! grams spanning node boundaries are kept; larger sets are reduced to the OR of their
//! strings' grams, and a concatenation with an inexact part has no exact set. Case variants fold to the same string and are deduplicated.
use corfedo_shard::grams::{UNIT_TEXT_BYTES, quadgram_keys, trigram_key, trigram_keys};
use regex_syntax::hir::{Class, Hir, HirKind};
use std::collections::BTreeSet;

/// Exact sets larger than this are reduced to their gram requirement.
const MAX_SET: usize = 16;
/// Classes with more characters than this match any string for requirement purposes.
const MAX_CLASS: usize = 32;

/// The gram family a leaf's postings use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Grams {
    Trigrams,
    Quadgrams,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Requirement {
    All,
    /// Every key's list (trigram or quadgram keys of the leaf's family). Quadgram keys are
    /// those of one text of at most [`UNIT_TEXT_BYTES`].
    Keys(Vec<u32>),
    /// Quadgram family only: the files containing a 3-byte folded string, the union of
    /// the quadgram range of the string and the tail gram of the string.
    Prefix(u32),
    And(Vec<Requirement>),
    Or(Vec<Requirement>),
}

impl Requirement {
    pub(crate) fn literal(bytes: &[u8], grams: Grams) -> Self {
        if grams == Grams::Quadgrams && bytes.len() > UNIT_TEXT_BYTES {
            // Pieces overlapping by three bytes hold every quadgram of the string.
            let step = UNIT_TEXT_BYTES - 3;
            let pieces = (0..bytes.len() - 3)
                .step_by(step)
                .map(|start| &bytes[start..bytes.len().min(start + UNIT_TEXT_BYTES)])
                .map(|piece| Self::literal(piece, grams))
                .collect();
            return Self::and(pieces, grams);
        }
        let mut keys: Vec<u32> = match (grams, bytes) {
            (Grams::Quadgrams, [a, b, c]) => return Self::Prefix(trigram_key(*a, *b, *c)),
            (Grams::Quadgrams, _) => quadgram_keys(bytes).collect(),
            (Grams::Trigrams, _) => trigram_keys(bytes).collect(),
        };
        keys.sort_unstable();
        keys.dedup();
        if keys.is_empty() {
            Self::All
        } else {
            Self::Keys(keys)
        }
    }

    /// `case` must match the case sensitivity the leaf's `regex::bytes::Regex` was built with.
    pub(crate) fn regex(pattern: &str, case: bool, grams: Grams) -> Self {
        corfedo_query::parse_regex(pattern, case, false)
            .map_or(Self::All, |hir| info(&hir, grams).into_requirement(grams))
    }

    /// Trigram `Keys` parts join into one list of keys; quadgram `Keys` stay apart, one per
    /// text.
    pub(crate) fn and(parts: Vec<Self>, grams: Grams) -> Self {
        let mut keys = Vec::new();
        let mut rest = Vec::new();
        let mut pending = parts;
        while let Some(part) = pending.pop() {
            match part {
                Self::All => {}
                Self::Keys(k) if grams == Grams::Trigrams => keys.extend(k),
                Self::And(children) => pending.extend(children),
                other => {
                    if !rest.contains(&other) {
                        rest.push(other);
                    }
                }
            }
        }
        if !keys.is_empty() {
            keys.sort_unstable();
            keys.dedup();
            rest.insert(0, Self::Keys(keys));
        }
        match rest.len() {
            0 => Self::All,
            1 => rest.pop().expect("one part"),
            _ => Self::And(rest),
        }
    }

    /// The requirements every match satisfies together: an `And`'s children, or itself.
    pub(crate) fn conjuncts(&self) -> &[Self] {
        match self {
            Self::And(children) => children,
            other => std::slice::from_ref(other),
        }
    }

    /// The key sets of a part every match holds one of as one text: a `Keys`, or an `Or` of
    /// `Keys` only, such as alternations and case-folding variants.
    pub(crate) fn key_choices(&self) -> Option<&[Self]> {
        match self {
            Self::Keys(_) => Some(std::slice::from_ref(self)),
            Self::Or(children) if children.iter().all(|c| matches!(c, Self::Keys(_))) => {
                Some(children)
            }
            _ => None,
        }
    }

    /// An empty alternative list is treated as unconstrained.
    fn or(parts: Vec<Self>) -> Self {
        let mut out: Vec<Self> = Vec::new();
        for part in parts {
            match part {
                Self::All => return Self::All,
                Self::Or(children) => {
                    for child in children {
                        if !out.contains(&child) {
                            out.push(child);
                        }
                    }
                }
                other => {
                    if !out.contains(&other) {
                        out.push(other);
                    }
                }
            }
        }
        match out.len() {
            0 => Self::All,
            1 => out.pop().expect("one alternative"),
            _ => Self::Or(out),
        }
    }

    fn of_set(set: &BTreeSet<Vec<u8>>, grams: Grams) -> Self {
        Self::or(set.iter().map(|s| Self::literal(s, grams)).collect())
    }
}

struct Info {
    exact: Option<BTreeSet<Vec<u8>>>,
    required: Requirement,
}

impl Info {
    fn exact(set: BTreeSet<Vec<u8>>) -> Self {
        Self {
            exact: Some(set),
            required: Requirement::All,
        }
    }

    fn any() -> Self {
        Self {
            exact: None,
            required: Requirement::All,
        }
    }

    fn into_requirement(self, grams: Grams) -> Requirement {
        match self.exact {
            Some(set) => {
                Requirement::and(vec![self.required, Requirement::of_set(&set, grams)], grams)
            }
            None => self.required,
        }
    }
}

fn info(hir: &Hir, grams: Grams) -> Info {
    match hir.kind() {
        HirKind::Empty | HirKind::Look(_) => Info::exact(BTreeSet::from([Vec::new()])),
        HirKind::Literal(literal) => Info::exact(BTreeSet::from([literal.0.to_ascii_lowercase()])),
        HirKind::Class(class) => class_strings(class).map_or_else(Info::any, Info::exact),
        HirKind::Capture(capture) => info(&capture.sub, grams),
        HirKind::Repetition(repetition) => {
            let sub = info(&repetition.sub, grams);
            match (repetition.min, repetition.max) {
                (0, Some(1)) => match sub.exact {
                    Some(mut set) if set.len() < MAX_SET => {
                        set.insert(Vec::new());
                        Info::exact(set)
                    }
                    _ => Info::any(),
                },
                (0, _) => Info::any(),
                (1, Some(1)) => sub,
                _ => Info {
                    exact: None,
                    required: sub.into_requirement(grams),
                },
            }
        }
        // `exact` is the set of the current run of exact children. Once a run ends, the
        // concatenation's matches are no longer one of a set of strings: the last run only
        // adds its requirement, so a parent never joins it to text outside the concatenation.
        HirKind::Concat(children) => {
            let mut parts = Vec::new();
            let mut exact = Some(BTreeSet::from([Vec::new()]));
            let mut whole = true;
            for child in children {
                let child = info(child, grams);
                parts.push(child.required);
                exact = match (exact, child.exact) {
                    (Some(a), Some(b)) if a.len() * b.len() <= MAX_SET => Some(
                        a.iter()
                            .flat_map(|x| b.iter().map(move |y| [x.as_slice(), y].concat()))
                            .collect(),
                    ),
                    (Some(a), b) => {
                        parts.push(Requirement::of_set(&a, grams));
                        whole = false;
                        b
                    }
                    (None, b) => b,
                };
            }
            if !whole && let Some(run) = exact.take() {
                parts.push(Requirement::of_set(&run, grams));
            }
            Info {
                exact,
                required: Requirement::and(parts, grams),
            }
        }
        HirKind::Alternation(children) => {
            let infos: Vec<Info> = children.iter().map(|c| info(c, grams)).collect();
            let size = infos
                .iter()
                .map(|i| i.exact.as_ref().map_or(usize::MAX, BTreeSet::len))
                .try_fold(0usize, usize::checked_add);
            if size.is_some_and(|n| n <= MAX_SET) {
                let mut set = BTreeSet::new();
                let mut required = Vec::new();
                for i in infos {
                    set.extend(i.exact.expect("exact alternative"));
                    required.push(i.required);
                }
                Info {
                    exact: Some(set),
                    required: Requirement::or(required),
                }
            } else {
                Info {
                    exact: None,
                    required: Requirement::or(
                        infos
                            .into_iter()
                            .map(|i| i.into_requirement(grams))
                            .collect(),
                    ),
                }
            }
        }
    }
}

/// The ASCII-folded strings a small class matches, or `None` for a large class.
fn class_strings(class: &Class) -> Option<BTreeSet<Vec<u8>>> {
    let mut out = BTreeSet::new();
    match class {
        Class::Unicode(c) => {
            let size: usize = c
                .ranges()
                .iter()
                .map(|r| r.end() as usize - r.start() as usize + 1)
                .sum();
            if size > MAX_CLASS {
                return None;
            }
            let mut buffer = [0; 4];
            for range in c.ranges() {
                for ch in range.start()..=range.end() {
                    out.insert(ch.encode_utf8(&mut buffer).as_bytes().to_ascii_lowercase());
                }
            }
        }
        Class::Bytes(c) => {
            let size: usize = c
                .ranges()
                .iter()
                .map(|r| usize::from(r.end() - r.start()) + 1)
                .sum();
            if size > MAX_CLASS {
                return None;
            }
            for range in c.ranges() {
                for b in range.start()..=range.end() {
                    out.insert(vec![b.to_ascii_lowercase()]);
                }
            }
        }
    }
    (out.len() <= MAX_SET).then_some(out)
}
