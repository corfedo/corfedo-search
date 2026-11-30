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
    KeyRange, PostingEncoder, PostingIndex, PostingLayout, PostingList, PostingSizes,
    SEGMENT_BLOCK_KEYS, ShardReader, encode_postings,
};
use std::{
    cmp::Reverse,
    collections::{BTreeSet, BinaryHeap},
    sync::Arc,
};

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
    families: [Box<[u8]>; FAMILIES],
    layouts: [PostingLayout; FAMILIES],
    charge: Option<MemoryCharge>,
}
// What a shard declares for its one-shard segment besides the families is the segment's charge
// besides them and the counts of the `Arc` that keeps it.
const _: () = assert!(
    SINGLE_FIXED_BYTES + 2 * std::mem::size_of::<usize>() as u64
        == corfedo_shard::SEGMENT_FIXED_BYTES
);
impl Segment {
    /// The one-shard segment of `reader` under its global `ordinal`.
    fn single_at(reader: &ShardReader, ordinal: u32) -> Self {
        let mut segment = Self::single(reader);
        segment.shards[0] = ordinal;
        segment
    }

    /// Every key of the shard's content, tail, symbol and language families with the list `{0}`.
    pub fn single(reader: &ShardReader) -> Self {
        let content = reader.content_postings();
        let [quad, tail, symbols] = [content.quad, content.tail, reader.symbol_postings()]
            .map(|index| one_shard_family(|| index.entries().map(|(key, _)| key)));
        let languages = reader.language_keys();
        let languages = one_shard_family(|| languages.iter().copied());
        Self::new(Box::new([0]), [quad, tail, symbols, languages])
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
            families,
            layouts,
            charge: None,
        }
    }

    pub fn memory_charge_bytes(&self) -> u64 {
        (std::mem::size_of::<Self>()
            + std::mem::size_of_val(&*self.shards)
            + self.families.iter().map(|f| f.len()).sum::<usize>()) as u64
    }

    pub(crate) fn with_charge(mut self, mut charge: MemoryCharge) -> Result<Self, MemoryError> {
        charge.shrink(self.memory_charge_bytes())?;
        self.charge = Some(charge);
        Ok(self)
    }

    fn index(&self, family: usize) -> PostingIndex<'_> {
        self.layouts[family].view(&self.families[family])
    }

    pub(crate) fn postings(&self, family: Family) -> Postings<'_> {
        match family {
            Family::Content => Postings {
                keys: self.index(0),
                tail: Some(self.index(1)),
                units: None,
            },
            Family::Symbols => Postings::trigrams(self.index(2)),
            Family::Languages => Postings::trigrams(self.index(3)),
        }
    }

    /// Encoded bytes of the content, tail, symbol and language families.
    pub fn family_bytes(&self) -> [usize; FAMILIES] {
        self.families.each_ref().map(|f| f.len())
    }

    pub fn shard_ordinals(&self) -> &[u32] {
        &self.shards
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
            let postings = segment.postings(family);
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
    /// shards densely in artifact-id order. A sizing pass computes the exact encoded
    /// sizes; the reservation covers the new segment and the merge scratch, while the old
    /// segments stay charged to their owners; the writing pass fills buffers of exactly the
    /// measured sizes. The new segment must stay within `bound` bytes, and the reservation
    /// within `reserve`.
    pub fn compact(&self, bound: u64, reserve: u64) -> Result<Self, CompactionError> {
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
        let mut merge = Merge::new(&self.segments, &remap, live as usize);
        #[cfg(feature = "allocation-profile")]
        let started = std::time::Instant::now();
        let sizes: [PostingSizes; FAMILIES] = std::array::from_fn(|family| {
            let mut encoder = PostingEncoder::measure(live, SEGMENT_BLOCK_KEYS);
            merge.run(family, &mut encoder);
            encoder.sizes()
        });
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
            + merge.scratch_bytes();
        // The segment owner, its `Arc` header and the segment vector; the new ordinal table is
        // outside the budget.
        let reserved = segment_bytes + arc + std::mem::size_of::<Arc<Segment>>() as u64 + scratch;
        check(segment_bytes, bound, reserved, reserve)?;
        let mut reservation = self.reserve(reserved, MemoryClass::Loading)?;
        #[cfg(feature = "allocation-profile")]
        let started = std::time::Instant::now();
        let families: [Box<[u8]>; FAMILIES] = std::array::from_fn(|family| {
            let mut encoder = PostingEncoder::write(live, SEGMENT_BLOCK_KEYS, sizes[family])
                .expect("measured segment sizes");
            merge.run(family, &mut encoder);
            encoder.finish(sizes[family]).into_boxed_slice()
        });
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
        drop(merge);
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

    /// Merges `inputs`, segments of this superindex, into one segment over their live shards,
    /// or none when no shard is live. Global ordinals are kept, so the result can replace the
    /// inputs in a later state of the superindex (`replace_segments`). The merged segment must
    /// stay within `bound` bytes, and the reservation within `reserve`.
    pub fn merge(
        &self,
        inputs: &[Arc<Segment>],
        bound: u64,
        reserve: u64,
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
        let mut merge = Merge::new(inputs, &remap, live as usize);
        let sizes: [PostingSizes; FAMILIES] = std::array::from_fn(|family| {
            let mut encoder = PostingEncoder::measure(live, SEGMENT_BLOCK_KEYS);
            merge.run(family, &mut encoder);
            encoder.sizes()
        });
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
            + merge.scratch_bytes();
        let reserved = segment_bytes
            + 2 * std::mem::size_of::<usize>() as u64
            + std::mem::size_of::<Arc<Segment>>() as u64
            + scratch;
        check(segment_bytes, bound, reserved, reserve)?;
        let mut reservation = self.reserve(reserved, MemoryClass::Loading)?;
        let families: [Box<[u8]>; FAMILIES] = std::array::from_fn(|family| {
            let mut encoder = PostingEncoder::write(live, SEGMENT_BLOCK_KEYS, sizes[family])
                .expect("measured segment sizes");
            merge.run(family, &mut encoder);
            encoder.finish(sizes[family]).into_boxed_slice()
        });
        drop(merge);
        drop(remap);
        let mut segment = Segment::new(ordinals.into_boxed_slice(), families);
        if let Some(charge) = &mut reservation {
            segment = segment.with_charge(charge.split(segment_bytes, MemoryClass::Superindex)?)?;
        }
        drop(reservation);
        Ok(Some(Arc::new(segment)))
    }

    /// The one-shard segments of `segment`'s live shards, each under its global ordinal, rebuilt
    /// from their readers; `reader` gives the reader of every live ordinal. They replace the segment
    /// when a rewrite of it is refused, and stay within what the shards declare. The reservation
    /// covers them and the scratch of building them one at a time, whose largest part is the
    /// largest sorted language key list of one shard; it must stay within `reserve`.
    pub fn singles<'a>(
        &self,
        segment: &Segment,
        reader: impl Fn(u32) -> Option<&'a ShardReader>,
        reserve: u64,
    ) -> Result<Vec<Arc<Segment>>, CompactionError> {
        let readers: Vec<(u32, &ShardReader)> = segment
            .shards
            .iter()
            .filter(|o| self.ordinals.live.contains(**o))
            .map(|&o| (o, reader(o).expect("live shard reader")))
            .collect();
        let bytes = |r: &ShardReader| r.one_shard_segment_bytes() + SINGLE_FIXED_BYTES;
        // The segments are built one at a time, each from its sorted language key list.
        let key_list = readers
            .iter()
            .map(|(_, r)| r.one_shard_key_list_bytes())
            .max()
            .unwrap_or(0);
        let scratch =
            (readers.capacity() * std::mem::size_of::<(u32, &ShardReader)>()) as u64 + key_list;
        let reserved = readers.iter().map(|(_, r)| bytes(r)).sum::<u64>()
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
            let mut single = Segment::single_at(reader, ordinal);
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

/// One-shard family of ascending `keys`, each with the list `{0}`.
fn one_shard_family<I: Iterator<Item = u32>>(keys: impl Fn() -> I) -> Box<[u8]> {
    encode_postings(1, SEGMENT_BLOCK_KEYS, |encoder| {
        for key in keys() {
            encoder.push(key, std::iter::once(0));
        }
    })
    .expect("one-shard segment")
    .into_boxed_slice()
}

/// Bytes of a one-shard segment besides its families: the segment and its ordinal.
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

/// K-way merge of the segments' lists of one family, in key order: one key range per
/// input segment, a heap of their next keys and one reused list buffer.
struct Merge<'a> {
    segments: &'a [Arc<Segment>],
    remap: &'a [Option<u32>],
    inputs: Vec<(KeyRange<'a>, PostingList<'a>)>,
    heap: BinaryHeap<Reverse<(u32, usize)>>,
    list: Vec<u32>,
}

impl<'a> Merge<'a> {
    fn new(segments: &'a [Arc<Segment>], remap: &'a [Option<u32>], live: usize) -> Self {
        Self {
            segments,
            remap,
            inputs: Vec::with_capacity(segments.len()),
            heap: BinaryHeap::with_capacity(segments.len()),
            list: Vec::with_capacity(live),
        }
    }

    fn scratch_bytes(&self) -> u64 {
        (self.inputs.capacity() * std::mem::size_of::<(KeyRange<'a>, PostingList<'a>)>()
            + self.heap.capacity() * std::mem::size_of::<Reverse<(u32, usize)>>()
            + self.list.capacity() * std::mem::size_of::<u32>()) as u64
    }

    fn run(&mut self, family: usize, encoder: &mut PostingEncoder) {
        self.inputs.clear();
        self.heap.clear();
        for (i, segment) in self.segments.iter().enumerate() {
            let mut range = segment.index(family).entries();
            let head = range.next();
            if let Some((key, list)) = head {
                self.heap.push(Reverse((key, i)));
                self.inputs.push((range, list));
            } else {
                self.inputs.push((range, PostingList::Single(0)));
            }
        }
        while let Some(Reverse((key, i))) = self.heap.pop() {
            self.list.clear();
            self.take(i);
            while let Some(&Reverse((next, j))) = self.heap.peek()
                && next == key
            {
                self.heap.pop();
                self.take(j);
            }
            self.list.sort_unstable();
            self.list.dedup();
            if !self.list.is_empty() {
                encoder.push(key, self.list.iter().copied());
            }
        }
    }

    /// Appends the new ordinals of input `i`'s current list and advances the input.
    fn take(&mut self, i: usize) {
        let shards = &self.segments[i].shards;
        let (range, list) = &mut self.inputs[i];
        for local in list.iter() {
            if let Some(new) = self.remap[shards[local as usize] as usize] {
                self.list.push(new);
            }
        }
        if let Some((key, next)) = range.next() {
            *list = next;
            self.heap.push(Reverse((key, i)));
        }
    }
}
