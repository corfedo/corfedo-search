//! Conservative encoded bounds and exact posting counts for partition admission.
use crate::{
    FileInput, IDENTITY_RECORD, MAX_ARTIFACT_BYTES, MAX_METADATA_BYTES, POSTING_HEADER,
    grams::{quadgram_keys, tail_key, trigram_keys, unit_count, unit_range},
    layout::{FILE_RECORD, PAGE_ALIGN, SHARD_SECTIONS, SYMBOL_RECORD},
    line_offsets, retain_symbols,
    shard::declares_name,
    tokens::{KeyScratch, field_entries},
    writer::stem_range,
};
use anyhow::Result;
use std::collections::BTreeSet;

pub const MAX_FILES: usize = 100_000;
pub const MAX_SYMBOLS: usize = 1_000_000;
pub const MAX_FILE_SYMBOLS: usize = 262_144;
pub const MAX_FILE_LINES: usize = 1_000_000;
pub const MAX_FILE_CONTENT_BYTES: usize = corfedo_extract::MAX_SOURCE_BYTES;

/// Encoded bytes one posting can cost when it is its own key: key delta, descriptor,
/// list length and list element varints of at most five bytes each, and a share of a
/// 12-byte header per eight keys.
const POSTING_BOUND: u64 = 22;
/// Encoded token posting bytes one distinct (field, key) entry of a file can cost besides its
/// key bytes, charging it the whole cost of its key and of its list even when other entries
/// share them: the key's `shared` and `rest_len` varints and mask byte and a 16th of an 8-byte
/// block header (3.5 bytes), its list's descriptor, LIST length and content counts length
/// varints of at most five bytes each (15), and its own list element and content count of at
/// most five bytes each (10): 28.5 bytes.
const TOKEN_ENTRY_BOUND: u64 = 32;
/// Partition input bytes per token entry a partition may hold: a partition holds at most
/// `partition_bytes / 8` entries unless one file alone has more. Source code has one entry per
/// 32 input bytes (TypeScript), 41 (Rust) or 85 (C#), so the input budget, not this limit,
/// closes its partitions; identifier-dense content, up to one entry per byte, is cut by it, which
/// bounds the token postings' share of a build's encoding memory.
pub const PARTITION_BYTES_PER_TOKEN_ENTRY: u64 = 8;
/// Container, identity, the largest language table, the symbol table header, posting and token
/// headers and alignment padding.
const FIXED_BOUND: u64 = (24
    + SHARD_SECTIONS * 24
    + IDENTITY_RECORD
    + 8
    + 1024 * 8
    + 8
    + 5 * POSTING_HEADER
    + 7 * (PAGE_ALIGN - 1)
    + 6 * 7) as u64;

/// A shard limit one file exceeds on its own. Other `FileResources::measure` errors are invalid input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileLimit {
    Content,
    Lines,
    Symbols,
    SymbolStrings,
}

impl std::fmt::Display for FileLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Content => "file byte budget",
            Self::Lines => "file line count budget",
            Self::Symbols => "file symbol count budget",
            Self::SymbolStrings => "string arena budget",
        })
    }
}

impl std::error::Error for FileLimit {}

/// Resource summary for one indivisible file, using the encoder's retained geometry.
pub struct FileResources {
    content: usize,
    metadata: usize,
    symbols: usize,
    postings: u64,
    /// Distinct (field, key) token entries and the sum of their key lengths.
    token_entries: u64,
    token_key_bytes: u64,
}

impl FileResources {
    /// `scratch` is reused across calls for the per-text sort and deduplication of keys.
    pub fn measure(input: &FileInput, scratch: &mut Vec<u32>) -> Result<Self> {
        if input.content.len() > MAX_FILE_CONTENT_BYTES {
            return Err(FileLimit::Content.into());
        }
        std::str::from_utf8(&input.content)?;
        let symbols = retain_symbols(input.symbols.clone(), &input.content);
        let lines = line_offsets(&input.content);
        if lines.len() > MAX_FILE_LINES {
            return Err(FileLimit::Lines.into());
        }
        if symbols.len() > MAX_FILE_SYMBOLS {
            return Err(FileLimit::Symbols.into());
        }
        let mut distinct = |keys: &mut dyn Iterator<Item = u32>| {
            scratch.clear();
            scratch.extend(keys);
            scratch.sort_unstable();
            scratch.dedup();
            scratch.len() as u64
        };
        let mut postings = distinct(&mut trigram_keys(input.path.as_str().as_bytes()));
        if input.class == crate::FileClass::Searched {
            let content = &input.content;
            for k in 0..unit_count(content.len()) {
                postings += distinct(&mut quadgram_keys(&content[unit_range(k, content.len())]));
            }
            postings += u64::from(tail_key(content).is_some());
        }
        for symbol in &symbols {
            postings += distinct(&mut trigram_keys(symbol.declaration.name.as_bytes()));
        }
        let (mut token_entries, mut token_key_bytes) = (0u64, 0u64);
        let mut tokens = KeyScratch::default();
        let mut count = |arena: &[u8], texts: &mut dyn Iterator<Item = std::ops::Range<usize>>| {
            field_entries(arena, texts, &mut tokens, |_, len, _| {
                token_entries += 1;
                token_key_bytes += u64::from(len);
            });
        };
        if input.class == crate::FileClass::Searched {
            count(&input.content, &mut std::iter::once(0..input.content.len()));
        }
        let mut names = Vec::new();
        let mut ranges = Vec::new();
        for symbol in symbols
            .iter()
            .filter(|s| declares_name(s.declaration.symbol_type))
        {
            let name = symbol.declaration.name.as_bytes();
            ranges.push(names.len()..names.len() + name.len());
            names.extend_from_slice(name);
        }
        count(&names, &mut ranges.into_iter());
        let path = input.path.as_str();
        count(path.as_bytes(), &mut std::iter::once(stem_range(path)));
        count(path.as_bytes(), &mut std::iter::once(0..path.len()));
        let strings: BTreeSet<&str> = std::iter::once(input.path.as_str())
            .chain(std::iter::once(input.language.as_str()))
            .chain(symbols.iter().flat_map(|s| {
                [
                    s.declaration.name.as_str(),
                    s.declaration.qualified_name.as_deref().unwrap_or(""),
                ]
            }))
            .collect();
        let string_bytes: usize = strings.iter().map(|s| s.len()).sum();
        if string_bytes > crate::layout::MAX_STRINGS_BYTES {
            return Err(FileLimit::SymbolStrings.into());
        }
        let metadata = FILE_RECORD + lines.len() * 4 + symbols.len() * SYMBOL_RECORD + string_bytes;
        Ok(Self {
            content: input.content.len(),
            metadata,
            symbols: symbols.len(),
            postings,
            token_entries,
            token_key_bytes,
        })
    }

    /// Distinct (field, key) token entries: the postings the file adds to the token postings.
    pub fn token_entries(&self) -> u64 {
        self.token_entries
    }
}

/// Only the current partition needs this state; previous partitions can remain on disk.
pub struct PartitionResources {
    /// The token entries a partition of more than one file may hold.
    token_limit: u64,
    /// Encoded bytes held for the module records: `MAX_METADATA_BYTES` in a build's partition 0.
    reserved: u64,
    files: usize,
    content: usize,
    metadata: usize,
    symbols: usize,
    postings: u64,
    token_entries: u64,
    token_key_bytes: u64,
}

impl PartitionResources {
    /// An empty partition of a build whose partitions take `partition_bytes` of input: it holds
    /// at most `partition_bytes / PARTITION_BYTES_PER_TOKEN_ENTRY` token entries, or one file
    /// with more.
    pub fn new(partition_bytes: usize) -> Self {
        Self {
            token_limit: partition_bytes as u64 / PARTITION_BYTES_PER_TOKEN_ENTRY,
            reserved: 0,
            files: 0,
            content: 0,
            metadata: 0,
            symbols: 0,
            postings: 0,
            token_entries: 0,
            token_key_bytes: 0,
        }
    }

    /// A build's partition 0, as [`Self::new`] with its encoded bound starting at
    /// `MAX_METADATA_BYTES` for the module records, so the shard stays within the artifact limit
    /// whatever module extraction yields.
    pub fn first(partition_bytes: usize) -> Self {
        Self {
            reserved: MAX_METADATA_BYTES as u64,
            ..Self::new(partition_bytes)
        }
    }

    /// False leaves admission state unchanged so the caller can start another partition.
    pub fn try_add(&mut self, file: &FileResources) -> bool {
        let files = self.files + 1;
        let content = self.content + file.content;
        let metadata = self.metadata + file.metadata;
        let symbols = self.symbols + file.symbols;
        let postings = self.postings + file.postings;
        let token_entries = self.token_entries + file.token_entries;
        let token_key_bytes = self.token_key_bytes + file.token_key_bytes;
        if files > MAX_FILES || symbols > MAX_SYMBOLS {
            return false;
        }
        if self.files != 0 && (metadata > MAX_METADATA_BYTES || token_entries > self.token_limit) {
            return false;
        }
        let encoded_bound = FIXED_BOUND
            .saturating_add(self.reserved)
            .saturating_add((metadata + content) as u64)
            .saturating_add(postings.saturating_mul(POSTING_BOUND))
            .saturating_add(token_key_bytes)
            .saturating_add(token_entries.saturating_mul(TOKEN_ENTRY_BOUND));
        if encoded_bound > MAX_ARTIFACT_BYTES {
            return false;
        }
        self.files = files;
        self.content = content;
        self.metadata = metadata;
        self.symbols = symbols;
        self.postings = postings;
        self.token_entries = token_entries;
        self.token_key_bytes = token_key_bytes;
        true
    }
}
