//! Immutable inverted segments with live shard ordinals: content quadgrams, content tails,
//! symbol-name trigrams and file language keys. Every list is stored, so an absent key means that
//! no shard of the segment contains the gram or language.
pub use crate::plan::sets::Bitmap as ShardBitmap;
use crate::plan::{
    postings::{Postings, conjunction, prefix_union},
    requirement::Requirement,
    sets::{Bitmap, Candidates},
};
use corfedo_model::{ArtifactId, MemoryBudget, MemoryCharge, MemoryClass, MemoryError, WorkMeter};
use corfedo_shard::{
    KeyRange, PostingIndex, PostingLayout, PostingList, PostingSizes, SEGMENT_BLOCK_KEYS,
    SHORT_ORDINALS, ShardReader,
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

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
/// The global ordinal of a segment's shard that was removed before its snapshot renumbered the
/// live shards.
const DEAD: u32 = u32::MAX;

/// A segment's keys over its local ordinals and their charge. The keys are immutable: snapshots
/// share them, each with its own global ordinals for its local ones. The charge moves between
/// managed memory, while the payload is in a tenant's current superindex, and the overlap pool,
/// while it is prepared or replaced.
#[derive(Debug)]
pub struct Payload {
    keys: Keys,
    charge: Mutex<Option<MemoryCharge>>,
}

/// A segment of one snapshot: a payload and the global ordinal of each of its local ordinals.
/// The table is snapshot bookkeeping bounded by the node's assignments, kept outside the managed
/// budget in the node's memory headroom, like the ordinal table.
#[derive(Clone, Debug)]
pub struct Segment {
    payload: Arc<Payload>,
    globals: Globals,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Globals {
    /// A one-shard segment's ordinal.
    Single(u32),
    Many(Arc<[u32]>),
}

impl Globals {
    fn as_slice(&self) -> &[u32] {
        match self {
            Self::Single(ordinal) => std::slice::from_ref(ordinal),
            Self::Many(ordinals) => ordinals,
        }
    }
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

// A payload's owner and `Arc` counts stay within what a shard declares for its segment besides
// its families.
const _: () = assert!(
    PAYLOAD_FIXED_BYTES + 2 * std::mem::size_of::<usize>() as u64
        <= corfedo_shard::SEGMENT_FIXED_BYTES
);
// A segment holds at most a tenant's placements, the most shards a shard's declared superindex
// share covers.
const _: () = assert!(corfedo_model::MAX_NODE_ASSIGNMENTS as u64 <= SHORT_ORDINALS as u64);

impl Payload {
    pub fn memory_charge_bytes(&self) -> u64 {
        let keys = match &self.keys {
            Keys::Shard { languages, .. } => std::mem::size_of_val(&**languages),
            Keys::Encoded { families, .. } => families.iter().map(|f| f.len()).sum(),
        };
        PAYLOAD_FIXED_BYTES + keys as u64
    }

    fn with_charge(mut self, mut charge: MemoryCharge) -> Result<Self, MemoryError> {
        charge.shrink(self.memory_charge_bytes())?;
        // Without locking: a platform whose mutex is boxed (macOS) allocates it at the first lock.
        *self.charge.get_mut().expect("payload charge") = Some(charge);
        Ok(self)
    }

    /// Whether the payload is charged to a budget.
    pub(crate) fn is_charged(&self) -> bool {
        self.charge.lock().expect("payload charge").is_some()
    }

    /// Replaces the payload's charge, which must hold its bytes, and returns the previous one.
    pub(crate) fn swap_charge(&self, charge: MemoryCharge) -> Option<MemoryCharge> {
        debug_assert_eq!(charge.bytes(), self.memory_charge_bytes());
        self.charge.lock().expect("payload charge").replace(charge)
    }

    /// Takes the payload's charge.
    pub(crate) fn take_charge(&self) -> Option<MemoryCharge> {
        self.charge.lock().expect("payload charge").take()
    }

    fn encoded(universe: u32, families: [Box<[u8]>; FAMILIES]) -> Self {
        let layouts = std::array::from_fn(|i| {
            let layout = PostingLayout::parse(&families[i], universe, SEGMENT_BLOCK_KEYS)
                .expect("segment posting header");
            debug_assert!(layout.view(&families[i]).validate(1 << 32).is_ok());
            layout
        });
        Self {
            keys: Keys::Encoded { families, layouts },
            charge: Mutex::new(None),
        }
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
}

impl Segment {
    /// The one-shard segment of `reader`: its content, tail, symbol and language keys, each with
    /// the list `{0}`. It reads the keys from the shard and copies only its language keys. Its
    /// global ordinal is set when it is inserted.
    pub fn single(reader: Arc<ShardReader>) -> Self {
        Self::single_with(reader, |_| Ok(None)).expect("uncharged segment")
    }

    /// [`Self::single`], its payload charged what `charge` returns for its bytes.
    pub(crate) fn single_with(
        reader: Arc<ShardReader>,
        charge: impl FnOnce(u64) -> Result<Option<MemoryCharge>, MemoryError>,
    ) -> Result<Self, MemoryError> {
        let languages = reader.language_keys().into_boxed_slice();
        let mut payload = Payload {
            keys: Keys::Shard { reader, languages },
            charge: Mutex::new(None),
        };
        if let Some(charge) = charge(payload.memory_charge_bytes())? {
            payload = payload.with_charge(charge)?;
        }
        Ok(Self {
            payload: Arc::new(payload),
            globals: Globals::Single(DEAD),
        })
    }

    /// The bytes the segment's payload is charged: its owner and its keys.
    pub fn memory_charge_bytes(&self) -> u64 {
        self.payload.memory_charge_bytes()
    }

    /// The payload, which every snapshot holding this segment shares.
    pub fn payload(&self) -> &Arc<Payload> {
        &self.payload
    }

    /// Whether `other` holds the same payload.
    pub fn same_payload(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.payload, &other.payload)
    }

    /// The bytes this segment's keys take in a segment they are merged into, at most: an encoded
    /// segment's own bytes, or what a one-shard segment's shard declares for its keys
    /// ([`ShardReader::superindex_bytes`]), which is the merge's bound for it.
    pub fn merge_bytes(&self) -> u64 {
        match &self.payload.keys {
            Keys::Shard { reader, .. } => reader.superindex_bytes(),
            Keys::Encoded { .. } => self.memory_charge_bytes(),
        }
    }

    /// Whether the segment reads one shard's keys from the shard.
    pub fn is_single(&self) -> bool {
        matches!(self.payload.keys, Keys::Shard { .. })
    }

    fn index(&self, family: usize) -> FamilyIndex<'_> {
        self.payload.index(family)
    }

    /// Encoded bytes of the content, tail, symbol and language families; zero for a segment
    /// that reads its keys from its shard.
    pub fn family_bytes(&self) -> [usize; FAMILIES] {
        match &self.payload.keys {
            Keys::Encoded { families, .. } => families.each_ref().map(|f| f.len()),
            Keys::Shard { .. } => [0; FAMILIES],
        }
    }

    /// The global ordinal of each local ordinal; `u32::MAX` for a shard removed before the
    /// snapshot renumbered its shards.
    pub fn shard_ordinals(&self) -> &[u32] {
        self.globals.as_slice()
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
        self.globals.as_slice() == other.globals.as_slice()
            && match (&self.payload.keys, &other.payload.keys) {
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
pub struct Ordinals {
    slots: Box<[Option<ArtifactId>]>,
    /// What each live shard declares for its keys ([`ShardReader::superindex_bytes`]); zero for
    /// a removed shard.
    declared: Box<[u64]>,
    live: Bitmap,
}

impl Ordinals {
    fn bytes_for(n: usize) -> u64 {
        (std::mem::size_of::<Self>()
            + n * (std::mem::size_of::<Option<ArtifactId>>() + std::mem::size_of::<u64>())
            + n.div_ceil(64) * 8) as u64
    }
}

/// Why a compaction was not prepared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CompactionError {
    /// The merged segment would be larger than what its live shards declare for their keys.
    #[error("merged segment exceeds what its shards declare for their keys")]
    OverBound,
    /// The merge scratch, the new segments and the inputs they replace would exceed the overlap
    /// pool's limit.
    #[error("compaction exceeds the overlap pool")]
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

/// A segment a merge prepared: its payload and the global ordinals of its shards in the
/// superindex it was prepared from, whose ordinal table it keeps, so that
/// [`Superindex::replace`] finds its shards in a later state. Its payload is charged to the
/// overlap pool; `overlap` holds what the replaced inputs take there at commit beyond the new
/// segments.
#[derive(Debug)]
pub struct Merged {
    segment: Segment,
    base: Arc<Ordinals>,
    pub(crate) overlap: Option<MemoryCharge>,
}

impl Merged {
    pub fn segment(&self) -> &Segment {
        &self.segment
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
                slots: Box::new([]),
                declared: Box::new([]),
                live: Bitmap::new(0),
            }),
            segments: Vec::new(),
        }
    }
}

/// Where a compaction charges its scratch and new segments: the overlap pool, of which it holds
/// at most `limit` bytes. Without a budget nothing is charged.
#[derive(Clone, Debug)]
pub struct Overlap {
    pub budget: Option<MemoryBudget>,
    pub limit: u64,
}

impl Overlap {
    /// No budget and no limit.
    pub fn unlimited() -> Self {
        Self {
            budget: None,
            limit: u64::MAX,
        }
    }

    fn reserve(&self, bytes: u64, class: MemoryClass) -> Result<Option<MemoryCharge>, MemoryError> {
        self.budget
            .as_ref()
            .map(|b| b.reserve(bytes, class))
            .transpose()
    }
}

/// The threads a merge runs on: the calling thread, which the caller provides, and up to
/// `threads − 1` extra workers. Without permits every extra worker runs; with them, an extra
/// worker runs only with a permit taken without waiting, and returns it between key ranges
/// while `queued` reports that queries wait for compute.
pub struct Workers {
    threads: usize,
    permits: Option<(Permits, Box<dyn Fn() -> bool + Send + Sync>)>,
}

/// Takes one compute permit without waiting, like a `PermitSource`; the permit is
/// released when dropped.
type Permits = Box<dyn Fn() -> Option<Box<dyn Send>> + Send + Sync>;

impl Workers {
    /// Up to `threads` threads, the extra ones with permits of `permits`.
    pub fn with_permits(
        threads: usize,
        permits: Permits,
        queued: Box<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        Self {
            threads: threads.max(1),
            permits: Some((permits, queued)),
        }
    }

    /// The most threads a merge runs on, which its scratch is sized for.
    pub fn threads(&self) -> usize {
        self.threads
    }

    /// A permit for one more extra worker; a unit permit without permits.
    fn permit(&self) -> Option<Box<dyn Send>> {
        match &self.permits {
            Some((permits, _)) => permits(),
            None => Some(Box::new(())),
        }
    }

    /// Whether extra workers return their permits.
    fn yields(&self) -> bool {
        self.permits.as_ref().is_some_and(|(_, queued)| queued())
    }
}

/// Up to `threads` threads, without permits.
impl From<usize> for Workers {
    fn from(threads: usize) -> Self {
        Self {
            threads: threads.max(1),
            permits: None,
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
            slots: slots.into(),
            declared: declared.into(),
            live: bits,
        });
        Some(remap)
    }

    pub fn slots(&self) -> &[Option<ArtifactId>] {
        &self.ordinals.slots
    }

    /// The ordinal table. Installs, removals and renumberings replace it; compactions keep it,
    /// so it identifies the shard set.
    pub fn ordinal_table(&self) -> &Arc<Ordinals> {
        &self.ordinals
    }

    /// This superindex's segments that hold the payloads of `segments`, in their order, or none
    /// when one of them is no longer present. A segment of another snapshot carries that
    /// snapshot's ordinals; work on this superindex reads the segments it holds itself.
    pub fn resolve(&self, segments: &[Segment]) -> Option<Vec<Segment>> {
        segments
            .iter()
            .map(|s| self.segments.iter().find(|c| c.same_payload(s)).cloned())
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

    /// Merges `inputs`, segments of this superindex, into one segment over their live shards
    /// on `workers`, or none when no shard is live. Its local ordinals follow the
    /// shards' global ordinals. The merge scratch is reserved in `overlap` before it is
    /// allocated; a sizing pass computes the exact encoded sizes; the overlap pool is reserved up
    /// to the larger of the scratch and new segment and the inputs' bytes, which the inputs take
    /// there once replaced; the writing pass fills buffers of exactly the measured sizes. The new
    /// segment must stay within `bound` bytes, and the reservations within the overlap limit; the
    /// inputs stay charged to their owners.
    pub fn merge(
        &self,
        inputs: &[Segment],
        bound: u64,
        overlap: &Overlap,
        workers: impl Into<Workers>,
    ) -> Result<Option<Merged>, CompactionError> {
        let workers = workers.into();
        let live: usize = inputs.iter().map(|s| self.live_shards(s)).sum();
        if live == 0 {
            return Ok(None);
        }
        let locals: usize = inputs.iter().map(|s| s.globals.as_slice().len()).sum();
        let (plan, scratch) = self.merge_scratch(inputs, workers.threads(), overlap.limit);
        if scratch > overlap.limit {
            return Err(CompactionError::OverReserve);
        }
        let reservation = overlap.reserve(scratch, MemoryClass::Loading)?;
        let mut ordinals: Vec<u32> = Vec::with_capacity(live);
        ordinals.extend(
            inputs
                .iter()
                .flat_map(|s| s.globals.as_slice().iter().copied())
                .filter(|o| self.is_live(*o)),
        );
        ordinals.sort_unstable();
        let mut remap: Vec<u32> = Vec::with_capacity(locals);
        let mut offsets: Vec<usize> = Vec::with_capacity(inputs.len());
        for segment in inputs {
            offsets.push(remap.len());
            remap.extend(
                segment
                    .globals
                    .as_slice()
                    .iter()
                    .map(|o| ordinals.binary_search(o).map_or(DEAD, |local| local as u32)),
            );
        }
        let mut merger = Merger::new(plan, &workers, inputs, &remap, &offsets);
        #[cfg(feature = "allocation-profile")]
        let started = std::time::Instant::now();
        let sizes: [PostingSizes; FAMILIES] = std::array::from_fn(|family| merger.measure(family));
        #[cfg(feature = "allocation-profile")]
        crate::measurements::update(|c| {
            c.compaction_sizing_ns += started.elapsed().as_nanos() as u64
        });
        let mut family_bytes = 0u64;
        for sizes in &sizes {
            family_bytes += sizes
                .section_len(SEGMENT_BLOCK_KEYS)
                .ok_or(MemoryError::Capacity)? as u64;
        }
        let payload_bytes = PAYLOAD_FIXED_BYTES + family_bytes;
        // The payload and the counts of its `Arc`, one allocation.
        let output = payload_bytes + 2 * size_of::<usize>() as u64;
        let replaced: u64 = inputs.iter().map(Segment::memory_charge_bytes).sum();
        let reserved = (scratch + output).max(replaced);
        check(payload_bytes, bound, reserved, overlap.limit)?;
        let mut charge = overlap.reserve(reserved - scratch, MemoryClass::Loading)?;
        #[cfg(feature = "allocation-profile")]
        let started = std::time::Instant::now();
        let families: [Box<[u8]>; FAMILIES] =
            std::array::from_fn(|family| merger.write(family, sizes[family]));
        #[cfg(feature = "allocation-profile")]
        crate::measurements::update(|c| {
            c.compaction_writing_ns += started.elapsed().as_nanos() as u64
        });
        let mut payload = Payload::encoded(live as u32, families);
        debug_assert_eq!(payload.memory_charge_bytes(), payload_bytes);
        if let Some(charge) = &mut charge {
            payload = payload.with_charge(charge.split(payload_bytes, MemoryClass::Superindex)?)?;
        }
        let segment = Segment {
            payload: Arc::new(payload),
            globals: Globals::Many(Arc::from(&ordinals[..])),
        };
        // The scratch is released before the reservation shrinks to what the inputs take beyond
        // the new segment.
        drop(merger);
        drop((ordinals, remap, offsets));
        let overlap = match (charge, reservation) {
            (Some(mut charge), Some(reservation)) => {
                charge.absorb(reservation)?;
                charge.shrink(replaced.saturating_sub(payload_bytes))?;
                Some(charge)
            }
            _ => None,
        };
        Ok(Some(Merged {
            segment,
            base: self.ordinals.clone(),
            overlap,
        }))
    }

    /// The merge plan of `inputs`, segments of this superindex, and the scratch [`Self::merge`]
    /// reserves for it: the live ordinals, each local ordinal's new one, the inputs' offsets
    /// into those and the merger's scratch.
    fn merge_scratch(
        &self,
        inputs: &[Segment],
        threads: usize,
        reserve: u64,
    ) -> (merge::Plan, u64) {
        let live: usize = inputs.iter().map(|s| self.live_shards(s)).sum();
        let locals: usize = inputs.iter().map(|s| s.globals.as_slice().len()).sum();
        let plan = merge::Plan::new(inputs, live as u32, threads, reserve);
        let scratch = (live * size_of::<u32>()
            + locals * size_of::<u32>()
            + inputs.len() * size_of::<usize>()) as u64
            + plan.scratch_bytes();
        (plan, scratch)
    }

    /// What [`Self::merge`] of `inputs`, segments of this superindex, on up to `threads`
    /// threads within `reserve` reserves at most: its scratch and a new segment of the inputs'
    /// [`Segment::merge_bytes`], or the inputs' bytes when they are more.
    pub fn merge_reservation_bytes(&self, inputs: &[Segment], threads: usize, reserve: u64) -> u64 {
        let (_, scratch) = self.merge_scratch(inputs, threads, reserve);
        let keys: u64 = inputs.iter().map(Segment::merge_bytes).sum();
        let replaced: u64 = inputs.iter().map(Segment::memory_charge_bytes).sum();
        (scratch + PAYLOAD_FIXED_BYTES + keys + 2 * size_of::<usize>() as u64).max(replaced)
    }

    /// The one-shard segments of `segment`'s live shards, reading their keys from their readers;
    /// `reader` gives the reader of every live ordinal. They replace the segment when a rewrite
    /// of it is refused. The reservation in `overlap` covers each segment's payload and language
    /// keys, at most its language table, and the language key list of one shard while it is
    /// sorted, and at least the bytes of `segment`, which it takes there once replaced; it must
    /// stay within the overlap limit.
    pub fn singles<'a>(
        &self,
        segment: &Segment,
        reader: impl Fn(u32) -> Option<&'a Arc<ShardReader>>,
        overlap: &Overlap,
    ) -> Result<Vec<Merged>, CompactionError> {
        let live = || {
            segment
                .globals
                .as_slice()
                .iter()
                .copied()
                .filter(|o| self.is_live(*o))
                .map(|o| (o, reader(o).expect("live shard reader")))
        };
        let (count, key_list, keys) = live().fold((0usize, 0u64, 0u64), |(n, max, sum), (_, r)| {
            let bytes = r.one_shard_key_list_bytes();
            (n + 1, max.max(bytes), sum + bytes)
        });
        let arc = 2 * std::mem::size_of::<usize>() as u64;
        let replaced = segment.memory_charge_bytes();
        let reserved = ((count * std::mem::size_of::<Merged>()) as u64
            + key_list
            + count as u64 * (PAYLOAD_FIXED_BYTES + arc)
            + keys)
            .max(replaced);
        if reserved > overlap.limit {
            return Err(CompactionError::OverReserve);
        }
        let mut reservation = overlap.reserve(reserved, MemoryClass::Loading)?;
        let mut singles = Vec::with_capacity(count);
        for (ordinal, reader) in live() {
            let mut single = Segment::single_with(reader.clone(), |bytes| {
                reservation
                    .as_mut()
                    .map(|c| c.split(bytes, MemoryClass::Superindex))
                    .transpose()
            })?;
            single.globals = Globals::Single(ordinal);
            singles.push(Merged {
                segment: single,
                base: self.ordinals.clone(),
                overlap: None,
            });
        }
        // What the replaced segment takes beyond the new ones stays with the first of them.
        if let Some(mut rest) = reservation {
            let taken: u64 = singles
                .iter()
                .map(|m| m.segment.memory_charge_bytes())
                .sum();
            rest.shrink(replaced.saturating_sub(taken))?;
            if let Some(first) = singles.first_mut() {
                first.overlap = Some(rest);
            }
        }
        Ok(singles)
    }

    /// This superindex with `inputs` replaced by `outputs`, at the first input's place, or none
    /// when an input is no longer present or appears twice. The outputs' shards take their ordinals in this
    /// superindex, found through the inputs' shards; a shard removed since the outputs were
    /// prepared keeps its postings in them and stays masked, or is `u32::MAX` once renumbered.
    /// An output without live shards is left out.
    pub fn replace(&self, inputs: &[Segment], outputs: Vec<Merged>) -> Option<Self> {
        let mut positions = Vec::with_capacity(inputs.len());
        for input in inputs {
            let position = self.segments.iter().position(|s| s.same_payload(input))?;
            if positions.contains(&position) {
                return None;
            }
            positions.push(position);
        }
        let first = *positions.iter().min()?;
        let current: BTreeMap<ArtifactId, u32> = positions
            .iter()
            .flat_map(|&p| self.segments[p].globals.as_slice().iter().copied())
            .filter(|o| self.is_live(*o))
            .map(|o| (self.ordinals.slots[o as usize].expect("live shard"), o))
            .collect();
        let mut placed = Vec::with_capacity(outputs.len());
        for Merged {
            mut segment, base, ..
        } in outputs
        {
            if !Arc::ptr_eq(&base, &self.ordinals) {
                let ordinal = |o: &u32| {
                    base.slots
                        .get(*o as usize)
                        .copied()
                        .flatten()
                        .and_then(|id| current.get(&id).copied())
                        .unwrap_or(DEAD)
                };
                segment.globals = match &segment.globals {
                    Globals::Single(o) => Globals::Single(ordinal(o)),
                    Globals::Many(ordinals) => {
                        Globals::Many(ordinals.iter().map(ordinal).collect())
                    }
                };
            }
            if self.live_shards(&segment) > 0 {
                placed.push(segment);
            }
        }
        let mut segments = Vec::with_capacity(self.segments.len() + placed.len());
        let mut placed = Some(placed);
        for (i, segment) in self.segments.iter().enumerate() {
            if i == first {
                segments.extend(placed.take().expect("outputs"));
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
}

/// Bytes of a payload besides its keys: its owner.
const PAYLOAD_FIXED_BYTES: u64 = std::mem::size_of::<Payload>() as u64;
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
