mod common;
use common::*;
use corfedo_shard::*;
use std::collections::BTreeMap;
type Lists = BTreeMap<u32, Vec<u32>>;
fn encode(universe: u32, lists: &Lists) -> Vec<u8> {
    encode_postings(universe, SHARD_BLOCK_KEYS, |e| {
        for (k, l) in lists {
            e.push(*k, l.iter().copied());
        }
    })
    .unwrap()
}

#[test]
fn missing_extra_and_moved_postings_are_semantic_errors_in_every_family() {
    let bytes = fixture();
    let reader = open(&bytes).unwrap();
    let content = reader.content_postings();
    for (id, index) in [
        (6, content.quad),
        (7, content.tail),
        (8, reader.symbol_postings()),
        (9, reader.path_postings()),
    ] {
        let original: Lists = index
            .entries()
            .map(|(k, l)| (k, l.iter().collect()))
            .collect();
        let universe = index.universe();
        for mutation in 0..3 {
            let mut map = original.clone();
            let moved = match mutation {
                0 => {
                    let key = *map.keys().next().unwrap();
                    map.remove(&key);
                    false
                }
                1 => {
                    map.insert(0, vec![0]);
                    false
                }
                _ => {
                    let (_, list) = map
                        .iter_mut()
                        .find(|(_, l)| (l.len() as u32) < universe)
                        .unwrap();
                    let free = (0..universe).find(|v| !list.contains(v)).unwrap();
                    list.remove(0);
                    list.push(free);
                    list.sort_unstable();
                    true
                }
            };
            let changed = replace(&bytes, id, encode(universe, &map));
            if moved {
                assert!(admit(&changed).is_ok(), "family {id} mutation {mutation}");
            }
            assert!(
                verify_artifact_semantics(&changed).is_err(),
                "family {id} mutation {mutation}"
            );
        }
    }
}

#[test]
fn an_extra_posting_without_a_missing_one_is_a_semantic_error() {
    let bytes = encode_shard(
        &header(),
        vec![
            input("a.txt", "abcd"),
            input("b.txt", "abceabce"),
            input("c.txt", "abcd"),
        ],
        records(),
    )
    .unwrap();
    let reader = open(&bytes).unwrap();
    let mut lists: Lists = reader
        .content_postings()
        .quad
        .entries()
        .map(|(k, l)| (k, l.iter().collect()))
        .collect();
    lists.insert(u32::from_be_bytes(*b"abcd"), vec![0, 1, 2]);
    let changed = replace(&bytes, 6, encode(3, &lists));
    assert!(admit(&changed).is_ok());
    assert!(verify_artifact_semantics(&changed).is_err());
}

#[test]
fn newline_positions_are_checked_by_semantic_checker() {
    let mut bytes = fixture();
    let at = section(&bytes, 4).start;
    put32(&mut bytes, at + 4, 1);
    assert!(open(&bytes).is_ok());
    assert!(verify_artifact_semantics(&bytes).is_err());
}

#[test]
fn symbol_geometry_is_checked_against_source_char_boundaries() {
    let mut bytes = fixture();
    // `struct Café;` starts inside `é`, and its name and header stay valid: `;`.
    let at = section(&bytes, 5).start + 8;
    put32(&mut bytes, at + 16, 11);
    put32(&mut bytes, at + 24, 1);
    put32(&mut bytes, at + 28, 0);
    bytes[at + 50..at + 52].copy_from_slice(&1u16.to_le_bytes());
    assert!(open(&bytes).is_ok());
    assert!(verify_artifact_semantics(&bytes).is_err());
}

#[test]
fn canonical_parent_is_checked_by_semantic_checker() {
    let bytes = fixture();
    let reader = open(&bytes).unwrap();
    let child = (0..reader.symbol_count())
        .find(|i| reader.symbol(*i).parent().is_some())
        .unwrap();
    let mut changed = bytes.clone();
    let at = section(&bytes, 5).start + 8 + child as usize * 52;
    put32(&mut changed, at + 44, u32::MAX);
    assert!(open(&changed).is_ok());
    assert!(verify_artifact_semantics(&changed).is_err());
}

#[test]
fn path_traits_are_checked_by_semantic_checker() {
    // An extra bit on a plain path and a missing bit on a test path.
    for (path, change) in [
        ("a.rs", layout::FILE_TRAIT_VENDOR),
        ("tests/a.rs", layout::FILE_TRAIT_TEST),
    ] {
        let bytes = encode_shard(&header(), vec![input(path, "fn a() {}\n")], records()).unwrap();
        let range = section(&bytes, 2);
        let languages = corfedo_shard::u32_at(&bytes, range.start + 4).unwrap() as usize;
        let at = range.start + 8 + languages * 8 + 10;
        let mut changed = bytes.clone();
        changed[at] ^= change as u8;
        assert!(open(&changed).is_ok(), "{path}");
        assert!(verify_artifact_semantics(&changed).is_err(), "{path}");
    }
}
