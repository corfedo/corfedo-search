mod common;
use common::*;
use corfedo_shard::{
    grams::{UNIT_BYTES, UNIT_OVERLAP, quadgram_keys, unit_count, unit_range},
    *,
};

/// Text without the letters `w`–`z`, so quadgrams of them occur only where placed.
fn filler(len: usize) -> String {
    "abcdefghij\n".repeat(len / 11 + 1)[..len].to_string()
}

fn place(len: usize, at: &[(usize, &str)]) -> String {
    let mut text = filler(len).into_bytes();
    for (offset, s) in at {
        text[*offset..offset + s.len()].copy_from_slice(s.as_bytes());
    }
    String::from_utf8(text).unwrap()
}

fn key(s: &str) -> u32 {
    quadgram_keys(s.as_bytes()).next().unwrap()
}

fn units_of(reader: &ShardReader, quadgram: &str) -> Vec<u32> {
    reader
        .content_postings()
        .quad
        .lookup(key(quadgram))
        .map_or(vec![], |list| list.iter().collect())
}

fn shard() -> Vec<u8> {
    let big = 2 * UNIT_BYTES + 1000;
    let mut stored = input("assets/blob.txt", &place(100, &[(0, "wxyz")]));
    stored.class = FileClass::Stored;
    encode_shard(
        &header(),
        vec![
            input("a.txt", &place(100, &[(10, "wwww")])),
            stored,
            input(
                "big.txt",
                &place(
                    big,
                    &[
                        // In the overlap of units 0 and 1.
                        (UNIT_BYTES + 10, "xxxx"),
                        // Only in the last unit, and at the end of the file.
                        (big - 4, "yyyy"),
                        // Just before unit 1 starts: only in unit 0.
                        (UNIT_BYTES - 5, "zzzz"),
                        // Unit 0's last quadgram ends where its overlap ends.
                        (UNIT_BYTES + UNIT_OVERLAP - 4, "wxwx"),
                    ],
                ),
            ),
            input("c.txt", &place(UNIT_BYTES + UNIT_OVERLAP, &[(0, "wwww")])),
        ],
        records(),
    )
    .unwrap()
}

#[test]
fn unit_geometry_follows_the_content_length() {
    assert_eq!(unit_count(0), 1);
    assert_eq!(unit_count(UNIT_BYTES + UNIT_OVERLAP), 1);
    assert_eq!(unit_count(UNIT_BYTES + UNIT_OVERLAP + 1), 2);
    assert_eq!(unit_count(2 * UNIT_BYTES + UNIT_OVERLAP), 2);
    assert_eq!(unit_count(2 * UNIT_BYTES + UNIT_OVERLAP + 1), 3);
    let len = 2 * UNIT_BYTES + 1000;
    assert_eq!(unit_range(0, len), 0..UNIT_BYTES + UNIT_OVERLAP);
    assert_eq!(
        unit_range(1, len),
        UNIT_BYTES..2 * UNIT_BYTES + UNIT_OVERLAP
    );
    assert_eq!(unit_range(2, len), 2 * UNIT_BYTES..len);
    // The last unit is never longer than the others.
    for len in [
        UNIT_BYTES + UNIT_OVERLAP + 1,
        5 * UNIT_BYTES + UNIT_OVERLAP + 1,
    ] {
        let last = unit_count(len) - 1;
        assert!(unit_range(last, len).len() <= UNIT_BYTES + UNIT_OVERLAP);
        assert!(unit_range(last, len).len() > UNIT_OVERLAP);
    }
}

#[test]
fn content_postings_list_the_units_of_searched_files() {
    let bytes = shard();
    let reader = open(&bytes).unwrap();
    verify_artifact_semantics(&bytes).unwrap();
    let units = reader.content_units();
    // a.txt, the stored file and c.txt have one unit each, big.txt three: unit 0 of each file
    // is its ordinal, and big.txt's units 1 and 2 follow the four files.
    assert_eq!(units.count(), 6);
    assert_eq!(reader.content_postings().quad.universe(), 6);
    assert_eq!(units.multi_unit_files(), [(2, 4)]);
    assert_eq!(
        (0..4)
            .map(|i| reader.file(i).further_units())
            .collect::<Vec<_>>(),
        [0..0, 0..0, 4..6, 0..0]
    );
    // The stored file's unit has no postings; a.txt and c.txt list their own unit.
    assert_eq!(units_of(&reader, "wxyz"), Vec::<u32>::new());
    assert_eq!(units_of(&reader, "wwww"), [0, 3]);
    assert_eq!(units_of(&reader, "xxxx"), [2, 4]);
    assert_eq!(units_of(&reader, "yyyy"), [5]);
    assert_eq!(units_of(&reader, "zzzz"), [2]);
    assert_eq!(units_of(&reader, "wxwx"), [2, 4]);
    // The tail family stays per file.
    assert_eq!(reader.content_postings().tail.universe(), 4);
}

#[test]
fn admission_bounds_content_postings_by_unit() {
    let bytes = shard();
    let reader = open(&bytes).unwrap();
    let quad: Vec<(u32, Vec<u32>)> = reader
        .content_postings()
        .quad
        .entries()
        .map(|(k, l)| (k, l.iter().collect()))
        .collect();
    let encode = |universe: u32, lists: &[(u32, Vec<u32>)]| {
        encode_postings(universe, SHARD_BLOCK_KEYS, |e| {
            for (k, l) in lists {
                e.push(*k, l.iter().copied());
            }
        })
        .unwrap()
    };
    assert!(open(&replace(&bytes, 6, encode(6, &quad))).is_ok());
    // Postings over files instead of units do not open.
    let files: Vec<(u32, Vec<u32>)> = quad.iter().map(|(k, _)| (*k, vec![0])).collect();
    assert!(open_only(&replace(&bytes, 6, encode(4, &files))).is_err());
    // More postings than the units' quadgram windows.
    let windows: u64 = [100usize, 2 * UNIT_BYTES + 1000, UNIT_BYTES + UNIT_OVERLAP]
        .iter()
        .flat_map(|len| (0..unit_count(*len)).map(|k| unit_range(k, *len).len() as u64 - 3))
        .sum();
    let lists: Vec<(u32, Vec<u32>)> = (0..=windows as u32 / 6)
        .map(|k| (k, (0..6).collect()))
        .collect();
    assert!(admit(&replace(&bytes, 6, encode(6, &lists))).is_err());
}

#[test]
fn postings_by_file_are_a_semantic_error_when_a_file_has_several_units() {
    let bytes = shard();
    let reader = open(&bytes).unwrap();
    // Every unit of big.txt listed for each of its keys: admissible, but not its content.
    let big = [2, 4, 5];
    let lists: Vec<(u32, Vec<u32>)> = reader
        .content_postings()
        .quad
        .entries()
        .map(|(k, l)| {
            let mut list: Vec<u32> = l.iter().collect();
            if list.iter().any(|u| big.contains(u)) {
                list.retain(|u| !big.contains(u));
                list.extend(big);
                list.sort_unstable();
            }
            (k, list)
        })
        .collect();
    let changed = replace(
        &bytes,
        6,
        encode_postings(6, SHARD_BLOCK_KEYS, |e| {
            for (k, l) in &lists {
                e.push(*k, l.iter().copied());
            }
        })
        .unwrap(),
    );
    assert!(admit(&changed).is_ok());
    assert!(verify_artifact_semantics(&changed).is_err());
}
