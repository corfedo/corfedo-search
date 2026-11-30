//! Token postings: identifier keys at token starts with the files of each field that hold them.
//!
//! ```text
//! offset 0   universe       u32   file_count
//! offset 4   key_count      u32
//! offset 8   block_keys     u32   16
//! offset 12  key_limit      u32   32
//! offset 16  body_len       u32
//! offset 20  arena_len      u32
//! offset 24  posting_count  u64   sum of list cardinalities over all fields
//! offset 32  ceil(key_count / 16) × { body_offset u32, arena_offset u32 }
//!            body: per key a varint `shared` (absent for a block's first key), a varint
//!            `rest_len`, the rest of the key, a field mask byte and, per field of the mask,
//!            a list descriptor as in the posting index (with a LIST's varint byte length)
//!            and, for content, a varint byte length of the list's counts
//!            zero padding to a multiple of 8 from the section start
//!            arena: per block, in key and field order, each list's bytes and, after a
//!            content list, one varint count per file
//! ```
//!
//! A key is the bytes from a token start ([`corfedo_query::token_start`] over the whole text)
//! in a maximal run of `[A-Za-z0-9_]` to the end of the run, cut at 32 bytes, as written. Keys
//! are ordered by their ASCII-folded bytes, then by their bytes, so the keys that start with a
//! form, folded, are a contiguous range. Lists follow the representation rule of the posting
//! index over the shard's files.
//!
//! Readers bound every offset, varint and ordinal by the section and the universe; a malformed
//! key ends a scan. Admission validation (`TokenPostings::validate`) checks every invariant.
use crate::{
    PostingList,
    layout::{align_up, u32_at, u64_at},
    presence::{
        TAG_BITMAP, TAG_LIST, TAG_SINGLE, bitmap_bytes, read_varint, strict_varint, validate_list,
        varint_len,
    },
};
use anyhow::{Context, Result, ensure};
use std::cmp::Ordering;

/// Keys per block.
pub const TOKEN_BLOCK_KEYS: u32 = 16;
/// The longest key.
pub const TOKEN_KEY_LIMIT: usize = 32;
const HEADER: usize = 32;
const BLOCK_HEADER: usize = 8;

/// A field of the token postings; the value is its bit in a key's field mask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TokenField {
    /// The content of a searched file.
    Content = 1,
    /// Each name the file's symbols declare ([`crate::SymbolView::declares_name`]).
    Declared = 2,
    /// The file name before its first `.` ([`corfedo_scoring::path_stem`]).
    File = 4,
    /// The relative path.
    Path = 8,
}

impl TokenField {
    /// The fields in mask order.
    pub const ALL: [Self; 4] = [Self::Content, Self::Declared, Self::File, Self::Path];
    pub fn bit(self) -> u8 {
        self as u8
    }

    pub(crate) fn from_bit(bit: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.bit() == bit)
    }

    fn index(self) -> usize {
        self.bit().trailing_zeros() as usize
    }
}

#[inline]
fn key_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Calls `key(start, len)` for every key of `text`, in position order: each token start in a
/// maximal run of `[A-Za-z0-9_]`, with the bytes to the end of the run cut at
/// [`TOKEN_KEY_LIMIT`].
pub fn token_keys(text: &[u8], mut key: impl FnMut(usize, usize)) {
    let mut i = 0;
    while i < text.len() {
        if !key_byte(text[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < text.len() && key_byte(text[i]) {
            i += 1;
        }
        for j in start..i {
            if corfedo_query::token_start(text, j) {
                key(j, (i - j).min(TOKEN_KEY_LIMIT));
            }
        }
    }
}

/// The order of keys: by their ASCII-folded bytes, then by their bytes.
pub fn token_key_order(a: &[u8], b: &[u8]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (x.to_ascii_lowercase(), y.to_ascii_lowercase());
        if x != y {
            return x.cmp(&y);
        }
    }
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

/// The folded order of `key` against `form`: `Equal` when the key starts with the form.
fn folded_prefix_order(key: &[u8], form: &[u8]) -> Ordering {
    for (i, f) in form.iter().enumerate() {
        let Some(k) = key.get(i) else {
            return Ordering::Less;
        };
        match k.to_ascii_lowercase().cmp(&f.to_ascii_lowercase()) {
            Ordering::Equal => {}
            other => return other,
        }
    }
    Ordering::Equal
}

/// Key positions [`field_entries`] collects before merging them into the distinct keys.
pub const PENDING_KEYS: usize = 4096;
/// Reusable buffers of [`field_entries`], proportional to a field's distinct keys: the key
/// positions not yet merged, as `(at, len)`, at most [`PENDING_KEYS`] or the number of distinct
/// keys, and the distinct keys found so far, as `(at, count, len)` in bytewise key order.
#[derive(Default)]
pub struct KeyScratch {
    pending: Vec<(u32, u8)>,
    distinct: Vec<(u32, u32, u8)>,
    merged: Vec<(u32, u32, u8)>,
}

impl KeyScratch {
    /// The capacity of the pending key positions.
    pub fn pending_capacity(&self) -> usize {
        self.pending.capacity()
    }

    /// The capacity of the distinct keys and of their merge buffer.
    pub fn distinct_capacity(&self) -> usize {
        self.distinct.capacity() + self.merged.capacity()
    }

    /// Sorts the pending positions, counts their keys and merges them into the distinct keys.
    fn merge(&mut self, arena: &[u8]) {
        let key = |at: u32, len: u8| &arena[at as usize..at as usize + len as usize];
        // The first eight bytes, zero-padded, decide most comparisons; keys hold no zero byte.
        let prefix = |&(at, len): &(u32, u8)| {
            let (at, len) = (at as usize, len as usize);
            match arena.get(at..at + 8) {
                Some(word) if len < 8 => {
                    u64::from_be_bytes(word.try_into().expect("eight bytes"))
                        & !(u64::MAX >> (8 * len))
                }
                Some(word) => u64::from_be_bytes(word.try_into().expect("eight bytes")),
                None => {
                    let mut word = [0u8; 8];
                    word[..len.min(8)].copy_from_slice(&arena[at..at + len.min(8)]);
                    u64::from_be_bytes(word)
                }
            }
        };
        self.pending.sort_unstable_by(|a, b| {
            prefix(a)
                .cmp(&prefix(b))
                .then_with(|| key(a.0, a.1).cmp(key(b.0, b.1)))
        });
        self.merged.clear();
        let mut runs = self
            .pending
            .chunk_by(|a, b| key(a.0, a.1) == key(b.0, b.1))
            .map(|run| (run[0].0, run.len() as u32, run[0].1))
            .peekable();
        let mut known = self.distinct.iter().copied().peekable();
        loop {
            let next = match (known.peek(), runs.peek()) {
                (None, None) => break,
                (Some(_), None) => known.next(),
                (None, Some(_)) => runs.next(),
                (Some(k), Some(r)) => match key(k.0, k.2).cmp(key(r.0, r.2)) {
                    Ordering::Less => known.next(),
                    Ordering::Greater => runs.next(),
                    Ordering::Equal => {
                        let (k, r) = (known.next().expect("key"), runs.next().expect("run"));
                        Some((k.0, k.1 + r.1, k.2))
                    }
                },
            };
            self.merged.extend(next);
        }
        std::mem::swap(&mut self.distinct, &mut self.merged);
        self.pending.clear();
    }
}

/// Calls `entry(at, len, count)` for every distinct key of a field's `texts`, ranges of
/// `arena`: the key's offset in `arena` at one of its positions, its length and its number of
/// positions. Keys are emitted in bytewise order. Positions are merged into the distinct keys
/// whenever more of them are pending than [`PENDING_KEYS`] and the distinct keys, so `scratch`
/// stays proportional to the distinct keys; it is reused across calls.
pub fn field_entries(
    arena: &[u8],
    texts: impl Iterator<Item = std::ops::Range<usize>>,
    scratch: &mut KeyScratch,
    mut entry: impl FnMut(u32, u8, u32),
) {
    scratch.pending.clear();
    scratch.distinct.clear();
    for range in texts {
        let base = range.start;
        token_keys(&arena[range], |start, len| {
            scratch.pending.push(((base + start) as u32, len as u8));
            if scratch.pending.len() >= PENDING_KEYS.max(scratch.distinct.len()) {
                scratch.merge(arena);
            }
        });
    }
    scratch.merge(arena);
    for &(at, count, len) in &scratch.distinct {
        entry(at, len, count);
    }
}

/// Section geometry read from the header, constant size, without reading keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TokenLayout {
    universe: u32,
    key_count: u32,
    blocks: u32,
    body_at: usize,
    body_len: usize,
    arena_at: usize,
    arena_len: usize,
    posting_count: u64,
    len: usize,
}

impl TokenLayout {
    /// Header checks only: universe, block size, key limit, the key/posting emptiness rule and
    /// the section length arithmetic.
    pub fn parse(bytes: &[u8], universe: u32) -> Result<Self> {
        ensure!(bytes.len() >= HEADER, "token header");
        let key_count = u32_at(bytes, 4);
        let body_len = u32_at(bytes, 16) as usize;
        let arena_len = u32_at(bytes, 20) as usize;
        let posting_count = u64_at(bytes, 24);
        ensure!(
            u32_at(bytes, 0) == universe
                && u32_at(bytes, 8) == TOKEN_BLOCK_KEYS
                && u32_at(bytes, 12) as usize == TOKEN_KEY_LIMIT,
            "token universe/block size/key limit"
        );
        ensure!(
            (key_count == 0) == (posting_count == 0),
            "token key/posting count"
        );
        let blocks = key_count.div_ceil(TOKEN_BLOCK_KEYS);
        // In `u64`, so no header value wraps where `usize` has 32 bits.
        let body_at = HEADER as u64 + u64::from(blocks) * BLOCK_HEADER as u64;
        let arena_at = (body_at + body_len as u64).next_multiple_of(8);
        ensure!(
            arena_at + arena_len as u64 == bytes.len() as u64,
            "token section length"
        );
        let (body_at, arena_at) = (body_at as usize, arena_at as usize);
        Ok(Self {
            universe,
            key_count,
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
    pub fn view(self, bytes: &[u8]) -> TokenPostings<'_> {
        assert_eq!(bytes.len(), self.len, "token section length");
        TokenPostings {
            bytes,
            layout: self,
        }
    }
}

/// A key of at most [`TOKEN_KEY_LIMIT`] bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct TokenKey {
    bytes: [u8; TOKEN_KEY_LIMIT],
    len: u8,
}

impl TokenKey {
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }
}

impl std::fmt::Debug for TokenKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", String::from_utf8_lossy(self.as_bytes()))
    }
}

/// The files of one field of a key and, for content, their counts.
#[derive(Clone, Copy, Debug)]
pub struct TokenList<'a> {
    pub files: PostingList<'a>,
    counts: &'a [u8],
}

impl<'a> TokenList<'a> {
    /// The content counts, one per file in ordinal order; empty for the other fields.
    pub fn counts(self) -> impl Iterator<Item = u32> + 'a {
        let (bytes, mut at) = (self.counts, 0);
        std::iter::from_fn(move || read_varint(bytes, &mut at).and_then(|c| u32::try_from(c).ok()))
    }

    /// `(file, count)` per file of a content list.
    pub fn content(self) -> impl Iterator<Item = (u32, u32)> + 'a {
        self.files.iter().zip(self.counts())
    }
}

/// One key with the lists of its fields.
#[derive(Clone, Copy, Debug)]
pub struct TokenEntry<'a> {
    pub key: TokenKey,
    lists: [Option<TokenList<'a>>; 4],
}

impl<'a> TokenEntry<'a> {
    pub fn list(&self, field: TokenField) -> Option<TokenList<'a>> {
        self.lists[field.index()]
    }
}

/// A key of a lookup with its list in the looked-up field.
#[derive(Clone, Copy, Debug)]
pub struct TokenMatch<'a> {
    pub key: TokenKey,
    pub list: TokenList<'a>,
}

#[derive(Clone, Copy, Debug)]
pub struct TokenPostings<'a> {
    bytes: &'a [u8],
    layout: TokenLayout,
}

impl<'a> TokenPostings<'a> {
    /// Header checks only; see [`TokenLayout::parse`].
    pub fn open(bytes: &'a [u8], universe: u32) -> Result<Self> {
        Ok(TokenLayout::parse(bytes, universe)?.view(bytes))
    }

    pub fn universe(self) -> u32 {
        self.layout.universe
    }

    pub fn key_count(self) -> u32 {
        self.layout.key_count
    }

    pub fn posting_count(self) -> u64 {
        self.layout.posting_count
    }

    pub fn byte_len(self) -> usize {
        self.layout.len
    }

    fn body(self) -> &'a [u8] {
        &self.bytes[self.layout.body_at..self.layout.body_at + self.layout.body_len]
    }

    fn arena(self) -> &'a [u8] {
        &self.bytes[self.layout.arena_at..]
    }

    fn block(self, block: u32) -> (usize, usize) {
        let at = HEADER + block as usize * BLOCK_HEADER;
        (
            u32_at(self.bytes, at) as usize,
            u32_at(self.bytes, at + 4) as usize,
        )
    }

    /// The first key of `block`; `None` when it is out of bounds.
    fn first_key(self, block: u32) -> Option<&'a [u8]> {
        let body = self.body();
        let mut at = self.block(block).0;
        let len = usize::try_from(read_varint(body, &mut at)?).ok()?;
        body.get(at..at.checked_add(len)?)
    }

    /// Every key in order.
    pub fn entries(self) -> TokenEntries<'a> {
        TokenEntries::new(self, 0)
    }

    /// The most block first keys the search of [`Self::prefixed`] reads: one per halving of
    /// the blocks.
    pub fn search_bound(self) -> u64 {
        u64::from(u32::BITS - self.layout.blocks.leading_zeros())
    }

    /// The keys whose folded bytes start with the folded `form`, with the lists of all their
    /// fields, in key order.
    pub fn prefixed<'f>(self, form: &'f [u8]) -> TokenPrefixed<'a, 'f> {
        let mut scanned = 0;
        let block = if self.layout.key_count == 0 {
            self.layout.blocks
        } else {
            // The first block whose first key, folded, is not below the form; the keys that
            // start with the form can begin in the block before it.
            let (mut low, mut high) = (0, self.layout.blocks);
            while low < high {
                let mid = low + (high - low) / 2;
                scanned += 1;
                let below = self
                    .first_key(mid)
                    .is_some_and(|key| folded_prefix_order(key, form) == Ordering::Less);
                if below {
                    low = mid + 1;
                } else {
                    high = mid;
                }
            }
            low.saturating_sub(1)
        };
        TokenPrefixed {
            entries: TokenEntries::new(self, block),
            form,
            scanned,
            matched: false,
        }
    }

    /// The keys that start with `form` with their lists in `field`, in key order: the keys
    /// whose folded bytes start with the folded form, and of those only the keys whose bytes
    /// start with the form when `case`. Keys without the field are skipped.
    pub fn lookup<'f>(self, field: TokenField, form: &'f [u8], case: bool) -> TokenMatches<'a, 'f> {
        TokenMatches {
            keys: self.prefixed(form),
            field,
            case,
        }
    }

    /// Checks every invariant of the encoding. `content` holds, per file, its content length
    /// when it is searched and `None` when it is stored; the check spends it on the file's
    /// content counts. `field_bytes` holds the bytes of each field's text over the shard, in
    /// [`TokenField::ALL`] order.
    pub fn validate(self, mut content: Vec<Option<u32>>, field_bytes: [u64; 4]) -> Result<()> {
        let layout = self.layout;
        ensure!(
            content.len() == layout.universe as usize,
            "token content universe"
        );
        ensure!(
            self.bytes[layout.body_at + layout.body_len..layout.arena_at]
                .iter()
                .all(|b| *b == 0),
            "token padding"
        );
        let (body, arena) = (self.body(), self.arena());
        let (mut at, mut arena_at, mut postings) = (0usize, 0usize, 0u64);
        let mut field_postings = [0u64; 4];
        let mut previous = [0u8; TOKEN_KEY_LIMIT];
        let mut previous_len = 0usize;
        let mut key = [0u8; TOKEN_KEY_LIMIT];
        for block in 0..layout.blocks {
            let (body_offset, arena_offset) = self.block(block);
            ensure!(
                body_offset == at && arena_offset == arena_at,
                "token block offsets"
            );
            let keys = TOKEN_BLOCK_KEYS.min(layout.key_count - block * TOKEN_BLOCK_KEYS);
            for i in 0..keys {
                let shared = if i == 0 {
                    0
                } else {
                    strict_varint(body, &mut at, TOKEN_KEY_LIMIT as u64)? as usize
                };
                let rest = strict_varint(body, &mut at, TOKEN_KEY_LIMIT as u64)? as usize;
                let len = shared + rest;
                ensure!(
                    (1..=TOKEN_KEY_LIMIT).contains(&len) && shared <= previous_len,
                    "token key length"
                );
                key[..shared].copy_from_slice(&previous[..shared]);
                key[shared..len]
                    .copy_from_slice(body.get(at..at + rest).context("token key bounds")?);
                at += rest;
                let key = &key[..len];
                ensure!(key.iter().all(|b| key_byte(*b)), "token key bytes");
                let common = previous[..previous_len]
                    .iter()
                    .zip(key)
                    .take_while(|(a, b)| a == b)
                    .count();
                ensure!(
                    (block == 0 && i == 0)
                        || token_key_order(&previous[..previous_len], key) == Ordering::Less,
                    "token key order"
                );
                ensure!(i == 0 || shared == common, "token shared prefix");
                previous[..len].copy_from_slice(key);
                previous_len = len;
                let mask = *body.get(at).context("token mask bounds")?;
                at += 1;
                ensure!(mask != 0 && mask & !0xf == 0, "token field mask");
                for field in TokenField::ALL {
                    if mask & field.bit() == 0 {
                        continue;
                    }
                    let list = validate_list(body, &mut at, arena, &mut arena_at, layout.universe)?;
                    let count = u64::from(list.len());
                    postings += count;
                    field_postings[field.index()] += count;
                    if field != TokenField::Content {
                        continue;
                    }
                    let counts_len = strict_varint(body, &mut at, u64::from(u32::MAX))? as usize;
                    let counts = arena
                        .get(arena_at..arena_at + counts_len)
                        .context("token counts bounds")?;
                    let mut c = 0;
                    for file in list.iter() {
                        let n = strict_varint(counts, &mut c, u64::from(u32::MAX))? as u32;
                        let budget = content[file as usize]
                            .as_mut()
                            .context("token content of a stored file")?;
                        ensure!(n >= 1 && n <= *budget, "token content count");
                        *budget -= n;
                    }
                    ensure!(c == counts_len, "token counts length");
                    arena_at += counts_len;
                }
            }
        }
        ensure!(
            at == layout.body_len
                && arena_at == layout.arena_len
                && postings == layout.posting_count,
            "token body/arena tiling or posting count"
        );
        ensure!(
            field_postings.iter().zip(field_bytes).all(|(p, b)| *p <= b),
            "token posting bound"
        );
        Ok(())
    }
}

/// Every key from a block on, in key order. Decoding stops at the first key that is out of
/// bounds.
#[derive(Clone)]
pub struct TokenEntries<'a> {
    postings: TokenPostings<'a>,
    body: &'a [u8],
    arena: &'a [u8],
    block: u32,
    remaining: u32,
    first: bool,
    at: usize,
    list_at: usize,
    key: TokenKey,
}

impl<'a> TokenEntries<'a> {
    fn new(postings: TokenPostings<'a>, block: u32) -> Self {
        Self {
            postings,
            body: postings.body(),
            arena: postings.arena(),
            block,
            remaining: 0,
            first: false,
            at: 0,
            list_at: 0,
            key: TokenKey {
                bytes: [0; TOKEN_KEY_LIMIT],
                len: 0,
            },
        }
    }

    fn stop(&mut self) -> Option<TokenEntry<'a>> {
        self.block = self.postings.layout.blocks;
        self.remaining = 0;
        None
    }

    fn varint(&mut self) -> Option<usize> {
        usize::try_from(read_varint(self.body, &mut self.at)?).ok()
    }

    fn decode(&mut self) -> Option<TokenEntry<'a>> {
        let layout = self.postings.layout;
        if self.remaining == 0 {
            if self.block >= layout.blocks {
                return None;
            }
            let (body_offset, arena_offset) = self.postings.block(self.block);
            self.remaining = TOKEN_BLOCK_KEYS.min(layout.key_count - self.block * TOKEN_BLOCK_KEYS);
            self.block += 1;
            self.at = body_offset;
            self.list_at = arena_offset;
            self.first = true;
        }
        self.remaining -= 1;
        let shared = if std::mem::take(&mut self.first) {
            0
        } else {
            self.varint()?
        };
        let rest = self.varint()?;
        let len = shared.checked_add(rest)?;
        if shared > self.key.len as usize || len > TOKEN_KEY_LIMIT {
            return None;
        }
        let bytes = self.body.get(self.at..self.at + rest)?;
        self.key.bytes[shared..len].copy_from_slice(bytes);
        self.key.len = len as u8;
        self.at += rest;
        let mask = *self.body.get(self.at)?;
        self.at += 1;
        let universe = layout.universe;
        let mut lists = [None; 4];
        for field in TokenField::ALL {
            if mask & field.bit() == 0 {
                continue;
            }
            let descriptor = read_varint(self.body, &mut self.at)?;
            let value = u32::try_from(descriptor >> 2).ok()?;
            let (files, list_len) = match descriptor & 3 {
                TAG_SINGLE => (PostingList::Single(value), 0),
                TAG_BITMAP => {
                    let words = bitmap_bytes(universe);
                    let words_at = self
                        .arena
                        .get(self.list_at..self.list_at.checked_add(words)?)?;
                    (
                        PostingList::Bitmap {
                            words: words_at,
                            count: value,
                            universe,
                        },
                        words,
                    )
                }
                TAG_LIST => {
                    let len = self.varint()?;
                    let bytes = self
                        .arena
                        .get(self.list_at..self.list_at.checked_add(len)?)?;
                    (
                        PostingList::Varint {
                            bytes,
                            count: value,
                            universe,
                        },
                        len,
                    )
                }
                _ => return None,
            };
            if let PostingList::Single(v) = files
                && v >= universe
            {
                return None;
            }
            self.list_at += list_len;
            let counts_len = if field == TokenField::Content {
                self.varint()?
            } else {
                0
            };
            let counts = self
                .arena
                .get(self.list_at..self.list_at.checked_add(counts_len)?)?;
            self.list_at += counts_len;
            lists[field.index()] = Some(TokenList { files, counts });
        }
        Some(TokenEntry {
            key: self.key,
            lists,
        })
    }
}

impl<'a> Iterator for TokenEntries<'a> {
    type Item = TokenEntry<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        self.decode().or_else(|| self.stop())
    }
}

/// The keys of a prefix scan; see [`TokenPostings::prefixed`].
#[derive(Clone)]
pub struct TokenPrefixed<'a, 'f> {
    entries: TokenEntries<'a>,
    form: &'f [u8],
    scanned: u64,
    /// Whether a key of the range was returned, so no key below it is left.
    matched: bool,
}

impl TokenPrefixed<'_, '_> {
    /// The keys read so far: the first keys of the blocks the search compared and every key
    /// decoded from the start block on, those before and after the range included.
    pub fn scanned(&self) -> u64 {
        self.scanned
    }

    /// The most keys the next call of `next` reads: one once a key of the range was returned;
    /// before that the keys left in the block being read, or in the next block when none is,
    /// and the first key of the block after it.
    pub fn next_bound(&self) -> u64 {
        let e = &self.entries;
        let layout = e.postings.layout;
        let keys = |block: u32| TOKEN_BLOCK_KEYS.min(layout.key_count - block * TOKEN_BLOCK_KEYS);
        let (current, following) = if e.remaining > 0 {
            (e.remaining, e.block < layout.blocks)
        } else if e.block < layout.blocks {
            (keys(e.block), e.block + 1 < layout.blocks)
        } else {
            (0, false)
        };
        if self.matched {
            u64::from(current > 0 || following)
        } else {
            u64::from(current) + u64::from(following)
        }
    }
}

impl<'a> Iterator for TokenPrefixed<'a, '_> {
    type Item = TokenEntry<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let entry = self.entries.next()?;
            self.scanned += 1;
            match folded_prefix_order(entry.key.as_bytes(), self.form) {
                Ordering::Less => continue,
                Ordering::Greater => {
                    self.entries.stop();
                    return None;
                }
                Ordering::Equal => {
                    self.matched = true;
                    return Some(entry);
                }
            }
        }
    }
}

/// The keys of a lookup; see [`TokenPostings::lookup`].
#[derive(Clone)]
pub struct TokenMatches<'a, 'f> {
    keys: TokenPrefixed<'a, 'f>,
    field: TokenField,
    case: bool,
}

impl<'a> Iterator for TokenMatches<'a, '_> {
    type Item = TokenMatch<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let entry = self.keys.next()?;
            let key = entry.key.as_bytes();
            if self.case && !key.starts_with(self.keys.form) {
                continue;
            }
            if let Some(list) = entry.list(self.field) {
                return Some(TokenMatch {
                    key: entry.key,
                    list,
                });
            }
        }
    }
}

/// Exact sizes of an encoded section, from a measuring pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TokenSizes {
    pub key_count: u32,
    pub body_len: u64,
    pub arena_len: u64,
    pub posting_count: u64,
}

impl TokenSizes {
    /// Encoded section bytes; `None` when an offset does not fit `u32`.
    pub fn section_len(&self) -> Option<usize> {
        if self.body_len > u64::from(u32::MAX) || self.arena_len > u64::from(u32::MAX) {
            return None;
        }
        let blocks = self.key_count.div_ceil(TOKEN_BLOCK_KEYS) as usize;
        Some(
            align_up(HEADER + blocks * BLOCK_HEADER + self.body_len as usize)
                + self.arena_len as usize,
        )
    }
}

enum Output {
    Measure,
    Write {
        bytes: Vec<u8>,
        blocks_at: usize,
        body_at: usize,
        body_end: usize,
        arena_at: usize,
        mask_at: usize,
    },
}

/// Two-pass encoder: a measuring pass computes [`TokenSizes`]; a writing pass with the same
/// lists fills one allocation of exactly the measured length.
pub struct TokenEncoder {
    universe: u32,
    sizes: TokenSizes,
    previous: [u8; TOKEN_KEY_LIMIT],
    previous_len: usize,
    /// The fields pushed for the current key.
    mask: u8,
    out: Output,
}

impl TokenEncoder {
    pub fn measure(universe: u32) -> Self {
        Self {
            universe,
            sizes: TokenSizes::default(),
            previous: [0; TOKEN_KEY_LIMIT],
            previous_len: 0,
            mask: 0,
            out: Output::Measure,
        }
    }

    /// Allocates the section for lists whose measured sizes are `sizes`.
    pub fn write(universe: u32, sizes: TokenSizes) -> Result<Self> {
        let len = sizes
            .section_len()
            .context("token section offsets exceed u32")?;
        let mut bytes = vec![0u8; len];
        for (at, value) in [
            (0, universe),
            (4, sizes.key_count),
            (8, TOKEN_BLOCK_KEYS),
            (12, TOKEN_KEY_LIMIT as u32),
            (16, sizes.body_len as u32),
            (20, sizes.arena_len as u32),
        ] {
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes[24..32].copy_from_slice(&sizes.posting_count.to_le_bytes());
        let body_at = HEADER + sizes.key_count.div_ceil(TOKEN_BLOCK_KEYS) as usize * BLOCK_HEADER;
        Ok(Self {
            out: Output::Write {
                blocks_at: HEADER,
                body_at,
                body_end: body_at + sizes.body_len as usize,
                arena_at: align_up(body_at + sizes.body_len as usize),
                mask_at: 0,
                bytes,
            },
            ..Self::measure(universe)
        })
    }

    pub fn sizes(&self) -> TokenSizes {
        self.sizes
    }

    fn body(&mut self, data: &[u8]) {
        self.sizes.body_len += data.len() as u64;
        if let Output::Write { bytes, body_at, .. } = &mut self.out {
            bytes[*body_at..*body_at + data.len()].copy_from_slice(data);
            *body_at += data.len();
        }
    }

    fn body_varint(&mut self, value: u64) {
        let mut buffer = [0u8; 10];
        let len = put_varint(&mut buffer, value);
        self.body(&buffer[..len]);
    }

    fn arena_varint(&mut self, value: u64) {
        let mut buffer = [0u8; 10];
        let len = put_varint(&mut buffer, value);
        self.sizes.arena_len += len as u64;
        if let Output::Write {
            bytes, arena_at, ..
        } = &mut self.out
        {
            bytes[*arena_at..*arena_at + len].copy_from_slice(&buffer[..len]);
            *arena_at += len;
        }
    }

    /// Appends the list of `field` for `key`: `postings` are `(file, count)` with strictly
    /// increasing files below the universe; counts are stored for content only and are at least
    /// 1 there. Keys are pushed in [`token_key_order`], the fields of one key in mask order.
    pub fn push<I>(&mut self, key: &[u8], field: TokenField, postings: I)
    where
        I: ExactSizeIterator<Item = (u32, u32)> + Clone,
    {
        let count = postings.len();
        assert!(count > 0, "empty token list");
        assert!(
            (1..=TOKEN_KEY_LIMIT).contains(&key.len()) && key.iter().all(|b| key_byte(*b)),
            "token key"
        );
        let previous = &self.previous[..self.previous_len];
        if self.sizes.key_count > 0 && key == previous {
            assert!(self.mask < field.bit(), "token field order");
        } else {
            assert!(
                self.sizes.key_count == 0 || token_key_order(previous, key) == Ordering::Less,
                "token key order"
            );
            let common = previous.iter().zip(key).take_while(|(a, b)| a == b).count();
            let shared = if self.sizes.key_count.is_multiple_of(TOKEN_BLOCK_KEYS) {
                if let Output::Write {
                    bytes, blocks_at, ..
                } = &mut self.out
                {
                    for value in [self.sizes.body_len as u32, self.sizes.arena_len as u32] {
                        bytes[*blocks_at..*blocks_at + 4].copy_from_slice(&value.to_le_bytes());
                        *blocks_at += 4;
                    }
                }
                0
            } else {
                self.body_varint(common as u64);
                common
            };
            self.body_varint((key.len() - shared) as u64);
            self.body(&key[shared..]);
            if let Output::Write {
                mask_at, body_at, ..
            } = &mut self.out
            {
                *mask_at = *body_at;
            }
            self.body(&[0]);
            self.previous[..key.len()].copy_from_slice(key);
            self.previous_len = key.len();
            self.sizes.key_count += 1;
            self.mask = 0;
        }
        self.mask |= field.bit();
        if let Output::Write { bytes, mask_at, .. } = &mut self.out {
            bytes[*mask_at] = self.mask;
        }
        self.sizes.posting_count += count as u64;
        let files = postings.clone().map(|(file, _)| file);
        if count == 1 {
            let ordinal = files.clone().next().expect("one ordinal");
            debug_assert!(ordinal < self.universe);
            self.body_varint((u64::from(ordinal) << 2) | TAG_SINGLE);
        } else {
            let mut list_len = 0usize;
            let mut prior: Option<u32> = None;
            for v in files.clone() {
                debug_assert!(v < self.universe && prior.is_none_or(|p| p < v));
                list_len += varint_len(u64::from(prior.map_or(v, |p| v - p - 1)));
                prior = Some(v);
            }
            let words = bitmap_bytes(self.universe);
            if words < list_len {
                self.body_varint(((count as u64) << 2) | TAG_BITMAP);
                if let Output::Write {
                    bytes, arena_at, ..
                } = &mut self.out
                {
                    for v in files {
                        bytes[*arena_at + v as usize / 8] |= 1 << (v % 8);
                    }
                    *arena_at += words;
                }
                self.sizes.arena_len += words as u64;
            } else {
                self.body_varint(((count as u64) << 2) | TAG_LIST);
                self.body_varint(list_len as u64);
                let mut prior: Option<u32> = None;
                for v in files {
                    self.arena_varint(u64::from(prior.map_or(v, |p| v - p - 1)));
                    prior = Some(v);
                }
            }
        }
        if field == TokenField::Content {
            let counts_len: usize = postings
                .clone()
                .map(|(_, c)| {
                    debug_assert!(c >= 1);
                    varint_len(u64::from(c))
                })
                .sum();
            self.body_varint(counts_len as u64);
            for (_, c) in postings {
                self.arena_varint(u64::from(c));
            }
        }
    }

    /// The written section. Panics when the writing pass did not reproduce the measured sizes.
    pub fn finish(self, measured: TokenSizes) -> Vec<u8> {
        assert_eq!(self.sizes, measured, "token passes disagree");
        match self.out {
            Output::Write {
                bytes,
                body_at,
                body_end,
                arena_at,
                ..
            } => {
                assert!(
                    body_at == body_end && arena_at == bytes.len(),
                    "token section filled"
                );
                bytes
            }
            Output::Measure => panic!("measuring encoder has no output"),
        }
    }
}

fn put_varint(buffer: &mut [u8; 10], mut value: u64) -> usize {
    let mut len = 0;
    while value >= 0x80 {
        buffer[len] = value as u8 | 0x80;
        len += 1;
        value >>= 7;
    }
    buffer[len] = value as u8;
    len + 1
}

/// Encodes the lists `push_all` pushes, calling it once to measure and once to write.
pub fn encode_tokens(universe: u32, push_all: impl Fn(&mut TokenEncoder)) -> Result<Vec<u8>> {
    let mut measure = TokenEncoder::measure(universe);
    push_all(&mut measure);
    let sizes = measure.sizes();
    let mut write = TokenEncoder::write(universe, sizes)?;
    push_all(&mut write);
    Ok(write.finish(sizes))
}
