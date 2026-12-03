//! Constant-size readers and fixed-record views over verified file mappings.
use crate::{
    ArtifactHeader, FORMAT_VERSION, MAX_ARTIFACT_BYTES, MAX_FILE_CONTENT_BYTES, MAX_FILE_LINES,
    MAX_FILE_SYMBOLS, MAX_FILES, MAX_SYMBOLS, PostingIndex, PostingLayout, SHARD_BLOCK_KEYS,
    TokenLayout, TokenPostings, layout::*, mapping::Mapping,
};
use anyhow::{Context, Result, ensure};
use corfedo_extract::SymbolType;
use corfedo_model::{
    ArtifactKind, ArtifactReference, ByteRange, MappedCharge, MemoryCharge, MemoryError,
    RepositoryPath,
};
use sha2::{Digest, Sha256};
use std::{ops::Range, path::Path};

const KINDS: [SymbolType; 21] = [
    SymbolType::Class,
    SymbolType::Interface,
    SymbolType::Struct,
    SymbolType::Record,
    SymbolType::Enum,
    SymbolType::Method,
    SymbolType::Function,
    SymbolType::Property,
    SymbolType::Constructor,
    SymbolType::TypeAlias,
    SymbolType::Resource,
    SymbolType::Module,
    SymbolType::Variable,
    SymbolType::Output,
    SymbolType::DataSource,
    SymbolType::Locals,
    SymbolType::Terraform,
    SymbolType::Trait,
    SymbolType::Impl,
    SymbolType::Const,
    SymbolType::Macro,
];
pub(crate) fn kind_from_code(code: u16) -> SymbolType {
    KINDS[code as usize]
}

/// Whether a symbol of `kind` declares its name: every kind but an impl block.
pub(crate) fn declares_name(kind: SymbolType) -> bool {
    kind != SymbolType::Impl
}

pub(crate) fn kind_code(kind: SymbolType) -> u16 {
    KINDS
        .iter()
        .position(|k| *k == kind)
        .expect("symbol kind table") as u16
}

/// Bytes a superindex segment's payload holds besides its encoded families: its owner and the
/// counts of the shared pointer that keeps it. `corfedo-search` checks that its payload fits.
pub const SEGMENT_FIXED_BYTES: u64 = 380;
/// Entries of a shard's language table, at most.
pub(crate) const MAX_LANGUAGES: usize = 1024;
/// Per file, the content budget that admission checks the token content counts against.
const LOAD_BYTES_PER_FILE: u64 = std::mem::size_of::<Option<u32>>() as u64;
/// The sorted language key list of the one-shard segment: 4 bytes per language table entry.
const LOAD_LANGUAGE_KEY_BYTES: u64 = std::mem::size_of::<u32>() as u64 * MAX_LANGUAGES as u64;
/// Hashing and UTF-8 state, the section table, the posting layouts, the posting encoder and the
/// owners of the reader and segment while they are built.
const LOAD_FIXED_BYTES: u64 = 64 * 1024;
/// Transient memory of a shard load besides what it retains: the content budgets of admission
/// (8 bytes per file, at most `MAX_FILES`), which the module index's norm check reuses once they
/// are released, the language key list of the one-shard segment and a fixed part. Opening a
/// cached shard needs only the key list and the fixed part.
pub const SHARD_LOAD_BYTES: u64 =
    LOAD_BYTES_PER_FILE * MAX_FILES as u64 + LOAD_LANGUAGE_KEY_BYTES + LOAD_FIXED_BYTES;
// `EngineLimits.ShardLoadBytes` in the protocol package ships this value.
const _: () = assert!(SHARD_LOAD_BYTES == 869_632);
/// The managed memory a search node retains for a loaded shard: its reader and its share of the
/// superindex ([`ShardReader::superindex_bytes`]). Search nodes check a load's charge against the
/// reference's declared value.
pub fn shard_resident_bytes(bytes: &[u8]) -> Result<u64> {
    let ranges = crate::format::decode_section_table(bytes, bytes.len(), false)?;
    let header = crate::format::decode_container_identity(bytes, &ranges)?;
    let layout = validate_layout(bytes, ranges, &header, Check::Open)?;
    Ok(layout.reader_bytes() + layout.superindex_bytes)
}

#[derive(Clone, Debug)]
pub(crate) struct Layout {
    sections: [Range<usize>; SHARD_SECTIONS],
    files_at: usize,
    file_count: u32,
    symbol_count: u32,
    units: ContentUnits,
    /// Content, tail, symbol and path posting sections.
    postings: [PostingLayout; 4],
    /// See [`ShardReader::superindex_bytes`].
    superindex_bytes: u64,
    tokens: TokenLayout,
    /// Partition 0's module index.
    modules: Option<crate::ModuleLayout>,
}

/// The content posting units of a shard's files. A searched file of `len` bytes has
/// [`crate::grams::unit_count`] units, a stored file one unit without postings. Unit 0 of
/// file `f` is unit `f`; the further units of the files with more than one follow the files'
/// units, in file order.
#[derive(Clone, Debug, Default)]
pub struct ContentUnits {
    files: u32,
    count: u32,
    /// Files with more than one unit, ascending, each with its unit 1.
    multi: Vec<(u32, u32)>,
}

impl Layout {
    fn reader_bytes(&self) -> u64 {
        (std::mem::size_of::<ShardReader>() + self.units.heap_bytes()) as u64
    }

    /// The distinct language keys of the language table, ascending.
    fn language_keys(&self, bytes: &[u8]) -> Vec<u32> {
        language_keys(
            &bytes[self.sections[SECTION_FILES as usize - 1].clone()],
            &bytes[self.sections[SECTION_STRINGS as usize - 1].clone()],
        )
    }
}

/// The distinct language keys of a language table, ascending.
fn language_keys(files: &[u8], strings: &[u8]) -> Vec<u32> {
    let mut keys: Vec<u32> = (0..u32_at(files, 4) as usize)
        .map(|i| {
            let (offset, len) = (u32_at(files, 8 + i * 8), u32_at(files, 12 + i * 8));
            crate::grams::language_key(&strings[offset as usize..offset as usize + len as usize])
        })
        .collect();
    keys.sort_unstable();
    keys.dedup();
    keys
}

/// What a shard declares for its keys in the superindex: for its content, tail and symbol
/// sections and its language keys what they take in any segment they are merged into, at most
/// ([`crate::superindex_bound`]), and a segment payload's fixed bytes. The language keys' share
/// also covers their copy in the shard's one-shard segment, 4 bytes per key.
fn superindex_bytes(postings: [PostingIndex<'_>; 3], languages: &[u32]) -> u64 {
    let deltas = languages
        .windows(2)
        .map(|w| crate::presence::varint_len(u64::from(w[1] - w[0])) as u64)
        .sum();
    let count = languages.len() as u64;
    postings.iter().map(|p| p.superindex_bound()).sum::<u64>()
        + crate::superindex_bound(count, deltas).max(std::mem::size_of::<u32>() as u64 * count)
        + SEGMENT_FIXED_BYTES
}

impl ContentUnits {
    pub fn file_count(&self) -> u32 {
        self.files
    }

    /// Units of all files: the universe of the content quadgram postings.
    pub fn count(&self) -> u32 {
        self.count
    }

    /// Files with more than one unit, ascending, each with its unit 1; its further units
    /// follow it up to the next entry's unit 1 or [`Self::count`].
    pub fn multi_unit_files(&self) -> &[(u32, u32)] {
        &self.multi
    }

    /// Units 1 and later of file `ordinal`; empty for a file with one unit.
    pub fn further_units(&self, ordinal: u32) -> Range<u32> {
        match self.multi.binary_search_by_key(&ordinal, |(file, _)| *file) {
            Ok(i) => self.multi[i].1..self.multi.get(i + 1).map_or(self.count, |(_, u)| *u),
            Err(_) => 0..0,
        }
    }

    fn heap_bytes(&self) -> usize {
        self.multi.capacity() * 8
    }
}

/// The quadgram and tail posting families of file content.
#[derive(Clone, Copy, Debug)]
pub struct ContentPostings<'a> {
    pub quad: PostingIndex<'a>,
    pub tail: PostingIndex<'a>,
}

pub struct ShardReader {
    mapping: Mapping,
    layout: Layout,
    reference: ArtifactReference,
    header: ArtifactHeader,
    mapped_charge: Option<MappedCharge>,
    memory_charge: Option<MemoryCharge>,
}

impl ShardReader {
    /// Verifies an artifact entering a cache or output directory: container, padding,
    /// SHA-256 with Source UTF-8 in the same pass, identity, records, content-range
    /// character boundaries, every posting invariant and every invariant of partition 0's
    /// module index.
    pub fn admit(path: &Path, reference: &ArtifactReference) -> Result<Self> {
        let mapping = map(path, reference)?;
        let bytes = mapping.bytes();
        let ranges = crate::format::decode_section_table(bytes, bytes.len(), true)?;
        ensure!(ranges.len() == SHARD_SECTIONS, "shard sections");
        hash_source(
            bytes,
            &ranges[SECTION_SOURCE as usize - 1],
            reference.sha256(),
        )?;
        let header = crate::format::decode_container_identity(bytes, &ranges)?;
        header.check_reference(reference)?;
        let layout = validate_layout(bytes, ranges, &header, Check::Admission)?;
        Ok(Self::new(mapping, layout, reference, header))
    }

    /// Opens an admitted artifact: container arithmetic, identity, records and strings,
    /// and posting and module index section headers. Source, padding, posting lists and the
    /// module index's records and terms are not read.
    pub fn open(path: &Path, reference: &ArtifactReference) -> Result<Self> {
        let mapping = map(path, reference)?;
        let bytes = mapping.bytes();
        let ranges = crate::format::decode_section_table(bytes, bytes.len(), false)?;
        ensure!(ranges.len() == SHARD_SECTIONS, "shard sections");
        let header = crate::format::decode_container_identity(bytes, &ranges)?;
        header.check_reference(reference)?;
        let layout = validate_layout(bytes, ranges, &header, Check::Open)?;
        Ok(Self::new(mapping, layout, reference, header))
    }

    fn new(
        mapping: Mapping,
        layout: Layout,
        reference: &ArtifactReference,
        header: ArtifactHeader,
    ) -> Self {
        Self {
            mapping,
            layout,
            reference: reference.clone(),
            header,
            mapped_charge: None,
            memory_charge: None,
        }
    }

    pub fn reference(&self) -> &ArtifactReference {
        &self.reference
    }

    pub fn header(&self) -> &ArtifactHeader {
        &self.header
    }

    pub fn file_count(&self) -> u32 {
        self.layout.file_count
    }

    pub fn symbol_count(&self) -> u32 {
        self.layout.symbol_count
    }

    pub fn content_units(&self) -> &ContentUnits {
        &self.layout.units
    }

    pub fn file(&self, ordinal: u32) -> FileView<'_> {
        assert!(ordinal < self.file_count(), "file ordinal");
        FileView {
            reader: self,
            ordinal,
            at: self.layout.files_at + ordinal as usize * FILE_RECORD,
        }
    }

    pub fn symbol(&self, ordinal: u32) -> SymbolView<'_> {
        assert!(ordinal < self.symbol_count(), "symbol ordinal");
        SymbolView {
            reader: self,
            ordinal,
            at: 8 + ordinal as usize * SYMBOL_RECORD,
        }
    }

    fn postings(&self, family: usize) -> PostingIndex<'_> {
        self.layout.postings[family].view(self.section(SECTION_CONTENT_POSTINGS + family as u32))
    }

    pub fn content_postings(&self) -> ContentPostings<'_> {
        ContentPostings {
            quad: self.postings(0),
            tail: self.postings(1),
        }
    }

    pub fn symbol_postings(&self) -> PostingIndex<'_> {
        self.postings(2)
    }

    pub fn path_postings(&self) -> PostingIndex<'_> {
        self.postings(3)
    }

    /// The token postings: per identifier key, the files whose content, declared names, file
    /// name or path hold it, with content counts.
    pub fn token_postings(&self) -> TokenPostings<'_> {
        self.layout
            .tokens
            .view(self.section(SECTION_TOKEN_POSTINGS))
    }

    /// The build's module index, held by its partition 0.
    pub fn module_index(&self) -> Option<crate::ModuleIndex<'_>> {
        self.layout
            .modules
            .map(|layout| layout.view(self.section(SECTION_MODULE_INDEX)))
    }

    /// What the build's module index takes in any merged module segment, at most
    /// ([`crate::ModuleLayout::share_bytes`]); zero outside partition 0. A search node keeps it
    /// charged for the module index while the shard is loaded.
    pub fn module_share_bytes(&self) -> u64 {
        self.layout.modules.map_or(0, |m| m.share_bytes())
    }

    pub fn mapped_bytes(&self) -> u64 {
        self.mapping.len()
    }

    pub fn numeric_totals(&self) -> (u64, u64, u64) {
        (
            u64::from(self.file_count()),
            u64::from(self.symbol_count()),
            self.section(SECTION_SOURCE).len() as u64,
        )
    }

    pub fn memory_charge_bytes(&self) -> Result<u64, MemoryError> {
        Ok(self.layout.reader_bytes())
    }

    /// What the shard declares for its keys in the superindex: what its content quadgram,
    /// content tail, symbol trigram and language keys take in any segment they are merged into,
    /// at most ([`crate::superindex_bound`]), or in its one-shard segment, and a segment
    /// payload's fixed bytes. Opening the shard computes it from the posting section headers and
    /// the language table.
    pub fn superindex_bytes(&self) -> u64 {
        self.layout.superindex_bytes
    }

    /// Heap bytes of the language key list that building the shard's one-shard superindex
    /// segment sorts and keeps: 4 bytes per language table entry.
    pub fn one_shard_key_list_bytes(&self) -> u64 {
        std::mem::size_of::<u32>() as u64 * u64::from(self.language_count())
    }

    /// Entries of the language table, whose labels ascend; a file's [`FileView::language_id`]
    /// indexes it.
    pub fn language_count(&self) -> u16 {
        u32_at(self.section(SECTION_FILES), 4) as u16
    }

    /// The label of language table entry `id`, below [`Self::language_count`]; admission checks
    /// every file's entry.
    pub fn language_label(&self, id: u16) -> &str {
        debug_assert!(id < self.language_count(), "language id");
        let at = 8 + id as usize * 8;
        let b = self.section(SECTION_FILES);
        self.string(u32_at(b, at), u32_at(b, at + 4))
    }

    /// The distinct [`crate::grams::language_key`]s of the shard's file languages, ascending.
    pub fn language_keys(&self) -> Vec<u32> {
        self.layout.language_keys(self.mapping.bytes())
    }

    pub fn with_memory_charge(mut self, mut charge: MemoryCharge) -> Result<Self, MemoryError> {
        if self.memory_charge.is_some() {
            return Err(MemoryError::Unaccounted);
        }
        charge.shrink(self.memory_charge_bytes()?)?;
        self.mapped_charge = Some(charge.track_mapped(self.mapped_bytes()));
        self.memory_charge = Some(charge);
        Ok(self)
    }

    pub(crate) fn section(&self, id: u32) -> &[u8] {
        &self.mapping.bytes()[self.layout.sections[id as usize - 1].clone()]
    }

    /// Callers pass only file-path, language and symbol string ranges, all of which
    /// `validate_layout` checked against the UTF-8 arena and its char boundaries.
    fn string(&self, offset: u32, len: u32) -> &str {
        let bytes = &self.section(SECTION_STRINGS)[offset as usize..offset as usize + len as usize];
        // SAFETY: every open and admission validates the strings section as UTF-8 and checks
        // this range's bounds and char boundaries (`validate_layout`); the section is
        // immutable while mapped.
        unsafe { std::str::from_utf8_unchecked(bytes) }
    }
}

#[derive(Clone, Copy)]
pub struct FileView<'a> {
    reader: &'a ShardReader,
    ordinal: u32,
    at: usize,
}

impl<'a> FileView<'a> {
    fn record(self) -> &'a [u8] {
        &self.reader.section(SECTION_FILES)[self.at..self.at + FILE_RECORD]
    }

    pub fn ordinal(self) -> u32 {
        self.ordinal
    }

    pub fn path(self) -> &'a str {
        self.reader
            .string(u32_at(self.record(), 0), u32_at(self.record(), 4))
    }

    pub fn language(self) -> &'a str {
        self.reader.language_label(self.language_id())
    }

    /// The file's entry in the shard's language table.
    pub fn language_id(self) -> u16 {
        u16_at(self.record(), 8)
    }

    pub fn content(self) -> &'a [u8] {
        let start = u64_at(self.record(), 12) as usize;
        &self.reader.section(SECTION_SOURCE)[start..start + self.content_len() as usize]
    }

    pub fn content_len(self) -> u32 {
        u32_at(self.record(), 20)
    }

    /// The content search reads: empty for a stored file, which only its path finds.
    pub fn searchable_content(self) -> &'a [u8] {
        if self.stored() { &[] } else { self.content() }
    }

    /// The content is kept for reading and only the path is searched.
    pub fn stored(self) -> bool {
        u16_at(self.record(), 10) & FILE_STORED != 0
    }

    /// A stored file above the file limit: the record has no content.
    pub fn content_omitted(self) -> bool {
        u16_at(self.record(), 10) & FILE_CONTENT_OMITTED != 0
    }

    /// The [`corfedo_scoring::file_traits`] of the path, stored in the record.
    pub fn traits(self) -> corfedo_scoring::FileTraits {
        let flags = u16_at(self.record(), 10);
        corfedo_scoring::FileTraits {
            test: flags & FILE_TRAIT_TEST != 0,
            generated: flags & FILE_TRAIT_GENERATED != 0,
            vendor: flags & FILE_TRAIT_VENDOR != 0,
            binary: flags & FILE_TRAIT_BINARY != 0,
        }
    }

    /// The file's size in the repository; the content length unless the content is omitted.
    pub fn size_bytes(self) -> u64 {
        u64_at(self.record(), 40)
    }

    pub fn line_offsets(self) -> U32Slice<'a> {
        let start = u32_at(self.record(), 24) as usize * 4;
        let end = start + u32_at(self.record(), 28) as usize * 4;
        U32Slice(&self.reader.section(SECTION_LINES)[start..end])
    }

    pub fn symbols(self) -> Range<u32> {
        let start = u32_at(self.record(), 32);
        start..start + u32_at(self.record(), 36)
    }

    /// The file's content posting units after unit 0, which is the file's ordinal.
    pub fn further_units(self) -> Range<u32> {
        self.reader.layout.units.further_units(self.ordinal)
    }
}

#[derive(Clone, Copy)]
pub struct SymbolView<'a> {
    reader: &'a ShardReader,
    ordinal: u32,
    at: usize,
}

impl<'a> SymbolView<'a> {
    fn record(self) -> &'a [u8] {
        &self.reader.section(SECTION_SYMBOLS)[self.at..self.at + SYMBOL_RECORD]
    }

    pub fn name_bytes(self) -> &'a [u8] {
        let b = self.record();
        let start = u32_at(b, 0) as usize;
        &self.reader.section(SECTION_STRINGS)[start..start + u32_at(b, 4) as usize]
    }

    pub fn name(self) -> &'a str {
        self.reader
            .string(u32_at(self.record(), 0), u32_at(self.record(), 4))
    }

    pub fn qualified_name(self) -> Option<&'a str> {
        self.optional(8)
    }

    fn optional(self, at: usize) -> Option<&'a str> {
        let b = self.record();
        let len = u32_at(b, at + 4);
        (len != 0).then(|| self.reader.string(u32_at(b, at), len))
    }

    pub fn kind(self) -> SymbolType {
        KINDS[u16_at(self.record(), 48) as usize]
    }

    /// Whether the symbol declares its name: every kind but an impl block.
    pub fn declares_name(self) -> bool {
        declares_name(self.kind())
    }

    pub fn byte_range(self) -> ByteRange {
        ByteRange::new(
            u32_at(self.record(), 16).into(),
            u32_at(self.record(), 20).into(),
        )
        .expect("validated symbol range")
    }

    pub fn lines(self) -> (u32, u32) {
        (u32_at(self.record(), 32), u32_at(self.record(), 36))
    }

    /// The range of the declared name.
    pub fn name_range(self) -> ByteRange {
        let start = u64::from(u32_at(self.record(), 16)) + u64::from(u32_at(self.record(), 24));
        ByteRange::new(start, start + u64::from(u16_at(self.record(), 50)))
            .expect("validated symbol name")
    }

    /// The range from the declared name to the end of the declaration's header.
    pub fn header(self) -> ByteRange {
        let name = self.name_range();
        ByteRange::new(
            name.start(),
            name.end() + u64::from(u32_at(self.record(), 28)),
        )
        .expect("validated symbol header")
    }

    pub fn file(self) -> u32 {
        u32_at(self.record(), 40)
    }

    pub fn local_index(self) -> u32 {
        self.ordinal - self.reader.file(self.file()).symbols().start
    }

    pub fn parent(self) -> Option<u32> {
        let p = u32_at(self.record(), 44);
        (p != NO_PARENT).then_some(p)
    }

    pub fn path(self) -> &'a str {
        self.reader.file(self.file()).path()
    }

    pub fn language(self) -> &'a str {
        self.reader.file(self.file()).language()
    }
}

fn checked_string(strings: &str, offset: u32, len: u32) -> Result<&str> {
    strings
        .get(offset as usize..offset as usize + len as usize)
        .context("string range/char boundary")
}

fn map(path: &Path, reference: &ArtifactReference) -> Result<Mapping> {
    ensure!(
        reference.kind() == ArtifactKind::Shard
            && reference.format().get() == FORMAT_VERSION
            && reference.size_bytes() <= MAX_ARTIFACT_BYTES,
        "shard format/size"
    );
    Mapping::open(path, reference.size_bytes())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Check {
    /// Records, strings and posting headers.
    Open,
    /// Additionally content-range character boundaries, every posting and token posting
    /// invariant and the natural posting bounds. Source UTF-8 is checked by the caller.
    Admission,
}

pub(crate) fn validate_layout(
    bytes: &[u8],
    ranges: Vec<Range<usize>>,
    header: &ArtifactHeader,
    check: Check,
) -> Result<Layout> {
    ensure!(ranges.len() == SHARD_SECTIONS, "shard sections");
    let sections: [Range<usize>; SHARD_SECTIONS] = ranges
        .try_into()
        .map_err(|_| anyhow::anyhow!("shard sections"))?;
    let section = |id: u32| &bytes[sections[id as usize - 1].clone()];
    let files = section(SECTION_FILES);
    let symbols = section(SECTION_SYMBOLS);
    let strings_bytes = section(SECTION_STRINGS);
    let lines = section(SECTION_LINES);
    let source_len = sections[SECTION_SOURCE as usize - 1].len();

    ensure!(
        strings_bytes.len() <= MAX_STRINGS_BYTES,
        "string arena budget"
    );
    let strings = std::str::from_utf8(strings_bytes)?;

    // The files section holds the file and language counts (u32 each) and one 8-byte string
    // reference per language, padded to the alignment of the file records that follow. The symbols
    // section holds the symbol count and a reserved zero u32, then the symbol records. The lines
    // section is an array of u32 offsets.
    ensure!(
        files.len() >= 8 && symbols.len() >= 8 && lines.len() % 4 == 0,
        "record headers"
    );
    let file_count = u32_at(files, 0);
    let language_count = u32_at(files, 4);
    let symbol_count = u32_at(symbols, 0);
    ensure!(
        file_count as usize <= MAX_FILES
            && language_count as usize <= MAX_LANGUAGES
            && symbol_count as usize <= MAX_SYMBOLS,
        "record count budget"
    );
    let files_at = align_up(8 + language_count as usize * 8);
    ensure!(
        files_at + file_count as usize * FILE_RECORD == files.len()
            && 8 + symbol_count as usize * SYMBOL_RECORD == symbols.len()
            && u32_at(symbols, 4) == 0,
        "record layout/reserved"
    );
    ensure!(
        files[8 + language_count as usize * 8..files_at]
            .iter()
            .all(|b| *b == 0),
        "file table padding"
    );

    // Language names are 1 to 128 bytes long, in strictly ascending order.
    let mut previous_language = None;
    for i in 0..language_count {
        let at = 8 + i as usize * 8;
        let language = checked_string(strings, u32_at(files, at), u32_at(files, at + 4))?;
        ensure!(
            !language.is_empty()
                && language.len() <= 128
                && previous_language.is_none_or(|p| p < language),
            "language order/length"
        );
        previous_language = Some(language);
    }

    // Upper bounds of the content, tail, symbol and path posting counts.
    let mut bounds = [0u64; 4];
    // Per file its content length when searched, and the bytes of each token field's text.
    let mut token_content = Vec::with_capacity(if check == Check::Admission {
        file_count as usize
    } else {
        0
    });
    let mut token_bytes = [0u64; 4];
    let mut units = ContentUnits {
        files: file_count,
        count: file_count,
        multi: Vec::new(),
    };

    // Files come in path order, and their content, line and symbol ranges tile the arenas in file
    // order.
    let (mut source_end, mut line_end, mut symbol_end) = (0usize, 0usize, 0u32);
    let mut previous_path = None;
    for i in 0..file_count {
        // File record: path string (offsets 0, 4), language (8), flags (10), content start (12) and
        // length (20), line range (24, 28), symbol range (32, 36) and size (40).
        let at = files_at + i as usize * FILE_RECORD;
        let f = &files[at..at + FILE_RECORD];
        let path = checked_string(strings, u32_at(f, 0), u32_at(f, 4))?;
        RepositoryPath::check(path)?;
        ensure!(previous_path.is_none_or(|p| p < path), "file path order");
        // Every prefix precedes its child in bytewise path order.
        for (end, _) in path.match_indices('/') {
            let prefix = &path[..end];
            let (mut lo, mut hi) = (0u32, i);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let p = files_at + mid as usize * FILE_RECORD;
                let candidate = checked_string(strings, u32_at(files, p), u32_at(files, p + 4))?;
                match candidate.cmp(prefix) {
                    std::cmp::Ordering::Less => lo = mid + 1,
                    std::cmp::Ordering::Greater => hi = mid,
                    std::cmp::Ordering::Equal => anyhow::bail!("file/directory conflict"),
                }
            }
        }
        previous_path = Some(path);

        let flags = u16_at(f, 10);
        let stored = flags & FILE_STORED != 0;
        let omitted = flags & FILE_CONTENT_OMITTED != 0;
        ensure!(
            u16_at(f, 8) < language_count as u16
                && flags & !(FILE_STORED | FILE_CONTENT_OMITTED | FILE_TRAITS) == 0
                && (stored || !omitted),
            "file language/flags"
        );

        // An omitted file has a size and no content; any other file has exactly its size in
        // content.
        let start = usize::try_from(u64_at(f, 12))?;
        let len = u32_at(f, 20) as usize;
        let size = u64_at(f, 40);
        ensure!(
            if omitted {
                len == 0 && size > 0
            } else {
                size == len as u64
            },
            "file size"
        );
        let end = start.checked_add(len).context("source range overflow")?;
        ensure!(
            start == source_end && end <= source_len && len <= MAX_FILE_CONTENT_BYTES,
            "content range tiling"
        );

        // A byte of the form 0b10xxxxxx continues a UTF-8 sequence, so no range may start or end on
        // one.
        if check == Check::Admission {
            let source = section(SECTION_SOURCE);
            let boundary = |p| p == source.len() || source.get(p).is_some_and(|b| b & 0xc0 != 0x80);
            ensure!(
                boundary(start) && boundary(end),
                "source file char boundary"
            );
        }
        source_end = end;

        // Token field bytes, in order: searched content, declared symbol names, path stems, paths.
        if check == Check::Admission {
            token_content.push((!stored).then_some(len as u32));
            token_bytes[0] += if stored { 0 } else { len as u64 };
            token_bytes[2] += corfedo_scoring::path_stem(path).len() as u64;
            token_bytes[3] += path.len() as u64;
        }

        // Posting bounds: at most len - 3 quadgrams per content unit, one tail key per searched
        // file of at least 3 bytes, and len - 2 trigrams per path.
        let count = if stored {
            1
        } else {
            let count = crate::grams::unit_count(len);
            for k in 0..count {
                bounds[0] += crate::grams::unit_range(k, len).len().saturating_sub(3) as u64;
            }
            bounds[1] += u64::from(len >= 3);
            count
        };
        if count > 1 {
            units.multi.push((i, units.count));
            units.count = units
                .count
                .checked_add(count - 1)
                .context("unit count overflow")?;
        }
        bounds[3] += path.len().saturating_sub(2) as u64;

        // Line offsets lie within the content, start at 0 and ascend strictly.
        let line_start = u32_at(f, 24) as usize;
        let line_count = u32_at(f, 28) as usize;
        ensure!(
            line_start == line_end
                && (1..=MAX_FILE_LINES).contains(&line_count)
                && line_start + line_count <= lines.len() / 4,
            "line range tiling"
        );
        let offsets = U32Slice(&lines[line_start * 4..(line_start + line_count) * 4]);
        let mut previous_line = None;
        for value in offsets.iter() {
            ensure!(
                value as usize <= len && previous_line.map_or(value == 0, |p| p < value),
                "line offset order/bounds"
            );
            previous_line = Some(value);
        }
        line_end += line_count;

        // A stored file has no symbols.
        let s_start = u32_at(f, 32);
        let s_count = u32_at(f, 36);
        ensure!(
            s_start == symbol_end
                && (!stored || s_count == 0)
                && s_count as usize <= MAX_FILE_SYMBOLS
                && u64::from(s_start) + u64::from(s_count) <= u64::from(symbol_count),
            "symbol range tiling"
        );
        let content = &section(SECTION_SOURCE)[start..end];
        let mut previous_symbol = None;
        for ordinal in s_start..s_start + s_count {
            // Symbol record: name (offsets 0, 4) and qualified name (8, 12) strings, byte range
            // (16, 20), name offset from the start (24), header length after the name (28), first
            // and last line (32, 36), file (40), parent (44), kind (48) and name length (50).
            let at = 8 + ordinal as usize * SYMBOL_RECORD;
            let s = &symbols[at..at + SYMBOL_RECORD];
            let name = checked_string(strings, u32_at(s, 0), u32_at(s, 4))?;
            ensure!(!name.is_empty(), "symbol name");
            bounds[2] += name.len().saturating_sub(2) as u64;
            checked_string(strings, u32_at(s, 8), u32_at(s, 12))?;
            let (start, end) = (u32_at(s, 16), u32_at(s, 20));
            let (first, last) = (u32_at(s, 32), u32_at(s, 36));
            let kind = u16_at(s, 48);
            ensure!(
                start < end
                    && end as usize <= len
                    && first >= 1
                    && first <= last
                    && last as usize <= line_count,
                "symbol range/lines"
            );
            ensure!(
                u32_at(s, 40) == i && (kind as usize) < KINDS.len(),
                "symbol file/kind"
            );
            if declares_name(kind_from_code(kind)) {
                token_bytes[1] += name.len() as u64;
            }

            let name_start = u64::from(start) + u64::from(u32_at(s, 24));
            let name_end = name_start + u64::from(u16_at(s, 50));
            let header_end = name_end + u64::from(u32_at(s, 28));
            ensure!(
                name_start < name_end && header_end <= u64::from(end),
                "symbol name/header range"
            );
            if check == Check::Admission {
                let boundary = |p: u64| {
                    p as usize == content.len()
                        || content.get(p as usize).is_some_and(|b| b & 0xc0 != 0x80)
                };
                ensure!(
                    boundary(name_start) && boundary(name_end) && boundary(header_end),
                    "symbol name/header char boundary"
                );
            }

            // Symbols are ordered by start and then by descending end, so an enclosing symbol comes
            // first.
            let key = (start, std::cmp::Reverse(end), name, kind);
            ensure!(previous_symbol.is_none_or(|p| p <= key), "symbol order");
            previous_symbol = Some(key);

            // A parent is an earlier symbol of the same file that strictly contains this one.
            let parent = u32_at(s, 44);
            if parent != NO_PARENT {
                ensure!(parent < ordinal - s_start, "symbol parent index");
                let p = 8 + (s_start + parent) as usize * SYMBOL_RECORD;
                let (ps, pe) = (u32_at(symbols, p + 16), u32_at(symbols, p + 20));
                ensure!(
                    ps <= start && end <= pe && (ps < start || end < pe),
                    "symbol parent containment"
                );
            }
        }
        symbol_end += s_count;
    }

    // The files' ranges cover every arena completely.
    ensure!(
        source_end == source_len && line_end == lines.len() / 4 && symbol_end == symbol_count,
        "arena tiling"
    );

    // Content postings address content units, symbol postings symbols, the others files. Content
    // keys are quadgrams (< 2^32), the other families' keys trigrams (< 2^24). The tail count is
    // exact, the others at most their bound.
    let universes = [units.count(), file_count, symbol_count, file_count];
    let mut postings = Vec::with_capacity(4);
    for (family, universe) in universes.into_iter().enumerate() {
        let bytes = section(SECTION_CONTENT_POSTINGS + family as u32);
        let layout = PostingLayout::parse(bytes, universe, SHARD_BLOCK_KEYS)?;
        if check == Check::Admission {
            let index = layout.view(bytes);
            index.validate(if family == 0 { 1 << 32 } else { 1 << 24 })?;
            let count = index.posting_count();
            ensure!(
                if family == 1 {
                    count == bounds[1]
                } else {
                    count <= bounds[family]
                },
                "posting count bound"
            );
        }
        postings.push(layout);
    }

    let token_section = section(SECTION_TOKEN_POSTINGS);
    let tokens = TokenLayout::parse(token_section, file_count)?;
    if check == Check::Admission {
        tokens
            .view(token_section)
            .validate(token_content, token_bytes)?;
    }

    // Only partition 0 carries a module index.
    let module_section = section(SECTION_MODULE_INDEX);
    let modules = if header.partition.is_some_and(|p| p.ordinal() == 0) {
        let modules = crate::ModuleLayout::parse(module_section)?;
        if check == Check::Admission {
            modules.view(module_section).validate()?;
        }
        Some(modules)
    } else {
        ensure!(
            module_section.is_empty(),
            "module index outside partition 0"
        );
        None
    };

    let postings: [PostingLayout; 4] = postings.try_into().expect("four posting families");
    let superindex_bytes = superindex_bytes(
        std::array::from_fn(|family| {
            postings[family].view(section(SECTION_CONTENT_POSTINGS + family as u32))
        }),
        &language_keys(files, strings_bytes),
    );
    Ok(Layout {
        sections,
        files_at,
        file_count,
        symbol_count,
        units,
        postings,
        superindex_bytes,
        tokens,
        modules,
    })
}

/// Carries at most one incomplete UTF-8 sequence across hashing chunks.
#[derive(Default)]
struct Utf8Chunks {
    tail: [u8; 4],
    len: usize,
}

impl Utf8Chunks {
    fn feed(&mut self, mut chunk: &[u8]) -> Result<()> {
        while self.len != 0 && !chunk.is_empty() {
            self.tail[self.len] = chunk[0];
            self.len += 1;
            chunk = &chunk[1..];
            match std::str::from_utf8(&self.tail[..self.len]) {
                Ok(_) => self.len = 0,
                Err(e) if e.error_len().is_none() => {}
                Err(e) => return Err(e.into()),
            }
        }
        if chunk.is_empty() {
            return Ok(());
        }
        match std::str::from_utf8(chunk) {
            Ok(_) => Ok(()),
            Err(e) if e.error_len().is_none() => {
                let tail = &chunk[e.valid_up_to()..];
                self.tail[..tail.len()].copy_from_slice(tail);
                self.len = tail.len();
                Ok(())
            }
            Err(e) => Err(e.into()),
        }
    }

    fn finish(self) -> Result<()> {
        ensure!(self.len == 0, "incomplete source UTF-8");
        Ok(())
    }
}

pub(crate) fn hash_source(bytes: &[u8], source: &Range<usize>, expected: &[u8; 32]) -> Result<()> {
    let mut hash = Sha256::new();
    hash.update(&bytes[..source.start]);
    let mut utf8 = Utf8Chunks::default();
    for chunk in bytes[source.clone()].chunks(1 << 20) {
        hash.update(chunk);
        utf8.feed(chunk)?;
    }
    utf8.finish()?;
    hash.update(&bytes[source.end..]);
    ensure!(
        <[u8; 32]>::from(hash.finalize()) == *expected,
        "artifact checksum"
    );
    Ok(())
}
