//! Fixed little-endian records, section ids and section alignment.
pub const SECTION_IDENTITY: u32 = 1;
pub const SECTION_FILES: u32 = 2;
pub const SECTION_STRINGS: u32 = 3;
pub const SECTION_LINES: u32 = 4;
pub const SECTION_SYMBOLS: u32 = 5;
pub const SECTION_CONTENT_POSTINGS: u32 = 6;
pub const SECTION_TAIL_POSTINGS: u32 = 7;
pub const SECTION_SYMBOL_POSTINGS: u32 = 8;
pub const SECTION_PATH_POSTINGS: u32 = 9;
pub const SECTION_SOURCE: u32 = 10;
pub const SECTION_TOKEN_POSTINGS: u32 = 11;
/// The module index of a build ([`crate::ModuleIndex`]) in partition 0, zero bytes in every other partition.
pub const SECTION_MODULE_INDEX: u32 = 12;
pub const SHARD_SECTIONS: usize = 12;
pub const DATASET_SECTIONS: usize = 2;
pub const FILE_RECORD: usize = 48;
/// File record flag: the content is kept for reading and only the path is searched.
pub const FILE_STORED: u16 = 1;
/// File record flag of a stored file above the file limit: the record has a path and a size, no content.
pub const FILE_CONTENT_OMITTED: u16 = 2;
/// File record flag: the path is a test path ([`corfedo_scoring::FileTraits::test`]).
pub const FILE_TRAIT_TEST: u16 = 4;
/// File record flag: the path is generated code ([`corfedo_scoring::FileTraits::generated`]).
pub const FILE_TRAIT_GENERATED: u16 = 8;
/// File record flag: the path is vendored code ([`corfedo_scoring::FileTraits::vendor`]).
pub const FILE_TRAIT_VENDOR: u16 = 16;
/// File record flag: the path names a binary file ([`corfedo_scoring::FileTraits::binary`]).
pub const FILE_TRAIT_BINARY: u16 = 32;
/// The trait flags of a file record: [`corfedo_scoring::file_traits`] of its path.
pub const FILE_TRAITS: u16 =
    FILE_TRAIT_TEST | FILE_TRAIT_GENERATED | FILE_TRAIT_VENDOR | FILE_TRAIT_BINARY;
/// The file record trait flags of `traits`.
pub(crate) fn trait_flags(traits: corfedo_scoring::FileTraits) -> u16 {
    [
        (traits.test, FILE_TRAIT_TEST),
        (traits.generated, FILE_TRAIT_GENERATED),
        (traits.vendor, FILE_TRAIT_VENDOR),
        (traits.binary, FILE_TRAIT_BINARY),
    ]
    .into_iter()
    .filter(|(set, _)| *set)
    .fold(0, |flags, (_, flag)| flags | flag)
}

/// Name and qualified name string records, byte range, the name's offset from the declaration
/// start and the header's length after the name, lines, file, parent, kind and the name's length.
pub const SYMBOL_RECORD: usize = 52;
pub const ALIGN: usize = 8;
/// Posting sections, Source, token postings and the module index start on their own 4 KiB pages
/// so that reads of one family never fault in the pages of another. A format constant, not the host page size.
pub const PAGE_ALIGN: usize = 4096;
pub const NO_PARENT: u32 = u32::MAX;
pub const MAX_STRINGS_BYTES: usize = 128 * 1024 * 1024;

#[inline]
pub fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(b[at..at + 2].try_into().expect("validated layout"))
}

#[inline]
pub fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("validated layout"))
}

#[inline]
pub fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("validated layout"))
}

pub const fn align_up(n: usize) -> usize {
    align_to(n, ALIGN)
}

pub const fn align_to(n: usize, alignment: usize) -> usize {
    (n + alignment - 1) & !(alignment - 1)
}

/// Start alignment of section `id` in an artifact with `sections` sections.
pub const fn section_alignment(sections: usize, id: u32) -> usize {
    if sections == SHARD_SECTIONS && id >= SECTION_CONTENT_POSTINGS {
        PAGE_ALIGN
    } else {
        ALIGN
    }
}

#[derive(Clone, Copy, Debug)]
pub struct U32Slice<'a>(pub(crate) &'a [u8]);
impl<'a> U32Slice<'a> {
    pub fn len(self) -> usize {
        self.0.len() / 4
    }

    pub fn is_empty(self) -> bool {
        self.0.is_empty()
    }

    pub fn get(self, i: usize) -> Option<u32> {
        (i < self.len()).then(|| u32_at(self.0, i * 4))
    }

    pub fn iter(self) -> impl ExactSizeIterator<Item = u32> + 'a {
        self.0.as_chunks::<4>().0.iter().map(|b| u32_at(b, 0))
    }

    pub fn partition_point(self, predicate: impl Fn(u32) -> bool) -> usize {
        let (mut low, mut high) = (0, self.len());
        while low < high {
            let mid = low + (high - low) / 2;
            if predicate(u32_at(self.0, mid * 4)) {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        low
    }
}
