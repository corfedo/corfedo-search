//! Deterministic fixed-record shard encoding and build-time declaration retention.
//! Postings are collected as `key << 32 | ordinal` pairs, sorted once per family; token
//! postings as one record per distinct key, file and field, sorted once after the other
//! families are encoded.
use crate::{
    ArtifactHeader, MAX_ARTIFACT_BYTES, MAX_FILE_CONTENT_BYTES, MAX_FILE_LINES, MAX_FILE_SYMBOLS,
    MAX_FILES, MAX_METADATA_BYTES, MAX_SYMBOLS, SHARD_BLOCK_KEYS, TokenField, encode_postings,
    encode_sections, encode_tokens,
    grams::{quadgram_keys, tail_key, trigram_keys, unit_count, unit_range},
    layout::*,
    shard::{declares_name, kind_from_code},
    tokens::{KeyScratch, field_entries, token_key_order},
};
use anyhow::{Result, ensure};
use corfedo_extract::{ExtractedSymbol, languages::SourceGeometry};
use corfedo_model::{ArtifactKind, RepositoryPath};
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone)]
pub struct FileInput {
    pub path: RepositoryPath,
    pub language: String,
    pub content: Vec<u8>,
    pub symbols: Vec<ExtractedSymbol>,
    pub class: FileClass,
}

/// How a file's content is kept and searched.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FileClass {
    /// Content, symbols and path are searched.
    #[default]
    Searched,
    /// The content is kept for reading; only the path is searched. The file has no symbols.
    Stored,
    /// A stored file above the file limit: path and size, no content.
    Omitted { size_bytes: u64 },
}

impl FileClass {
    pub(crate) fn flags(self) -> u16 {
        match self {
            Self::Searched => 0,
            Self::Stored => FILE_STORED,
            Self::Omitted { .. } => FILE_STORED | FILE_CONTENT_OMITTED,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetainedSymbol {
    pub declaration: ExtractedSymbol,
    pub parent: Option<u32>,
}

pub fn line_offsets(bytes: &[u8]) -> Vec<u32> {
    source_line_offsets(bytes).collect()
}

fn source_line_offsets(bytes: &[u8]) -> impl Iterator<Item = u32> + '_ {
    std::iter::once(0).chain(
        bytes
            .iter()
            .enumerate()
            .filter(|(_, b)| **b == b'\n')
            .map(|(i, _)| (i + 1) as u32),
    )
}

/// Whether a declaration's name lies in it within the record's name length, and its header ends
/// between the name's end and the declaration's end, all on character boundaries.
pub fn name_geometry_valid(s: &ExtractedSymbol, content: &[u8]) -> bool {
    let boundary = |i: u32| {
        (i as usize) == content.len() || content.get(i as usize).is_some_and(|b| b & 0xc0 != 0x80)
    };
    s.byte_start <= s.name_start
        && s.name_start < s.name_end
        && s.name_end <= s.header_end
        && s.header_end <= s.byte_end
        && s.name_end - s.name_start <= u32::from(u16::MAX)
        && boundary(s.name_start)
        && boundary(s.name_end)
        && boundary(s.header_end)
}

/// Assigns ordinals after geometry validation. Equal ranges do not parent each other.
pub fn retain_symbols(mut symbols: Vec<ExtractedSymbol>, content: &[u8]) -> Vec<RetainedSymbol> {
    let geometry = SourceGeometry::new(content);
    symbols.retain(|s| {
        geometry.as_ref().is_some_and(|g| g.contains(s)) && name_geometry_valid(s, content)
    });
    symbols.sort_by(|a, b| {
        (
            a.byte_start,
            std::cmp::Reverse(a.byte_end),
            &a.name,
            a.symbol_type,
        )
            .cmp(&(
                b.byte_start,
                std::cmp::Reverse(b.byte_end),
                &b.name,
                b.symbol_type,
            ))
    });
    symbols.dedup_by(|a, b| a.same_declaration(b));
    let mut out: Vec<RetainedSymbol> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    for s in symbols {
        while let Some(&i) = stack.last() {
            let p = &out[i].declaration;
            if p.byte_end <= s.byte_start || p.byte_end < s.byte_end {
                stack.pop();
            } else {
                break;
            }
        }
        let equal = stack.last().is_some_and(|&i| {
            let p = &out[i].declaration;
            p.byte_start == s.byte_start && p.byte_end == s.byte_end
        });
        let parent = stack
            .iter()
            .rev()
            .find(|&&i| {
                let p = &out[i].declaration;
                p.byte_start < s.byte_start || p.byte_end > s.byte_end
            })
            .map(|&i| i as u32);
        let i = out.len();
        out.push(RetainedSymbol {
            declaration: s,
            parent,
        });
        if !equal {
            stack.push(i);
        }
    }
    out
}

/// Strings arena with first-use placement; the map only answers lookups, so the arena
/// order does not depend on hashing.
#[derive(Default)]
struct Strings<'a> {
    bytes: Vec<u8>,
    ranges: HashMap<&'a str, (u32, u32)>,
}

impl<'a> Strings<'a> {
    fn intern(&mut self, text: &'a str) -> Result<(u32, u32)> {
        if text.is_empty() {
            return Ok((0, 0));
        }
        if let Some(&range) = self.ranges.get(text) {
            return Ok(range);
        }
        ensure!(
            text.len() <= MAX_STRINGS_BYTES - self.bytes.len(),
            "string arena budget"
        );
        let range = (self.bytes.len() as u32, text.len() as u32);
        self.bytes.extend_from_slice(text.as_bytes());
        self.ranges.insert(text, range);
        Ok(range)
    }
}

fn string_record(out: &mut Vec<u8>, range: (u32, u32)) {
    out.extend(range.0.to_le_bytes());
    out.extend(range.1.to_le_bytes());
}

/// Appends `key << 32 | ordinal` for each distinct key in `scratch`.
fn add_distinct(pairs: &mut Vec<u64>, scratch: &mut Vec<u32>, ordinal: u32) {
    scratch.sort_unstable();
    scratch.dedup();
    pairs.extend(
        scratch
            .iter()
            .map(|&key| (u64::from(key) << 32) | u64::from(ordinal)),
    );
}

/// Adds the distinct quadgram keys of each content posting unit of searched file `ordinal`:
/// unit 0 is `ordinal`, the further units are numbered from `further` on, which advances past
/// them.
fn add_units(
    pairs: &mut Vec<u64>,
    scratch: &mut Vec<u32>,
    content: &[u8],
    ordinal: u32,
    further: &mut u32,
) {
    let count = unit_count(content.len());
    for k in 0..count {
        scratch.clear();
        scratch.extend(quadgram_keys(&content[unit_range(k, content.len())]));
        add_distinct(
            pairs,
            scratch,
            if k == 0 { ordinal } else { *further + k - 1 },
        );
    }
    *further += count - 1;
}

/// Encodes sorted `key << 32 | ordinal` pairs; each run of equal keys is one list.
pub(crate) fn encode_pairs(universe: u32, pairs: &mut [u64]) -> Result<Vec<u8>> {
    pairs.sort_unstable();
    let pairs = &*pairs;
    encode_postings(universe, SHARD_BLOCK_KEYS, |encoder| {
        for run in pairs.chunk_by(|a, b| a >> 32 == b >> 32) {
            encoder.push((run[0] >> 32) as u32, run.iter().map(|p| *p as u32));
        }
    })
}

/// One distinct key of a file's field: the key's offset in Source (content) or Strings (the
/// other fields), its length, the file, the field's bit and, for content, the key's number of
/// positions in the file.
#[derive(Clone, Copy)]
struct TokenRecord {
    at: u32,
    file: u32,
    count: u32,
    len: u8,
    field: u8,
}

const _: () = assert!(std::mem::size_of::<TokenRecord>() == 16);
/// The byte range of the file name of `path` before its first `.`
/// ([`corfedo_scoring::path_stem`]).
pub(crate) fn stem_range(path: &str) -> std::ops::Range<usize> {
    let start = path.rfind('/').map_or(0, |i| i + 1);
    start..start + corfedo_scoring::path_stem(path).len()
}

/// Calls `record` for each distinct key of each field of every file, in file order, from the
/// encoded file table, Strings, symbol table and Source.
fn token_records(
    files: &[u8],
    strings: &[u8],
    symbols: &[u8],
    source: &[u8],
    scratch: &mut KeyScratch,
    mut record: impl FnMut(TokenRecord),
) -> Result<()> {
    let files_at = align_up(8 + u32_at(files, 4) as usize * 8);
    for file in 0..u32_at(files, 0) {
        let f = &files[files_at + file as usize * FILE_RECORD..][..FILE_RECORD];
        let entry_of = |field: TokenField| {
            let bit = field.bit();
            move |at: u32, len: u8, count: u32| TokenRecord {
                at,
                file,
                count,
                len,
                field: bit,
            }
        };
        if u16_at(f, 10) & FILE_STORED == 0 {
            let start = u64_at(f, 12) as usize;
            let entry = entry_of(TokenField::Content);
            field_entries(
                source,
                std::iter::once(start..start + u32_at(f, 20) as usize),
                scratch,
                |at, len, count| record(entry(at, len, count)),
            );
        }
        let symbol_start = u32_at(f, 32);
        let names = (symbol_start..symbol_start + u32_at(f, 36)).filter_map(|ordinal| {
            let s = &symbols[8 + ordinal as usize * SYMBOL_RECORD..][..SYMBOL_RECORD];
            let (offset, len) = (u32_at(s, 0) as usize, u32_at(s, 4) as usize);
            declares_name(kind_from_code(u16_at(s, 48))).then_some(offset..offset + len)
        });
        let entry = entry_of(TokenField::Declared);
        field_entries(strings, names, scratch, |at, len, count| {
            record(entry(at, len, count))
        });
        let (offset, len) = (u32_at(f, 0) as usize, u32_at(f, 4) as usize);
        let stem = stem_range(std::str::from_utf8(&strings[offset..offset + len])?);
        let entry = entry_of(TokenField::File);
        field_entries(
            strings,
            std::iter::once(offset + stem.start..offset + stem.end),
            scratch,
            |at, len, count| record(entry(at, len, count)),
        );
        let entry = entry_of(TokenField::Path);
        field_entries(
            strings,
            std::iter::once(offset..offset + len),
            scratch,
            |at, len, count| record(entry(at, len, count)),
        );
    }
    Ok(())
}

/// Encodes the token postings of a shard from its encoded file table, Strings, symbol table and
/// Source: one 16-byte record per distinct key, file and field, counted first so the record
/// array is allocated once, then sorted by key, field and file.
pub(crate) fn encode_token_postings(
    files: &[u8],
    strings: &[u8],
    symbols: &[u8],
    source: &[u8],
) -> Result<Vec<u8>> {
    let mut scratch = KeyScratch::default();
    let mut count = 0usize;
    token_records(files, strings, symbols, source, &mut scratch, |_| {
        count += 1
    })?;
    let mut records = Vec::with_capacity(count);
    token_records(files, strings, symbols, source, &mut scratch, |r| {
        records.push(r)
    })?;
    drop(scratch);
    let key = |r: &TokenRecord| {
        let arena = if r.field == TokenField::Content.bit() {
            source
        } else {
            strings
        };
        &arena[r.at as usize..r.at as usize + r.len as usize]
    };
    records.sort_unstable_by(|a, b| {
        token_key_order(key(a), key(b))
            .then(a.field.cmp(&b.field))
            .then(a.file.cmp(&b.file))
    });
    encode_tokens(u32_at(files, 0), |encoder| {
        for run in records.chunk_by(|a, b| key(a) == key(b)) {
            for list in run.chunk_by(|a, b| a.field == b.field) {
                let field = TokenField::from_bit(list[0].field).expect("token field");
                encoder.push(key(&list[0]), field, list.iter().map(|r| (r.file, r.count)));
            }
        }
    })
}

/// Encodes a shard of `inputs`. `module_records` is section 12: the build's module records in
/// partition 0, at most `MAX_METADATA_BYTES`, and empty in every other partition.
pub fn encode_shard(
    header: &ArtifactHeader,
    mut inputs: Vec<FileInput>,
    module_records: Vec<u8>,
) -> Result<Vec<u8>> {
    ensure!(header.kind == ArtifactKind::Shard, "shard kind");
    header.validate()?;
    ensure!(
        if header.partition.is_some_and(|p| p.ordinal() == 0) {
            module_records.len() <= MAX_METADATA_BYTES
        } else {
            module_records.is_empty()
        },
        "module records length"
    );

    // Files are written in path order, and no path may also be the directory of another.
    inputs.sort_by(|a, b| a.path.cmp(&b.path));
    ensure!(inputs.len() <= MAX_FILES, "file count budget");
    let file_count = inputs.len() as u32;
    ensure!(
        inputs.windows(2).all(|w| w[0].path != w[1].path),
        "duplicate file path"
    );
    {
        let paths: HashSet<&str> = inputs.iter().map(|f| f.path.as_str()).collect();
        ensure!(
            paths.iter().all(|path| !path
                .match_indices('/')
                .any(|(i, _)| paths.contains(&path[..i]))),
            "file/directory conflict"
        );
    }

    // Check each file's content and class, and select the symbols the shard stores.
    let mut retained = Vec::with_capacity(inputs.len());
    let mut symbol_total = 0usize;
    for input in &mut inputs {
        ensure!(
            input.content.len() <= MAX_FILE_CONTENT_BYTES,
            "file byte budget"
        );
        std::str::from_utf8(&input.content)?;
        ensure!(
            input.class == FileClass::Searched || input.symbols.is_empty(),
            "stored file symbols"
        );
        if let FileClass::Omitted { size_bytes } = input.class {
            ensure!(
                input.content.is_empty() && size_bytes > 0,
                "omitted file content"
            );
        }
        let symbols = retain_symbols(std::mem::take(&mut input.symbols), &input.content);
        ensure!(
            symbols.len() <= MAX_FILE_SYMBOLS,
            "file metadata count budget"
        );
        symbol_total += symbols.len();
        ensure!(symbol_total <= MAX_SYMBOLS, "symbol count budget");
        retained.push(symbols);
    }

    // Contents leave the inputs so each is released once copied into Source.
    let contents: Vec<Vec<u8>> = inputs
        .iter_mut()
        .map(|f| std::mem::take(&mut f.content))
        .collect();

    // The language table holds each language name once, sorted; file records refer to it by index.
    let languages: BTreeSet<&str> = inputs.iter().map(|f| f.language.as_str()).collect();
    ensure!(
        languages.len() <= crate::shard::MAX_LANGUAGES
            && languages.iter().all(|l| !l.is_empty() && l.len() <= 128),
        "language table"
    );
    let language_ids: HashMap<&str, u16> = languages
        .iter()
        .enumerate()
        .map(|(i, l)| (*l, i as u16))
        .collect();

    let mut strings = Strings::default();
    for input in &inputs {
        strings.intern(input.path.as_str())?;
        strings.intern(&input.language)?;
    }

    // Files section header: file and language counts and the language name references, padded to
    // the alignment of the file records.
    let mut files =
        Vec::with_capacity(align_up(8 + languages.len() * 8) + inputs.len() * FILE_RECORD);
    files.extend((inputs.len() as u32).to_le_bytes());
    files.extend((languages.len() as u32).to_le_bytes());
    for language in &languages {
        string_record(&mut files, strings.intern(language)?);
    }
    files.resize(align_up(files.len()), 0);

    let source_len: usize = contents.iter().map(Vec::len).sum();
    ensure!(source_len as u64 <= MAX_ARTIFACT_BYTES, "source budget");
    let mut source = Vec::with_capacity(source_len);
    let mut lines = Vec::new();
    let mut symbols = Vec::with_capacity(8 + symbol_total * SYMBOL_RECORD);
    symbols.extend((symbol_total as u32).to_le_bytes());
    symbols.extend(0u32.to_le_bytes());
    let (mut content_pairs, mut tail_pairs, mut symbol_pairs, mut path_pairs) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut scratch = Vec::new();
    let mut symbol_count = 0u32;
    let mut units = file_count;

    // Per file: append its line offsets, file record, symbol records and content, and collect its
    // posting keys.
    for (ordinal, ((input, retained), content)) in
        inputs.iter().zip(&retained).zip(contents).enumerate()
    {
        let ordinal = ordinal as u32;
        let line_start = (lines.len() / 4) as u32;
        let mut line_count = 0u32;
        for line in source_line_offsets(&content) {
            lines.extend(line.to_le_bytes());
            line_count += 1;
        }
        ensure!(
            line_count as usize <= MAX_FILE_LINES,
            "file metadata count budget"
        );

        // File record: path, language, flags, content start, content length, line range, symbol
        // range and size.
        string_record(&mut files, strings.intern(input.path.as_str())?);
        files.extend(language_ids[input.language.as_str()].to_le_bytes());
        let traits = trait_flags(corfedo_scoring::file_traits(input.path.as_str()));
        files.extend((input.class.flags() | traits).to_le_bytes());
        files.extend((source.len() as u64).to_le_bytes());
        for value in [
            content.len() as u32,
            line_start,
            line_count,
            symbol_count,
            retained.len() as u32,
        ] {
            files.extend(value.to_le_bytes());
        }
        let size_bytes = match input.class {
            FileClass::Omitted { size_bytes } => size_bytes,
            _ => content.len() as u64,
        };
        files.extend(size_bytes.to_le_bytes());

        if input.class == FileClass::Searched {
            add_units(
                &mut content_pairs,
                &mut scratch,
                &content,
                ordinal,
                &mut units,
            );
            if let Some(tail) = tail_key(&content) {
                tail_pairs.push((u64::from(tail) << 32) | u64::from(ordinal));
            }
        }
        scratch.clear();
        scratch.extend(trigram_keys(input.path.as_str().as_bytes()));
        add_distinct(&mut path_pairs, &mut scratch, ordinal);

        for retained in retained {
            let s = &retained.declaration;
            string_record(&mut symbols, strings.intern(&s.name)?);
            string_record(
                &mut symbols,
                strings.intern(s.qualified_name.as_deref().unwrap_or(""))?,
            );
            for value in [
                s.byte_start,
                s.byte_end,
                s.name_start - s.byte_start,
                s.header_end - s.name_end,
                s.start_line,
                s.end_line,
                ordinal,
                retained.parent.unwrap_or(NO_PARENT),
            ] {
                symbols.extend(value.to_le_bytes());
            }
            symbols.extend(crate::shard::kind_code(s.symbol_type).to_le_bytes());
            symbols.extend(((s.name_end - s.name_start) as u16).to_le_bytes());
            scratch.clear();
            scratch.extend(trigram_keys(s.name.as_bytes()));
            add_distinct(&mut symbol_pairs, &mut scratch, symbol_count);
            symbol_count += 1;
        }
        source.extend_from_slice(&content);
    }

    // Each posting family is encoded and its keys released before the next.
    let content = encode_pairs(units, &mut content_pairs)?;
    drop(content_pairs);
    let tail = encode_pairs(file_count, &mut tail_pairs)?;
    drop(tail_pairs);
    let symbol = encode_pairs(symbol_count, &mut symbol_pairs)?;
    drop(symbol_pairs);
    let path = encode_pairs(file_count, &mut path_pairs)?;
    drop(path_pairs);

    let tokens = encode_token_postings(&files, &strings.bytes, &symbols, &source)?;
    let bytes = encode_sections(
        header,
        &[
            files,
            strings.bytes,
            lines,
            symbols,
            content,
            tail,
            symbol,
            path,
            source,
            tokens,
            module_records,
        ],
    )?;

    #[cfg(debug_assertions)]
    crate::verify_artifact_semantics(&bytes)?;
    Ok(bytes)
}
