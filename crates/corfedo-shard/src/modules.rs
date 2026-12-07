//! The module index of a build: section 12 of its partition 0, an inverted index of its modules'
//! analyzed evidence terms in four fields, with each module's path, ranking attributes and field
//! norms, and the repository's name and name terms.
//!
//! ```text
//! offset 0   module_count        u32
//! offset 4   term_count          u32
//! offset 8   entry_count         u32   lists over all terms and fields
//! offset 12  name_len            u32   1..=256
//! offset 16  leaf_terms          u32
//! offset 20  organization_terms  u32
//! offset 24  name_terms_len      u32
//! offset 28  paths_len           u32
//! offset 32  body_len            u32
//! offset 36  arena_len           u32
//! offset 40  key_bytes           u32   the terms' bytes
//! offset 44  posting_bytes       u32   the postings' bytes: the arena and the inline postings
//! offset 48  field_tokens        4 × u64   per field, the sum of its frequencies
//! offset 80  name                the repository name, UTF-8 without control characters
//!            name terms          per term a varint length and its bytes: the terms of the name's
//!                                last segment (its leaf), then those of the segment before it
//!                                (its organization), each list strictly ascending
//!            records             module_count × { path_end u32, quality_millis u16,
//!                                category u8, norms [u8; 4] }
//!            paths               the modules' paths, strictly ascending
//!            term index          ceil(term_count / 16) × { body_offset u32, arena_offset u32 },
//!                                the body and the arena
//! ```
//!
//! A module is a directory, `.` for the root; its number is its position in path order. The
//! term index holds the terms in strictly ascending byte order. The body holds per term a varint
//! `shared` (absent for a block's first term), a varint `rest_len`, the rest of the term, a
//! field mask byte and, per field of the mask, a varint count of the modules whose field holds
//! the term, then either the one posting (count 1) or a varint byte length of the list in the
//! arena. A posting is a module number with the term's frequency in the field: a varint
//! `(delta << 1) | (frequency > 1)` followed by a varint `frequency − 2` when the flag is set,
//! or, in the concepts field, whose frequencies are 1, a varint `delta`. A list's first delta is
//! its first module, the others `module − previous − 1`. A module's field norm is
//! [`field_norm_id`] of the field's length, the sum of its frequencies.
//!
//! Merged module segments use the same term index over their own module numbers
//! ([`ModuleTerms`], [`ModuleTermEncoder`]). Readers bound every offset and varint by the
//! section; a malformed entry ends a scan. Admission validation ([`ModuleIndex::validate`])
//! checks every invariant.
use crate::{
    MAX_METADATA_BYTES,
    layout::{u16_at, u32_at, u64_at},
    presence::{read_varint, strict_varint, varint_len},
};
use anyhow::{Context, Result, ensure};
use std::{
    cmp::Ordering,
    collections::HashMap,
    sync::atomic::{self, AtomicUsize},
};

/// Evidence fields of a module.
pub const MODULE_FIELDS: usize = 4;
/// Terms per block of a term index.
pub const MODULE_BLOCK_KEYS: u32 = 16;
/// The longest term.
pub const MODULE_TERM_LIMIT: usize = 255;
/// UTF-8 bytes of a repository name, at most.
pub const MODULE_NAME_LIMIT: usize = 256;
/// Name terms of a module index, at most: the analyzed terms of the name's last two segments,
/// at least one byte of the name each.
pub const MODULE_NAME_TERMS: u32 = MODULE_NAME_LIMIT as u32;
/// Encoded bytes of a module index's name terms, at most: lowercasing and ASCII folding at most
/// double a name's bytes, and each term takes a length byte.
pub const MODULE_NAME_TERM_BYTES: usize = 4 * MODULE_NAME_LIMIT;
/// Bytes of a module index besides its terms and postings that its build's share covers: a
/// merged segment's owner and its entry for the build. A build's share covers what it takes in
/// any merged segment ([`ModuleLayout::share_bytes`]).
pub const MODULE_SEGMENT_FIXED_BYTES: u64 = 256;
/// Modules whose field lengths admission sums at once: 16 bytes each, within the content budget
/// of a shard load's admission (`SHARD_LOAD_BYTES`), which it uses after the token postings'
/// check.
const NORM_CHECK_MODULES: usize = 50_000;
const _: () = assert!(
    (NORM_CHECK_MODULES * 16) as u64
        <= crate::budget::MAX_FILES as u64 * std::mem::size_of::<Option<u32>>() as u64
);
const HEADER: usize = 80;
const RECORD: usize = 11;
const BLOCK_HEADER: usize = 8;
/// What a merged list adds per entry of a build beyond the build's postings: the entry's count
/// and byte length (five bytes each) and its first delta, which grows to five bytes.
const MERGED_ENTRY_BYTES: u64 = 14;
/// What a merged term adds beyond its bytes: `shared` and `rest_len` (two bytes each) and the
/// field mask.
const MERGED_TERM_BYTES: u64 = 5;

/// An evidence field of a module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ModuleField {
    /// Repository name, module path and file names.
    Surface,
    /// Each concept term once.
    Concepts,
    /// Analyzed declared-name terms with their counts.
    Identifiers,
    /// Imports and import terms.
    Imports,
}

impl ModuleField {
    pub const ALL: [Self; MODULE_FIELDS] = [
        Self::Surface,
        Self::Concepts,
        Self::Identifiers,
        Self::Imports,
    ];

    pub fn index(self) -> usize {
        self as usize
    }

    fn bit(self) -> u8 {
        1 << self.index()
    }

    /// Whether postings of the field carry frequencies; the concepts field's are 1.
    fn frequencies(self) -> bool {
        self != Self::Concepts
    }
}

/// The module categories ranking distinguishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleCategory {
    Source,
    Tests,
    Other,
}

impl ModuleCategory {
    fn code(self) -> u8 {
        self as u8
    }

    fn from_code(code: u8) -> Option<Self> {
        [Self::Source, Self::Tests, Self::Other]
            .into_iter()
            .find(|c| c.code() == code)
    }
}

/// Field lengths by norm id, as Lucene's `SmallFloat` encodes them: exact up to 40, then
/// four significant bits.
#[rustfmt::skip]
const FIELD_NORMS: [u32; 256] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 42, 44, 46, 48, 50, 52, 54, 56, 60,
    64, 68, 72, 76, 80, 84, 88, 96, 104, 112, 120, 128, 136, 144, 152, 168, 184, 200, 216, 232,
    248, 264, 280, 312, 344, 376, 408, 440, 472, 504, 536, 600, 664, 728, 792, 856, 920, 984,
    1_048, 1_176, 1_304, 1_432, 1_560, 1_688, 1_816, 1_944, 2_072, 2_328, 2_584, 2_840, 3_096,
    3_352, 3_608, 3_864, 4_120, 4_632, 5_144, 5_656, 6_168, 6_680, 7_192, 7_704, 8_216, 9_240,
    10_264, 11_288, 12_312, 13_336, 14_360, 15_384, 16_408, 18_456, 20_504, 22_552, 24_600, 26_648,
    28_696, 30_744, 32_792, 36_888, 40_984, 45_080, 49_176, 53_272, 57_368, 61_464, 65_560, 73_752,
    81_944, 90_136, 98_328, 106_520, 114_712, 122_904, 131_096, 147_480, 163_864, 180_248, 196_632,
    213_016, 229_400, 245_784, 262_168, 294_936, 327_704, 360_472, 393_240, 426_008, 458_776,
    491_544, 524_312, 589_848, 655_384, 720_920, 786_456, 851_992, 917_528, 983_064, 1_048_600,
    1_179_672, 1_310_744, 1_441_816, 1_572_888, 1_703_960, 1_835_032, 1_966_104, 2_097_176,
    2_359_320, 2_621_464, 2_883_608, 3_145_752, 3_407_896, 3_670_040, 3_932_184, 4_194_328,
    4_718_616, 5_242_904, 5_767_192, 6_291_480, 6_815_768, 7_340_056, 7_864_344, 8_388_632,
    9_437_208, 10_485_784, 11_534_360, 12_582_936, 13_631_512, 14_680_088, 15_728_664, 16_777_240,
    18_874_392, 20_971_544, 23_068_696, 25_165_848, 27_263_000, 29_360_152, 31_457_304, 33_554_456,
    37_748_760, 41_943_064, 46_137_368, 50_331_672, 54_525_976, 58_720_280, 62_914_584, 67_108_888,
    75_497_496, 83_886_104, 92_274_712, 100_663_320, 109_051_928, 117_440_536, 125_829_144,
    134_217_752, 150_994_968, 167_772_184, 184_549_400, 201_326_616, 218_103_832, 234_881_048,
    251_658_264, 268_435_480, 301_989_912, 335_544_344, 369_098_776, 402_653_208, 436_207_640,
    469_762_072, 503_316_504, 536_870_936, 603_979_800, 671_088_664, 738_197_528, 805_306_392,
    872_415_256, 939_524_120, 1_006_632_984, 1_073_741_848, 1_207_959_576, 1_342_177_304,
    1_476_395_032, 1_610_612_760, 1_744_830_488, 1_879_048_216, 2_013_265_944,
];

/// The norm id of a field of `length` tokens: the greatest id whose length does not exceed it.
pub fn field_norm_id(length: u32) -> u8 {
    (FIELD_NORMS.partition_point(|n| *n <= length) - 1) as u8
}

/// The field length a norm id stands for.
pub fn field_norm(id: u8) -> u32 {
    FIELD_NORMS[id as usize]
}

/// The postings of one field of a term, modules ascending with their frequencies.
#[derive(Debug, Clone, Copy)]
pub enum ModuleList<'a> {
    Inline {
        module: u32,
        frequency: u32,
    },
    Encoded {
        count: u32,
        bytes: &'a [u8],
        frequencies: bool,
    },
}

impl<'a> ModuleList<'a> {
    /// The modules of the list.
    pub fn count(self) -> u32 {
        match self {
            Self::Inline { .. } => 1,
            Self::Encoded { count, .. } => count,
        }
    }

    /// Bytes of the list's postings.
    pub fn byte_len(self) -> usize {
        match self {
            Self::Inline { .. } => 0,
            Self::Encoded { bytes, .. } => bytes.len(),
        }
    }

    pub fn postings(self) -> ModulePostings<'a> {
        match self {
            Self::Inline { module, frequency } => ModulePostings {
                bytes: &[],
                at: 0,
                remaining: 1,
                previous: None,
                frequencies: true,
                inline: Some((module, frequency)),
            },
            Self::Encoded {
                count,
                bytes,
                frequencies,
            } => ModulePostings {
                bytes,
                at: 0,
                remaining: count,
                previous: None,
                frequencies,
                inline: None,
            },
        }
    }
}

/// The `(module, frequency)` postings of a list, ascending; a malformed list ends early.
#[derive(Debug, Clone)]
pub struct ModulePostings<'a> {
    bytes: &'a [u8],
    at: usize,
    remaining: u32,
    previous: Option<u32>,
    frequencies: bool,
    inline: Option<(u32, u32)>,
}

impl Iterator for ModulePostings<'_> {
    type Item = (u32, u32);

    #[inline]
    fn next(&mut self) -> Option<(u32, u32)> {
        if self.remaining == 0 {
            return None;
        }
        self.remaining -= 1;
        if let Some(posting) = self.inline.take() {
            return Some(posting);
        }
        let Some((delta, frequency)) = read_posting(self.bytes, &mut self.at, self.frequencies)
        else {
            self.remaining = 0;
            return None;
        };
        let module = match self.previous {
            None => delta,
            Some(previous) => match previous.checked_add(delta).and_then(|m| m.checked_add(1)) {
                Some(module) => module,
                None => {
                    self.remaining = 0;
                    return None;
                }
            },
        };
        self.previous = Some(module);
        Some((module, frequency))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(self.remaining as usize))
    }
}

/// A posting's delta and frequency, bounded by `bytes`.
#[inline]
fn read_posting(bytes: &[u8], at: &mut usize, frequencies: bool) -> Option<(u32, u32)> {
    let value = read_varint(bytes, at)?;
    if !frequencies {
        return Some((u32::try_from(value).ok()?, 1));
    }
    let delta = u32::try_from(value >> 1).ok()?;
    let frequency = if value & 1 == 0 {
        1
    } else {
        u32::try_from(read_varint(bytes, at)?.checked_add(2)?).ok()?
    };
    Some((delta, frequency))
}

/// The lists of one term, by field.
#[derive(Debug, Clone, Copy, Default)]
pub struct ModuleEntry<'a> {
    pub lists: [Option<ModuleList<'a>>; MODULE_FIELDS],
}

/// A term index: terms in byte order, each with its lists over `universe` modules.
#[derive(Debug, Clone, Copy)]
pub struct ModuleTerms<'a> {
    universe: u32,
    term_count: u32,
    blocks: &'a [u8],
    body: &'a [u8],
    arena: &'a [u8],
}

impl<'a> ModuleTerms<'a> {
    /// A term index of `term_count` terms over `universe` modules: its block table, body and
    /// arena.
    pub fn new(
        universe: u32,
        term_count: u32,
        blocks: &'a [u8],
        body: &'a [u8],
        arena: &'a [u8],
    ) -> Self {
        Self {
            universe,
            term_count,
            blocks,
            body,
            arena,
        }
    }

    pub fn universe(self) -> u32 {
        self.universe
    }

    pub fn term_count(self) -> u32 {
        self.term_count
    }

    /// The blocks of [`MODULE_BLOCK_KEYS`] terms.
    pub fn block_count(self) -> u32 {
        self.term_count.div_ceil(MODULE_BLOCK_KEYS)
    }

    /// Work units of one [`Self::lookup`]: the block search's comparisons and a block's terms.
    pub fn lookup_cost(self) -> u64 {
        1 + u64::from(self.block_count().max(1).ilog2()) + u64::from(MODULE_BLOCK_KEYS)
    }

    /// The body and arena offsets of `block`.
    fn block(self, block: u32) -> Option<(usize, usize)> {
        let at = block as usize * BLOCK_HEADER;
        let header = self.blocks.get(at..at + BLOCK_HEADER)?;
        Some((u32_at(header, 0) as usize, u32_at(header, 4) as usize))
    }

    /// The first term of `block`, none when out of bounds.
    pub fn first_key(self, block: u32) -> Option<&'a [u8]> {
        let (mut at, _) = self.block(block)?;
        let len = usize::try_from(read_varint(self.body, &mut at)?).ok()?;
        self.body.get(at..at.checked_add(len)?)
    }

    /// The lists of `term`, or none when the index does not hold it.
    pub fn lookup(self, term: &[u8]) -> Option<ModuleEntry<'a>> {
        let blocks = self.block_count();
        let (mut low, mut high) = (0, blocks);
        while low < high {
            let mid = low + (high - low) / 2;
            if self.first_key(mid)? <= term {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        if low == 0 {
            return None;
        }
        let mut entries = ModuleEntries::new(self, low - 1);
        for _ in 0..MODULE_BLOCK_KEYS {
            let (key, entry) = entries.next()?;
            match key.cmp(term) {
                Ordering::Less => {}
                Ordering::Equal => return Some(entry),
                Ordering::Greater => return None,
            }
        }
        None
    }

    /// Every term with its lists, in term order.
    pub fn entries(self) -> ModuleEntries<'a> {
        ModuleEntries::new(self, 0)
    }

    /// Every term with its lists from the block that holds the terms from `term` on: its
    /// first terms may precede `term`.
    pub fn entries_from(self, term: &[u8]) -> ModuleEntries<'a> {
        let (mut low, mut high) = (0, self.block_count());
        while low < high {
            let mid = low + (high - low) / 2;
            match self.first_key(mid) {
                Some(key) if key <= term => low = mid + 1,
                _ => high = mid,
            }
        }
        ModuleEntries::new(self, low.saturating_sub(1))
    }

    /// Checks every invariant of the term index: block offsets, varints, terms of 1 to
    /// [`MODULE_TERM_LIMIT`] UTF-8 bytes in strictly ascending order with maximal shared
    /// prefixes, field masks, list counts and lengths, modules strictly ascending below the
    /// universe, frequencies and the exact tiling of body and arena. Returns its totals.
    pub fn validate(self) -> Result<ModuleTermSizes> {
        self.validate_postings(|_, _, _| {})
    }

    /// [`Self::validate`], calling `each` with every posting's module, field and frequency as
    /// it is checked.
    fn validate_postings(
        self,
        mut each: impl FnMut(u32, ModuleField, u32),
    ) -> Result<ModuleTermSizes> {
        ensure!(
            self.blocks.len() == self.block_count() as usize * BLOCK_HEADER,
            "module block table"
        );
        let (body, arena) = (self.body, self.arena);
        let (mut at, mut arena_at) = (0usize, 0usize);
        let mut sizes = ModuleTermSizes::default();
        let mut previous: Vec<u8> = Vec::with_capacity(MODULE_TERM_LIMIT);
        let mut key: Vec<u8> = Vec::with_capacity(MODULE_TERM_LIMIT);
        for block in 0..self.block_count() {
            let (body_offset, arena_offset) = self.block(block).context("module block bounds")?;
            ensure!(
                body_offset == at && arena_offset == arena_at,
                "module block offsets"
            );
            let keys = MODULE_BLOCK_KEYS.min(self.term_count - block * MODULE_BLOCK_KEYS);
            for i in 0..keys {
                let limit = MODULE_TERM_LIMIT as u64;
                let shared = if i == 0 {
                    0
                } else {
                    strict_varint(body, &mut at, limit)? as usize
                };
                let rest = strict_varint(body, &mut at, limit)? as usize;
                let len = shared + rest;
                ensure!(
                    (1..=MODULE_TERM_LIMIT).contains(&len) && shared <= previous.len(),
                    "module term length"
                );
                key.clear();
                key.extend_from_slice(&previous[..shared]);
                key.extend_from_slice(body.get(at..at + rest).context("module term bounds")?);
                at += rest;
                ensure!(std::str::from_utf8(&key).is_ok(), "module term UTF-8");
                ensure!(
                    (block == 0 && i == 0) || previous.as_slice() < key.as_slice(),
                    "module term order"
                );
                ensure!(
                    i == 0 || shared == common_prefix(&previous, &key),
                    "module term shared prefix"
                );
                std::mem::swap(&mut previous, &mut key);
                sizes.terms += 1;
                sizes.key_bytes += len as u64;
                let mask = *body.get(at).context("module mask bounds")?;
                at += 1;
                ensure!(mask != 0 && mask & !0xf == 0, "module field mask");
                for field in ModuleField::ALL {
                    if mask & field.bit() == 0 {
                        continue;
                    }
                    sizes.entries += 1;
                    let count = strict_varint(body, &mut at, u64::from(self.universe))?;
                    ensure!(count >= 1, "module list count");
                    let (bytes, start) = if count == 1 {
                        (body, at)
                    } else {
                        let len = strict_varint(body, &mut at, u64::from(u32::MAX))? as usize;
                        let list = arena
                            .get(arena_at..arena_at + len)
                            .context("module list bounds")?;
                        arena_at += len;
                        (list, 0)
                    };
                    let mut p = start;
                    let mut module: Option<u32> = None;
                    for _ in 0..count {
                        let value = strict_varint(bytes, &mut p, (u64::from(u32::MAX) << 1) | 1)?;
                        let (delta, frequency) = if field.frequencies() {
                            let frequency = if value & 1 == 0 {
                                1
                            } else {
                                strict_varint(bytes, &mut p, u64::from(u32::MAX) - 2)? + 2
                            };
                            (value >> 1, frequency)
                        } else {
                            (value, 1)
                        };
                        let next = match module {
                            None => delta,
                            Some(m) => u64::from(m) + delta + 1,
                        };
                        ensure!(next < u64::from(self.universe), "module posting bounds");
                        module = Some(next as u32);
                        sizes.field_tokens[field.index()] += frequency;
                        each(next as u32, field, frequency as u32);
                    }
                    if count == 1 {
                        sizes.posting_bytes += (p - at) as u64;
                        at = p;
                    } else {
                        ensure!(p == bytes.len(), "module list length");
                        sizes.posting_bytes += bytes.len() as u64;
                    }
                }
            }
        }
        ensure!(
            at == body.len() && arena_at == arena.len(),
            "module body/arena tiling"
        );
        ensure!(sizes.terms == self.term_count, "module term count");
        sizes.body = body.len() as u64;
        sizes.arena = arena.len() as u64;
        Ok(sizes)
    }
}

fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

/// Every term of a term index from a block on, in term order. Decoding stops at the first entry
/// out of bounds.
pub struct ModuleEntries<'a> {
    terms: ModuleTerms<'a>,
    block: u32,
    /// Terms read in the current block.
    read: u32,
    at: usize,
    arena_at: usize,
    key: Vec<u8>,
    done: bool,
}

impl<'a> ModuleEntries<'a> {
    fn new(terms: ModuleTerms<'a>, block: u32) -> Self {
        let mut entries = Self {
            terms,
            block,
            read: 0,
            at: 0,
            arena_at: 0,
            key: Vec::with_capacity(MODULE_TERM_LIMIT),
            done: false,
        };
        entries.start_block();
        entries
    }

    fn start_block(&mut self) {
        match self
            .terms
            .block(self.block)
            .filter(|_| self.block < self.terms.block_count())
        {
            Some((at, arena_at)) => {
                self.at = at;
                self.arena_at = arena_at;
                self.read = 0;
            }
            None => self.done = true,
        }
    }

    /// The next term and its lists; the term borrows the scan.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Option<(&[u8], ModuleEntry<'a>)> {
        if self.done {
            return None;
        }
        if self.read == MODULE_BLOCK_KEYS {
            self.block += 1;
            self.start_block();
            if self.done {
                return None;
            }
        }
        let index = self.block * MODULE_BLOCK_KEYS + self.read;
        if index >= self.terms.term_count {
            self.done = true;
            return None;
        }
        let entry = self.decode();
        if entry.is_none() {
            self.done = true;
        }
        self.read += 1;
        Some((&self.key, entry?))
    }

    fn decode(&mut self) -> Option<ModuleEntry<'a>> {
        let ModuleTerms { body, arena, .. } = self.terms;
        let at = &mut self.at;
        if self.read == 0 {
            let len = usize::try_from(read_varint(body, at)?).ok()?;
            self.key.clear();
            self.key
                .extend_from_slice(body.get(*at..at.checked_add(len)?)?);
            *at += len;
        } else {
            let shared = usize::try_from(read_varint(body, at)?).ok()?;
            let rest = usize::try_from(read_varint(body, at)?).ok()?;
            if shared > self.key.len() {
                return None;
            }
            self.key.truncate(shared);
            self.key
                .extend_from_slice(body.get(*at..at.checked_add(rest)?)?);
            *at += rest;
        }
        let mask = *body.get(*at)?;
        *at += 1;
        let mut entry = ModuleEntry::default();
        for field in ModuleField::ALL {
            if mask & field.bit() == 0 {
                continue;
            }
            let count = u32::try_from(read_varint(body, at)?).ok()?;
            entry.lists[field.index()] = Some(if count == 1 {
                let (module, frequency) = read_posting(body, at, field.frequencies())?;
                ModuleList::Inline { module, frequency }
            } else {
                let len = usize::try_from(read_varint(body, at)?).ok()?;
                let bytes = arena.get(self.arena_at..self.arena_at.checked_add(len)?)?;
                self.arena_at += len;
                ModuleList::Encoded {
                    count,
                    bytes,
                    frequencies: field.frequencies(),
                }
            });
        }
        Some(entry)
    }
}

/// Sizes and totals of a term index.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModuleTermSizes {
    pub terms: u32,
    /// Lists over all terms and fields.
    pub entries: u32,
    pub body: u64,
    pub arena: u64,
    /// The terms' bytes.
    pub key_bytes: u64,
    /// The postings' bytes: the arena and the inline postings.
    pub posting_bytes: u64,
    /// Per field, the sum of its frequencies.
    pub field_tokens: [u64; MODULE_FIELDS],
}

impl ModuleTermSizes {
    /// Bytes of the block table.
    pub fn block_bytes(&self) -> u64 {
        u64::from(self.terms.div_ceil(MODULE_BLOCK_KEYS)) * BLOCK_HEADER as u64
    }
}

/// Where an encoder's bytes go: counted only, appended to an owned buffer, or written into a
/// slice of exactly their length.
enum Out<'a> {
    Count,
    Owned(Vec<u8>),
    Slice(&'a mut [u8], usize),
}

impl Out<'_> {
    fn put(&mut self, bytes: &[u8]) {
        match self {
            Self::Count => {}
            Self::Owned(out) => out.extend_from_slice(bytes),
            Self::Slice(out, at) => {
                out[*at..*at + bytes.len()].copy_from_slice(bytes);
                *at += bytes.len();
            }
        }
    }

    fn varint(&mut self, value: u64) {
        let mut bytes = [0u8; 10];
        let mut len = 0;
        let mut value = value;
        while value >= 0x80 {
            bytes[len] = value as u8 | 0x80;
            value >>= 7;
            len += 1;
        }
        bytes[len] = value as u8;
        self.put(&bytes[..=len]);
    }

    fn written(&self) -> usize {
        match self {
            Self::Count => 0,
            Self::Owned(out) => out.len(),
            Self::Slice(_, at) => *at,
        }
    }
}

/// What a part of a term index, a run of consecutive terms measured on its own, measures: its
/// sizes without its terms' keys, whose encoding depends on where the part starts, and what
/// [`plan_module_parts`] needs to place it. A part's buffers are allocated with it, so measuring
/// allocates nothing.
pub struct ModuleTermPart {
    /// The part's sizes; `body` leaves out the keys.
    sizes: ModuleTermSizes,
    first: Vec<u8>,
    last: Vec<u8>,
    /// Per class `k % 16` of the part's `k`th term after its first, the bytes of those terms'
    /// keys as a block's first term and as a later term of a block.
    full: [u64; MODULE_BLOCK_KEYS as usize],
    shared: [u64; MODULE_BLOCK_KEYS as usize],
}

impl Default for ModuleTermPart {
    fn default() -> Self {
        Self {
            sizes: ModuleTermSizes::default(),
            first: Vec::with_capacity(MODULE_TERM_LIMIT),
            last: Vec::with_capacity(MODULE_TERM_LIMIT),
            full: [0; MODULE_BLOCK_KEYS as usize],
            shared: [0; MODULE_BLOCK_KEYS as usize],
        }
    }
}

/// Heap bytes of a [`ModuleTermPart`] besides the part itself.
pub const MODULE_TERM_PART_BYTES: u64 = 2 * MODULE_TERM_LIMIT as u64;

/// Where a part of a term index starts: its first term's number and its body and arena offsets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModuleTermStart {
    terms: u32,
    body: u64,
    arena: u64,
    /// The part before it with terms, whose last term precedes its first.
    previous: Option<usize>,
}

fn full_key_len(term: &[u8]) -> u64 {
    (varint_len(term.len() as u64) + term.len()) as u64
}

fn shared_key_len(previous: &[u8], term: &[u8]) -> u64 {
    let shared = common_prefix(previous, term);
    (varint_len(shared as u64) + varint_len((term.len() - shared) as u64) + term.len() - shared)
        as u64
}

/// Places `parts`, measured in term order, one after the other in one term index: fills
/// `starts` with each part's start and returns the index's sizes. Fails when the parts' terms
/// are not ascending across parts.
pub fn plan_module_parts(
    parts: &[ModuleTermPart],
    starts: &mut Vec<ModuleTermStart>,
) -> Result<ModuleTermSizes> {
    starts.clear();
    let mut total = ModuleTermSizes::default();
    let mut previous: Option<usize> = None;
    for (i, part) in parts.iter().enumerate() {
        starts.push(ModuleTermStart {
            terms: total.terms,
            body: total.body,
            arena: total.arena,
            previous,
        });
        if part.sizes.terms == 0 {
            continue;
        }
        let align = total.terms % MODULE_BLOCK_KEYS;
        let mut keys = match previous {
            Some(p) if align != 0 => {
                ensure!(parts[p].last < part.first, "module term order");
                shared_key_len(&parts[p].last, &part.first)
            }
            p => {
                ensure!(
                    p.is_none_or(|p| parts[p].last < part.first),
                    "module term order"
                );
                full_key_len(&part.first)
            }
        };
        // The part's kth term starts a block when (align + k) % 16 == 0.
        let starting = ((MODULE_BLOCK_KEYS - align) % MODULE_BLOCK_KEYS) as usize;
        for class in 0..MODULE_BLOCK_KEYS as usize {
            keys += if class == starting {
                part.full[class]
            } else {
                part.shared[class]
            };
        }
        let s = &part.sizes;
        total.terms = total.terms.checked_add(s.terms).context("module terms")?;
        total.entries = total
            .entries
            .checked_add(s.entries)
            .context("module lists")?;
        total.body += s.body + keys;
        total.arena += s.arena;
        total.key_bytes += s.key_bytes;
        total.posting_bytes += s.posting_bytes;
        for (t, part) in total.field_tokens.iter_mut().zip(s.field_tokens) {
            *t += part;
        }
        previous = Some(i);
    }
    Ok(total)
}

/// Writes a term index of `sizes` whose parts [`plan_module_parts`] placed at `starts`: `write`
/// takes one encoder per part from its iterator, in order, each over its own slices of the
/// index's block table, body and arena, and pushes each part's terms in order, on any threads.
/// An encoder exists only from when it is taken until its part is finished. Returns the block
/// table, body and arena; fails when a part was not written or its encoder did not fill its
/// slices exactly.
pub fn write_module_parts(
    sizes: ModuleTermSizes,
    parts: &[ModuleTermPart],
    starts: &[ModuleTermStart],
    write: impl FnOnce(&mut (dyn Iterator<Item = ModuleTermEncoder<'_>> + Send)),
) -> Result<(Vec<u8>, Vec<u8>, Vec<u8>)> {
    ensure!(
        sizes.body <= u64::from(u32::MAX) && sizes.arena <= u64::from(u32::MAX),
        "module term index offsets exceed u32"
    );
    let mut blocks = vec![0u8; sizes.block_bytes() as usize];
    let mut body = vec![0u8; sizes.body as usize];
    let mut arena = vec![0u8; sizes.arena as usize];
    let filled = AtomicUsize::new(0);
    {
        let (mut b, mut d, mut a) = (&mut blocks[..], &mut body[..], &mut arena[..]);
        let filled = &filled;
        let mut encoders = starts.iter().enumerate().map(move |(i, start)| {
            let next = starts.get(i + 1).copied().unwrap_or(ModuleTermStart {
                terms: sizes.terms,
                body: sizes.body,
                arena: sizes.arena,
                previous: None,
            });
            let headers = (next.terms.div_ceil(MODULE_BLOCK_KEYS)
                - start.terms.div_ceil(MODULE_BLOCK_KEYS)) as usize
                * BLOCK_HEADER;
            let (own_b, rest_b) = std::mem::take(&mut b).split_at_mut(headers);
            let (own_d, rest_d) =
                std::mem::take(&mut d).split_at_mut((next.body - start.body) as usize);
            let (own_a, rest_a) =
                std::mem::take(&mut a).split_at_mut((next.arena - start.arena) as usize);
            (b, d, a) = (rest_b, rest_d, rest_a);
            let end = (own_b.len(), own_d.len(), own_a.len(), parts[i].sizes.terms);
            let mut encoder = ModuleTermEncoder {
                blocks: Out::Slice(own_b, 0),
                body: Out::Slice(own_d, 0),
                arena: Out::Slice(own_a, 0),
                sizes: ModuleTermSizes::default(),
                start: *start,
                previous: Vec::with_capacity(MODULE_TERM_LIMIT),
                part: Some(PartSlot::Write(end, filled)),
            };
            if let Some(p) = start.previous {
                encoder.previous.extend_from_slice(&parts[p].last);
            }
            encoder
        });
        write(&mut encoders);
    }
    ensure!(
        filled.into_inner() == starts.len(),
        "module term index parts"
    );
    Ok((blocks, body, arena))
}

/// What a part's encoder must have written when it ends: its block table, body and arena bytes
/// and its terms.
type Filled = (usize, usize, usize, u32);

/// A part encoder's role: measuring a part, or writing a part that counts itself in the parts
/// filled when it ends with exactly its slices written.
enum PartSlot<'a> {
    Measure(&'a mut ModuleTermPart),
    Write(Filled, &'a AtomicUsize),
}

/// Encoder of a term index or of a part of one. A measuring pass computes
/// [`ModuleTermSizes`]; a writing pass with the same terms fills buffers of exactly the
/// measured sizes. A part is measured with [`Self::measure_part`] and written by an encoder
/// [`write_module_parts`] provides.
pub struct ModuleTermEncoder<'a> {
    blocks: Out<'a>,
    body: Out<'a>,
    arena: Out<'a>,
    sizes: ModuleTermSizes,
    start: ModuleTermStart,
    previous: Vec<u8>,
    part: Option<PartSlot<'a>>,
}

impl<'a> ModuleTermEncoder<'a> {
    pub fn measure() -> Self {
        Self {
            blocks: Out::Count,
            body: Out::Count,
            arena: Out::Count,
            sizes: ModuleTermSizes::default(),
            start: ModuleTermStart::default(),
            previous: Vec::new(),
            part: None,
        }
    }

    /// A measuring pass of a part into `part`, which it resets.
    pub fn measure_part(part: &'a mut ModuleTermPart) -> Self {
        part.sizes = ModuleTermSizes::default();
        part.first.clear();
        part.last.clear();
        part.full = [0; MODULE_BLOCK_KEYS as usize];
        part.shared = [0; MODULE_BLOCK_KEYS as usize];
        Self {
            part: Some(PartSlot::Measure(part)),
            ..Self::measure()
        }
    }

    /// A writing pass of measured `sizes`; fails when its offsets exceed `u32`.
    pub fn write(sizes: ModuleTermSizes) -> Result<Self> {
        ensure!(
            sizes.body <= u64::from(u32::MAX) && sizes.arena <= u64::from(u32::MAX),
            "module term index offsets exceed u32"
        );
        Ok(Self {
            blocks: Out::Owned(Vec::with_capacity(sizes.block_bytes() as usize)),
            body: Out::Owned(Vec::with_capacity(sizes.body as usize)),
            arena: Out::Owned(Vec::with_capacity(sizes.arena as usize)),
            sizes: ModuleTermSizes::default(),
            start: ModuleTermStart::default(),
            previous: Vec::with_capacity(MODULE_TERM_LIMIT),
            part: None,
        })
    }

    pub fn sizes(&self) -> ModuleTermSizes {
        self.sizes
    }

    fn body(&mut self, bytes: &[u8]) {
        self.sizes.body += bytes.len() as u64;
        self.body.put(bytes);
    }

    fn body_varint(&mut self, value: u64) {
        self.sizes.body += varint_len(value) as u64;
        self.body.varint(value);
    }

    fn arena_varint(&mut self, value: u64) {
        self.sizes.arena += varint_len(value) as u64;
        self.arena.varint(value);
    }

    /// Adds the next term, greater than the one before, with its lists by field: postings
    /// `(module, frequency)` with modules strictly ascending and frequencies of at least 1, 1 in
    /// the concepts field. A term has at least one list.
    pub fn push(&mut self, term: &[u8], lists: [&[(u32, u32)]; MODULE_FIELDS]) -> Result<()> {
        ensure!(
            (1..=MODULE_TERM_LIMIT).contains(&term.len()) && std::str::from_utf8(term).is_ok(),
            "module term"
        );
        let has_previous = self.sizes.terms > 0 || self.start.previous.is_some();
        ensure!(
            !has_previous || self.previous.as_slice() < term,
            "module term order"
        );
        ensure!(lists.iter().any(|l| !l.is_empty()), "module term lists");
        let index = self.start.terms + self.sizes.terms;
        if let Some(PartSlot::Measure(part)) = &mut self.part {
            // A measured part's keys are sized by where it starts.
            let k = self.sizes.terms;
            if k == 0 {
                part.first.extend_from_slice(term);
            } else {
                let class = (k % MODULE_BLOCK_KEYS) as usize;
                part.full[class] += full_key_len(term);
                part.shared[class] += shared_key_len(&self.previous, term);
            }
        } else if index.is_multiple_of(MODULE_BLOCK_KEYS) {
            let body = (self.start.body + self.sizes.body) as u32;
            let arena = (self.start.arena + self.sizes.arena) as u32;
            self.blocks.put(&body.to_le_bytes());
            self.blocks.put(&arena.to_le_bytes());
            self.body_varint(term.len() as u64);
            self.body(term);
        } else {
            let shared = common_prefix(&self.previous, term);
            self.body_varint(shared as u64);
            self.body_varint((term.len() - shared) as u64);
            self.body(&term[shared..]);
        }
        self.previous.clear();
        self.previous.extend_from_slice(term);
        self.sizes.terms = self.sizes.terms.checked_add(1).context("module terms")?;
        self.sizes.key_bytes += term.len() as u64;
        let mask = ModuleField::ALL
            .iter()
            .filter(|f| !lists[f.index()].is_empty())
            .fold(0u8, |mask, f| mask | f.bit());
        self.body(&[mask]);
        for field in ModuleField::ALL {
            let list = lists[field.index()];
            if list.is_empty() {
                continue;
            }
            self.sizes.entries = self.sizes.entries.checked_add(1).context("module lists")?;
            self.body_varint(list.len() as u64);
            let mut previous: Option<u32> = None;
            let mut len = 0u64;
            for &(module, frequency) in list {
                ensure!(
                    previous.is_none_or(|p| p < module) && frequency >= 1,
                    "module postings"
                );
                ensure!(
                    field.frequencies() || frequency == 1,
                    "module concept frequency"
                );
                let delta = previous.map_or(module, |p| module - p - 1);
                previous = Some(module);
                self.sizes.field_tokens[field.index()] += u64::from(frequency);
                len += posting_len(field, delta, frequency);
            }
            self.sizes.posting_bytes += len;
            if list.len() > 1 {
                self.body_varint(len);
            }
            let mut previous: Option<u32> = None;
            for &(module, frequency) in list {
                let delta = previous.map_or(module, |p| module - p - 1);
                previous = Some(module);
                let (value, extra) = posting_values(field, delta, frequency);
                if list.len() == 1 {
                    self.body_varint(value);
                    if let Some(extra) = extra {
                        self.body_varint(extra);
                    }
                } else {
                    self.arena_varint(value);
                    if let Some(extra) = extra {
                        self.arena_varint(extra);
                    }
                }
            }
        }
        Ok(())
    }

    /// Ends a part: a measured part takes its sizes and last term; a written part reports what
    /// it filled to [`write_module_parts`].
    pub fn finish_part(mut self) {
        match self.part.take() {
            Some(PartSlot::Measure(part)) => {
                part.sizes = self.sizes;
                part.last.clear();
                part.last.extend_from_slice(&self.previous);
            }
            Some(PartSlot::Write(end, filled)) => {
                let written = (
                    self.blocks.written(),
                    self.body.written(),
                    self.arena.written(),
                    self.sizes.terms,
                );
                if written == end {
                    filled.fetch_add(1, atomic::Ordering::Relaxed);
                }
            }
            None => {}
        }
    }

    /// The block table, body and arena of a writing pass, which must have pushed the terms of
    /// its measuring pass.
    pub fn finish(self) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let take = |out: Out<'_>| match out {
            Out::Owned(out) => out,
            _ => unreachable!("a writing pass owns its buffers"),
        };
        debug_assert_eq!(self.blocks.written() as u64, self.sizes.block_bytes());
        (take(self.blocks), take(self.body), take(self.arena))
    }
}

/// The varints of a posting: the delta with its flag, and `frequency − 2` when set.
fn posting_values(field: ModuleField, delta: u32, frequency: u32) -> (u64, Option<u64>) {
    if !field.frequencies() {
        (u64::from(delta), None)
    } else if frequency == 1 {
        (u64::from(delta) << 1, None)
    } else {
        ((u64::from(delta) << 1) | 1, Some(u64::from(frequency - 2)))
    }
}

fn posting_len(field: ModuleField, delta: u32, frequency: u32) -> u64 {
    let (value, extra) = posting_values(field, delta, frequency);
    (varint_len(value) + extra.map_or(0, varint_len)) as u64
}

fn push_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// Section geometry read from the header and checked against the section's length, with the
/// repository name and name terms; constant work besides the name.
#[derive(Debug, Clone, Copy)]
pub struct ModuleLayout {
    module_count: u32,
    term_count: u32,
    entry_count: u32,
    name_len: usize,
    leaf_terms: u32,
    organization_terms: u32,
    name_terms_len: usize,
    paths_len: usize,
    body_len: usize,
    arena_len: usize,
    key_bytes: u32,
    posting_bytes: u32,
    field_tokens: [u64; MODULE_FIELDS],
}

impl ModuleLayout {
    /// Parses a module index section: its header, region lengths that tile the section, a
    /// repository name of 1 to 256 UTF-8 bytes without control characters and its name terms.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() >= HEADER && bytes.len() <= MAX_METADATA_BYTES,
            "module index length"
        );
        let field_tokens = std::array::from_fn(|i| u64_at(bytes, 48 + 8 * i));
        let layout = Self {
            module_count: u32_at(bytes, 0),
            term_count: u32_at(bytes, 4),
            entry_count: u32_at(bytes, 8),
            name_len: u32_at(bytes, 12) as usize,
            leaf_terms: u32_at(bytes, 16),
            organization_terms: u32_at(bytes, 20),
            name_terms_len: u32_at(bytes, 24) as usize,
            paths_len: u32_at(bytes, 28) as usize,
            body_len: u32_at(bytes, 32) as usize,
            arena_len: u32_at(bytes, 36) as usize,
            key_bytes: u32_at(bytes, 40),
            posting_bytes: u32_at(bytes, 44),
            field_tokens,
        };
        let records = layout.module_count as u64 * RECORD as u64;
        let blocks = u64::from(layout.term_count.div_ceil(MODULE_BLOCK_KEYS)) * BLOCK_HEADER as u64;
        let total = HEADER as u64
            + layout.name_len as u64
            + layout.name_terms_len as u64
            + records
            + layout.paths_len as u64
            + blocks
            + layout.body_len as u64
            + layout.arena_len as u64;
        ensure!(total == bytes.len() as u64, "module index regions");
        ensure!(
            (1..=MODULE_NAME_LIMIT).contains(&layout.name_len),
            "module repository name length"
        );
        ensure!(
            u64::from(layout.leaf_terms) + u64::from(layout.organization_terms)
                <= u64::from(MODULE_NAME_TERMS)
                && layout.name_terms_len <= MODULE_NAME_TERM_BYTES,
            "module name terms size"
        );
        let view = layout.view(bytes);
        let name = std::str::from_utf8(view.name_bytes()).context("module repository name")?;
        ensure!(
            !name.chars().any(char::is_control),
            "module repository name characters"
        );
        let mut terms = view.name_term_bytes();
        for count in [layout.leaf_terms, layout.organization_terms] {
            let mut previous: &[u8] = &[];
            for _ in 0..count {
                let term = next_name_term(&mut terms).context("module name term")?;
                ensure!(
                    std::str::from_utf8(term).is_ok() && previous < term,
                    "module name term order"
                );
                previous = term;
            }
        }
        ensure!(terms.is_empty(), "module name terms length");
        Ok(layout)
    }

    pub fn view(self, bytes: &[u8]) -> ModuleIndex<'_> {
        ModuleIndex {
            bytes,
            layout: self,
        }
    }

    pub fn module_count(&self) -> u32 {
        self.module_count
    }

    /// What the build's modules take in any merged segment, at most: per term its bytes and
    /// [`MERGED_TERM_BYTES`], per list [`MERGED_ENTRY_BYTES`], its postings, its share of the
    /// block table and [`MODULE_SEGMENT_FIXED_BYTES`]. A build's postings stay contiguous in a
    /// merged segment, so only a list's first delta and its framing change.
    pub fn share_bytes(&self) -> u64 {
        let terms = u64::from(self.term_count);
        MODULE_SEGMENT_FIXED_BYTES
            + u64::from(self.key_bytes)
            + MERGED_TERM_BYTES * terms
            + terms.div_ceil(u64::from(MODULE_BLOCK_KEYS)) * BLOCK_HEADER as u64
            + MERGED_ENTRY_BYTES * u64::from(self.entry_count)
            + u64::from(self.posting_bytes)
    }
}

fn next_name_term<'a>(bytes: &mut &'a [u8]) -> Option<&'a [u8]> {
    let mut at = 0;
    let len = usize::try_from(read_varint(bytes, &mut at)?).ok()?;
    if !(1..=MODULE_TERM_LIMIT).contains(&len) || at != varint_len(len as u64) {
        return None;
    }
    let term = bytes.get(at..at + len)?;
    *bytes = &bytes[at + len..];
    Some(term)
}

/// One module of a build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModuleRecord<'a> {
    pub path: &'a str,
    pub quality_millis: u16,
    pub category: ModuleCategory,
    /// Norm ids of the fields' lengths, in [`ModuleField::ALL`] order.
    pub norms: [u8; MODULE_FIELDS],
}

/// A build's module records without their paths: each module's quality, category and field
/// norms. Admission checked the records; a module beyond them panics.
#[derive(Debug, Clone, Copy)]
pub struct ModuleRecords<'a> {
    bytes: &'a [u8],
}

impl ModuleRecords<'_> {
    /// Module `module`'s quality and category.
    #[inline]
    pub fn attributes(self, module: u32) -> (u16, ModuleCategory) {
        let at = module as usize * RECORD;
        let r = &self.bytes[at..at + RECORD];
        (
            u16_at(r, 4),
            ModuleCategory::from_code(r[6]).expect("admitted module category"),
        )
    }

    /// The norm id of module `module`'s field `field`.
    #[inline]
    pub fn norm(self, module: u32, field: ModuleField) -> u8 {
        self.bytes[module as usize * RECORD + 7 + field.index()]
    }
}

/// A build's module index over its section's bytes.
#[derive(Debug, Clone, Copy)]
pub struct ModuleIndex<'a> {
    bytes: &'a [u8],
    layout: ModuleLayout,
}

impl<'a> ModuleIndex<'a> {
    pub fn layout(self) -> ModuleLayout {
        self.layout
    }

    fn name_bytes(self) -> &'a [u8] {
        &self.bytes[HEADER..HEADER + self.layout.name_len]
    }

    fn name_term_bytes(self) -> &'a [u8] {
        let at = HEADER + self.layout.name_len;
        &self.bytes[at..at + self.layout.name_terms_len]
    }

    fn records_at(self) -> usize {
        HEADER + self.layout.name_len + self.layout.name_terms_len
    }

    fn paths_at(self) -> usize {
        self.records_at() + self.layout.module_count as usize * RECORD
    }

    /// The repository's display name.
    pub fn repository_name(self) -> &'a str {
        // The layout's parse checked the name.
        std::str::from_utf8(self.name_bytes()).expect("checked repository name")
    }

    /// The distinct analyzed terms of the name's last segment, ascending.
    pub fn leaf_terms(self) -> impl Iterator<Item = &'a str> {
        self.name_terms().take(self.layout.leaf_terms as usize)
    }

    /// The distinct analyzed terms of the segment before the name's last, ascending.
    pub fn organization_terms(self) -> impl Iterator<Item = &'a str> {
        self.name_terms().skip(self.layout.leaf_terms as usize)
    }

    fn name_terms(self) -> impl Iterator<Item = &'a str> {
        let mut bytes = self.name_term_bytes();
        // The layout's parse checked the terms.
        std::iter::from_fn(move || {
            next_name_term(&mut bytes).map(|t| std::str::from_utf8(t).expect("checked name term"))
        })
    }

    pub fn module_count(self) -> u32 {
        self.layout.module_count
    }

    /// Per field, the sum of its frequencies over the build's modules.
    pub fn field_tokens(self) -> [u64; MODULE_FIELDS] {
        self.layout.field_tokens
    }

    /// Module `module`, below [`Self::module_count`]. Admission checked the records and paths;
    /// a module beyond them panics.
    pub fn module(self, module: u32) -> ModuleRecord<'a> {
        let at = self.records_at() + module as usize * RECORD;
        let r = &self.bytes[at..at + RECORD];
        let start = if module == 0 {
            0
        } else {
            u32_at(self.bytes, at - RECORD) as usize
        };
        let paths = &self.bytes[self.paths_at()..self.paths_at() + self.layout.paths_len];
        let path = std::str::from_utf8(&paths[start..u32_at(r, 0) as usize])
            .expect("admitted module path");
        ModuleRecord {
            path,
            quality_millis: u16_at(r, 4),
            category: ModuleCategory::from_code(r[6]).expect("admitted module category"),
            norms: [r[7], r[8], r[9], r[10]],
        }
    }

    /// The modules' records without their paths.
    #[inline]
    pub fn records(self) -> ModuleRecords<'a> {
        ModuleRecords {
            bytes: &self.bytes[self.records_at()..self.paths_at()],
        }
    }

    /// The norm ids of module `module`'s fields.
    #[inline]
    pub fn norms(self, module: u32) -> [u8; MODULE_FIELDS] {
        let at = self.records_at() + module as usize * RECORD + 7;
        let r = &self.bytes[at..at + MODULE_FIELDS];
        [r[0], r[1], r[2], r[3]]
    }

    /// The build's term index over its modules.
    pub fn terms(self) -> ModuleTerms<'a> {
        let blocks_at = self.paths_at() + self.layout.paths_len;
        let body_at =
            blocks_at + self.layout.term_count.div_ceil(MODULE_BLOCK_KEYS) as usize * BLOCK_HEADER;
        let arena_at = body_at + self.layout.body_len;
        ModuleTerms::new(
            self.layout.module_count,
            self.layout.term_count,
            &self.bytes[blocks_at..body_at],
            &self.bytes[body_at..arena_at],
            &self.bytes[arena_at..arena_at + self.layout.arena_len],
        )
    }

    /// Checks every invariant of the section besides those [`ModuleLayout::parse`] checks: the
    /// records (paths tiling the path bytes, strictly ascending, each `.` or a repository path;
    /// qualities of at most 1000; categories), the term index ([`ModuleTerms::validate`]) and
    /// its totals in the header, and each module's norms against its fields' lengths in the
    /// postings.
    pub fn validate(self) -> Result<()> {
        let layout = self.layout;
        let paths = &self.bytes[self.paths_at()..self.paths_at() + layout.paths_len];
        let mut start = 0usize;
        let mut previous: Option<&[u8]> = None;
        for module in 0..layout.module_count {
            let at = self.records_at() + module as usize * RECORD;
            let r = &self.bytes[at..at + RECORD];
            let end = u32_at(r, 0) as usize;
            ensure!(start < end && end <= paths.len(), "module path bounds");
            let path = &paths[start..end];
            let text = std::str::from_utf8(path).context("module path UTF-8")?;
            ensure!(
                text == "." || corfedo_model::RepositoryPath::check(text).is_ok(),
                "module path"
            );
            ensure!(previous.is_none_or(|p| p < path), "module path order");
            ensure!(u16_at(r, 4) <= 1000, "module quality");
            ensure!(ModuleCategory::from_code(r[6]).is_some(), "module category");
            previous = Some(path);
            start = end;
        }
        ensure!(start == paths.len(), "module paths length");
        // The term index's check sums the fields' lengths of the first modules as it goes.
        let first = layout.module_count.min(NORM_CHECK_MODULES as u32);
        let mut lengths: Vec<[u32; MODULE_FIELDS]> = vec![[0; MODULE_FIELDS]; first as usize];
        let sizes = self.terms().validate_postings(|module, field, frequency| {
            if let Some(length) = lengths.get_mut(module as usize) {
                let length = &mut length[field.index()];
                *length = length.saturating_add(frequency);
            }
        })?;
        ensure!(
            sizes.entries == layout.entry_count
                && sizes.key_bytes == u64::from(layout.key_bytes)
                && sizes.posting_bytes == u64::from(layout.posting_bytes)
                && sizes.field_tokens == layout.field_tokens,
            "module index totals"
        );
        self.check_norms(0, &lengths)?;
        self.validate_norms(first, lengths)
    }

    /// Checks the norms of the modules from `first` on against their fields' `lengths`.
    fn check_norms(self, first: u32, lengths: &[[u32; MODULE_FIELDS]]) -> Result<()> {
        for (i, lengths) in lengths.iter().enumerate() {
            let norms = self.norms(first + i as u32);
            ensure!(lengths.map(field_norm_id) == norms, "module field norms");
        }
        Ok(())
    }

    /// Sums the fields' lengths of the modules from `first` on, up to [`NORM_CHECK_MODULES`] at
    /// a time, over the postings in `lengths` and checks each module's norms.
    fn validate_norms(self, mut first: u32, mut lengths: Vec<[u32; MODULE_FIELDS]>) -> Result<()> {
        let count = self.layout.module_count;
        while first < count {
            let end = count.min(first.saturating_add(NORM_CHECK_MODULES as u32));
            lengths.clear();
            lengths.resize((end - first) as usize, [0; MODULE_FIELDS]);
            let mut entries = self.terms().entries();
            while let Some((_, entry)) = entries.next() {
                for field in ModuleField::ALL {
                    let Some(list) = entry.lists[field.index()] else {
                        continue;
                    };
                    for (module, frequency) in list.postings() {
                        // Postings ascend: the rest of the list is beyond the chunk.
                        if module >= end {
                            break;
                        }
                        if module >= first {
                            let length = &mut lengths[(module - first) as usize][field.index()];
                            *length = length.saturating_add(frequency);
                        }
                    }
                }
            }
            self.check_norms(first, &lengths)?;
            first = end;
        }
        Ok(())
    }
}

/// Builds the module index of a build: its repository name and name terms, then its modules in
/// ascending path order, each with its fields' distinct terms and frequencies.
pub struct ModuleIndexBuilder {
    name: String,
    leaf_terms: Vec<String>,
    organization_terms: Vec<String>,
    records: Vec<u8>,
    paths: Vec<u8>,
    last_path: Option<String>,
    module_count: u32,
    slots: HashMap<Box<str>, usize>,
    postings: Vec<[Vec<(u32, u32)>; MODULE_FIELDS]>,
    /// Bytes the section takes at least: the header, the name and name terms, the records and
    /// paths, per term its mask and length byte, per list its count byte and per posting a byte.
    /// The builder fails as soon as it exceeds `MAX_METADATA_BYTES`, so what it holds stays
    /// bounded by that limit.
    least: u64,
}

impl ModuleIndexBuilder {
    /// The index of a repository named `name`, with the distinct terms of its leaf and its
    /// organization in any order.
    pub fn new(
        name: &str,
        mut leaf_terms: Vec<String>,
        mut organization_terms: Vec<String>,
    ) -> Result<Self> {
        ensure!(
            (1..=MODULE_NAME_LIMIT).contains(&name.len()) && !name.chars().any(char::is_control),
            "module repository name"
        );
        for terms in [&mut leaf_terms, &mut organization_terms] {
            terms.sort();
            terms.dedup();
            ensure!(
                terms
                    .iter()
                    .all(|t| (1..=MODULE_TERM_LIMIT).contains(&t.len())),
                "module name term"
            );
        }
        let name_term_bytes: usize = (leaf_terms.iter().chain(&organization_terms))
            .map(|t| varint_len(t.len() as u64) + t.len())
            .sum();
        ensure!(
            leaf_terms.len() + organization_terms.len() <= MODULE_NAME_TERMS as usize
                && name_term_bytes <= MODULE_NAME_TERM_BYTES,
            "module name terms size"
        );
        Ok(Self {
            least: (HEADER + name.len() + name_term_bytes) as u64,
            name: name.to_owned(),
            leaf_terms,
            organization_terms,
            records: Vec::new(),
            paths: Vec::new(),
            last_path: None,
            module_count: 0,
            slots: HashMap::new(),
            postings: Vec::new(),
        })
    }

    /// Adds the next module, whose path follows the last one's: `.` or a repository path, a
    /// quality of at most 1000, its category and per field its distinct terms with their
    /// frequencies (1 in the concepts field).
    pub fn push(
        &mut self,
        path: &str,
        quality_millis: u32,
        category: ModuleCategory,
        fields: [Vec<(String, u32)>; MODULE_FIELDS],
    ) -> Result<()> {
        ensure!(
            path == "." || corfedo_model::RepositoryPath::check(path).is_ok(),
            "module path"
        );
        ensure!(
            self.last_path.as_deref().is_none_or(|p| p < path),
            "module path order"
        );
        let quality = u16::try_from(quality_millis)
            .ok()
            .filter(|q| *q <= 1000)
            .context("module quality")?;
        let module = self.module_count;
        self.module_count = module.checked_add(1).context("module count")?;
        let mut norms = [0u8; MODULE_FIELDS];
        for (field, terms) in ModuleField::ALL.into_iter().zip(fields) {
            let mut length = 0u32;
            for (term, frequency) in terms {
                ensure!(
                    frequency >= 1 && (field.frequencies() || frequency == 1),
                    "module frequency"
                );
                length = length.saturating_add(frequency);
                let slot = match self.slots.get(term.as_str()) {
                    Some(slot) => *slot,
                    None => {
                        self.least += 2;
                        self.postings.push(Default::default());
                        self.slots
                            .insert(term.into_boxed_str(), self.postings.len() - 1);
                        self.postings.len() - 1
                    }
                };
                let list = &mut self.postings[slot][field.index()];
                ensure!(
                    list.last().is_none_or(|(m, _)| *m < module),
                    "module field terms are distinct"
                );
                self.least += if list.is_empty() { 2 } else { 1 };
                list.push((module, frequency));
            }
            norms[field.index()] = field_norm_id(length);
        }
        self.least += (RECORD + path.len()) as u64;
        ensure!(
            self.least <= MAX_METADATA_BYTES as u64,
            "module index budget"
        );
        self.paths.extend_from_slice(path.as_bytes());
        let path_end = u32::try_from(self.paths.len()).context("module paths")?;
        self.records.extend_from_slice(&path_end.to_le_bytes());
        self.records.extend_from_slice(&quality.to_le_bytes());
        self.records.push(category.code());
        self.records.extend_from_slice(&norms);
        self.last_path = Some(path.to_owned());
        Ok(())
    }

    /// The section; fails above `MAX_METADATA_BYTES`.
    pub fn finish(self) -> Result<Vec<u8>> {
        let mut order: Vec<(&str, usize)> = self
            .slots
            .iter()
            .map(|(term, slot)| (&**term, *slot))
            .collect();
        order.sort_unstable();
        let push_all = |encoder: &mut ModuleTermEncoder| -> Result<()> {
            for (term, slot) in &order {
                let lists = &self.postings[*slot];
                encoder.push(
                    term.as_bytes(),
                    std::array::from_fn(|i| lists[i].as_slice()),
                )?;
            }
            Ok(())
        };
        let mut measure = ModuleTermEncoder::measure();
        push_all(&mut measure)?;
        let sizes = measure.sizes();
        let mut name_terms = Vec::new();
        for term in self.leaf_terms.iter().chain(&self.organization_terms) {
            push_varint(&mut name_terms, term.len() as u64);
            name_terms.extend_from_slice(term.as_bytes());
        }
        // Checked before the term index is allocated.
        let len = (HEADER + self.name.len() + name_terms.len() + self.records.len()) as u64
            + self.paths.len() as u64
            + sizes.block_bytes()
            + sizes.body
            + sizes.arena;
        ensure!(len <= MAX_METADATA_BYTES as u64, "module index budget");
        let len = len as usize;
        let mut encoder = ModuleTermEncoder::write(sizes)?;
        push_all(&mut encoder)?;
        let (blocks, body, arena) = encoder.finish();
        let mut out = Vec::with_capacity(len);
        for value in [
            self.module_count,
            sizes.terms,
            sizes.entries,
            self.name.len() as u32,
            self.leaf_terms.len() as u32,
            self.organization_terms.len() as u32,
            name_terms.len() as u32,
            self.paths.len() as u32,
            body.len() as u32,
            arena.len() as u32,
            sizes.key_bytes as u32,
            sizes.posting_bytes as u32,
        ] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        for tokens in sizes.field_tokens {
            out.extend_from_slice(&tokens.to_le_bytes());
        }
        for part in [
            self.name.as_bytes(),
            &name_terms,
            &self.records,
            &self.paths,
            &blocks,
            &body,
            &arena,
        ] {
            out.extend_from_slice(part);
        }
        debug_assert_eq!(out.len(), len);
        Ok(out)
    }
}
