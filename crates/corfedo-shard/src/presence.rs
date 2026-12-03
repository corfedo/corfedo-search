//! Blocked posting indexes shared by shard sections and superindex segments.
//!
//! ```text
//! offset 0   universe          u32
//! offset 4   key_count         u32
//! offset 8   block_keys        u32
//! offset 12  key_delta_bytes   u32   over every key after the first, the varint length of its
//!                                    gap to the key before it
//! offset 16  body_len          u32
//! offset 20  arena_len         u32
//! offset 24  posting_count     u64
//! offset 32  ceil(key_count / block_keys) × { first_key u32, body_offset u32, arena_offset u32 }
//!            body: per key a varint key delta (0 for a block's first key) and its list's
//!            descriptor
//!            zero padding to a multiple of 8 from the section start
//!            arena: the LIST and BITMAP lists of each block, in key order
//! ```
//!
//! A list's descriptor starts with one byte:
//!
//! ```text
//! 0..=127    SINGLE: the ordinal
//! 128..=191  SINGLE: an ordinal in 128..16,384, its high six bits, then one byte of its low bits
//! 192..=207  PAIR: the first ordinal f and the gap g = second − f − 1, both below 16,384, as the
//!            28 bits (f << 14) | g over the byte's low four bits and three more bytes
//! 224..=239  LIST of 3 + (byte − 224) ordinals, then a varint byte length
//! 240        LIST: a varint count, then a varint byte length
//! 241        BITMAP: a varint count; `ceil(universe / 64)` little-endian words in the arena
//! 242        SINGLE: an ordinal of at least 16,384, as a varint
//! ```
//!
//! A LIST's arena bytes are its first ordinal, then `next − previous − 1`, as varints. A list
//! of one ordinal is a SINGLE, of two ordinals that fit a PAIR a PAIR; otherwise a list is a
//! BITMAP exactly when the bitmap is smaller than its LIST bytes, and a LIST of 3 to 18
//! ordinals takes the short form, so the encoding of a set of lists is unique.
//!
//! Readers bound every offset, varint and ordinal by the section and the universe, so
//! arbitrary bytes behind a valid header never read out of bounds; a malformed list ends
//! early. Admission validation (`PostingIndex::validate`) checks every invariant.
use crate::layout::{align_up, u32_at, u64_at};
use anyhow::{Context, Result, bail, ensure};

pub const POSTING_HEADER: usize = 32;
/// Keys per block in shard sections.
pub const SHARD_BLOCK_KEYS: u32 = 8;
/// Keys per block in superindex segments.
pub const SEGMENT_BLOCK_KEYS: u32 = 32;
const BLOCK_HEADER: usize = 12;
/// A `u32` value fits five varint bytes.
const MAX_VARINT: usize = 5;
/// The body is padded to a multiple of 8 bytes.
const MAX_PADDING: u64 = 7;
/// First bytes of the descriptors; see the module documentation.
const SHORT_SINGLE: u8 = 128;
const PAIR: u8 = 192;
const PAIR_END: u8 = 207;
const SHORT_LIST: u8 = 224;
const LIST: u8 = 240;
const BITMAP: u8 = 241;
const LONG_SINGLE: u8 = 242;
/// Two-byte SINGLE ordinals, and a PAIR's first ordinal and gap, are below this.
pub const SHORT_ORDINALS: u32 = 1 << 14;
/// The counts of a short LIST.
const SHORT_LIST_COUNTS: std::ops::RangeInclusive<u32> = 3..=18;

/// Whether the ascending ordinals `first` and `second` fit a PAIR.
#[inline]
fn pairs(first: u32, second: u32) -> bool {
    first < SHORT_ORDINALS && second - first - 1 < SHORT_ORDINALS
}

/// Reads the descriptor at `body[*at..]` and its list at `arena[*arena_at..]`, advancing both;
/// `None` when they are out of bounds, malformed or hold an ordinal beyond `universe`.
#[inline]
pub(crate) fn read_list<'a>(
    body: &[u8],
    at: &mut usize,
    arena: &'a [u8],
    arena_at: &mut usize,
    universe: u32,
) -> Option<PostingList<'a>> {
    let first = *body.get(*at)?;
    *at += 1;
    let list = match first {
        0..SHORT_SINGLE => PostingList::Single(u32::from(first)),
        SHORT_SINGLE..PAIR => {
            let low = *body.get(*at)?;
            *at += 1;
            PostingList::Single((u32::from(first - SHORT_SINGLE) << 8) | u32::from(low))
        }
        PAIR..=PAIR_END => {
            let rest = body.get(*at..*at + 3)?;
            *at += 3;
            let value = (u32::from(first - PAIR) << 24)
                | (u32::from(rest[0]) << 16)
                | (u32::from(rest[1]) << 8)
                | u32::from(rest[2]);
            let f = value >> 14;
            PostingList::Pair(f, f + (value & (SHORT_ORDINALS - 1)) + 1)
        }
        SHORT_LIST..=LIST => {
            let count = if first == LIST {
                u32::try_from(read_varint(body, at)?).ok()?
            } else {
                u32::from(first - SHORT_LIST) + SHORT_LIST_COUNTS.start()
            };
            let len = usize::try_from(read_varint(body, at)?).ok()?;
            let bytes = arena.get(*arena_at..arena_at.checked_add(len)?)?;
            *arena_at += len;
            PostingList::Varint {
                bytes,
                count,
                universe,
            }
        }
        BITMAP => {
            let count = u32::try_from(read_varint(body, at)?).ok()?;
            let len = bitmap_bytes(universe);
            let words = arena.get(*arena_at..arena_at.checked_add(len)?)?;
            *arena_at += len;
            PostingList::Bitmap {
                words,
                count,
                universe,
            }
        }
        LONG_SINGLE => PostingList::Single(u32::try_from(read_varint(body, at)?).ok()?),
        _ => return None,
    };
    match list {
        PostingList::Single(v) | PostingList::Pair(_, v) if v >= universe => None,
        list => Some(list),
    }
}

#[inline]
pub(crate) fn varint_len(value: u64) -> usize {
    (64 - (value | 1).leading_zeros() as usize).div_ceil(7)
}

/// Bounded unsigned LEB128; `None` past the end of `bytes` or beyond five bytes.
#[inline]
pub(crate) fn read_varint(bytes: &[u8], at: &mut usize) -> Option<u64> {
    let first = *bytes.get(*at)?;
    *at += 1;
    if first < 0x80 {
        return Some(u64::from(first));
    }
    let mut value = u64::from(first & 0x7f);
    for shift in [7, 14, 21, 28] {
        let b = *bytes.get(*at)?;
        *at += 1;
        value |= u64::from(b & 0x7f) << shift;
        if b < 0x80 {
            return Some(value);
        }
    }
    None
}

/// Minimal-length varint at most `max`.
pub(crate) fn strict_varint(bytes: &[u8], at: &mut usize, max: u64) -> Result<u64> {
    let start = *at;
    let value = read_varint(bytes, at).context("posting varint bounds")?;
    let len = *at - start;
    ensure!(
        len <= MAX_VARINT && len == varint_len(value) && value <= max,
        "posting varint encoding"
    );
    Ok(value)
}

/// Checks the list descriptor at `body[*at..]` and its list at `arena[*arena_at..]`: form,
/// count, canonical representation, ordinals strictly increasing below `universe` and the exact
/// LIST length. Advances both offsets past them.
pub(crate) fn validate_list<'a>(
    body: &[u8],
    at: &mut usize,
    arena: &'a [u8],
    arena_at: &mut usize,
    universe: u32,
) -> Result<PostingList<'a>> {
    let words = bitmap_bytes(universe);
    let first = *body.get(*at).context("posting descriptor bounds")?;
    *at += 1;
    match first {
        0..SHORT_SINGLE => {
            ensure!(u32::from(first) < universe, "posting ordinal bound");
            Ok(PostingList::Single(u32::from(first)))
        }
        SHORT_SINGLE..PAIR | PAIR..=PAIR_END => {
            *at -= 1;
            let list =
                read_list(body, at, arena, arena_at, universe).context("posting ordinal bound")?;
            ensure!(
                !matches!(list, PostingList::Single(v) if v < u32::from(SHORT_SINGLE)),
                "posting single canonical form"
            );
            Ok(list)
        }
        SHORT_LIST..=LIST => {
            let count = if first == LIST {
                let count = strict_varint(body, at, u64::from(u32::MAX))? as u32;
                ensure!(
                    count == 2 || count > *SHORT_LIST_COUNTS.end(),
                    "posting list count/canonical form"
                );
                count
            } else {
                u32::from(first - SHORT_LIST) + SHORT_LIST_COUNTS.start()
            };
            let len = strict_varint(body, at, u64::from(u32::MAX))? as usize;
            let list = arena
                .get(*arena_at..*arena_at + len)
                .context("posting list bounds")?;
            ensure!(len <= words, "posting list count/canonical form");
            let mut p = 0;
            let mut ordinal = strict_varint(list, &mut p, u64::from(u32::MAX))?;
            let head = ordinal;
            for i in 1..=count {
                ensure!(ordinal < u64::from(universe), "posting ordinal bound");
                if i < count {
                    ordinal += strict_varint(list, &mut p, u64::from(u32::MAX))? + 1;
                }
                if i == 1 && count == 2 {
                    ensure!(
                        !pairs(head as u32, (ordinal.min(u64::from(u32::MAX))) as u32),
                        "posting pair canonical form"
                    );
                }
            }
            ensure!(p == len, "posting list length");
            *arena_at += len;
            Ok(PostingList::Varint {
                bytes: list,
                count,
                universe,
            })
        }
        BITMAP => {
            let count = strict_varint(body, at, u64::from(u32::MAX))?;
            let bitmap = arena
                .get(*arena_at..*arena_at + words)
                .context("posting bitmap bounds")?;
            let (mut popcount, mut list_len, mut prior) = (0u64, 0usize, None);
            let mut head = [0u32; 2];
            for (w, chunk) in bitmap.as_chunks::<8>().0.iter().enumerate() {
                let mut bits = u64::from_le_bytes(*chunk);
                while bits != 0 {
                    let v = w as u32 * 64 + bits.trailing_zeros();
                    bits &= bits - 1;
                    ensure!(v < universe, "posting bitmap high bits");
                    if popcount < 2 {
                        head[popcount as usize] = v;
                    }
                    popcount += 1;
                    list_len += varint_len(u64::from(prior.map_or(v, |p: u32| v - p - 1)));
                    prior = Some(v);
                }
            }
            ensure!(
                count >= 2
                    && popcount == count
                    && words < list_len
                    && !(count == 2 && pairs(head[0], head[1])),
                "posting bitmap count/canonical form"
            );
            *arena_at += words;
            Ok(PostingList::Bitmap {
                words: bitmap,
                count: count as u32,
                universe,
            })
        }
        LONG_SINGLE => {
            let ordinal = strict_varint(body, at, u64::from(u32::MAX))?;
            ensure!(
                ordinal >= u64::from(SHORT_ORDINALS) && ordinal < u64::from(universe),
                "posting single canonical form/bound"
            );
            Ok(PostingList::Single(ordinal as u32))
        }
        _ => bail!("posting descriptor"),
    }
}

#[inline]
pub(crate) fn bitmap_bytes(universe: u32) -> usize {
    (universe as usize).div_ceil(64) * 8
}

/// Section geometry read from the header, constant size, without reading lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PostingLayout {
    universe: u32,
    key_count: u32,
    block_keys: u32,
    blocks: u32,
    body_at: usize,
    body_len: usize,
    arena_at: usize,
    arena_len: usize,
    posting_count: u64,
    len: usize,
}

impl PostingLayout {
    /// Header checks only: universe, block size, the key/posting emptiness rule and the
    /// section length arithmetic.
    pub fn parse(bytes: &[u8], universe: u32, block_keys: u32) -> Result<Self> {
        ensure!(bytes.len() >= POSTING_HEADER, "posting header");
        let key_count = u32_at(bytes, 4);
        let body_len = u32_at(bytes, 16) as usize;
        let arena_len = u32_at(bytes, 20) as usize;
        let posting_count = u64_at(bytes, 24);
        ensure!(
            u32_at(bytes, 0) == universe && u32_at(bytes, 8) == block_keys && block_keys > 0,
            "posting universe/block size"
        );
        ensure!(
            (key_count == 0) == (posting_count == 0),
            "posting key/posting count"
        );
        let blocks = key_count.div_ceil(block_keys);
        let body_at = POSTING_HEADER + blocks as usize * BLOCK_HEADER;
        let arena_at = align_up(body_at + body_len);
        ensure!(
            arena_at + arena_len == bytes.len(),
            "posting section length"
        );
        Ok(Self {
            universe,
            key_count,
            block_keys,
            blocks,
            body_at,
            body_len,
            arena_at,
            arena_len,
            posting_count,
            len: bytes.len(),
        })
    }

    /// Binds the same immutable bytes from which this layout was parsed.
    pub fn view(self, bytes: &[u8]) -> PostingIndex<'_> {
        assert_eq!(bytes.len(), self.len, "posting section length");
        PostingIndex {
            bytes,
            layout: self,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PostingIndex<'a> {
    bytes: &'a [u8],
    layout: PostingLayout,
}

impl<'a> PostingIndex<'a> {
    /// Header checks only; see [`PostingLayout::parse`].
    pub fn open(bytes: &'a [u8], universe: u32, block_keys: u32) -> Result<Self> {
        Ok(PostingLayout::parse(bytes, universe, block_keys)?.view(bytes))
    }

    pub fn layout(self) -> PostingLayout {
        self.layout
    }

    pub fn universe(self) -> u32 {
        self.layout.universe
    }

    pub fn key_count(self) -> u32 {
        self.layout.key_count
    }

    pub fn block_keys(self) -> u32 {
        self.layout.block_keys
    }

    pub fn block_count(self) -> u32 {
        self.layout.blocks
    }

    /// The first key of `block`, read from the block table.
    pub fn block_first_key(self, block: u32) -> u32 {
        assert!(block < self.layout.blocks, "posting block");
        self.block(block).0
    }

    pub fn posting_count(self) -> u64 {
        self.layout.posting_count
    }

    /// Over every key after the first, the varint length of its gap to the key before it.
    pub fn key_delta_bytes(self) -> u32 {
        u32_at(self.bytes, 12)
    }

    /// What the section's keys take in any superindex segment they are merged into, at most
    /// ([`superindex_bound`]).
    pub fn superindex_bound(self) -> u64 {
        superindex_bound(
            u64::from(self.layout.key_count),
            u64::from(self.key_delta_bytes()),
        )
    }

    pub fn byte_len(self) -> usize {
        self.layout.len
    }

    /// Work units of one lookup: the block search and the decodes within a block.
    pub fn lookup_cost(self) -> u64 {
        1 + u64::from(self.layout.blocks.max(1).ilog2()) + u64::from(self.layout.block_keys)
    }

    fn body(self) -> &'a [u8] {
        &self.bytes[self.layout.body_at..self.layout.body_at + self.layout.body_len]
    }

    fn arena(self) -> &'a [u8] {
        &self.bytes[self.layout.arena_at..]
    }

    fn block(self, block: u32) -> (u32, usize, usize) {
        let at = POSTING_HEADER + block as usize * BLOCK_HEADER;
        (
            u32_at(self.bytes, at),
            u32_at(self.bytes, at + 4) as usize,
            u32_at(self.bytes, at + 8) as usize,
        )
    }

    /// The last block whose first key is at most `key`, or block 0.
    fn block_of(self, key: u32) -> u32 {
        let (mut low, mut high) = (0, self.layout.blocks);
        while low < high {
            let mid = low + (high - low) / 2;
            if self.block(mid).0 <= key {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        low.saturating_sub(1)
    }

    pub fn lookup(self, key: u32) -> Option<PostingList<'a>> {
        let mut entries = self.range(key, key);
        entries.next().map(|(_, list)| list)
    }

    /// Every `(key, list)` with `first ≤ key ≤ last`, in key order.
    pub fn range(self, first: u32, last: u32) -> KeyRange<'a> {
        let block = if self.layout.key_count == 0 || first > last {
            self.layout.blocks
        } else {
            self.block_of(first)
        };
        KeyRange::new(self, block, first, last)
    }

    /// Every `(key, list)` in key order.
    pub fn entries(self) -> KeyRange<'a> {
        KeyRange::new(self, 0, 0, u32::MAX)
    }

    /// Checks every invariant of the encoding; `key_bound` is exclusive.
    pub fn validate(self, key_bound: u64) -> Result<()> {
        let layout = self.layout;
        ensure!(
            self.bytes[layout.body_at + layout.body_len..layout.arena_at]
                .iter()
                .all(|b| *b == 0),
            "posting padding"
        );
        let (body, arena) = (self.body(), self.arena());
        let (mut at, mut arena_at, mut postings) = (0usize, 0usize, 0u64);
        let mut previous: Option<u32> = None;
        let mut deltas = 0u64;
        for block in 0..layout.blocks {
            let (first, body_offset, arena_offset) = self.block(block);
            ensure!(
                body_offset == at && arena_offset == arena_at,
                "posting block offsets"
            );
            let keys = layout
                .block_keys
                .min(layout.key_count - block * layout.block_keys);
            let mut key = first;
            for i in 0..keys {
                let delta = strict_varint(body, &mut at, u64::from(u32::MAX))? as u32;
                if i == 0 {
                    ensure!(delta == 0, "posting block first key delta");
                } else {
                    ensure!(delta > 0, "posting key order");
                    key = key.checked_add(delta).context("posting key overflow")?;
                }
                ensure!(
                    previous.is_none_or(|p| p < key) && u64::from(key) < key_bound,
                    "posting key order/bound"
                );
                if let Some(p) = previous {
                    deltas += varint_len(u64::from(key - p)) as u64;
                }
                previous = Some(key);
                let list = validate_list(body, &mut at, arena, &mut arena_at, layout.universe)?;
                postings += u64::from(list.len());
            }
        }
        ensure!(
            at == layout.body_len
                && arena_at == layout.arena_len
                && postings == layout.posting_count,
            "posting body/arena tiling or posting count"
        );
        ensure!(
            deltas == u64::from(self.key_delta_bytes()),
            "posting key delta bytes"
        );
        Ok(())
    }
}

/// The bytes a family of `key_count` keys, whose gaps after the first take `delta_bytes`,
/// takes in any superindex segment of at most [`SHORT_ORDINALS`] shards it is merged into, at
/// most: the header and padding, a block table entry per [`SEGMENT_BLOCK_KEYS`] keys, at most
/// five bytes for its first key's delta and two bytes per key besides its own deltas. A key's
/// predecessor in a merge is at least its predecessor in the family, so its delta is at most
/// the family's; a block's first key takes one byte; a SINGLE takes at most two bytes; a PAIR
/// four; and a longer list at most two bytes per ordinal once the one-byte deltas of the keys
/// it merges are saved. A family without keys takes the header.
pub fn superindex_bound(key_count: u64, delta_bytes: u64) -> u64 {
    if key_count == 0 {
        POSTING_HEADER as u64
    } else {
        POSTING_HEADER as u64
            + MAX_PADDING
            + BLOCK_HEADER as u64 * key_count.div_ceil(u64::from(SEGMENT_BLOCK_KEYS))
            + MAX_VARINT as u64
            + delta_bytes
            + 2 * key_count
    }
}

/// `(key, list)` pairs of a key range in increasing key order. Decoding stops at the
/// first key that is out of bounds or does not increase.
#[derive(Clone)]
pub struct KeyRange<'a> {
    index: PostingIndex<'a>,
    body: &'a [u8],
    arena: &'a [u8],
    block: u32,
    remaining: u32,
    at: usize,
    list_at: usize,
    key: Option<u32>,
    first: u32,
    last: u32,
}

impl<'a> KeyRange<'a> {
    fn new(index: PostingIndex<'a>, block: u32, first: u32, last: u32) -> Self {
        Self {
            index,
            body: index.body(),
            arena: index.arena(),
            block,
            remaining: 0,
            at: 0,
            list_at: 0,
            key: None,
            first,
            last,
        }
    }

    fn stop(&mut self) -> Option<(u32, PostingList<'a>)> {
        self.block = self.index.layout.blocks;
        self.remaining = 0;
        None
    }
}

impl<'a> Iterator for KeyRange<'a> {
    type Item = (u32, PostingList<'a>);
    fn next(&mut self) -> Option<Self::Item> {
        let layout = self.index.layout;
        loop {
            let starts_block = self.remaining == 0;
            if starts_block {
                if self.block >= layout.blocks {
                    return None;
                }
                let (first_key, body_offset, arena_offset) = self.index.block(self.block);
                self.remaining = layout
                    .block_keys
                    .min(layout.key_count - self.block * layout.block_keys);
                self.block += 1;
                self.at = body_offset;
                self.list_at = arena_offset;
                if self.key.is_some_and(|k| k >= first_key) || first_key > self.last {
                    return self.stop();
                }
                self.key = Some(first_key);
            }
            self.remaining -= 1;
            let Some(delta) = read_varint(self.body, &mut self.at) else {
                return self.stop();
            };
            let key = if starts_block {
                self.key
            } else {
                u32::try_from(delta)
                    .ok()
                    .filter(|d| *d > 0)
                    .and_then(|d| self.key?.checked_add(d))
            };
            let Some(key) = key else {
                return self.stop();
            };
            self.key = Some(key);
            let Some(list) = read_list(
                self.body,
                &mut self.at,
                self.arena,
                &mut self.list_at,
                layout.universe,
            ) else {
                return self.stop();
            };
            if key > self.last {
                return self.stop();
            }
            if key >= self.first {
                return Some((key, list));
            }
        }
    }
}

/// One posting list borrowed from an index. Iteration yields strictly increasing
/// ordinals below `universe`.
#[derive(Clone, Copy, Debug)]
pub enum PostingList<'a> {
    Single(u32),
    /// Two ordinals, ascending.
    Pair(u32, u32),
    Varint {
        bytes: &'a [u8],
        count: u32,
        universe: u32,
    },
    Bitmap {
        words: &'a [u8],
        count: u32,
        universe: u32,
    },
}

impl<'a> PostingList<'a> {
    /// The stored cardinality.
    pub fn len(self) -> u32 {
        match self {
            Self::Single(_) => 1,
            Self::Pair(..) => 2,
            Self::Varint { count, .. } | Self::Bitmap { count, .. } => count,
        }
    }

    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    pub fn iter(self) -> PostingIter<'a> {
        match self {
            Self::Single(v) => PostingIter::Single(Some(v)),
            Self::Pair(a, b) => PostingIter::Pair([a, b], 0),
            Self::Varint {
                bytes,
                count,
                universe,
            } => PostingIter::Varint {
                bytes,
                at: 0,
                remaining: count,
                next: 0,
                universe,
            },
            Self::Bitmap {
                words, universe, ..
            } => PostingIter::Bitmap {
                words,
                index: 0,
                current: words
                    .first_chunk::<8>()
                    .map_or(0, |w| u64::from_le_bytes(*w)),
                universe,
            },
        }
    }

    pub fn cursor(self) -> Cursor<'a> {
        Cursor {
            list: self,
            iter: self.iter(),
            current: None,
            decoded: 0,
        }
    }
}

pub enum PostingIter<'a> {
    Single(Option<u32>),
    /// Two ordinals and how many were yielded.
    Pair([u32; 2], usize),
    Varint {
        bytes: &'a [u8],
        at: usize,
        remaining: u32,
        /// The smallest ordinal the next value may take.
        next: u64,
        universe: u32,
    },
    Bitmap {
        words: &'a [u8],
        index: usize,
        current: u64,
        universe: u32,
    },
}

impl Iterator for PostingIter<'_> {
    type Item = u32;
    #[inline]
    fn next(&mut self) -> Option<u32> {
        match self {
            Self::Single(v) => v.take(),
            Self::Pair(values, next) => {
                let value = values.get(*next).copied();
                *next += 1;
                value
            }
            Self::Varint {
                bytes,
                at,
                remaining,
                next,
                universe,
            } => {
                if *remaining == 0 {
                    return None;
                }
                let value = read_varint(bytes, at).map(|gap| *next + gap);
                match value {
                    Some(v) if v < u64::from(*universe) => {
                        *remaining -= 1;
                        *next = v + 1;
                        Some(v as u32)
                    }
                    _ => {
                        *remaining = 0;
                        None
                    }
                }
            }
            Self::Bitmap {
                words,
                index,
                current,
                universe,
            } => loop {
                if *current != 0 {
                    let v = *index as u32 * 64 + current.trailing_zeros();
                    *current &= *current - 1;
                    if v >= *universe {
                        *current = 0;
                        return None;
                    }
                    return Some(v);
                }
                *index += 1;
                *current = u64::from_le_bytes(*words.get(*index * 8..)?.first_chunk::<8>()?);
            },
        }
    }
}

/// Forward membership probes for increasing targets.
pub struct Cursor<'a> {
    list: PostingList<'a>,
    iter: PostingIter<'a>,
    current: Option<u32>,
    decoded: u64,
}

impl<'a> Cursor<'a> {
    pub fn list(&self) -> PostingList<'a> {
        self.list
    }

    /// Whether the list contains `target`; targets must not decrease between calls.
    #[inline]
    pub fn seek(&mut self, target: u32) -> bool {
        match self.list {
            PostingList::Single(v) => {
                self.decoded += 1;
                v == target
            }
            PostingList::Pair(a, b) => {
                self.decoded += 1;
                a == target || b == target
            }
            PostingList::Bitmap {
                words, universe, ..
            } => {
                self.decoded += 1;
                let at = target as usize / 64 * 8;
                target < universe
                    && words
                        .get(at..at + 8)
                        .is_some_and(|w| u64_at(w, 0) >> (target % 64) & 1 == 1)
            }
            PostingList::Varint { .. } => {
                if self.decoded == 0 {
                    self.current = self.iter.next();
                    self.decoded = 1;
                }
                while let Some(v) = self.current {
                    if v >= target {
                        return v == target;
                    }
                    self.current = self.iter.next();
                    self.decoded += 1;
                }
                false
            }
        }
    }

    /// Values and words examined so far, for metering.
    pub fn decoded(&self) -> u64 {
        self.decoded
    }

    /// [`Self::seek`] examining at most `limit` values and words: whether the list contains
    /// `target`, or `None` when the limit ended the seek before it decided, and a following call
    /// with the same target goes on from there. Targets must not decrease between calls.
    pub fn seek_within(&mut self, target: u32, limit: u64) -> Option<bool> {
        match self.list {
            PostingList::Single(_) | PostingList::Pair(..) | PostingList::Bitmap { .. } => {
                (limit > 0).then(|| self.seek(target))
            }
            PostingList::Varint { .. } => {
                let start = self.decoded;
                if self.decoded == 0 {
                    if limit == 0 {
                        return None;
                    }
                    self.current = self.iter.next();
                    self.decoded = 1;
                }
                while let Some(v) = self.current {
                    if v >= target {
                        return Some(v == target);
                    }
                    if self.decoded - start == limit {
                        return None;
                    }
                    self.current = self.iter.next();
                    self.decoded += 1;
                }
                Some(false)
            }
        }
    }

    /// The most values and words the next [`Self::seek`] examines: one for a single value, a
    /// pair or a bitmap; for a varint list, its values not yet examined and the end of the list.
    pub fn seek_bound(&self) -> u64 {
        match self.list {
            PostingList::Varint { count, .. } => {
                (u64::from(count) + 1).saturating_sub(self.decoded)
            }
            PostingList::Single(_) | PostingList::Pair(..) | PostingList::Bitmap { .. } => 1,
        }
    }
}

/// Exact sizes of an encoded index, from a measuring pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PostingSizes {
    pub key_count: u32,
    /// See [`PostingIndex::key_delta_bytes`].
    pub key_delta_bytes: u64,
    pub body_len: u64,
    pub arena_len: u64,
    pub posting_count: u64,
}

impl PostingSizes {
    /// Encoded section bytes; `None` when an offset does not fit `u32`.
    pub fn section_len(&self, block_keys: u32) -> Option<usize> {
        if [self.key_delta_bytes, self.body_len, self.arena_len]
            .iter()
            .any(|v| *v > u64::from(u32::MAX))
        {
            return None;
        }
        let blocks = self.key_count.div_ceil(block_keys) as usize;
        Some(
            align_up(POSTING_HEADER + blocks * BLOCK_HEADER + self.body_len as usize)
                + self.arena_len as usize,
        )
    }

    fn body_at(&self, block_keys: u32) -> usize {
        POSTING_HEADER + self.key_count.div_ceil(block_keys) as usize * BLOCK_HEADER
    }
}

/// How one list is encoded; see the module documentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ListEncoding {
    Single(u32),
    Pair(u32, u32),
    List { count: u32, len: usize },
    Bitmap { count: u32, words: usize },
}

impl ListEncoding {
    /// The unique encoding of `list`, a non-empty list of strictly increasing ordinals below
    /// `universe`.
    #[inline]
    pub(crate) fn of<I>(universe: u32, list: &I) -> Self
    where
        I: ExactSizeIterator<Item = u32> + Clone,
    {
        let count = list.len();
        assert!(count > 0, "empty posting list");
        let mut head = list.clone();
        let first = head.next().expect("one ordinal");
        debug_assert!(first < universe);
        if count == 1 {
            return Self::Single(first);
        }
        if count == 2 {
            let second = head.next().expect("two ordinals");
            if pairs(first, second) {
                return Self::Pair(first, second);
            }
        }
        let mut len = 0usize;
        let mut prior: Option<u32> = None;
        for v in list.clone() {
            debug_assert!(v < universe && prior.is_none_or(|p| p < v));
            len += varint_len(u64::from(prior.map_or(v, |p| v - p - 1)));
            prior = Some(v);
        }
        let words = bitmap_bytes(universe);
        let count = count as u32;
        if words < len {
            Self::Bitmap { count, words }
        } else {
            Self::List { count, len }
        }
    }

    /// Body bytes of the descriptor.
    #[inline]
    pub(crate) fn body(self) -> usize {
        match self {
            Self::Single(o) if o < u32::from(SHORT_SINGLE) => 1,
            Self::Single(o) if o < SHORT_ORDINALS => 2,
            Self::Single(o) => 1 + varint_len(u64::from(o)),
            Self::Pair(..) => 4,
            Self::List { count, len } => {
                let count = if SHORT_LIST_COUNTS.contains(&count) {
                    0
                } else {
                    varint_len(u64::from(count))
                };
                1 + count + varint_len(len as u64)
            }
            Self::Bitmap { count, .. } => 1 + varint_len(u64::from(count)),
        }
    }

    /// Arena bytes of the list.
    #[inline]
    pub(crate) fn arena(self) -> usize {
        match self {
            Self::List { len, .. } => len,
            Self::Bitmap { words, .. } => words,
            Self::Single(_) | Self::Pair(..) => 0,
        }
    }

    /// Writes the descriptor at `body[*body_at..]` and the list at `arena[*arena_at..]`, whose
    /// bitmap bytes must be zero.
    #[inline]
    pub(crate) fn write<I>(
        self,
        list: I,
        body: &mut [u8],
        body_at: &mut usize,
        arena: &mut [u8],
        arena_at: &mut usize,
    ) where
        I: Iterator<Item = u32>,
    {
        let mut put = |bytes: &[u8]| {
            body[*body_at..*body_at + bytes.len()].copy_from_slice(bytes);
            *body_at += bytes.len();
        };
        match self {
            Self::Single(o) if o < u32::from(SHORT_SINGLE) => put(&[o as u8]),
            Self::Single(o) if o < SHORT_ORDINALS => {
                put(&[SHORT_SINGLE | (o >> 8) as u8, o as u8]);
            }
            Self::Single(o) => {
                put(&[LONG_SINGLE]);
                put_varint(body, body_at, u64::from(o));
            }
            Self::Pair(a, b) => {
                let value = (a << 14) | (b - a - 1);
                put(&[
                    PAIR | (value >> 24) as u8,
                    (value >> 16) as u8,
                    (value >> 8) as u8,
                    value as u8,
                ]);
            }
            Self::List { count, len } => {
                if SHORT_LIST_COUNTS.contains(&count) {
                    put(&[SHORT_LIST + (count - SHORT_LIST_COUNTS.start()) as u8]);
                } else {
                    put(&[LIST]);
                    put_varint(body, body_at, u64::from(count));
                }
                put_varint(body, body_at, len as u64);
                let mut prior: Option<u32> = None;
                for v in list {
                    put_varint(arena, arena_at, u64::from(prior.map_or(v, |p| v - p - 1)));
                    prior = Some(v);
                }
            }
            Self::Bitmap { count, words } => {
                put(&[BITMAP]);
                put_varint(body, body_at, u64::from(count));
                for v in list {
                    arena[*arena_at + v as usize / 8] |= 1 << (v % 8);
                }
                *arena_at += words;
            }
        }
    }
}

#[inline]
fn put_varint(bytes: &mut [u8], at: &mut usize, mut value: u64) {
    while value >= 0x80 {
        bytes[*at] = value as u8 | 0x80;
        *at += 1;
        value >>= 7;
    }
    bytes[*at] = value as u8;
    *at += 1;
}

/// A zeroed section of `sizes` with its header written.
fn section(universe: u32, block_keys: u32, sizes: PostingSizes) -> Result<Vec<u8>> {
    let len = sizes
        .section_len(block_keys)
        .context("posting section offsets exceed u32")?;
    let mut bytes = vec![0u8; len];
    for (at, value) in [
        (0, universe),
        (4, sizes.key_count),
        (8, block_keys),
        (12, sizes.key_delta_bytes as u32),
        (16, sizes.body_len as u32),
        (20, sizes.arena_len as u32),
    ] {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes[24..32].copy_from_slice(&sizes.posting_count.to_le_bytes());
    Ok(bytes)
}

/// Receives the lists of one pass of [`encode_postings`]: the measuring pass, then the writing
/// pass, which must push the same lists.
pub enum PostingEncoder<'a> {
    Measure(PartMeasure),
    Write(PartEncoder<'a>),
}

impl PostingEncoder<'_> {
    /// Appends the list of `key`; keys must increase and lists hold strictly increasing
    /// ordinals below the universe.
    #[inline]
    pub fn push<I>(&mut self, key: u32, list: I)
    where
        I: ExactSizeIterator<Item = u32> + Clone,
    {
        match self {
            Self::Measure(measure) => measure.push(key, list),
            Self::Write(write) => write.push(key, list),
        }
    }
}

/// Encodes the lists `push_all` pushes, calling it once to measure and once to write; the
/// index is one part ([`plan_parts`], [`write_parts`]).
pub fn encode_postings(
    universe: u32,
    block_keys: u32,
    push_all: impl Fn(&mut PostingEncoder<'_>),
) -> Result<Vec<u8>> {
    let mut measure = PostingEncoder::Measure(PartMeasure::new(universe, block_keys));
    push_all(&mut measure);
    let PostingEncoder::Measure(measure) = measure else {
        unreachable!("measuring pass")
    };
    let mut starts = Vec::with_capacity(1);
    let sizes = plan_parts(block_keys, &[measure.finish()], &mut starts);
    write_parts(universe, block_keys, sizes, &starts, |encoders| {
        let mut write = PostingEncoder::Write(encoders.next().expect("one part"));
        push_all(&mut write);
        let PostingEncoder::Write(write) = write else {
            unreachable!("writing pass")
        };
        write.finish();
    })
}

/// The largest block size a part can be measured for.
pub const MAX_PART_BLOCK_KEYS: u32 = 32;

/// Sizes of one part of an index, a run of consecutive keys, measured without knowing where
/// the part starts. Only a key that starts a block depends on it: its delta is the one-byte 0
/// and it opens a block table entry. So the part records the delta bytes of its keys after the
/// first and, per key position modulo the block size, the bytes those keys save when they start
/// blocks; [`plan_parts`] places the parts and derives their exact sizes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PartSizes {
    pub key_count: u32,
    pub posting_count: u64,
    pub arena_len: u64,
    /// Body bytes of every descriptor and LIST length and of every key delta after the first.
    body_len: u64,
    /// The varint bytes of every key's gap after the first.
    delta_bytes: u64,
    first_key: u32,
    last_key: u32,
    block_savings: [u64; MAX_PART_BLOCK_KEYS as usize],
}

/// Measures one part; see [`PartSizes`].
pub struct PartMeasure {
    universe: u32,
    block_keys: u32,
    sizes: PartSizes,
}

impl PartMeasure {
    pub fn new(universe: u32, block_keys: u32) -> Self {
        assert!(
            block_keys > 0 && block_keys <= MAX_PART_BLOCK_KEYS,
            "posting part block size"
        );
        Self {
            universe,
            block_keys,
            sizes: PartSizes::default(),
        }
    }

    /// Adds the list of `key`; keys must increase.
    #[inline]
    pub fn push<I>(&mut self, key: u32, list: I)
    where
        I: ExactSizeIterator<Item = u32> + Clone,
    {
        let encoding = ListEncoding::of(self.universe, &list);
        let s = &mut self.sizes;
        if s.key_count == 0 {
            s.first_key = key;
        } else {
            assert!(key > s.last_key, "posting key order");
            let delta = varint_len(u64::from(key - s.last_key)) as u64;
            s.body_len += delta;
            s.delta_bytes += delta;
            s.block_savings[(s.key_count % self.block_keys) as usize] += delta - 1;
        }
        s.last_key = key;
        s.key_count += 1;
        s.posting_count += list.len() as u64;
        s.body_len += encoding.body() as u64;
        s.arena_len += encoding.arena() as u64;
    }

    pub fn finish(self) -> PartSizes {
        self.sizes
    }
}

/// Where a part starts in its index and the exact bytes it writes there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartStart {
    key_index: u32,
    previous: u32,
    body_offset: u64,
    arena_offset: u64,
    body_len: u64,
    arena_len: u64,
    blocks: u32,
    sizes: PartSizes,
}

/// Places `parts`, consecutive in key order, in one index: the index's sizes and each part's
/// start. Empty parts write nothing.
pub fn plan_parts(
    block_keys: u32,
    parts: &[PartSizes],
    starts: &mut Vec<PartStart>,
) -> PostingSizes {
    assert!(
        block_keys > 0 && block_keys <= MAX_PART_BLOCK_KEYS,
        "posting part block size"
    );
    starts.clear();
    let mut sizes = PostingSizes::default();
    let mut previous: Option<u32> = None;
    for part in parts {
        let at = sizes.key_count;
        // The local index of the part's first key that starts a block.
        let first_block = (block_keys - at % block_keys) % block_keys;
        // The varint bytes of the gap between the part's first key and the key before it.
        let gap = match previous {
            Some(p) if part.key_count > 0 => {
                assert!(part.first_key > p, "posting part order");
                varint_len(u64::from(part.first_key - p)) as u64
            }
            _ => 0,
        };
        let first_delta = if first_block != 0 && gap > 0 {
            gap
        } else {
            u64::from(part.key_count > 0)
        };
        let body_len = if part.key_count == 0 {
            0
        } else {
            part.body_len + first_delta - part.block_savings[first_block as usize]
        };
        let blocks = if first_block < part.key_count {
            (part.key_count - 1 - first_block) / block_keys + 1
        } else {
            0
        };
        starts.push(PartStart {
            key_index: at,
            previous: previous.unwrap_or(0),
            body_offset: sizes.body_len,
            arena_offset: sizes.arena_len,
            body_len,
            arena_len: part.arena_len,
            blocks,
            sizes: *part,
        });
        if part.key_count > 0 {
            previous = Some(part.last_key);
        }
        sizes.key_count = sizes
            .key_count
            .checked_add(part.key_count)
            .expect("posting key count");
        sizes.key_delta_bytes += gap + part.delta_bytes;
        sizes.body_len += body_len;
        sizes.arena_len += part.arena_len;
        sizes.posting_count += part.posting_count;
    }
    sizes
}

/// Allocates the section of `sizes`, splits it at the parts' `starts` and passes one encoder per
/// part, in order, to `write`, which must push every part's lists exactly as they were measured.
/// Returns the section, byte for byte what [`encode_postings`] writes for the same lists.
pub fn write_parts(
    universe: u32,
    block_keys: u32,
    sizes: PostingSizes,
    starts: &[PartStart],
    write: impl FnOnce(&mut (dyn Iterator<Item = PartEncoder<'_>> + Send)),
) -> Result<Vec<u8>> {
    let mut bytes = section(universe, block_keys, sizes)?;
    let body_at = sizes.body_at(block_keys);
    let arena_at = align_up(body_at + sizes.body_len as usize);
    let (head, arena) = bytes.split_at_mut(arena_at);
    let (blocks, body) = head[POSTING_HEADER..].split_at_mut(body_at - POSTING_HEADER);
    let body = &mut body[..sizes.body_len as usize];
    let (mut blocks, mut body, mut arena) = (blocks, body, arena);
    let mut encoders = starts.iter().map(move |start| {
        let (b, rest) =
            std::mem::take(&mut blocks).split_at_mut(start.blocks as usize * BLOCK_HEADER);
        blocks = rest;
        let (d, rest) = std::mem::take(&mut body).split_at_mut(start.body_len as usize);
        body = rest;
        let (a, rest) = std::mem::take(&mut arena).split_at_mut(start.arena_len as usize);
        arena = rest;
        PartEncoder {
            universe,
            block_keys,
            start: *start,
            key_index: start.key_index,
            previous: start.previous,
            pushed: 0,
            blocks: b,
            blocks_at: 0,
            body: d,
            body_at: 0,
            arena: a,
            arena_at: 0,
        }
    });
    write(&mut encoders);
    assert!(encoders.next().is_none(), "posting parts written");
    Ok(bytes)
}

/// Writes one part into its slices of the section; see [`write_parts`].
pub struct PartEncoder<'a> {
    universe: u32,
    block_keys: u32,
    start: PartStart,
    key_index: u32,
    previous: u32,
    /// Keys pushed, checked against the measured part.
    pushed: u32,
    blocks: &'a mut [u8],
    blocks_at: usize,
    body: &'a mut [u8],
    body_at: usize,
    arena: &'a mut [u8],
    arena_at: usize,
}

impl PartEncoder<'_> {
    /// Writes the list of `key`; the part's keys and lists in the order they were measured.
    #[inline]
    pub fn push<I>(&mut self, key: u32, list: I)
    where
        I: ExactSizeIterator<Item = u32> + Clone,
    {
        let encoding = ListEncoding::of(self.universe, &list);
        if self.key_index.is_multiple_of(self.block_keys) {
            let offsets = [
                key,
                (self.start.body_offset + self.body_at as u64) as u32,
                (self.start.arena_offset + self.arena_at as u64) as u32,
            ];
            for value in offsets {
                self.blocks[self.blocks_at..self.blocks_at + 4]
                    .copy_from_slice(&value.to_le_bytes());
                self.blocks_at += 4;
            }
            put_varint(self.body, &mut self.body_at, 0);
        } else {
            put_varint(self.body, &mut self.body_at, u64::from(key - self.previous));
        }
        self.previous = key;
        self.key_index += 1;
        self.pushed += 1;
        encoding.write(
            list,
            self.body,
            &mut self.body_at,
            self.arena,
            &mut self.arena_at,
        );
    }

    /// Checks that the part was written exactly as measured.
    pub fn finish(self) {
        assert!(
            self.pushed == self.start.sizes.key_count
                && self.blocks_at == self.blocks.len()
                && self.body_at == self.body.len()
                && self.arena_at == self.arena.len(),
            "posting part disagrees with its measurement"
        );
    }
}
