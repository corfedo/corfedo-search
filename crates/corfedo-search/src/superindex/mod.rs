//! Immutable inverted segments with live shard ordinals: content quadgrams, content tails,
//! symbol-name trigrams and file language keys. Every list is stored, so an absent key means that
//! no shard of the segment contains the gram or language.
pub use crate::plan::sets::Bitmap as ShardBitmap;
use crate::plan::{
    postings::{Postings, conjunction, prefix_union},
    requirement::Requirement,
    sets::{Bitmap, Candidates},
};
use corfedo_model::{ArtifactId, MemoryCharge, MemoryClass, MemoryError, WorkMeter};
use corfedo_shard::{
    KeyRange, PostingIndex, PostingLayout, PostingList, PostingSizes, SEGMENT_BLOCK_KEYS,
    ShardReader,
};
use std::{collections::BTreeSet, sync::Arc};

mod merge;
use merge::Merger;

#[derive(Clone, Copy)]
pub(crate) enum Family {
    Content,
    Symbols,
    Languages,
}

/// Content quadgrams, content tails, symbol-name trigrams and language keys.
const FAMILIES: usize = 4;
#[derive(Debug)]
pub struct Segment {
    shards: Box<[u32]>,
    keys: Keys,
    charge: Option<MemoryCharge>,
}

// The encoded variant stays inline: a shard declares a segment owner of this size for either
// kind, and boxing would add an allocation to every encoded segment.
#[allow(clippy::large_enum_variant)]
enum Keys {
    /// One shard's keys, read from its own content, tail and symbol posting sections, and its
    /// language keys, ascending. Every key stands for the list `{0}`.
    Shard {
        reader: Arc<ShardReader>,
        languages: Box<[u32]>,
    },
    /// Encoded families whose lists hold the segment's local ordinals.
    Encoded {
        families: [Box<[u8]>; FAMILIES],
        layouts: [PostingLayout; FAMILIES],
    },
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Shard { reader, languages } => f
                .debug_struct("Shard")
                .field("artifact", &reader.reference().id())
                .field("languages", languages)
                .finish(),
            Self::Encoded { layouts, .. } => {
                f.debug_struct("Encoded").field("layouts", layouts).finish()
            }
        }
    }
}

// A one-shard segment's owner, ordinal and `Arc` counts stay within what a shard declares for
// it besides its families.
const _: () = assert!(
    SINGLE_FIXED_BYTES + 2 * std::mem::size_of::<usize>() as u64
        <= corfedo_shard::SEGMENT_FIXED_BYTES
);

impl Segment {
    /// The one-shard segment of `reader` under its global `ordinal`.
    fn single_at(reader: Arc<ShardReader>, ordinal: u32) -> Self {
        let mut segment = Self::single(reader);
        segment.shards[0] = ordinal;
        segment
    }

    /// The one-shard segment of `reader`: its content, tail, symbol and language keys, each with
    /// the list `{0}`. It reads the keys from the shard and copies only its language keys.
    pub fn single(reader: Arc<ShardReader>) -> Self {
        let languages = reader.language_keys().into_boxed_slice();
        Self {
            shards: Box::new([0]),
            keys: Keys::Shard { reader, languages },
            charge: None,
        }
    }

    fn new(shards: Box<[u32]>, families: [Box<[u8]>; FAMILIES]) -> Self {
        let universe = shards.len() as u32;
        let layouts = std::array::from_fn(|i| {
            let layout = PostingLayout::parse(&families[i], universe, SEGMENT_BLOCK_KEYS)
                .expect("segment posting header");
            debug_assert!(layout.view(&families[i]).validate(1 << 32).is_ok());
            layout
        });
        Self {
            shards,
            keys: Keys::Encoded { families, layouts },
            charge: None,
        }
    }

    pub fn memory_charge_bytes(&self) -> u64 {
        let keys = match &self.keys {
            Keys::Shard { languages, .. } => std::mem::size_of_val(&**languages),
            Keys::Encoded { families, .. } => families.iter().map(|f| f.len()).sum(),
        };
        (std::mem::size_of::<Self>() + std::mem::size_of_val(&*self.shards) + keys) as u64
    }

    pub(crate) fn with_charge(mut self, mut charge: MemoryCharge) -> Result<Self, MemoryError> {
        charge.shrink(self.memory_charge_bytes())?;
        self.charge = Some(charge);
        Ok(self)
    }

    /// The bytes this segment's keys take in a segment they are merged into, at most: an encoded
    /// segment's own bytes, or what a one-shard segment's shard declares beyond its reader, which
    /// is the merge's bound for it.
    pub fn merge_bytes(&self) -> u64 {
        match &self.keys {
            Keys::Shard { reader, .. } => reader
                .reference()
                .resident_bytes()
                .saturating_sub(reader.memory_charge_bytes().unwrap_or(0)),
            Keys::Encoded { .. } => self.memory_charge_bytes(),
        }
    }

    /// Whether the segment reads one shard's keys from the shard.
    pub fn is_single(&self) -> bool {
        matches!(self.keys, Keys::Shard { .. })
    }

    fn index(&self, family: usize) -> FamilyIndex<'_> {
        match &self.keys {
            Keys::Encoded { families, layouts } => {
                FamilyIndex::Encoded(layouts[family].view(&families[family]))
            }
            Keys::Shard { reader, languages } => match family {
                0 => FamilyIndex::Shard(reader.content_postings().quad),
                1 => FamilyIndex::Shard(reader.content_postings().tail),
                2 => FamilyIndex::Shard(reader.symbol_postings()),
                _ => FamilyIndex::Languages(languages),
            },
        }
    }

    /// Encoded bytes of the content, tail, symbol and language families; zero for a segment
    /// that reads its keys from its shard.
    pub fn family_bytes(&self) -> [usize; FAMILIES] {
        match &self.keys {
            Keys::Encoded { families, .. } => families.each_ref().map(|f| f.len()),
            Keys::Shard { .. } => [0; FAMILIES],
        }
    }

    pub fn shard_ordinals(&self) -> &[u32] {
        &self.shards
    }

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

/// Segments are equal when they hold the same shards and keys; their charges are not compared.
impl PartialEq for Segment {
    fn eq(&self, other: &Self) -> bool {
        self.shards == other.shards
            && match (&self.keys, &other.keys) {
                (Keys::Encoded { families: a, .. }, Keys::Encoded { families: b, .. }) => a == b,
                (
                    Keys::Shard {
                        reader: a,
                        languages: x,
                    },
                    Keys::Shard {
                        reader: b,
                        languages: y,
                    },
                ) => Arc::ptr_eq(a, b) && x == y,
                _ => false,
            }
    }
}

/// One family of a segment.
#[derive(Clone, Copy)]
enum FamilyIndex<'a> {
    /// Lists over the segment's local ordinals.
    Encoded(PostingIndex<'a>),
    /// A shard's posting section: its keys, each standing for the list `{0}`.
    Shard(PostingIndex<'a>),
    /// A shard's ascending language keys, each standing for the list `{0}`.
    Languages(&'a [u32]),
}

impl<'a> FamilyIndex<'a> {
    fn postings(self) -> Postings<'a> {
        match self {
            Self::Encoded(index) => Postings::trigrams(index),
            _ => unreachable!("encoded family"),
        }
    }

    /// Work units of one lookup.
    fn lookup_cost(self) -> u64 {
        match self {
            Self::Encoded(index) | Self::Shard(index) => index.lookup_cost(),
            Self::Languages(keys) => 1 + u64::from(keys.len().max(1).ilog2()),
        }
    }

    fn contains(self, key: u32) -> bool {
        match self {
            Self::Encoded(index) | Self::Shard(index) => index.lookup(key).is_some(),
            Self::Languages(keys) => keys.binary_search(&key).is_ok(),
        }
    }

    /// The postings the family's lists hold.
    fn posting_count(self) -> u64 {
        match self {
            Self::Encoded(index) => index.posting_count(),
            Self::Shard(index) => u64::from(index.key_count()),
            Self::Languages(keys) => keys.len() as u64,
        }
    }

    /// Blocks of the family; a language key is a block of its own.
    fn block_count(self) -> u32 {
        match self {
            Self::Encoded(index) | Self::Shard(index) => index.block_count(),
            Self::Languages(keys) => keys.len() as u32,
        }
    }

    fn block_first_key(self, block: u32) -> u32 {
        match self {
            Self::Encoded(index) | Self::Shard(index) => index.block_first_key(block),
            Self::Languages(keys) => keys[block as usize],
        }
    }

    /// Every `(key, list)` with `first ≤ key ≤ last`, in key order, with lists over the
    /// segment's local ordinals.
    fn range(self, first: u32, last: u32) -> FamilyRange<'a> {
        match self {
            Self::Encoded(index) => FamilyRange::Encoded(index.range(first, last)),
            Self::Shard(index) => FamilyRange::Shard(index.range(first, last)),
            Self::Languages(keys) => {
                let from = keys.partition_point(|k| *k < first);
                let to = keys.partition_point(|k| *k <= last).max(from);
                FamilyRange::Languages(keys[from..to].iter())
            }
        }
    }
}

#[derive(Clone)]
enum FamilyRange<'a> {
    Encoded(KeyRange<'a>),
    Shard(KeyRange<'a>),
    Languages(std::slice::Iter<'a, u32>),
}

impl<'a> Iterator for FamilyRange<'a> {
    type Item = (u32, PostingList<'a>);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Encoded(range) => range.next(),
            Self::Shard(range) => range.next().map(|(key, _)| (key, PostingList::Single(0))),
            Self::Languages(keys) => keys.next().map(|key| (*key, PostingList::Single(0))),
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

/// The ordinal table: bookkeeping bounded by the node's assignments, kept outside the managed
/// budget in the node's memory headroom.
#[derive(Debug)]
struct Ordinals {
    slots: Box<[Option<ArtifactId>]>,
    live: Bitmap,
}

impl Ordinals {
    fn bytes_for(n: usize) -> u64 {
        (std::mem::size_of::<Self>()
            + n * std::mem::size_of::<Option<ArtifactId>>()
            + n.div_ceil(64) * 8) as u64
    }
}

/// A rebased compaction: the superindex and the new ordinal of each live ordinal of its base.
pub type Rebased = (Superindex, Vec<Option<u32>>);
/// Why a compaction was not prepared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CompactionError {
    /// The merged segment would be larger than the one-shard segments of its live shards, which
    /// is what the shards declare for it.
    #[error("merged segment exceeds the one-shard segments of its shards")]
    OverBound,
    /// The new segments and the merge scratch would exceed the compaction reserve.
    #[error("compaction exceeds the compaction reserve")]
    OverReserve,
    #[error(transparent)]
    Memory(#[from] MemoryError),
}

impl CompactionError {
    /// Whether the same work would be refused again: only memory other owners hold passes.
    pub fn refused(self) -> bool {
        !matches!(self, Self::Memory(MemoryError::Busy))
    }
}

#[derive(Clone, Debug)]
pub struct Superindex {
    ordinals: Arc<Ordinals>,
    segments: Vec<Arc<Segment>>,
}

impl Default for Superindex {
    fn default() -> Self {
        Self {
            ordinals: Arc::new(Ordinals {
                slots: Box::new([]),
                live: Bitmap::new(0),
            }),
            segments: Vec::new(),
        }
    }
}

impl Superindex {
    fn reserve(&self, bytes: u64, class: MemoryClass) -> Result<Option<MemoryCharge>, MemoryError> {
        let charge = self.segments.iter().find_map(|s| s.charge.as_ref());
        charge.map(|c| c.reserve_sibling(bytes, class)).transpose()
    }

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
            .filter(|&o| {
                self.ordinals
                    .slots
                    .get(o as usize)
                    .is_some_and(Option::is_some)
            })
            .collect();
        if removed.is_empty() && inserted.is_empty() {
            return Ok(vec![]);
        }
        let start = self.ordinals.slots.len();
        let end = start + inserted.len();
        u32::try_from(end).map_err(|_| MemoryError::Capacity)?;
        let mut slots = Vec::with_capacity(end);
        slots.extend_from_slice(&self.ordinals.slots);
        let mut live = Bitmap::new(end as u32);
        live.words[..self.ordinals.live.words.len()].copy_from_slice(&self.ordinals.live.words);
        if !removed.is_empty() {
            for &ordinal in &removed {
                slots[ordinal as usize] = None;
                live.set(ordinal, false);
            }
            // A segment without live shards only holds memory.
            self.segments
                .retain(|s| s.shards.iter().any(|o| live.contains(*o)));
        }
        let mut ordinals = Vec::with_capacity(inserted.len());
        for (ordinal, (id, mut segment)) in (start as u32..).zip(inserted) {
            slots.push(Some(id));
            live.set(ordinal, true);
            segment.shards[0] = ordinal;
            self.segments.push(Arc::new(segment));
            ordinals.push(ordinal);
        }
        self.ordinals = Arc::new(Ordinals {
            slots: slots.into(),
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

    pub fn slots(&self) -> &[Option<ArtifactId>] {
        &self.ordinals.slots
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

    pub fn segments(&self) -> &[Arc<Segment>] {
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

    /// The bytes the segments' keys take merged into one segment, at most; see
    /// [`Segment::merge_bytes`].
    pub fn merge_bytes(&self) -> u64 {
        self.segments.iter().map(|s| s.merge_bytes()).sum()
    }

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
    /// requirement over `family`.
    pub(crate) fn requirement(
        &self,
        family: Family,
        requirement: &Requirement,
        out: &mut Bitmap,
        meter: &mut WorkMeter,
    ) -> Option<()> {
        let mut cursors = Vec::new();
        for segment in &self.segments {
            if segment.is_single() {
                if segment.shard_matches(family, requirement, meter)? {
                    out.set(segment.shards[0], true);
                }
                continue;
            }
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
                        out.set(segment.shards[ordinal as usize], true);
                    }
                }
                Requirement::Prefix(prefix) => {
                    prefix_union(postings, *prefix, meter, |ordinal| {
                        out.set(segment.shards[ordinal as usize], true)
                    })?;
                }
                _ => unreachable!("leaf requirement"),
            }
        }
        Some(())
    }

    /// Merges every segment into one, dropping removed shards and renumbering live
    /// shards densely in artifact-id order, on up to `threads` threads. A sizing pass computes
    /// the exact encoded sizes; the reservation covers the new segment and the merge scratch,
    /// while the old segments stay charged to their owners; the writing pass fills buffers of
    /// exactly the measured sizes. The new segment must stay within `bound` bytes, and the
    /// reservation within `reserve`.
    pub fn compact(
        &self,
        bound: u64,
        reserve: u64,
        threads: usize,
    ) -> Result<Self, CompactionError> {
        if self.is_empty() {
            return Ok(Self::default());
        }
        let mut ids = Vec::with_capacity(self.len());
        ids.extend(self.ordinals.slots.iter().flatten().copied());
        ids.sort_unstable();
        let remap: Vec<Option<u32>> = self
            .ordinals
            .slots
            .iter()
            .map(|id| id.map(|id| ids.binary_search(&id).expect("live shard") as u32))
            .collect();
        let live = ids.len() as u32;
        let mut merger = Merger::new(&self.segments, &remap, live, threads, reserve);
        #[cfg(feature = "allocation-profile")]
        let started = std::time::Instant::now();
        let sizes: [PostingSizes; FAMILIES] = std::array::from_fn(|family| merger.measure(family));
        #[cfg(feature = "allocation-profile")]
        crate::measurements::update(|c| {
            c.compaction_sizing_ns += started.elapsed().as_nanos() as u64
        });
        let mut family_bytes = 0u64;
        for sizes in &sizes {
            let len = sizes
                .section_len(SEGMENT_BLOCK_KEYS)
                .ok_or(MemoryError::Capacity)?;
            family_bytes += len as u64;
        }
        let arc = 2 * std::mem::size_of::<usize>() as u64;
        let segment_bytes =
            std::mem::size_of::<Segment>() as u64 + family_bytes + u64::from(live) * 4;
        let scratch = (ids.capacity() * std::mem::size_of::<ArtifactId>()
            + remap.capacity() * std::mem::size_of::<Option<u32>>()) as u64
            + merger.scratch_bytes();
        // The segment owner, its `Arc` header and the segment vector; the new ordinal table is
        // outside the budget.
        let reserved = segment_bytes + arc + std::mem::size_of::<Arc<Segment>>() as u64 + scratch;
        check(segment_bytes, bound, reserved, reserve)?;
        let mut reservation = self.reserve(reserved, MemoryClass::Loading)?;
        #[cfg(feature = "allocation-profile")]
        let started = std::time::Instant::now();
        let families: [Box<[u8]>; FAMILIES] =
            std::array::from_fn(|family| merger.write(family, sizes[family]));
        #[cfg(feature = "allocation-profile")]
        crate::measurements::update(|c| {
            c.compaction_writing_ns += started.elapsed().as_nanos() as u64
        });
        let mut segment = Segment::new((0..live).collect(), families);
        debug_assert_eq!(segment.memory_charge_bytes(), segment_bytes);
        let mut live_bits = Bitmap::new(live);
        for i in 0..live {
            live_bits.set(i, true);
        }
        if let Some(charge) = &mut reservation {
            segment = segment.with_charge(charge.split(segment_bytes, MemoryClass::Superindex)?)?;
        }
        let compacted = Self {
            ordinals: Arc::new(Ordinals {
                slots: ids.iter().copied().map(Some).collect(),
                live: live_bits,
            }),
            segments: vec![Arc::new(segment)],
        };
        // The scratch is released before the remaining reservation.
        drop(merger);
        drop((ids, remap));
        drop(reservation);
        Ok(compacted)
    }

    /// Whether `ordinal` holds a live shard.
    pub fn is_live(&self, ordinal: u32) -> bool {
        self.ordinals.live.contains(ordinal)
    }

    /// Live shards of `segment`.
    pub fn live_shards(&self, segment: &Segment) -> usize {
        segment
            .shards
            .iter()
            .filter(|o| self.ordinals.live.contains(**o))
            .count()
    }

    /// Merges `inputs`, segments of this superindex, into one segment over their live shards
    /// on up to `threads` threads, or none when no shard is live. Global ordinals are kept, so
    /// the result can replace the inputs in a later state of the superindex
    /// (`replace_segments`). The merged segment must stay within `bound` bytes, and the
    /// reservation within `reserve`.
    pub fn merge(
        &self,
        inputs: &[Arc<Segment>],
        bound: u64,
        reserve: u64,
        threads: usize,
    ) -> Result<Option<Arc<Segment>>, CompactionError> {
        let mut ordinals: Vec<u32> = inputs
            .iter()
            .flat_map(|s| s.shards.iter().copied())
            .filter(|o| self.ordinals.live.contains(*o))
            .collect();
        ordinals.sort_unstable();
        if ordinals.is_empty() {
            return Ok(None);
        }
        let mut remap: Vec<Option<u32>> = vec![None; self.ordinals.slots.len()];
        for (local, ordinal) in ordinals.iter().enumerate() {
            remap[*ordinal as usize] = Some(local as u32);
        }
        let live = ordinals.len() as u32;
        let mut merger = Merger::new(inputs, &remap, live, threads, reserve);
        let sizes: [PostingSizes; FAMILIES] = std::array::from_fn(|family| merger.measure(family));
        let mut family_bytes = 0u64;
        for sizes in &sizes {
            family_bytes += sizes
                .section_len(SEGMENT_BLOCK_KEYS)
                .ok_or(MemoryError::Capacity)? as u64;
        }
        let segment_bytes =
            std::mem::size_of::<Segment>() as u64 + family_bytes + u64::from(live) * 4;
        let scratch = (remap.capacity() * std::mem::size_of::<Option<u32>>()
            + ordinals.capacity() * std::mem::size_of::<u32>()) as u64
            + merger.scratch_bytes();
        let reserved = segment_bytes
            + 2 * std::mem::size_of::<usize>() as u64
            + std::mem::size_of::<Arc<Segment>>() as u64
            + scratch;
        check(segment_bytes, bound, reserved, reserve)?;
        let mut reservation = self.reserve(reserved, MemoryClass::Loading)?;
        let families: [Box<[u8]>; FAMILIES] =
            std::array::from_fn(|family| merger.write(family, sizes[family]));
        drop(merger);
        drop(remap);
        let mut segment = Segment::new(ordinals.into_boxed_slice(), families);
        if let Some(charge) = &mut reservation {
            segment = segment.with_charge(charge.split(segment_bytes, MemoryClass::Superindex)?)?;
        }
        drop(reservation);
        Ok(Some(Arc::new(segment)))
    }

    /// The one-shard segments of `segment`'s live shards, each under its global ordinal, reading
    /// their keys from their readers; `reader` gives the reader of every live ordinal. They
    /// replace the segment when a rewrite of it is refused. The reservation covers each segment's
    /// owner and language keys, at most its language table, and the language key list of one
    /// shard while it is sorted; it must stay within `reserve`.
    pub fn singles<'a>(
        &self,
        segment: &Segment,
        reader: impl Fn(u32) -> Option<&'a Arc<ShardReader>>,
        reserve: u64,
    ) -> Result<Vec<Arc<Segment>>, CompactionError> {
        let readers: Vec<(u32, &Arc<ShardReader>)> = segment
            .shards
            .iter()
            .filter(|o| self.ordinals.live.contains(**o))
            .map(|&o| (o, reader(o).expect("live shard reader")))
            .collect();
        let key_list = readers
            .iter()
            .map(|(_, r)| r.one_shard_key_list_bytes())
            .max()
            .unwrap_or(0);
        let scratch = (readers.capacity() * std::mem::size_of::<(u32, &Arc<ShardReader>)>()) as u64
            + key_list;
        let reserved = readers
            .iter()
            .map(|(_, r)| SINGLE_FIXED_BYTES + r.one_shard_key_list_bytes())
            .sum::<u64>()
            + (readers.len()
                * (std::mem::size_of::<Arc<Segment>>() + 2 * std::mem::size_of::<usize>()))
                as u64
            + scratch;
        if reserved > reserve {
            return Err(CompactionError::OverReserve);
        }
        let mut reservation = self.reserve(reserved, MemoryClass::Loading)?;
        let mut singles = Vec::with_capacity(readers.len());
        for (ordinal, reader) in readers {
            let mut single = Segment::single_at(reader.clone(), ordinal);
            if let Some(charge) = &mut reservation {
                let bytes = single.memory_charge_bytes();
                single = single.with_charge(charge.split(bytes, MemoryClass::Superindex)?)?;
            }
            singles.push(Arc::new(single));
        }
        Ok(singles)
    }

    /// This superindex with `inputs` replaced by `outputs`, at the first input's place, or none
    /// when the inputs no longer stand for the outputs' shards. An input no longer present may
    /// only have been dropped because none of its shards stayed live; an absent input with a live
    /// shard was replaced by another compaction. When no input is present, there is nothing to
    /// replace. Shards removed since the outputs were prepared keep their postings in them and
    /// stay masked by the live ordinals, as in any segment.
    pub fn replace_segments(
        &self,
        inputs: &[Arc<Segment>],
        outputs: Vec<Arc<Segment>>,
    ) -> Option<Self> {
        let mut positions = Vec::with_capacity(inputs.len());
        for input in inputs {
            match self.segments.iter().position(|s| Arc::ptr_eq(s, input)) {
                Some(position) => positions.push(position),
                None if input.shards.iter().any(|o| self.is_live(*o)) => return None,
                None => {}
            }
        }
        let first = *positions.iter().min()?;
        let mut segments = Vec::with_capacity(self.segments.len() + outputs.len());
        let mut outputs = Some(outputs);
        for (i, segment) in self.segments.iter().enumerate() {
            if i == first {
                segments.extend(outputs.take().expect("outputs"));
            }
            if !positions.contains(&i) {
                segments.push(segment.clone());
            }
        }
        Some(Self {
            ordinals: self.ordinals.clone(),
            segments,
        })
    }

    /// Applies `compacted`, the compaction of `base`, to this superindex, a later state of
    /// `base`. Shards removed since `base` become removed ordinals; segments installed since
    /// keep their ordinals above the compacted ones. Returns the superindex and the new ordinal
    /// of each live ordinal of `base`, or none when this superindex does not descend from `base`.
    pub fn rebase_compaction(&self, base: &Self, compacted: Self) -> Option<Rebased> {
        let old = base.ordinals.slots.len();
        let in_base: BTreeSet<*const Segment> = base.segments.iter().map(Arc::as_ptr).collect();
        // Since `base`, segments may only have been dropped, when none of their shards stayed
        // live, or added for shards installed since; a merge of `base`'s segments conflicts.
        if self.segments.iter().any(|s| {
            !in_base.contains(&Arc::as_ptr(s)) && s.shards.iter().any(|o| (*o as usize) < old)
        }) || self.ordinals.slots.len() < old
            || !self.ordinals.slots[..old]
                .iter()
                .zip(base.ordinals.slots.iter())
                .all(|(now, then)| now.is_none() || now == then)
        {
            return None;
        }
        let ids = &compacted.ordinals.slots;
        let remap: Vec<Option<u32>> = base
            .ordinals
            .slots
            .iter()
            .map(|id| id.map(|id| ids.binary_search(&Some(id)).expect("compacted shard") as u32))
            .collect();
        if Arc::ptr_eq(&self.ordinals, &base.ordinals) {
            return Some((compacted, remap));
        }
        // Compacted shards take the ordinals below `live <= old`; ordinals between stay unused,
        // so segments installed since `base` keep theirs.
        let universe = self.ordinals.slots.len();
        let mut slots: Vec<Option<ArtifactId>> = vec![None; universe];
        for (ordinal, new) in remap.iter().enumerate() {
            if let Some(new) = new {
                slots[*new as usize] = self.ordinals.slots[ordinal];
            }
        }
        slots[old..].copy_from_slice(&self.ordinals.slots[old..]);
        let mut bits = Bitmap::new(universe as u32);
        for (ordinal, id) in slots.iter().enumerate() {
            bits.set(ordinal as u32, id.is_some());
        }
        let mut segments = compacted.segments.clone();
        segments.extend(
            self.segments
                .iter()
                .filter(|s| !in_base.contains(&Arc::as_ptr(s)))
                .cloned(),
        );
        Some((
            Self {
                ordinals: Arc::new(Ordinals {
                    slots: slots.into(),
                    live: bits,
                }),
                segments,
            },
            remap,
        ))
    }
}

/// Bytes of a one-shard segment besides its language keys: the segment and its ordinal.
const SINGLE_FIXED_BYTES: u64 = std::mem::size_of::<Segment>() as u64 + 4;
/// Refuses a new segment of `segment_bytes` above `bound`, or a reservation above `reserve`.
fn check(
    segment_bytes: u64,
    bound: u64,
    reserved: u64,
    reserve: u64,
) -> Result<(), CompactionError> {
    if segment_bytes > bound {
        return Err(CompactionError::OverBound);
    }
    if reserved > reserve {
        return Err(CompactionError::OverReserve);
    }
    Ok(())
}
