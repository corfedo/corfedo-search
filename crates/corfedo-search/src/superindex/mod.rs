//! Immutable inverted segments with live shard ordinals: content quadgrams, content tails,
//! symbol-name trigrams and file language keys. Every list is stored, so an absent key means that
//! no shard of the segment contains the gram or language.
//!
//! The superindex is a tenant's ordinal table and segments. Segments and their charges are in
//! [`segment`], query lookups in [`lookup`], and merges, rewrites and their funding in
//! [`compaction`].
pub use crate::plan::sets::Bitmap as ShardBitmap;
use crate::plan::sets::Bitmap;
use corfedo_model::{ArtifactId, MemoryCharge, MemoryError};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

mod compaction;
mod lookup;
mod segment;

pub(crate) use compaction::Refusal;
pub use compaction::{CompactionError, Merged, Overlap, Workers};
use corfedo_compaction::one_budget;
pub(crate) use lookup::Family;
pub use lookup::ShardSet;
use segment::Globals;
pub use segment::{Segment, SegmentId};

/// Content quadgrams, content tails, symbol-name trigrams and language keys.
const FAMILIES: usize = 4;
/// The global ordinal of a segment's shard that was removed before its snapshot renumbered the
/// live shards.
const DEAD: u32 = u32::MAX;

/// The ordinal table: bookkeeping bounded by the node's assignments, kept outside the managed
/// budget in the node's memory headroom.
#[derive(Debug)]
struct Ordinals {
    /// Identifies the shard set; see [`Superindex::shard_set`].
    id: ShardSetId,
    slots: Box<[Option<ArtifactId>]>,
    /// What each live shard declares for its keys ([`ShardReader::superindex_bytes`]); zero for
    /// a removed shard.
    declared: Box<[u64]>,
    live: Bitmap,
}

/// Identifies a superindex's shard set: installs, removals and renumberings give a superindex
/// a new one; compactions keep it. Identifiers are not reused within the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ShardSetId(u64);

impl ShardSetId {
    fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

impl Ordinals {
    fn bytes_for(n: usize) -> u64 {
        (std::mem::size_of::<Self>()
            + n * (std::mem::size_of::<Option<ArtifactId>>() + std::mem::size_of::<u64>())
            + n.div_ceil(64) * 8) as u64
    }
}

/// Ordinals are renumbered only in a universe of at least this many ordinals, so a small
/// tenant's churn does not renumber it again and again.
const DENSIFY_UNIVERSE: usize = 128;

#[derive(Clone, Debug)]
pub struct Superindex {
    ordinals: Arc<Ordinals>,
    segments: Vec<Segment>,
}

impl Default for Superindex {
    fn default() -> Self {
        Self {
            ordinals: Arc::new(Ordinals {
                id: ShardSetId::next(),
                slots: Box::new([]),
                declared: Box::new([]),
                live: Bitmap::new(0),
            }),
            segments: Vec::new(),
        }
    }
}
impl Superindex {
    pub fn insert(&mut self, id: ArtifactId, segment: Segment) -> Result<u32, MemoryError> {
        Ok(self.insert_all(vec![(id, segment)])?[0])
    }

    /// Adds one-shard segments under consecutive new ordinals, copying the ordinal table once.
    pub fn insert_all(
        &mut self,
        shards: Vec<(ArtifactId, Segment)>,
    ) -> Result<Vec<u32>, MemoryError> {
        self.update(&[], shards)
    }

    /// Marks `removed` ordinals removed (ordinals not live are ignored), drops the segments
    /// left without live shards and adds one-shard segments under consecutive new ordinals,
    /// copying the ordinal table once.
    pub fn update(
        &mut self,
        removed: &[u32],
        inserted: Vec<(ArtifactId, Segment)>,
    ) -> Result<Vec<u32>, MemoryError> {
        let removed: Vec<u32> = removed
            .iter()
            .copied()
            .filter(|&o| self.is_live(o))
            .collect();
        if removed.is_empty() && inserted.is_empty() {
            return Ok(vec![]);
        }
        let start = self.ordinals.slots.len();
        let end = start + inserted.len();
        u32::try_from(end).map_err(|_| MemoryError::Capacity)?;
        let mut slots = Vec::with_capacity(end);
        slots.extend_from_slice(&self.ordinals.slots);
        let mut declared = Vec::with_capacity(end);
        declared.extend_from_slice(&self.ordinals.declared);
        let mut live = Bitmap::new(end as u32);
        live.words[..self.ordinals.live.words.len()].copy_from_slice(&self.ordinals.live.words);
        if !removed.is_empty() {
            for &ordinal in &removed {
                slots[ordinal as usize] = None;
                declared[ordinal as usize] = 0;
                live.set(ordinal, false);
            }
            // A segment without live shards only holds memory.
            self.segments
                .retain(|s| s.globals.as_slice().iter().any(|o| live.contains(*o)));
        }
        let mut ordinals = Vec::with_capacity(inserted.len());
        for (ordinal, (id, mut segment)) in (start as u32..).zip(inserted) {
            slots.push(Some(id));
            declared.push(segment.merge_bytes());
            live.set(ordinal, true);
            segment.globals = Globals::Single(ordinal);
            self.segments.push(segment);
            ordinals.push(ordinal);
        }
        self.ordinals = Arc::new(Ordinals {
            id: ShardSetId::next(),
            slots: slots.into(),
            declared: declared.into(),
            live,
        });
        Ok(ordinals)
    }

    pub fn remove(&mut self, ordinal: u32) -> Result<(), MemoryError> {
        self.remove_all(&[ordinal])
    }

    /// Marks shards removed, copying the ordinal table once. Ordinals not live are ignored.
    pub fn remove_all(&mut self, ordinals: &[u32]) -> Result<(), MemoryError> {
        self.update(ordinals, vec![]).map(|_| ())
    }

    /// Once removed ordinals outnumber live ones in a universe of at least 128 ordinals,
    /// renumbers the live shards densely in ordinal order: the segments keep their payloads and
    /// get new ordinal tables, in which removed shards are `u32::MAX`. Returns the new ordinal of
    /// each old live ordinal, or none when nothing was renumbered. The universe so stays at most
    /// about twice the live shards.
    pub fn densify(&mut self) -> Option<Vec<Option<u32>>> {
        let universe = self.ordinals.slots.len();
        let live = self.len();
        if universe < DENSIFY_UNIVERSE || universe - live <= live {
            return None;
        }
        let mut remap = vec![None; universe];
        let mut slots = Vec::with_capacity(live);
        let mut declared = Vec::with_capacity(live);
        for (ordinal, id) in self.ordinals.slots.iter().enumerate() {
            if let Some(id) = id {
                remap[ordinal] = Some(slots.len() as u32);
                slots.push(Some(*id));
                declared.push(self.ordinals.declared[ordinal]);
            }
        }
        let mut bits = Bitmap::new(live as u32);
        for ordinal in 0..live as u32 {
            bits.set(ordinal, true);
        }
        let renumber = |o: &u32| remap.get(*o as usize).copied().flatten().unwrap_or(DEAD);
        for segment in &mut self.segments {
            segment.globals = match &segment.globals {
                Globals::Single(o) => Globals::Single(renumber(o)),
                Globals::Many(ordinals) => Globals::Many(ordinals.iter().map(renumber).collect()),
            };
        }
        self.ordinals = Arc::new(Ordinals {
            id: ShardSetId::next(),
            slots: slots.into(),
            declared: declared.into(),
            live: bits,
        });
        Some(remap)
    }

    pub fn slots(&self) -> &[Option<ArtifactId>] {
        &self.ordinals.slots
    }

    /// The shard set's identifier.
    pub fn shard_set(&self) -> ShardSetId {
        self.ordinals.id
    }

    /// This superindex's segments that hold the payloads of `segments`, in their order, or none
    /// when one of them is no longer present. A segment of another snapshot carries that
    /// snapshot's ordinals; work on this superindex reads the segments it holds itself.
    pub fn resolve(&self, segments: &[Segment]) -> Option<Vec<Segment>> {
        let positions = self.positions();
        segments
            .iter()
            .map(|s| positions.get(&s.id()).map(|&p| self.segments[p].clone()))
            .collect()
    }

    /// Each segment's position, by its payload.
    fn positions(&self) -> BTreeMap<SegmentId, usize> {
        (self.segments.iter().enumerate())
            .map(|(i, s)| (s.id(), i))
            .collect()
    }

    pub fn ordinal_bytes(&self) -> u64 {
        if self.slots().is_empty() {
            0
        } else {
            Ordinals::bytes_for(self.slots().len())
        }
    }

    pub fn ordinal_universe(&self) -> u32 {
        self.ordinals.slots.len() as u32
    }

    pub fn segment_count(&self) -> usize {
        self.segments.len()
    }

    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    pub fn has_removed_ordinals(&self) -> bool {
        self.ordinals.slots.iter().any(Option::is_none)
    }

    pub fn len(&self) -> usize {
        self.ordinals.slots.iter().filter(|s| s.is_some()).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn segment_bytes(&self) -> u64 {
        self.segments.iter().map(|s| s.memory_charge_bytes()).sum()
    }

    /// The estimated bytes of the segments' keys merged into one segment; see
    /// [`Segment::merge_bytes`].
    pub fn merge_bytes(&self) -> u64 {
        self.segments.iter().map(|s| s.merge_bytes()).sum()
    }

    /// Whether `ordinal` holds a live shard.
    pub fn is_live(&self, ordinal: u32) -> bool {
        self.ordinals.live.contains(ordinal)
    }

    /// What the live shards of `segment` declare for their keys.
    pub fn live_declared(&self, segment: &Segment) -> u64 {
        segment
            .globals
            .as_slice()
            .iter()
            .filter(|o| self.is_live(**o))
            .map(|o| self.ordinals.declared[*o as usize])
            .sum()
    }

    /// What the live shards of `segment` declare beyond the bytes its payload is charged: the
    /// slack that keeps their declared share funded until a merge needs it.
    pub fn slack(&self, segment: &Segment) -> u64 {
        self.live_declared(segment)
            .saturating_sub(segment.memory_charge_bytes())
    }

    /// The bytes of `segment` beyond what its live shards declare: what a rewrite without its
    /// removed shards frees in managed memory.
    pub fn overhang(&self, segment: &Segment) -> u64 {
        segment
            .memory_charge_bytes()
            .saturating_sub(self.live_declared(segment))
    }

    /// The slack of every segment.
    pub fn slack_bytes(&self) -> u64 {
        self.segments.iter().map(|s| self.slack(s)).sum()
    }

    /// Live shards of `segment`.
    pub fn live_shards(&self, segment: &Segment) -> usize {
        segment
            .globals
            .as_slice()
            .iter()
            .filter(|o| self.is_live(**o))
            .count()
    }
}

impl Superindex {
    /// Whether new segments `segments` and their `slack` can join this superindex, whose
    /// tenant's slack is `tenant_slack`: either nothing is charged, or every segment is and every
    /// charge belongs to one budget. A superindex's segments are all charged or all uncharged, so
    /// its first segment stands for them.
    pub(crate) fn admits(
        &self,
        segments: &[&Segment],
        slack: &[MemoryCharge],
        tenant_slack: Option<&MemoryCharge>,
    ) -> bool {
        let guards: Vec<_> = (segments.iter().copied())
            .chain(self.segments.first())
            .map(|s| s.payload.charge())
            .collect();
        let charged: Vec<&MemoryCharge> = guards.iter().filter_map(|g| g.as_ref()).collect();
        if charged.is_empty() {
            return slack.is_empty() && tenant_slack.is_none();
        }
        let charges: Vec<&MemoryCharge> = (charged.iter().copied())
            .chain(slack)
            .chain(tenant_slack)
            .collect();
        charged.len() == guards.len() && one_budget(&charges)
    }
}
