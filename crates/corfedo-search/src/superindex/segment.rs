//! Segments: a payload of keys over local ordinals, shared by snapshots, with the global ordinal
//! of each local one in a snapshot. A payload's charge moves only in [`super::compaction`].
use super::{DEAD, FAMILIES};
use crate::plan::postings::Postings;
use corfedo_model::{MemoryCharge, MemoryError};
use corfedo_shard::{
    KeyRange, PostingIndex, PostingLayout, PostingList, SEGMENT_BLOCK_KEYS, SHORT_ORDINALS,
    ShardReader,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

/// A segment's keys over its local ordinals and their charge. The keys are immutable: snapshots
/// share them, each with its own global ordinals for its local ones. The charge moves between
/// managed memory, while the payload is in a tenant's current superindex, and the overlap pool,
/// while it is prepared or replaced.
#[derive(Debug)]
pub(crate) struct Payload {
    pub(super) keys: Keys,
    pub(super) charge: Mutex<Option<MemoryCharge>>,
}

/// Identifies a segment's payload, which snapshots share: every segment holding the payload has
/// its identifier. Identifiers are not reused within the process. The segment, not the payload,
/// holds it, since a payload's fixed bytes are bounded by what a shard declares for them
/// (`corfedo_shard::SEGMENT_FIXED_BYTES`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SegmentId(u64);

impl SegmentId {
    pub(super) fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// A segment of one snapshot: a payload, its identifier and the global ordinal of each of its
/// local ordinals.
/// The table is snapshot bookkeeping bounded by the node's assignments, kept outside the managed
/// budget in the node's memory headroom, like the ordinal table.
#[derive(Clone, Debug)]
pub struct Segment {
    pub(super) id: SegmentId,
    pub(super) payload: Arc<Payload>,
    pub(super) globals: Globals,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Globals {
    /// A one-shard segment's ordinal.
    Single(u32),
    Many(Arc<[u32]>),
}

impl Globals {
    pub(super) fn as_slice(&self) -> &[u32] {
        match self {
            Self::Single(ordinal) => std::slice::from_ref(ordinal),
            Self::Many(ordinals) => ordinals,
        }
    }
}

// The encoded variant stays inline: a shard declares a segment owner of this size for either
// kind, and boxing would add an allocation to every encoded segment.
#[allow(clippy::large_enum_variant)]
pub(super) enum Keys {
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

    /// The payload's charge, which only a compaction's commit moves.
    pub(super) fn charge(&self) -> std::sync::MutexGuard<'_, Option<MemoryCharge>> {
        self.charge.lock().expect("payload charge")
    }

    pub(super) fn with_charge(mut self, mut charge: MemoryCharge) -> Result<Self, MemoryError> {
        charge.shrink(self.memory_charge_bytes())?;
        // Without locking: a platform whose mutex is boxed (macOS) allocates it at the first lock.
        *self.charge.get_mut().expect("payload charge") = Some(charge);
        Ok(self)
    }

    pub(super) fn encoded(universe: u32, families: [Box<[u8]>; FAMILIES]) -> Self {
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

    pub(super) fn index(&self, family: usize) -> FamilyIndex<'_> {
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
            id: SegmentId::next(),
            payload: Arc::new(payload),
            globals: Globals::Single(DEAD),
        })
    }

    /// The bytes the segment's payload is charged: its owner and its keys.
    pub fn memory_charge_bytes(&self) -> u64 {
        self.payload.memory_charge_bytes()
    }

    /// The payload's identifier.
    pub fn id(&self) -> SegmentId {
        self.id
    }

    /// The estimated bytes of this segment's keys in a segment they are merged into: an encoded
    /// segment's own bytes, or what a one-shard segment's shard declares for its keys
    /// ([`ShardReader::superindex_bytes`]), which bounds them. Encoded keys may take more once
    /// merged, when their shards' local ordinals grow; a merge measures its segment before
    /// building it.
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

    pub(super) fn index(&self, family: usize) -> FamilyIndex<'_> {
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
}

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
pub(super) enum FamilyIndex<'a> {
    /// Lists over the segment's local ordinals.
    Encoded(PostingIndex<'a>),
    /// A shard's posting section: its keys, each standing for the list `{0}`.
    Shard(PostingIndex<'a>),
    /// A shard's ascending language keys, each standing for the list `{0}`.
    Languages(&'a [u32]),
}

impl<'a> FamilyIndex<'a> {
    pub(super) fn postings(self) -> Postings<'a> {
        match self {
            Self::Encoded(index) => Postings::trigrams(index),
            _ => unreachable!("encoded family"),
        }
    }

    /// Work units of one lookup.
    pub(super) fn lookup_cost(self) -> u64 {
        match self {
            Self::Encoded(index) | Self::Shard(index) => index.lookup_cost(),
            Self::Languages(keys) => 1 + u64::from(keys.len().max(1).ilog2()),
        }
    }

    pub(super) fn contains(self, key: u32) -> bool {
        match self {
            Self::Encoded(index) | Self::Shard(index) => index.lookup(key).is_some(),
            Self::Languages(keys) => keys.binary_search(&key).is_ok(),
        }
    }

    /// The postings the family's lists hold.
    pub(super) fn posting_count(self) -> u64 {
        match self {
            Self::Encoded(index) => index.posting_count(),
            Self::Shard(index) => u64::from(index.key_count()),
            Self::Languages(keys) => keys.len() as u64,
        }
    }

    /// Blocks of the family; a language key is a block of its own.
    pub(super) fn block_count(self) -> u32 {
        match self {
            Self::Encoded(index) | Self::Shard(index) => index.block_count(),
            Self::Languages(keys) => keys.len() as u32,
        }
    }

    pub(super) fn block_first_key(self, block: u32) -> u32 {
        match self {
            Self::Encoded(index) | Self::Shard(index) => index.block_first_key(block),
            Self::Languages(keys) => keys[block as usize],
        }
    }

    /// Every `(key, list)` with `first ≤ key ≤ last`, in key order, with lists over the
    /// segment's local ordinals.
    pub(super) fn range(self, first: u32, last: u32) -> FamilyRange<'a> {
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
pub(super) enum FamilyRange<'a> {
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

/// Bytes of a payload besides its keys: its owner.
pub(super) const PAYLOAD_FIXED_BYTES: u64 = std::mem::size_of::<Payload>() as u64;

/// Whether `charges` all belong to one budget.
pub(super) fn one_budget(charges: &[&MemoryCharge]) -> bool {
    charges.windows(2).all(|w| w[0].same_budget(w[1]))
}
