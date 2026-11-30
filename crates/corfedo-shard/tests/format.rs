mod common;
use common::*;
use corfedo_model::*;
use corfedo_shard::{layout::*, *};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;

type Lists = BTreeMap<u32, Vec<u32>>;
fn lists(index: PostingIndex<'_>) -> Lists {
    index
        .entries()
        .map(|(k, l)| (k, l.iter().collect()))
        .collect()
}

fn oracle<'a>(texts: impl Iterator<Item = &'a [u8]>, keys: fn(&[u8]) -> Vec<u32>) -> Lists {
    let mut out = Lists::new();
    for (ordinal, text) in texts.enumerate() {
        for key in keys(text) {
            let list = out.entry(key).or_default();
            if list.last() != Some(&(ordinal as u32)) {
                list.push(ordinal as u32);
            }
        }
    }
    out
}

fn naive_keys(text: &[u8], n: usize) -> Vec<u32> {
    let mut keys: Vec<u32> = text
        .windows(n)
        .map(|w| {
            w.iter()
                .fold(0, |k, b| (k << 8) | u32::from(b.to_ascii_lowercase()))
        })
        .collect();
    keys.sort_unstable();
    keys.dedup();
    keys
}

#[test]
fn round_trip_every_file_and_symbol_field() {
    let mut inputs = vec![
        input("a.rs", "struct Café;\nimpl Café { fn run() {} }\n"),
        input("b.txt", "東京"),
        input("c.txt", ""),
    ];
    inputs[0].symbols[0].qualified_name = Some(String::new());
    let bytes = encode_shard(&header(), inputs.clone(), records()).unwrap();
    verify_artifact_semantics(&bytes).unwrap();
    let reader = open(&bytes).unwrap();
    assert_eq!(reader.header(), &header());
    assert_eq!(reader.file_count(), inputs.len() as u32);
    assert_eq!(reader.mapped_bytes(), bytes.len() as u64);
    let mut symbol_ordinal = 0;
    for (ordinal, input) in inputs.iter().enumerate() {
        let file = reader.file(ordinal as u32);
        assert_eq!(file.ordinal(), ordinal as u32);
        assert_eq!(file.path(), input.path.as_str());
        assert_eq!(file.language(), input.language);
        assert_eq!(file.content(), input.content);
        assert_eq!(file.content_len() as usize, input.content.len());
        assert_eq!(
            file.line_offsets().iter().collect::<Vec<_>>(),
            line_offsets(&input.content)
        );
        let retained = retain_symbols(input.symbols.clone(), &input.content);
        assert_eq!(
            file.symbols(),
            symbol_ordinal..symbol_ordinal + retained.len() as u32
        );
        for (local, expected) in retained.iter().enumerate() {
            let symbol = reader.symbol(symbol_ordinal + local as u32);
            let s = &expected.declaration;
            assert_eq!(symbol.name(), s.name);
            assert_eq!(symbol.name_bytes(), s.name.as_bytes());
            assert_eq!(
                symbol.qualified_name(),
                s.qualified_name.as_deref().filter(|s| !s.is_empty())
            );
            assert_eq!(symbol.kind(), s.symbol_type);
            assert_eq!(symbol.file(), ordinal as u32);
            assert_eq!(symbol.local_index(), local as u32);
            assert_eq!(symbol.parent(), expected.parent);
            assert_eq!(symbol.lines(), (s.start_line, s.end_line));
            assert_eq!(
                (symbol.byte_range().start(), symbol.byte_range().end()),
                (s.byte_start as u64, s.byte_end as u64)
            );
            assert_eq!(symbol.path(), input.path.as_str());
            assert_eq!(symbol.language(), input.language);
        }
        symbol_ordinal += retained.len() as u32;
    }
    assert_eq!(reader.symbol_count(), symbol_ordinal);
    let contents = || inputs.iter().map(|f| f.content.as_slice());
    let postings = reader.content_postings();
    assert_eq!(
        lists(postings.quad),
        oracle(contents(), |t| naive_keys(t, 4))
    );
    assert_eq!(
        lists(postings.tail),
        oracle(contents(), |t| if t.len() >= 3 {
            naive_keys(&t[t.len() - 3..], 3)
        } else {
            vec![]
        })
    );
    assert_eq!(
        lists(reader.path_postings()),
        oracle(inputs.iter().map(|f| f.path.as_str().as_bytes()), |t| {
            naive_keys(t, 3)
        })
    );
    let names: Vec<_> = (0..reader.symbol_count())
        .map(|s| reader.symbol(s).name_bytes())
        .collect();
    assert_eq!(
        lists(reader.symbol_postings()),
        oracle(names.into_iter(), |t| naive_keys(t, 3))
    );
}

#[test]
fn identity_record_round_trips_every_kind_and_revision_length() {
    for kind in [
        ArtifactKind::Shard,
        ArtifactKind::Dependencies,
        ArtifactKind::BuildManifest,
        ArtifactKind::Credentials,
    ] {
        for revision in [
            "0123456789abcdef0123456789abcdef01234567".to_owned(),
            "f".repeat(64),
        ] {
            let mut h = header();
            h.kind = kind;
            h.partition = (kind == ArtifactKind::Shard).then(|| Partition::new(2, 5).unwrap());
            h.content.revision = SourceRevision::new(revision.clone()).unwrap();
            let record = encode_identity(&h).unwrap();
            assert_eq!(record.len(), IDENTITY_RECORD);
            assert_eq!(
                u32::from_le_bytes(record[4..8].try_into().unwrap()) as usize,
                revision.len() / 2
            );
            assert_eq!(decode_identity(&record).unwrap(), h);
        }
    }
}

#[test]
fn posting_sections_and_source_start_on_page_boundaries() {
    let bytes = fixture();
    let (_, ranges) = decode_sections(&bytes).unwrap();
    assert_eq!(ranges.len(), SHARD_SECTIONS);
    for (i, range) in ranges.iter().enumerate() {
        let id = i as u32 + 1;
        let alignment = if id >= SECTION_CONTENT_POSTINGS {
            PAGE_ALIGN
        } else {
            ALIGN
        };
        assert_eq!(range.start % alignment, 0, "section {id}");
    }
    assert_eq!(ranges[0].len(), IDENTITY_RECORD);
    assert_eq!(ranges[0].start, 24 + SHARD_SECTIONS * 24);
    assert_eq!(ranges[SHARD_SECTIONS - 1].end, bytes.len());
}

#[test]
fn string_interning_is_deterministic_and_shares_identical_ranges() {
    let a = input("a.rs", "fn shared() {}\n");
    let b = input("b.rs", "fn shared() {}\n");
    let bytes = encode_shard(&header(), vec![b.clone(), a.clone()], records()).unwrap();
    assert_eq!(
        bytes,
        encode_shard(&header(), vec![a, b], records()).unwrap()
    );
    let symbols = section(&bytes, 5);
    assert_eq!(
        &bytes[symbols.start + 8..symbols.start + 16],
        &bytes[symbols.start + 8 + SYMBOL_RECORD..symbols.start + 16 + SYMBOL_RECORD]
    );
}

#[test]
fn stored_files_keep_content_and_path_postings_only() {
    let stored = FileInput {
        class: FileClass::Stored,
        ..input("Cargo.lock", "name = \"serde\"\n")
    };
    let omitted = FileInput {
        content: vec![],
        class: FileClass::Omitted {
            size_bytes: 9 << 20,
        },
        ..input("yarn.lock", "")
    };
    let bytes = encode_shard(
        &header(),
        vec![stored, omitted, input("a.rs", "fn serde() {}\n")],
        records(),
    )
    .unwrap();
    let reader = admit(&bytes).unwrap();
    let (lock, yarn, source) = (reader.file(0), reader.file(2), reader.file(1));
    assert_eq!(
        (lock.path(), source.path(), yarn.path()),
        ("Cargo.lock", "a.rs", "yarn.lock")
    );
    assert!(lock.stored() && !lock.content_omitted());
    assert_eq!(lock.content(), b"name = \"serde\"\n");
    assert!(lock.searchable_content().is_empty());
    assert_eq!(lock.size_bytes(), lock.content_len() as u64);
    assert!(yarn.stored() && yarn.content_omitted());
    assert_eq!((yarn.content_len(), yarn.size_bytes()), (0, 9 << 20));
    assert!(!source.stored() && source.searchable_content() == source.content());
    assert_eq!(source.size_bytes(), source.content_len() as u64);
    let content = lists(reader.content_postings().quad);
    assert!(content.iter().all(|(_, files)| files == &vec![1]));
    assert_eq!(lists(reader.content_postings().tail).len(), 1);
    let paths = lists(reader.path_postings());
    for ordinal in 0..3 {
        assert!(paths.iter().any(|(_, files)| files.contains(&ordinal)));
    }
    verify_artifact_semantics(&bytes).unwrap();
}

#[test]
fn file_records_store_the_path_traits() {
    use corfedo_scoring::{FileTraits, file_traits};
    let paths = [
        ("src/lib.rs", FileTraits::default()),
        (
            "tests/run.rs",
            FileTraits {
                test: true,
                ..Default::default()
            },
        ),
        (
            "dist/app.js",
            FileTraits {
                generated: true,
                ..Default::default()
            },
        ),
        (
            "vendor/pkg/a_test.go",
            FileTraits {
                test: true,
                vendor: true,
                ..Default::default()
            },
        ),
        (
            "Assets/Logo.PNG",
            FileTraits {
                binary: true,
                ..Default::default()
            },
        ),
    ];
    // The documented record bits.
    assert_eq!(
        [
            layout::FILE_TRAIT_TEST,
            layout::FILE_TRAIT_GENERATED,
            layout::FILE_TRAIT_VENDOR,
            layout::FILE_TRAIT_BINARY
        ],
        [4, 8, 16, 32]
    );
    let mut stored = input("Cargo.lock", "name = \"serde\"\n");
    stored.class = FileClass::Stored;
    let mut stored_vendor = input("vendor/Cargo.lock", "name = \"serde\"\n");
    stored_vendor.class = FileClass::Stored;
    let omitted_test = FileInput {
        content: vec![],
        class: FileClass::Omitted {
            size_bytes: 9 << 20,
        },
        ..input("tests/data/orders.json", "")
    };
    let inputs = paths
        .iter()
        .map(|(path, _)| input(path, "text\n"))
        .chain([stored, stored_vendor, omitted_test])
        .collect();
    let bytes = encode_shard(&header(), inputs, records()).unwrap();
    verify_artifact_semantics(&bytes).unwrap();
    let reader = open(&bytes).unwrap();
    for ordinal in 0..reader.file_count() {
        let file = reader.file(ordinal);
        assert_eq!(file.traits(), file_traits(file.path()), "{}", file.path());
    }
    let file = |path: &str| {
        (0..reader.file_count())
            .map(|o| reader.file(o))
            .find(|f| f.path() == path)
            .unwrap()
    };
    for (path, traits) in paths {
        assert_eq!(file(path).traits(), traits, "{path}");
    }
    let lock = file("Cargo.lock");
    assert!(lock.stored() && lock.traits() == FileTraits::default());
    let vendored = file("vendor/Cargo.lock");
    assert!(vendored.stored() && !vendored.content_omitted());
    assert_eq!(
        vendored.traits(),
        FileTraits {
            vendor: true,
            ..Default::default()
        }
    );
    let omitted = file("tests/data/orders.json");
    assert!(omitted.content_omitted());
    assert_eq!(
        omitted.traits(),
        FileTraits {
            test: true,
            ..Default::default()
        }
    );
}

#[test]
fn empty_shard_has_every_posting_family() {
    let bytes = encode_shard(&header(), vec![], records()).unwrap();
    let reader = open(&bytes).unwrap();
    assert_eq!(reader.file_count(), 0);
    assert_eq!(reader.symbol_count(), 0);
    assert_eq!(reader.content_postings().quad.key_count(), 0);
    assert_eq!(reader.content_postings().tail.key_count(), 0);
    assert_eq!(reader.symbol_postings().key_count(), 0);
    assert_eq!(reader.path_postings().key_count(), 0);
    assert_eq!(reader.numeric_totals(), (0, 0, 0));
    assert_eq!(reader.mapped_bytes(), bytes.len() as u64);
}

#[test]
fn symbol_ordinals_map_directly_across_empty_files() {
    let bytes = encode_shard(
        &header(),
        vec![
            input("a.txt", ""),
            input("b.rs", "fn first() {}\nfn second() {}\n"),
            input("c.txt", ""),
            input("d.rs", "fn third() {}\n"),
            input("e.txt", ""),
        ],
        records(),
    )
    .unwrap();
    let reader = open(&bytes).unwrap();
    let mut next = 0;
    for ordinal in 0..reader.file_count() {
        let file = reader.file(ordinal);
        assert_eq!(file.symbols().start, next);
        for symbol in file.symbols() {
            assert_eq!(reader.symbol(symbol).file(), ordinal);
        }
        next = file.symbols().end;
    }
    assert_eq!(next, 3);
    assert_eq!(reader.symbol_count(), next);
}

#[test]
fn reader_survives_unlink_and_unique_replacement_commit() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old");
    let bytes = fixture();
    write_artifact(&old, &bytes).unwrap();
    std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o444)).unwrap();
    let reader = ShardReader::open(&old, &reference(&bytes)).unwrap();
    std::fs::remove_file(&old).unwrap();
    let new = dir.path().join("new");
    let replacement =
        encode_shard(&header(), vec![input("x.txt", "replacement")], records()).unwrap();
    write_artifact(&new, &replacement).unwrap();
    let other = ShardReader::open(&new, &reference(&replacement)).unwrap();
    assert_eq!(
        reader.file(0).content(),
        b"struct Caf\xc3\xa9;\nimpl Caf\xc3\xa9 { fn run() {} }\n"
    );
    assert_eq!(reader.symbol(0).name(), "Café");
    assert_eq!(other.file(0).content(), b"replacement");
}

#[test]
fn utf8_sequences_cross_hashing_chunk_boundaries() {
    for gap in 1..4 {
        let text = "a".repeat((1 << 20) - gap) + "🦀é";
        let bytes = encode_shard(&header(), vec![input("x.txt", &text)], records()).unwrap();
        assert_eq!(open(&bytes).unwrap().file(0).content(), text.as_bytes());
    }
}

#[test]
fn line_offsets_include_empty_final_line() {
    assert_eq!(line_offsets(b"a\nb\n"), [0, 2, 4]);
    assert_eq!(line_offsets(b""), [0]);
    assert_eq!(line_offsets(b"a"), [0]);
}

#[test]
fn retained_geometry_filters_invalid_ranges_and_parents_equal_ranges_independently() {
    let text = "class A { method B {} }";
    let symbol = |name: &str, start, end| corfedo_extract::ExtractedSymbol {
        name: name.into(),
        qualified_name: None,
        symbol_type: corfedo_extract::SymbolType::Class,
        start_line: 1,
        end_line: 1,
        byte_start: start,
        byte_end: end,
        name_start: start,
        name_end: end,
        header_end: end,
    };
    let retained = retain_symbols(
        vec![
            symbol("bad", 0, 999),
            symbol("A", 0, 22),
            symbol("alias", 0, 22),
            symbol("B", 10, 20),
            symbol("bad-line", 11, 11),
        ],
        text.as_bytes(),
    );
    assert_eq!(retained.len(), 3);
    assert_eq!(retained[0].parent, None);
    assert_eq!(retained[1].parent, None);
    assert_eq!(retained[2].parent, Some(0));
}

/// Every lookup path of every family; results are discarded.
fn read_postings(reader: &ShardReader) {
    let postings = reader.content_postings();
    for index in [
        postings.quad,
        postings.tail,
        reader.symbol_postings(),
        reader.path_postings(),
    ] {
        for (key, list) in index.entries() {
            let _ = index.lookup(key);
            assert!(list.iter().all(|v| v < index.universe()));
            let mut cursor = list.cursor();
            for target in 0..index.universe() {
                cursor.seek(target);
            }
        }
        for _ in index.range(0x6100_0000, 0x7a00_0000) {}
    }
}

#[test]
fn mutation_corpus_never_panics_in_open_admission_or_posting_reads() {
    let bytes = fixture();
    let skip: Vec<_> = {
        let (_, ranges) = decode_sections(&bytes).unwrap();
        ranges.windows(2).map(|w| w[0].end..w[1].start).collect()
    };
    for i in 0..bytes.len() {
        if skip.iter().any(|gap| gap.contains(&i) && i % 97 != 0) {
            continue;
        }
        let mut bad = bytes.clone();
        bad[i] ^= 255;
        assert!(std::panic::catch_unwind(|| admit(&bad)).is_ok(), "{i}");
        let opened = std::panic::catch_unwind(|| open_only(&bad));
        assert!(opened.is_ok(), "{i}");
        if let Ok(Ok(reader)) = opened {
            read_postings(&reader);
        }
    }
    for cut in 0..bytes.len() {
        assert!(decode_sections(&bytes[..cut]).is_err());
    }
}
