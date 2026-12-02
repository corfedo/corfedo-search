//! Candidate sets over a universe of ordinals (files, content units or symbols): a bitmap, all
//! ordinals or none, with metered set operations and ascending iteration.
use corfedo_model::WorkMeter;
use std::ops::Range;

#[derive(Clone, Debug)]
pub struct Bitmap {
    pub(crate) universe: u32,
    pub(crate) words: Vec<u64>,
}

impl Bitmap {
    pub(crate) fn new(universe: u32) -> Self {
        Self {
            universe,
            words: vec![0; (universe as usize).div_ceil(64)],
        }
    }

    pub fn contains(&self, ordinal: u32) -> bool {
        ordinal < self.universe && self.words[ordinal as usize / 64] & (1 << (ordinal % 64)) != 0
    }

    pub(crate) fn set(&mut self, ordinal: u32, present: bool) {
        assert!(ordinal < self.universe);
        let word = &mut self.words[ordinal as usize / 64];
        let bit = 1 << (ordinal % 64);
        if present {
            *word |= bit;
        } else {
            *word &= !bit;
        }
    }

    pub fn iter(&self) -> BitmapIter<'_> {
        self.iter_range(0..self.universe)
    }

    pub(crate) fn iter_range(&self, range: Range<u32>) -> BitmapIter<'_> {
        let end = range.end.min(self.universe);
        let start = range.start.min(end);
        let index = start as usize / 64;
        let current = self.words.get(index).copied().unwrap_or(0) & (u64::MAX << (start % 64));
        BitmapIter {
            words: &self.words,
            index,
            current,
            end,
        }
    }
}

pub struct BitmapIter<'a> {
    words: &'a [u64],
    index: usize,
    current: u64,
    end: u32,
}

impl Iterator for BitmapIter<'_> {
    type Item = u32;
    fn next(&mut self) -> Option<u32> {
        loop {
            if self.index as u64 * 64 >= u64::from(self.end) {
                return None;
            }
            if self.current != 0 {
                let bit = self.current.trailing_zeros();
                self.current &= self.current - 1;
                let ordinal = self.index as u32 * 64 + bit;
                return (ordinal < self.end).then_some(ordinal);
            }
            self.index += 1;
            self.current = *self.words.get(self.index)?;
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Candidates {
    All(u32),
    Empty(u32),
    Bits(Bitmap),
}

impl Candidates {
    pub(crate) fn universe(&self) -> u32 {
        match self {
            Self::All(n) | Self::Empty(n) => *n,
            Self::Bits(b) => b.universe,
        }
    }

    /// Number of candidate ordinals.
    pub(crate) fn len(&self) -> u32 {
        match self {
            Self::All(n) => *n,
            Self::Empty(_) => 0,
            Self::Bits(b) => b.words.iter().map(|w| w.count_ones()).sum(),
        }
    }

    /// Fills `prefix` with the candidates before each word of a bitmap, empty for the other
    /// sets, for [`Self::slot`]; the number of candidates.
    pub(crate) fn slots(&self, prefix: &mut Vec<u32>) -> u32 {
        prefix.clear();
        match self {
            Self::All(n) => *n,
            Self::Empty(_) => 0,
            Self::Bits(b) => {
                let mut before = 0;
                for word in &b.words {
                    prefix.push(before);
                    before += word.count_ones();
                }
                before
            }
        }
    }

    /// The slot of candidate `ordinal`, its index among the candidates in ascending order, with
    /// `prefix` from [`Self::slots`]; `None` when `ordinal` is not a candidate.
    #[inline]
    pub(crate) fn slot(&self, prefix: &[u32], ordinal: u32) -> Option<u32> {
        match self {
            Self::All(n) => (ordinal < *n).then_some(ordinal),
            Self::Empty(_) => None,
            Self::Bits(b) => {
                let w = ordinal as usize / 64;
                let word = *b.words.get(w)?;
                let bit = 1u64 << (ordinal % 64);
                (word & bit != 0).then(|| prefix[w] + (word & (bit - 1)).count_ones())
            }
        }
    }

    pub(crate) fn bitmap(universe: u32, meter: &mut WorkMeter) -> Option<Self> {
        meter
            .spend(u64::from(universe).div_ceil(64) * 8)
            .then(|| Self::Bits(Bitmap::new(universe)))
    }

    pub(crate) fn insert(&mut self, ordinal: u32) {
        if let Self::Bits(b) = self {
            b.set(ordinal, true);
        }
    }

    pub(crate) fn contains(&self, ordinal: u32) -> bool {
        match self {
            Self::All(n) => ordinal < *n,
            Self::Empty(_) => false,
            Self::Bits(b) => b.contains(ordinal),
        }
    }

    pub(crate) fn iter(&self) -> CandidateIter<'_> {
        self.iter_range(0..self.universe())
    }

    pub(crate) fn iter_range(&self, range: Range<u32>) -> CandidateIter<'_> {
        match self {
            Self::All(n) => CandidateIter::All(range.start.min(*n)..range.end.min(*n)),
            Self::Empty(_) => CandidateIter::All(0..0),
            Self::Bits(b) => CandidateIter::Bits(b.iter_range(range)),
        }
    }

    pub(crate) fn combine(self, rhs: Self, union: bool, meter: &mut WorkMeter) -> Option<Self> {
        debug_assert_eq!(self.universe(), rhs.universe());
        match (self, rhs, union) {
            (a @ Self::All(_), _, true)
            | (_, a @ Self::All(_), true)
            | (a @ Self::Empty(_), _, false)
            | (_, a @ Self::Empty(_), false) => Some(a),
            (Self::All(_), b, false) | (Self::Empty(_), b, true) => Some(b),
            (a, Self::All(_), false) | (a, Self::Empty(_), true) => Some(a),
            (Self::Bits(mut a), Self::Bits(b), _) => {
                for (word, rhs) in a.words.iter_mut().zip(b.words) {
                    if !meter.spend(1) {
                        return None;
                    }
                    if union {
                        *word |= rhs;
                    } else {
                        *word &= rhs;
                    }
                }
                Some(Self::Bits(a).normalize())
            }
        }
    }

    /// The ordinals of the universe the set does not hold.
    pub(crate) fn complement(self, meter: &mut WorkMeter) -> Option<Self> {
        match self {
            Self::All(n) => Some(Self::Empty(n)),
            Self::Empty(n) => Some(Self::All(n)),
            Self::Bits(mut b) => {
                if !meter.spend(b.words.len() as u64) {
                    return None;
                }
                for word in &mut b.words {
                    *word = !*word;
                }
                if !b.universe.is_multiple_of(64)
                    && let Some(last) = b.words.last_mut()
                {
                    *last &= (1 << (b.universe % 64)) - 1;
                }
                Some(Self::Bits(b).normalize())
            }
        }
    }

    /// A copy of the set; a bitmap's copy is reserved before it is made.
    pub(super) fn copy(&self, meter: &mut WorkMeter) -> Option<Self> {
        if let Self::Bits(b) = self
            && !meter.spend(b.words.len() as u64 * 8)
        {
            return None;
        }
        Some(self.clone())
    }

    pub(crate) fn normalize(self) -> Self {
        match self {
            Self::Bits(b) if b.words.iter().all(|w| *w == 0) => Self::Empty(b.universe),
            other => other,
        }
    }
}

pub(crate) enum CandidateIter<'a> {
    All(Range<u32>),
    Bits(BitmapIter<'a>),
}

impl Iterator for CandidateIter<'_> {
    type Item = u32;
    fn next(&mut self) -> Option<u32> {
        match self {
            Self::All(i) => i.next(),
            Self::Bits(i) => i.next(),
        }
    }
}
