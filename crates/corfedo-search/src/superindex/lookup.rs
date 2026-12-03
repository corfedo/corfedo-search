//! Query lookups: the shards of a superindex whose keys may satisfy a requirement.
use super::{DEAD, Segment, Superindex};
use crate::plan::{
    postings::{Postings, conjunction, prefix_union},
    requirement::Requirement,
    sets::{Bitmap, Candidates},
};
use corfedo_model::WorkMeter;

#[derive(Clone, Copy)]
pub(crate) enum Family {
    Content,
    Symbols,
    Languages,
}

impl Segment {
    /// Whether this one-shard segment's shard may satisfy `requirement` over `family`.
    fn shard_matches(
        &self,
        family: Family,
        requirement: &Requirement,
        meter: &mut WorkMeter,
    ) -> Option<bool> {
        let (keys, tail) = match family {
            Family::Content => (self.index(0), Some(self.index(1))),
            Family::Symbols => (self.index(2), None),
            Family::Languages => (self.index(3), None),
        };
        match requirement {
            Requirement::Keys(wanted) => {
                for key in wanted {
                    if !meter.spend(keys.lookup_cost()) {
                        return None;
                    }
                    if !keys.contains(*key) {
                        return Some(false);
                    }
                }
                Some(true)
            }
            Requirement::Prefix(prefix) => {
                let (first, last) = corfedo_shard::grams::prefix_range(*prefix);
                let cost = keys.lookup_cost() + tail.map_or(0, |t| t.lookup_cost()) + 1;
                if !meter.spend(cost) {
                    return None;
                }
                Some(
                    keys.range(first, last).next().is_some()
                        || tail.is_some_and(|t| t.contains(*prefix)),
                )
            }
            _ => unreachable!("leaf requirement"),
        }
    }
}

#[derive(Clone, Debug)]
pub enum ShardSet {
    All,
    Bits(Bitmap),
}

impl ShardSet {
    pub fn contains(&self, ordinal: u32) -> bool {
        match self {
            Self::All => true,
            Self::Bits(b) => b.contains(ordinal),
        }
    }

    pub(crate) fn combine(self, rhs: Self, union: bool, meter: &mut WorkMeter) -> Option<Self> {
        match (self, rhs, union) {
            (a @ Self::All, _, true) | (_, a @ Self::All, true) => Some(a),
            (Self::All, b, false) | (b, Self::All, false) => Some(b),
            (Self::Bits(a), Self::Bits(b), _) => {
                let set = Candidates::Bits(a).combine(Candidates::Bits(b), union, meter)?;
                Some(Self::Bits(match set {
                    Candidates::Bits(b) => b,
                    Candidates::Empty(n) => Bitmap::new(n),
                    Candidates::All(_) => unreachable!(),
                }))
            }
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        matches!(self,Self::Bits(b) if b.words.iter().all(|w|*w==0))
    }
}

impl Superindex {
    pub(crate) fn mask(&self, set: ShardSet, meter: &mut WorkMeter) -> Option<ShardSet> {
        match set {
            ShardSet::All => Some(ShardSet::All),
            ShardSet::Bits(mut b) => {
                for (word, live) in b.words.iter_mut().zip(&self.ordinals.live.words) {
                    if !meter.spend(1) {
                        return None;
                    }
                    *word &= live;
                }
                Some(ShardSet::Bits(b))
            }
        }
    }

    /// Sets the global ordinals of the shards that may satisfy a `Keys` or `Prefix`
    /// requirement over `family`. Removed shards that a renumbering left without an ordinal are
    /// skipped.
    pub(crate) fn requirement(
        &self,
        family: Family,
        requirement: &Requirement,
        out: &mut Bitmap,
        meter: &mut WorkMeter,
    ) -> Option<()> {
        let mut cursors = Vec::new();
        for segment in &self.segments {
            let globals = segment.globals.as_slice();
            if segment.is_single() {
                if globals[0] != DEAD && segment.shard_matches(family, requirement, meter)? {
                    out.set(globals[0], true);
                }
                continue;
            }
            let mut set = |local: u32| {
                let global = globals[local as usize];
                if global != DEAD {
                    out.set(global, true);
                }
            };
            let postings = match family {
                Family::Content => Postings {
                    keys: segment.index(0).postings().keys,
                    tail: Some(segment.index(1).postings().keys),
                    units: None,
                },
                Family::Symbols => segment.index(2).postings(),
                Family::Languages => segment.index(3).postings(),
            };
            match requirement {
                Requirement::Keys(keys) => {
                    let local = conjunction(postings.keys, keys, &mut cursors, meter)?;
                    for ordinal in local.iter() {
                        if !meter.spend(1) {
                            return None;
                        }
                        set(ordinal);
                    }
                }
                Requirement::Prefix(prefix) => {
                    prefix_union(postings, *prefix, meter, set)?;
                }
                _ => unreachable!("leaf requirement"),
            }
        }
        Some(())
    }
}
