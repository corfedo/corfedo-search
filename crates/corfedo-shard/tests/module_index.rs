//! Section 12 holds a build's module index in partition 0 and nothing in other partitions;
//! admission checks every invariant of the index.
mod common;
use common::*;
use corfedo_model::*;
use corfedo_shard::{layout::*, *};

fn partition(ordinal: u32, count: u32) -> ArtifactHeader {
    ArtifactHeader {
        partition: Some(Partition::new(ordinal, count).unwrap()),
        ..header()
    }
}

/// Admits or opens the bytes against a reference with their own partition.
fn read(bytes: &[u8], admission: bool) -> anyhow::Result<ShardReader> {
    let partition = decode_sections(bytes)?.0.partition;
    let fixture = reference(bytes);
    let reference = ArtifactReference::new(
        fixture.id(),
        fixture.content().clone(),
        ArtifactKind::Shard,
        fixture.format(),
        partition,
        *fixture.sha256(),
        fixture.size_bytes(),
        fixture.location().clone(),
        fixture.resident_bytes(),
    )?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("fixture");
    write_artifact(&path, bytes)?;
    if admission {
        ShardReader::admit(&path, &reference)
    } else {
        ShardReader::open(&path, &reference)
    }
}

type Fields = [Vec<(String, u32)>; MODULE_FIELDS];

fn fields(surface: &[(&str, u32)], concepts: &[&str], identifiers: &[(&str, u32)]) -> Fields {
    let pairs = |v: &[(&str, u32)]| v.iter().map(|(t, f)| (t.to_string(), *f)).collect();
    [
        pairs(surface),
        concepts.iter().map(|t| (t.to_string(), 1)).collect(),
        pairs(identifiers),
        vec![("http".into(), 1)],
    ]
}

/// Three modules with lists inline and in the arena.
fn small() -> Vec<u8> {
    let mut b =
        ModuleIndexBuilder::new("acme/payments", vec!["payment".into()], vec!["acm".into()])
            .unwrap();
    b.push(
        ".",
        500,
        ModuleCategory::Source,
        fields(&[("acm", 1), ("payment", 1)], &[], &[]),
    )
    .unwrap();
    b.push(
        "src/charge",
        1000,
        ModuleCategory::Source,
        fields(
            &[("acm", 1), ("charg", 2), ("payment", 1), ("src", 1)],
            &["billing", "charg"],
            &[("charg", 7), ("refund", 2)],
        ),
    )
    .unwrap();
    b.push(
        "tests/charge",
        0,
        ModuleCategory::Tests,
        fields(
            &[("acm", 1), ("charg", 1), ("test", 1)],
            &["charg"],
            &[("refund", 1)],
        ),
    )
    .unwrap();
    b.finish().unwrap()
}

/// Many modules and terms: several blocks, long lists and large frequencies.
fn large() -> Vec<u8> {
    let mut b =
        ModuleIndexBuilder::new("org/group/large", vec!["larg".into()], vec!["group".into()])
            .unwrap();
    for m in 0..60u32 {
        let identifiers: Vec<(String, u32)> = (0..40u32)
            .filter(|t| (m + t) % 3 != 0)
            .map(|t| (format!("term{t:02}"), 1 + (m * t) % 300))
            .collect();
        let fields: Fields = [
            vec![(format!("m{m:02}"), 1), ("src".into(), 1)],
            vec![(format!("concept{}", m % 5), 1)],
            identifiers,
            if m % 2 == 0 {
                vec![("tokio".into(), 1)]
            } else {
                vec![]
            },
        ];
        let category = [
            ModuleCategory::Source,
            ModuleCategory::Tests,
            ModuleCategory::Other,
        ];
        b.push(
            &format!("src/m{m:02}"),
            m * 10,
            category[m as usize % 3],
            fields,
        )
        .unwrap();
    }
    b.finish().unwrap()
}

fn checked(bytes: &[u8]) -> anyhow::Result<ModuleIndex<'_>> {
    let index = ModuleLayout::parse(bytes)?.view(bytes);
    index.validate()?;
    Ok(index)
}

/// Reads everything a search node reads from an admitted index.
fn traverse(index: ModuleIndex<'_>) -> u64 {
    let mut seen = 0u64;
    let _ = (
        index.repository_name(),
        index.leaf_terms().count(),
        index.organization_terms().count(),
    );
    for m in 0..index.module_count() {
        seen += u64::from(index.module(m).quality_millis) + u64::from(index.norms(m)[0]);
    }
    let terms = index.terms();
    let mut entries = terms.entries();
    let mut keys = vec![];
    while let Some((key, entry)) = entries.next() {
        keys.push(key.to_vec());
        for list in entry.lists.into_iter().flatten() {
            seen += list
                .postings()
                .map(|(m, f)| u64::from(m) + u64::from(f))
                .sum::<u64>();
        }
    }
    for key in keys {
        assert!(terms.lookup(&key).is_some());
    }
    seen
}

#[test]
fn an_index_reads_back_what_was_built() {
    let bytes = small();
    let index = checked(&bytes).unwrap();
    assert_eq!(index.repository_name(), "acme/payments");
    assert_eq!(index.leaf_terms().collect::<Vec<_>>(), ["payment"]);
    assert_eq!(index.organization_terms().collect::<Vec<_>>(), ["acm"]);
    assert_eq!(index.module_count(), 3);
    assert_eq!(
        index.module(1),
        ModuleRecord {
            path: "src/charge",
            quality_millis: 1000,
            category: ModuleCategory::Source,
            norms: [5, 2, 9, 1],
        }
    );
    assert_eq!(index.module(2).category, ModuleCategory::Tests);
    for m in 0..3 {
        let record = index.module(m);
        let records = index.records();
        assert_eq!(
            records.attributes(m),
            (record.quality_millis, record.category)
        );
        assert_eq!(index.norms(m), record.norms);
        for field in ModuleField::ALL {
            assert_eq!(records.norm(m, field), record.norms[field.index()]);
        }
    }
    assert_eq!(index.field_tokens(), [2 + 5 + 3, 3, 10, 3]);
    let charg = index.terms().lookup(b"charg").unwrap();
    let postings = |field: ModuleField| -> Vec<(u32, u32)> {
        charg.lists[field.index()]
            .map(|l| l.postings().collect())
            .unwrap_or_default()
    };
    assert_eq!(postings(ModuleField::Surface), [(1, 2), (2, 1)]);
    assert_eq!(postings(ModuleField::Concepts), [(1, 1), (2, 1)]);
    assert_eq!(postings(ModuleField::Identifiers), [(1, 7)]);
    assert!(postings(ModuleField::Imports).is_empty());
    assert!(index.terms().lookup(b"char").is_none());
    assert!(index.terms().lookup(b"zzz").is_none());
    assert!(index.terms().lookup(b"").is_none());
}

#[test]
#[should_panic]
fn records_beyond_the_last_module_panic() {
    let bytes = small();
    checked(&bytes).unwrap().records().attributes(3);
}

#[test]
fn every_term_of_many_blocks_is_found_with_its_postings() {
    let bytes = large();
    let index = checked(&bytes).unwrap();
    assert!(index.terms().term_count() > 3 * MODULE_BLOCK_KEYS);
    for t in 0..40u32 {
        let entry = index
            .terms()
            .lookup(format!("term{t:02}").as_bytes())
            .unwrap();
        let expected: Vec<(u32, u32)> = (0..60u32)
            .filter(|m| (m + t) % 3 != 0)
            .map(|m| (m, 1 + (m * t) % 300))
            .collect();
        let list = entry.lists[ModuleField::Identifiers.index()].unwrap();
        assert_eq!(list.count() as usize, expected.len());
        assert_eq!(list.postings().collect::<Vec<_>>(), expected);
    }
    let mut entries = index.terms().entries();
    let mut previous = vec![];
    let mut count = 0;
    while let Some((key, _)) = entries.next() {
        assert!(previous.as_slice() < key);
        previous = key.to_vec();
        count += 1;
    }
    assert_eq!(count, index.terms().term_count());
}

#[test]
fn field_norms_follow_the_lucene_table() {
    for (length, id) in [
        (0, 0),
        (40, 40),
        (41, 40),
        (42, 41),
        (2_013_265_944, 255),
        (u32::MAX, 255),
    ] {
        assert_eq!(field_norm_id(length), id, "{length}");
    }
    for id in 0..=255u8 {
        assert_eq!(field_norm_id(field_norm(id)), id);
    }
}

#[test]
fn a_share_covers_the_build_in_any_merged_segment() {
    let bytes = large();
    let layout = ModuleLayout::parse(&bytes).unwrap();
    let index = layout.view(&bytes);
    let sizes = index.terms().validate().unwrap();
    // The build's terms with every key written in full, every list framed and moved.
    let merged = sizes.key_bytes
        + 5 * u64::from(sizes.terms)
        + sizes.block_bytes()
        + 14 * u64::from(sizes.entries)
        + sizes.posting_bytes;
    assert!(layout.share_bytes() >= merged + MODULE_SEGMENT_FIXED_BYTES);
    assert!(layout.share_bytes() < bytes.len() as u64 * 2);
}

#[test]
fn the_builder_rejects_what_the_format_cannot_hold() {
    let new = || ModuleIndexBuilder::new("acme/repo", vec![], vec![]).unwrap();
    assert!(ModuleIndexBuilder::new("", vec![], vec![]).is_err());
    assert!(ModuleIndexBuilder::new(&"n".repeat(257), vec![], vec![]).is_err());
    assert!(ModuleIndexBuilder::new("acme/\nrepo", vec![], vec![]).is_err());
    assert!(ModuleIndexBuilder::new("acme/repo", vec!["".into()], vec![]).is_err());
    let terms = |n: usize, len: usize| (0..n).map(|i| format!("{i:0len$}")).collect::<Vec<_>>();
    assert!(ModuleIndexBuilder::new("acme/repo", terms(256, 3), vec![]).is_ok());
    assert!(ModuleIndexBuilder::new("acme/repo", terms(200, 3), terms(57, 4)).is_err());
    assert!(ModuleIndexBuilder::new("acme/repo", terms(100, 255), vec![]).is_err());
    let empty = || -> Fields { Default::default() };
    let mut b = new();
    b.push("src", 0, ModuleCategory::Source, empty()).unwrap();
    assert!(b.push("src", 0, ModuleCategory::Source, empty()).is_err());
    assert!(b.push("lib", 0, ModuleCategory::Source, empty()).is_err());
    assert!(
        new()
            .push("../x", 0, ModuleCategory::Source, empty())
            .is_err()
    );
    assert!(
        new()
            .push("src", 1001, ModuleCategory::Source, empty())
            .is_err()
    );
    let concept = [vec![], vec![("x".into(), 2)], vec![], vec![]];
    assert!(
        new()
            .push("src", 0, ModuleCategory::Source, concept)
            .is_err()
    );
    let twice = [
        vec![("x".into(), 1), ("x".into(), 1)],
        vec![],
        vec![],
        vec![],
    ];
    assert!(new().push("src", 0, ModuleCategory::Source, twice).is_err());
    let zero = [vec![("x".into(), 0)], vec![], vec![], vec![]];
    assert!(new().push("src", 0, ModuleCategory::Source, zero).is_err());
    let long = [vec![("x".repeat(256), 1)], vec![], vec![], vec![]];
    let mut b = new();
    b.push("src", 0, ModuleCategory::Source, long).unwrap();
    assert!(b.finish().is_err());
    let mut b = new();
    for i in 0..140_000 {
        let terms = [
            vec![(format!("{i}{}", "x".repeat(240)), 1)],
            vec![],
            vec![],
            vec![],
        ];
        b.push(&format!("d{i:06}"), 0, ModuleCategory::Source, terms)
            .unwrap();
    }
    assert!(b.finish().is_err(), "over MAX_METADATA_BYTES");
}

#[test]
fn admission_bounds_the_name_terms_by_the_name() {
    let bytes = small();
    let name = layout::u32_at(&bytes, 12) as usize;
    let old = layout::u32_at(&bytes, 24) as usize;
    let with_terms = |count: usize| {
        let mut terms = vec![];
        for i in 0..count {
            let term = format!("t{i:04}");
            terms.push(term.len() as u8);
            terms.extend_from_slice(term.as_bytes());
        }
        let mut b = bytes[..80 + name].to_vec();
        b.extend_from_slice(&terms);
        b.extend_from_slice(&bytes[80 + name + old..]);
        put32(&mut b, 16, count as u32);
        put32(&mut b, 20, 0);
        put32(&mut b, 24, terms.len() as u32);
        b
    };
    // 170 terms of 6 bytes fit the 1 KiB of name terms; 171 do not.
    checked(&with_terms(170)).unwrap();
    assert!(checked(&with_terms(171)).is_err());
    assert!(ModuleLayout::parse(&with_terms(171)).is_err());
}

/// The bytes with `f` applied to the u32 or byte at `at`.
fn with(bytes: &[u8], f: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut b = bytes.to_vec();
    f(&mut b);
    b
}

#[test]
fn admission_rejects_broken_invariants() {
    let bytes = small();
    checked(&bytes).unwrap();
    let records = 80 + "acme/payments".len() + 1 + "payment".len() + 1 + "acm".len();
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("module count", with(&bytes, |b| put32(b, 0, 4))),
        (
            "term count",
            with(&bytes, |b| {
                let v = layout::u32_at(b, 4) + 1;
                put32(b, 4, v)
            }),
        ),
        (
            "entry count",
            with(&bytes, |b| {
                let v = layout::u32_at(b, 8) + 1;
                put32(b, 8, v)
            }),
        ),
        (
            "key bytes",
            with(&bytes, |b| {
                let v = layout::u32_at(b, 40) + 1;
                put32(b, 40, v)
            }),
        ),
        (
            "posting bytes",
            with(&bytes, |b| {
                let v = layout::u32_at(b, 44) - 1;
                put32(b, 44, v)
            }),
        ),
        (
            "field tokens",
            with(&bytes, |b| {
                let v = layout::u64_at(b, 56) + 1;
                put64(b, 56, v)
            }),
        ),
        ("name", with(&bytes, |b| b[80] = 0x07)),
        ("name UTF-8", with(&bytes, |b| b[80] = 0xff)),
        ("name term length", with(&bytes, |b| b[80 + 13] = 0)),
        ("path end", with(&bytes, |b| put32(b, records, 0))),
        (
            "quality",
            with(&bytes, |b| {
                b[records + 4..records + 6].copy_from_slice(&1001u16.to_le_bytes())
            }),
        ),
        ("category", with(&bytes, |b| b[records + 6] = 3)),
        ("norms", with(&bytes, |b| b[records + 11 + 9] += 1)),
        ("trailing byte", with(&bytes, |b| b.push(0))),
        ("truncated", bytes[..bytes.len() - 1].to_vec()),
    ];
    for (name, case) in cases {
        assert!(checked(&case).is_err(), "{name}");
    }
    // Paths out of order: swap the first two paths' bytes, `.` and `s`.
    let paths = records + 3 * 11;
    let swapped = with(&bytes, |b| {
        b[paths] = b's';
        b[paths + 1] = b'.';
    });
    assert!(checked(&swapped).is_err());
}

#[test]
fn any_damaged_byte_fails_admission_or_reads_safely() {
    for bytes in [small(), large()] {
        let reference = traverse(checked(&bytes).unwrap());
        for at in 0..bytes.len() {
            for mask in [0x01u8, 0x80, 0xff] {
                let damaged = with(&bytes, |b| b[at] ^= mask);
                if let Ok(index) = checked(&damaged) {
                    // Some bytes carry values every reading accepts (a quality, a path byte).
                    traverse(index);
                }
            }
        }
        for len in 0..bytes.len() {
            assert!(checked(&bytes[..len]).is_err());
        }
        assert_eq!(traverse(checked(&bytes).unwrap()), reference);
    }
}

#[test]
fn partition_zero_holds_the_index_on_its_own_page() {
    let index = small();
    let bytes = encode_shard(&header(), vec![input("a.rs", "fn a() {}\n")], index.clone()).unwrap();
    verify_artifact_semantics(&bytes).unwrap();
    let reader = open(&bytes).unwrap();
    assert_eq!(
        reader.module_index().unwrap().repository_name(),
        "acme/payments"
    );
    assert_eq!(
        reader.module_share_bytes(),
        ModuleLayout::parse(&index).unwrap().share_bytes()
    );
    assert_eq!(section(&bytes, SECTION_MODULE_INDEX).start % PAGE_ALIGN, 0);
    let other = encode_shard(&partition(1, 2), vec![input("b.rs", "fn b() {}\n")], vec![]).unwrap();
    verify_artifact_semantics(&other).unwrap();
    let reader = read(&other, true).unwrap();
    assert!(reader.module_index().is_none());
    assert_eq!(reader.module_share_bytes(), 0);
    assert!(section(&other, SECTION_MODULE_INDEX).is_empty());
}

#[test]
fn partition_zero_without_files_holds_the_index() {
    let bytes = encode_shard(&partition(0, 2), vec![], records()).unwrap();
    verify_artifact_semantics(&bytes).unwrap();
    let reader = read(&bytes, true).unwrap();
    assert_eq!((reader.file_count(), reader.symbol_count()), (0, 0));
    assert_eq!(reader.module_index().unwrap().module_count(), 0);
}

#[test]
fn a_partition_zero_needs_a_valid_index() {
    assert!(encode_shard(&header(), vec![], vec![]).is_err());
    for broken in [vec![], b"{}".to_vec(), with(&small(), |b| put32(b, 8, 0))] {
        let bytes = replace(&fixture(), SECTION_MODULE_INDEX, broken);
        assert!(admit(&bytes).is_err());
        assert!(verify_artifact_semantics(&bytes).is_err());
    }
    // Opening checks the header and the name; the terms are checked at admission only.
    let terms = replace(
        &fixture(),
        SECTION_MODULE_INDEX,
        with(&small(), |b| put32(b, 8, 0)),
    );
    open_only(&terms).unwrap();
    let header = replace(
        &fixture(),
        SECTION_MODULE_INDEX,
        with(&small(), |b| put32(b, 12, 0)),
    );
    assert!(open_only(&header).is_err());
}

#[test]
fn an_index_in_another_partition_is_rejected() {
    assert!(encode_shard(&partition(1, 2), vec![], records()).is_err());
    let bytes = encode_shard(&partition(1, 2), vec![], vec![]).unwrap();
    read(&bytes, true).unwrap();
    for index in [records(), b" ".to_vec()] {
        let changed = replace(&bytes, SECTION_MODULE_INDEX, index);
        assert!(read(&changed, true).is_err());
        assert!(read(&changed, false).is_err());
        assert!(verify_artifact_semantics(&changed).is_err());
    }
}

/// A term with its lists by field.
type TermLists = (Vec<u8>, [Vec<(u32, u32)>; MODULE_FIELDS]);

/// Terms with lists over `universe` modules, in term order, some sharing long prefixes.
fn term_lists(count: usize, universe: u32) -> Vec<TermLists> {
    let mut seed = 0x9e37_79b9_u64;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let mut terms: Vec<Vec<u8>> = (0..count)
        .map(|i| {
            let stem = ["alpha", "alphabet", "beta", "betamax", "gamma"][i % 5];
            format!("{stem}{:0width$}", next(100_000), width = 1 + (i % 6)).into_bytes()
        })
        .collect();
    terms.sort();
    terms.dedup();
    terms
        .into_iter()
        .map(|term| {
            let lists = std::array::from_fn(|field| {
                if next(3) == 0 && field != 0 {
                    return vec![];
                }
                let mut modules: Vec<u32> = (0..1 + next(6))
                    .map(|_| next(u64::from(universe)) as u32)
                    .collect();
                modules.sort_unstable();
                modules.dedup();
                modules
                    .into_iter()
                    .map(|m| (m, if field == 1 { 1 } else { 1 + next(4) as u32 }))
                    .collect()
            });
            (term, lists)
        })
        .collect()
}

#[test]
fn a_term_index_written_in_parts_equals_the_one_written_whole() {
    let terms = term_lists(700, 5000);
    let push = |encoder: &mut ModuleTermEncoder<'_>, range: std::ops::Range<usize>| {
        for (term, lists) in &terms[range] {
            encoder
                .push(term, std::array::from_fn(|f| lists[f].as_slice()))
                .unwrap();
        }
    };
    let mut measure = ModuleTermEncoder::measure();
    push(&mut measure, 0..terms.len());
    let sizes = measure.sizes();
    let mut write = ModuleTermEncoder::write(sizes).unwrap();
    push(&mut write, 0..terms.len());
    let whole = write.finish();
    // Splits at every alignment within a block, empty parts and a single part.
    for cuts in [
        vec![],
        vec![1],
        vec![16],
        vec![15, 16, 17],
        vec![3, 3, 40, 41, 300, 699],
        (1..terms.len()).step_by(37).collect(),
    ] {
        let mut bounds = vec![0];
        bounds.extend(cuts.iter().copied());
        bounds.push(terms.len());
        let ranges: Vec<_> = bounds.windows(2).map(|w| w[0]..w[1]).collect();
        let mut parts: Vec<ModuleTermPart> =
            ranges.iter().map(|_| ModuleTermPart::default()).collect();
        for (part, range) in parts.iter_mut().zip(&ranges) {
            let mut encoder = ModuleTermEncoder::measure_part(part);
            push(&mut encoder, range.clone());
            encoder.finish_part();
        }
        let mut starts = vec![];
        let planned = plan_module_parts(&parts, &mut starts).unwrap();
        assert_eq!(planned, sizes, "{cuts:?}");
        let written = write_module_parts(planned, &parts, &starts, |encoders| {
            // Parts are written in reverse order to show that order does not matter.
            let mut encoders: Vec<_> = encoders.zip(&ranges).collect();
            encoders.reverse();
            for (mut encoder, range) in encoders {
                push(&mut encoder, range.clone());
                encoder.finish_part();
            }
        })
        .unwrap();
        assert_eq!(written, whole, "{cuts:?}");
    }
}

#[test]
fn a_part_that_is_not_written_whole_fails_the_term_index() {
    let terms = term_lists(40, 100);
    let mut parts = vec![ModuleTermPart::default(), ModuleTermPart::default()];
    for (part, range) in parts.iter_mut().zip([0..20, 20..terms.len()]) {
        let mut encoder = ModuleTermEncoder::measure_part(part);
        for (term, lists) in &terms[range] {
            encoder
                .push(term, std::array::from_fn(|f| lists[f].as_slice()))
                .unwrap();
        }
        encoder.finish_part();
    }
    let mut starts = vec![];
    let sizes = plan_module_parts(&parts, &mut starts).unwrap();
    let result = write_module_parts(sizes, &parts, &starts, |encoders| {
        let mut first = encoders.next().unwrap();
        for (term, lists) in &terms[0..10] {
            first
                .push(term, std::array::from_fn(|f| lists[f].as_slice()))
                .unwrap();
        }
        first.finish_part();
    });
    assert!(result.is_err());
}

#[test]
fn admission_checks_the_norms_of_modules_beyond_the_first_chunk() {
    let mut b =
        ModuleIndexBuilder::new("acme/big", vec!["big".into()], vec!["acme".into()]).unwrap();
    let count = 50_010u32;
    for m in 0..count {
        let frequency = 1 + m % 3;
        b.push(
            &format!("m{m:06}"),
            0,
            ModuleCategory::Source,
            fields(&[("alpha", frequency), ("beta", 1)], &[], &[]),
        )
        .unwrap();
    }
    let bytes = b.finish().unwrap();
    checked(&bytes).unwrap();
    let records = 80 + "acme/big".len() + 1 + "big".len() + 1 + "acme".len();
    for module in [0usize, 49_999, 50_000, count as usize - 1] {
        let damaged = with(&bytes, |b| b[records + module * 11 + 7] += 1);
        assert!(checked(&damaged).is_err(), "{module}");
    }
}
