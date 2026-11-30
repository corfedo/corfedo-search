mod common;
use common::*;
use corfedo_model::*;
use corfedo_shard::{
    layout::{FILE_RECORD, SYMBOL_RECORD},
    *,
};

fn reject(change: impl FnOnce(&mut Vec<u8>)) {
    let mut bytes = fixture();
    change(&mut bytes);
    assert!(open(&bytes).is_err());
}

fn file_at(bytes: &[u8], ordinal: usize) -> usize {
    let range = section(bytes, 2);
    range.start
        + 8
        + corfedo_shard::u32_at(bytes, range.start + 4).unwrap() as usize * 8
        + ordinal * FILE_RECORD
}

fn symbol_at(bytes: &[u8], ordinal: usize) -> usize {
    section(bytes, 5).start + 8 + ordinal * SYMBOL_RECORD
}
macro_rules! malformed {
    ($name:ident, $change:expr) => {
        #[test]
        fn $name() {
            reject($change);
        }
    };
}
malformed!(bad_magic, |b| b[0] ^= 1);
malformed!(bad_version, |b| put32(b, 8, 2));
malformed!(reserved_header_word, |b| put32(b, 12, 1));
malformed!(reserved_header_tail, |b| put32(b, 20, 1));
malformed!(reserved_directory_flags, |b| put32(b, 28, 1));
malformed!(misaligned_section, |b| {
    let p = section(b, 2).start;
    put64(b, 56, p as u64 + 1);
});
malformed!(nonzero_alignment_padding, |b| {
    let ranges = decode_sections(b).unwrap().1;
    let gap = ranges.windows(2).find(|v| v[0].end < v[1].start).unwrap()[0].end;
    b[gap] = 1;
});
malformed!(excess_alignment_padding, |b| {
    let p = section(b, 2).start;
    put64(b, 56, p as u64 + 8);
});
malformed!(section_overlap, |b| put64(b, 56, 0));
malformed!(trailing_bytes, |b| b.push(0));
malformed!(wrong_section_count, |b| put32(b, 16, 7));
malformed!(wrong_section_id, |b| put32(b, 24, 2));
malformed!(section_size_mismatch, |b| put64(b, 40, u64::MAX));
malformed!(invalid_strings_utf8, |b| {
    let s = section(b, 3).start;
    b[s] = 255;
});
malformed!(invalid_source_utf8, |b| {
    let s = section(b, 10).start;
    b[s] = 255;
});
#[test]
fn content_range_splitting_a_character_is_rejected_at_admission() {
    let bytes = encode_shard(
        &header(),
        vec![input("a.txt", "é"), input("b.txt", "x")],
        records(),
    )
    .unwrap();
    let mut changed = bytes.clone();
    let (first, second) = (file_at(&bytes, 0), file_at(&bytes, 1));
    put32(&mut changed, first + 20, 1);
    put64(&mut changed, first + 40, 1);
    put64(&mut changed, second + 12, 1);
    put32(&mut changed, second + 20, 2);
    put64(&mut changed, second + 40, 2);
    assert!(open(&bytes).is_ok());
    assert!(open_only(&changed).is_ok());
    assert!(admit(&changed).is_err());
}
malformed!(nonzero_page_padding, |b| {
    let gap = section(b, 9).start - 1;
    b[gap] = 1;
});
malformed!(identity_kind, |b| {
    let at = section(b, 1).start;
    put32(b, at, 3);
});
malformed!(identity_revision, |b| {
    let at = section(b, 1).start;
    b[at + 80] ^= 1;
});
malformed!(identity_partition, |b| {
    let at = section(b, 1).start;
    put32(b, at + 72, 2);
});
malformed!(identity_reserved, |b| {
    let at = section(b, 1).start;
    put32(b, at + 76, 1);
});
malformed!(string_range_not_char_boundary, |b| {
    let at = symbol_at(b, 0);
    let start = corfedo_shard::u32_at(b, at).unwrap();
    put32(b, at, start + 4);
    put32(b, at + 4, 1);
});
malformed!(string_range_out_of_bounds, |b| {
    let at = file_at(b, 0);
    put32(b, at, u32::MAX);
});
malformed!(unsorted_paths, |b| {
    let a = file_at(b, 0);
    let c = file_at(b, 1);
    let first = b[a..a + 8].to_vec();
    let last = b[c..c + 8].to_vec();
    b[a..a + 8].copy_from_slice(&last);
    b[c..c + 8].copy_from_slice(&first);
});
malformed!(duplicate_paths, |b| {
    let a = file_at(b, 0);
    let c = file_at(b, 1);
    let path = b[a..a + 8].to_vec();
    b[c..c + 8].copy_from_slice(&path);
});
malformed!(invalid_relative_path, |b| {
    let strings = section(b, 3).start;
    b[strings] = b'/';
});
malformed!(non_tiling_content, |b| {
    let at = file_at(b, 0);
    put64(b, at + 12, 1);
});
malformed!(content_too_large, |b| {
    let at = file_at(b, 0);
    put32(b, at + 20, MAX_FILE_CONTENT_BYTES as u32 + 1);
});
malformed!(non_tiling_lines, |b| {
    let at = file_at(b, 0);
    put32(b, at + 24, 1);
});
malformed!(empty_line_range, |b| {
    let at = file_at(b, 0);
    put32(b, at + 28, 0);
});
malformed!(line_offset_not_zero, |b| {
    let at = section(b, 4).start;
    put32(b, at, 1);
});
malformed!(line_offset_not_increasing, |b| {
    let at = section(b, 4).start;
    put32(b, at + 4, 0);
});
malformed!(line_offset_past_content, |b| {
    let at = section(b, 4).start;
    put32(b, at + 4, u32::MAX);
});
malformed!(non_tiling_symbols, |b| {
    let at = file_at(b, 0);
    put32(b, at + 32, 1);
});
malformed!(symbol_file_disagrees, |b| {
    let at = symbol_at(b, 0);
    put32(b, at + 40, 1);
});
malformed!(bad_symbol_parent, |b| {
    let at = symbol_at(b, 0);
    put32(b, at + 44, 0);
});
malformed!(unknown_symbol_kind, |b| {
    let at = symbol_at(b, 0);
    b[at + 48..at + 50].fill(255);
});
malformed!(symbol_table_reserved_word, |b| {
    let at = section(b, 5).start;
    put32(b, at + 4, 1);
});
malformed!(file_reserved_flags, |b| {
    let at = file_at(b, 0);
    b[at + 10] = 64;
});
malformed!(stored_file_with_symbols, |b| {
    let at = file_at(b, 0);
    b[at + 10] = 1;
});
malformed!(content_omitted_without_stored, |b| {
    let at = file_at(b, 1);
    b[at + 10] = 2;
});
malformed!(file_size_differs_from_content, |b| {
    let at = file_at(b, 1);
    put64(b, at + 40, 1);
});
#[test]
fn content_omitted_record_has_no_content_and_a_size() {
    let omitted = |size_bytes| FileInput {
        content: vec![],
        class: FileClass::Omitted { size_bytes },
        ..input("a.lock", "")
    };
    assert!(encode_shard(&header(), vec![omitted(0)], records()).is_err());
    assert!(
        encode_shard(
            &header(),
            vec![FileInput {
                content: b"x".to_vec(),
                ..omitted(9)
            }],
            records()
        )
        .is_err()
    );
    let bytes = encode_shard(&header(), vec![omitted(9)], records()).unwrap();
    let mut changed = bytes.clone();
    put64(&mut changed, file_at(&bytes, 0) + 40, 0);
    assert!(admit(&bytes).is_ok());
    assert!(open(&changed).is_err());
}
malformed!(language_index_out_of_bounds, |b| {
    let at = file_at(b, 0);
    b[at + 8..at + 10].fill(255);
});
malformed!(language_empty, |b| {
    let at = section(b, 2).start;
    put32(b, at + 12, 0);
});
malformed!(file_count_budget, |b| {
    let at = section(b, 2).start;
    put32(b, at, MAX_FILES as u32 + 1);
});
malformed!(language_count_budget, |b| {
    let at = section(b, 2).start;
    put32(b, at + 4, 1025);
});
malformed!(symbol_count_budget, |b| {
    let at = section(b, 5).start;
    put32(b, at, MAX_SYMBOLS as u32 + 1);
});
malformed!(posting_reserved_word, |b| {
    let at = section(b, 6).start;
    put32(b, at + 12, 1);
});
malformed!(posting_universe, |b| {
    let at = section(b, 9).start;
    put32(b, at, 3);
});
malformed!(posting_block_size, |b| {
    let at = section(b, 7).start;
    put32(b, at + 8, 16);
});
malformed!(posting_list_bytes, |b| {
    // The last arena byte of the content family.
    let end = section(b, 6).end;
    b[end - 1] ^= 0x40;
});
malformed!(posting_count, |b| {
    let at = section(b, 8).start;
    put32(b, at + 24, 1);
});
malformed!(symbol_name_empty, |b| {
    let at = symbol_at(b, 0);
    b[at + 50..at + 52].fill(0);
});
malformed!(symbol_name_past_declaration, |b| {
    let at = symbol_at(b, 0);
    put32(b, at + 24, 1000);
});
malformed!(symbol_header_past_declaration, |b| {
    let at = symbol_at(b, 0);
    put32(b, at + 28, 1000);
});
malformed!(symbol_name_inside_a_character, |b| {
    let at = symbol_at(b, 0);
    assert_eq!(b[at + 50], "Café".len() as u8);
    b[at + 50] -= 1;
});
fn rebuilt(b: &[u8], id: u32, universe: u32, lists: &[(u32, Vec<u32>)]) -> Vec<u8> {
    let postings = encode_postings(universe, SHARD_BLOCK_KEYS, |e| {
        for (k, l) in lists {
            e.push(*k, l.iter().copied());
        }
    })
    .unwrap();
    replace(b, id, postings)
}

#[test]
fn natural_posting_bounds_and_tail_count() {
    let bytes = fixture();
    let reader = open(&bytes).unwrap();
    let files = reader.file_count();
    // More tail postings than files of at least three bytes.
    let tails: Vec<_> = reader
        .content_postings()
        .tail
        .entries()
        .map(|(k, l)| (k, l.iter().collect::<Vec<_>>()))
        .collect();
    let mut extra = tails.clone();
    extra.push((0x00ff_fffe, vec![0]));
    assert!(open(&rebuilt(&bytes, 7, files, &extra)).is_err());
    let mut fewer = tails;
    fewer.pop();
    assert!(open(&rebuilt(&bytes, 7, files, &fewer)).is_err());
    // More symbol postings than trigrams of the symbol names.
    let names: u32 = (0..reader.symbol_count())
        .map(|s| reader.symbol(s).name().len().saturating_sub(2) as u32)
        .sum();
    let symbols = reader.symbol_count();
    let lists: Vec<_> = (0..=names).map(|k| (k, vec![0])).collect();
    assert!(open(&rebuilt(&bytes, 8, symbols, &lists)).is_err());
    // Keys of trigram families stay below 2^24.
    assert!(open(&rebuilt(&bytes, 9, files, &[(1 << 24, vec![0])])).is_err());
    assert!(open(&rebuilt(&bytes, 9, files, &[((1 << 24) - 1, vec![0])])).is_ok());
}

#[test]
fn identity_record_rules() {
    let record = encode_identity(&header()).unwrap();
    assert!(decode_identity(&record).is_ok());
    assert!(decode_identity(&record[..111]).is_err());
    let reject = |at: usize, value: &[u8]| {
        let mut changed = record;
        changed[at..at + value.len()].copy_from_slice(value);
        assert!(decode_identity(&changed).is_err(), "offset {at}");
    };
    reject(0, &0u32.to_le_bytes());
    reject(0, &5u32.to_le_bytes());
    reject(4, &21u32.to_le_bytes());
    reject(4, &16u32.to_le_bytes());
    reject(8, &[0; 16]);
    reject(24, &[0; 16]);
    reject(40, &[0; 16]);
    reject(56, &0u64.to_le_bytes());
    reject(64, &0u32.to_le_bytes());
    reject(68, &1u32.to_le_bytes());
    reject(72, &0u32.to_le_bytes());
    reject(76, &1u32.to_le_bytes());
    reject(80, &[0; 20]);
    reject(100, &[1]);
    let mut dataset = header();
    dataset.kind = ArtifactKind::Dependencies;
    dataset.partition = None;
    let mut record = encode_identity(&dataset).unwrap();
    assert!(decode_identity(&record).is_ok());
    // No artifact kind has the code 3.
    let mut unknown = record;
    unknown[0..4].copy_from_slice(&3u32.to_le_bytes());
    assert!(decode_identity(&unknown).is_err());
    record[72] = 1;
    assert!(decode_identity(&record).is_err());
}

#[test]
fn every_identity_field_is_checked_against_the_reference() {
    let bytes = fixture();
    let at = section(&bytes, 1).start;
    for (offset, value) in [
        (8, vec![0x31; 16]),
        (24, vec![0x32; 16]),
        (40, vec![0x33; 16]),
        (56, 7u64.to_le_bytes().to_vec()),
        (64, 9u32.to_le_bytes().to_vec()),
        (80, vec![0xbb; 20]),
    ] {
        let mut changed = bytes.clone();
        changed[at + offset..at + offset + value.len()].copy_from_slice(&value);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("artifact");
        std::fs::write(&path, &changed).unwrap();
        let mut expected = reference(&changed);
        expected = ArtifactReference::new(
            reference(&bytes).id(),
            reference(&bytes).content().clone(),
            ArtifactKind::Shard,
            expected.format(),
            expected.partition(),
            *expected.sha256(),
            expected.size_bytes(),
            expected.location().clone(),
            expected.resident_bytes(),
        )
        .unwrap();
        assert!(ShardReader::open(&path, &expected).is_err(), "{offset}");
        assert!(ShardReader::admit(&path, &expected).is_err(), "{offset}");
    }
}

#[test]
fn open_skips_source_and_posting_lists_that_admission_checks() {
    let bytes = fixture();
    let mut source = bytes.clone();
    let at = section(&source, 10).start;
    source[at] = 0xff;
    let mut lists = bytes.clone();
    let end = section(&lists, 6).end;
    lists[end - 1] ^= 0x40;
    let mut padding = bytes.clone();
    let gap = section(&padding, 10).start - 1;
    padding[gap] = 1;
    for changed in [&source, &lists, &padding] {
        assert!(open_only(changed).is_ok());
        assert!(admit(changed).is_err());
    }
    let mut strings = bytes.clone();
    let at = section(&strings, 3).start;
    strings[at] = 0xff;
    let mut records = bytes.clone();
    let at = file_at(&records, 0);
    put32(&mut records, at + 28, 0);
    let mut identity = bytes.clone();
    let at = section(&identity, 1).start;
    put32(&mut identity, at + 76, 1);
    let mut header = bytes.clone();
    let at = section(&header, 6).start;
    put32(&mut header, at + 8, 16);
    for changed in [&strings, &records, &identity, &header] {
        assert!(open_only(changed).is_err());
        assert!(admit(changed).is_err());
    }
}

#[test]
fn checksum_and_reference_size_mismatch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("artifact");
    let bytes = fixture();
    let mut changed = bytes.clone();
    let at = section(&changed, 10).start;
    changed[at] = b'S';
    std::fs::write(&path, changed).unwrap();
    assert!(ShardReader::admit(&path, &reference(&bytes)).is_err());
    std::fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
    assert!(ShardReader::admit(&path, &reference(&bytes)).is_err());
    assert!(ShardReader::open(&path, &reference(&bytes)).is_err());
}

/// A container with `sections` written at `alignment` behind a JSON identity.
fn legacy(sections: Vec<Vec<u8>>, header_word: u32, alignment: usize) -> Vec<u8> {
    let mut bytes = MAGIC.to_vec();
    for n in [1u32, header_word, sections.len() as u32, 0] {
        bytes.extend(n.to_le_bytes());
    }
    let mut offset = 24 + sections.len() * 24;
    let mut offsets = Vec::new();
    for (i, s) in sections.iter().enumerate() {
        offset = offset.next_multiple_of(alignment);
        offsets.push(offset);
        bytes.extend((i as u32 + 1).to_le_bytes());
        bytes.extend(0u32.to_le_bytes());
        bytes.extend((offset as u64).to_le_bytes());
        bytes.extend((s.len() as u64).to_le_bytes());
        offset += s.len();
    }
    for (s, offset) in sections.into_iter().zip(offsets) {
        bytes.resize(offset, 0);
        bytes.extend(s);
    }
    bytes
}

fn json_identity() -> Vec<u8> {
    let h = header();
    format!(
        r#"{{"content":{{"tenant_id":"{}","repository_id":42,"build":{{"build_id":"{}","attempt":3}},"revision":"{}"}},"artifact_id":"{}","kind":"Shard","partition":{{"ordinal":0,"count":1}}}}"#,
        h.content.tenant_id,
        h.content.build.build_id,
        h.content.revision.as_str(),
        h.artifact_id
    )
    .into_bytes()
}

#[test]
fn earlier_layouts_and_json_identities_are_rejected() {
    // Five sections behind header word 3.
    let five = legacy(
        vec![
            json_identity(),
            b"[]".to_vec(),
            vec![],
            0u32.to_le_bytes().to_vec(),
            0u32.to_le_bytes().to_vec(),
        ],
        3,
        1,
    );
    assert!(open_only(&five).is_err());
    // Eight sections, eight-byte aligned, JSON identity.
    let eight = legacy(
        (0..8)
            .map(|i| if i == 0 { json_identity() } else { vec![0; 8] })
            .collect(),
        0,
        8,
    );
    assert!(open_only(&eight).is_err());
    // The current layout with a JSON identity in place of the record.
    let bytes = fixture();
    let (_, ranges) = decode_sections(&bytes).unwrap();
    let mut sections: Vec<Vec<u8>> = ranges.iter().map(|r| bytes[r.clone()].to_vec()).collect();
    sections[0] = json_identity();
    let mut current = MAGIC.to_vec();
    for n in [1u32, 0, layout::SHARD_SECTIONS as u32, 0] {
        current.extend(n.to_le_bytes());
    }
    let mut offset: usize = 24 + layout::SHARD_SECTIONS * 24;
    let mut offsets = Vec::new();
    for (i, s) in sections.iter().enumerate() {
        offset = offset.next_multiple_of(if i >= 5 { 4096 } else { 8 });
        offsets.push(offset);
        current.extend((i as u32 + 1).to_le_bytes());
        current.extend(0u32.to_le_bytes());
        current.extend((offset as u64).to_le_bytes());
        current.extend((s.len() as u64).to_le_bytes());
        offset += s.len();
    }
    for (s, offset) in sections.into_iter().zip(offsets) {
        current.resize(offset, 0);
        current.extend(s);
    }
    assert!(open_only(&current).is_err());
    assert!(admit(&current).is_err());
}
