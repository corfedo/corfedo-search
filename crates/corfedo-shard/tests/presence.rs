//! Posting index encoding: lookups, ranges, iteration and cursors against an oracle,
//! canonical list representations, admission rejections and robustness.
use corfedo_shard::*;
use std::collections::BTreeMap;

type Lists = BTreeMap<u32, Vec<u32>>;

fn encode(universe: u32, block_keys: u32, lists: &Lists) -> Vec<u8> {
    encode_postings(universe, block_keys, |e| {
        for (key, list) in lists {
            e.push(*key, list.iter().copied());
        }
    })
    .unwrap()
}

fn index(bytes: &[u8], universe: u32, block_keys: u32) -> PostingIndex<'_> {
    PostingIndex::open(bytes, universe, block_keys).unwrap()
}

/// Deterministic pseudo-random numbers.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

fn random_lists(rng: &mut Rng, keys: usize, universe: u32, key_space: u64) -> Lists {
    let mut lists = Lists::new();
    while lists.len() < keys {
        let key = rng.below(key_space) as u32;
        let density = rng.below(4);
        let mut list: Vec<u32> = (0..universe)
            .filter(|_| match density {
                0 => rng.below(u64::from(universe)) == 0,
                1 => rng.below(8) == 0,
                2 => rng.below(2) == 0,
                _ => rng.below(64) != 0,
            })
            .collect();
        if list.is_empty() {
            list.push(rng.below(u64::from(universe)) as u32);
        }
        lists.insert(key, list);
    }
    lists
}

fn check_against_oracle(universe: u32, block_keys: u32, lists: &Lists) {
    let bytes = encode(universe, block_keys, lists);
    let index = index(&bytes, universe, block_keys);
    index.validate(1 << 32).unwrap();
    assert_eq!(index.key_count() as usize, lists.len());
    assert_eq!(
        index.posting_count(),
        lists.values().map(|l| l.len() as u64).sum::<u64>()
    );
    let entries: Lists = index
        .entries()
        .map(|(k, list)| {
            assert_eq!(list.len() as usize, lists[&k].len());
            (k, list.iter().collect())
        })
        .collect();
    assert_eq!(&entries, lists);
    let keys: Vec<u32> = lists.keys().copied().collect();
    let mut probes: Vec<u32> = keys.clone();
    for k in &keys {
        probes.extend([k.wrapping_sub(1), k.wrapping_add(1)]);
    }
    probes.extend([0, u32::MAX]);
    for probe in &probes {
        assert_eq!(
            index.lookup(*probe).map(|l| l.iter().collect::<Vec<_>>()),
            lists.get(probe).cloned(),
            "lookup {probe}"
        );
    }
    for (i, first) in probes.iter().enumerate() {
        let last = probes[(i * 7 + 3) % probes.len()];
        let expected: Vec<_> = lists
            .range(*first..=last.max(*first))
            .filter(|_| *first <= last)
            .map(|(k, l)| (*k, l.clone()))
            .collect();
        let actual: Vec<_> = index
            .range(*first, last)
            .map(|(k, l)| (k, l.iter().collect::<Vec<_>>()))
            .collect();
        assert_eq!(actual, expected, "range {first}..={last}");
    }
    let mut rng = Rng(u64::from(universe) * 31 + lists.len() as u64 + 1);
    for (key, list) in lists {
        let mut targets: Vec<u32> = (0..64)
            .map(|_| rng.below(u64::from(universe)) as u32)
            .collect();
        for v in list {
            targets.extend([v.saturating_sub(1), *v, v.saturating_add(1)]);
        }
        targets.sort_unstable();
        targets.dedup();
        let mut cursor = index.lookup(*key).unwrap().cursor();
        // Seeks within limits of 1 to 3 values decide the same targets with the same values
        // examined, each call examining at most its limit.
        let mut bounded = index.lookup(*key).unwrap().cursor();
        for (i, target) in targets.into_iter().enumerate() {
            assert_eq!(cursor.seek(target), list.binary_search(&target).is_ok());
            let limit = 1 + i as u64 % 3;
            let found = loop {
                let before = bounded.decoded();
                let found = bounded.seek_within(target, limit);
                assert!(bounded.decoded() - before <= limit);
                if let Some(found) = found {
                    break found;
                }
            };
            assert_eq!(found, list.binary_search(&target).is_ok());
            assert_eq!(bounded.decoded(), cursor.decoded());
        }
    }
}

#[test]
fn lookups_ranges_and_iteration_match_the_oracle_at_block_boundaries() {
    let mut rng = Rng(7);
    for universe in [1u32, 63, 64, 65, 1000] {
        for keys in [0usize, 1, 7, 8, 9, 16, 17, 40] {
            for block_keys in [SHARD_BLOCK_KEYS, SEGMENT_BLOCK_KEYS] {
                let lists = random_lists(&mut rng, keys, universe, 4 * keys as u64 + 1);
                check_against_oracle(universe, block_keys, &lists);
            }
        }
    }
}

#[test]
fn large_universes_and_wide_keys_round_trip() {
    let mut rng = Rng(11);
    // Miri interprets every seek; a smaller universe keeps multi-word bitmaps and wide keys.
    let (keys, universe) = if cfg!(miri) {
        (2, 5_000)
    } else {
        (20, 100_000)
    };
    let lists = random_lists(&mut rng, keys, universe, 1 << 32);
    check_against_oracle(universe, SHARD_BLOCK_KEYS, &lists);
    let empty = encode(0, SHARD_BLOCK_KEYS, &Lists::new());
    let index = index(&empty, 0, SHARD_BLOCK_KEYS);
    index.validate(1 << 24).unwrap();
    assert_eq!(index.entries().count(), 0);
    assert!(index.lookup(0).is_none());
}

fn representation(universe: u32, list: &[u32]) -> &'static str {
    let bytes = encode(universe, 8, &Lists::from([(5, list.to_vec())]));
    index(&bytes, universe, 8).validate(1 << 24).unwrap();
    match index(&bytes, universe, 8).lookup(5).unwrap() {
        PostingList::Single(_) => "single",
        PostingList::Pair(..) => "pair",
        PostingList::Varint { .. } => "list",
        PostingList::Bitmap { .. } => "bitmap",
    }
}

/// The descriptor's first byte and the body bytes of the list of a one-key index.
fn descriptor(universe: u32, list: &[u32]) -> (u8, usize) {
    let bytes = encode(universe, 8, &Lists::from([(5, list.to_vec())]));
    let body_len = u32::from_le_bytes(bytes[16..20].try_into().unwrap()) as usize;
    // The key's delta byte precedes the descriptor.
    (bytes[32 + 12 + 1], body_len - 1)
}

#[test]
fn descriptors_at_their_boundaries() {
    let universe = 100_000;
    for (ordinal, first, len) in [
        (0, 0, 1),
        (127, 127, 1),
        (128, 128, 2),
        (16_383, 191, 2),
        (16_384, 242, 4),
        (99_999, 242, 4),
    ] {
        assert_eq!(descriptor(universe, &[ordinal]), (first, len), "{ordinal}");
        check_against_oracle(universe, 8, &Lists::from([(5, vec![ordinal])]));
    }
    // Pairs: first ordinal and gap below 16,384.
    for (list, form) in [
        (vec![0, 1], "pair"),
        (vec![16_383, 32_767], "pair"),
        (vec![0, 16_384], "pair"),
        (vec![0, 16_385], "list"),
        (vec![16_384, 16_385], "list"),
    ] {
        assert_eq!(representation(universe, &list), form, "{list:?}");
        check_against_oracle(universe, 8, &Lists::from([(5, list)]));
    }
    assert_eq!(descriptor(universe, &[0, 1]).1, 4);
    // Lists of 3 to 18 ordinals take one descriptor byte before their length.
    for (count, first) in [(3u32, 224), (18, 239), (19, 240)] {
        let list: Vec<u32> = (0..count).map(|i| i * 1000).collect();
        let (byte, len) = descriptor(universe, &list);
        assert_eq!(byte, first, "{count}");
        assert_eq!(len, if count < 19 { 2 } else { 3 }, "{count}");
        check_against_oracle(universe, 8, &Lists::from([(5, list)]));
    }
}

#[test]
fn single_list_and_bitmap_thresholds() {
    assert_eq!(representation(1, &[0]), "single");
    assert_eq!(representation(100_000, &[99_999]), "single");
    // Two ordinals that fit a pair are a pair whatever the bitmap's size.
    assert_eq!(representation(2, &[0, 1]), "pair");
    // Universe 64: an 8-byte bitmap. Eight 1-byte varints tie and stay a LIST; nine
    // switch to the bitmap.
    assert_eq!(representation(64, &(0..8).collect::<Vec<_>>()), "list");
    assert_eq!(representation(64, &(0..9).collect::<Vec<_>>()), "bitmap");
    // Universe 65: a 16-byte bitmap.
    assert_eq!(representation(65, &(0..16).collect::<Vec<_>>()), "list");
    assert_eq!(representation(65, &(0..17).collect::<Vec<_>>()), "bitmap");
    // Gaps of 128 need two varint bytes: eight values cost 1 + 7 × 2 bytes against a
    // 120-byte bitmap.
    let wide: Vec<u32> = (0..8).map(|i| i * 129).collect();
    assert_eq!(representation(129 * 7 + 1, &wide), "list");
    assert_eq!(representation(128, &(0..16).collect::<Vec<_>>()), "list");
    assert_eq!(representation(128, &(0..17).collect::<Vec<_>>()), "bitmap");
}

#[test]
fn varints_of_one_to_five_bytes_round_trip() {
    let values = [
        0u32,
        127,
        128,
        16_383,
        16_384,
        2_097_151,
        2_097_152,
        268_435_455,
        268_435_456,
    ];
    let mut lists = Lists::new();
    let mut key = 0u32;
    for v in values {
        key = key.saturating_add(v).max(key + 1);
        lists.insert(key, vec![0, 1]);
    }
    lists.insert(u32::MAX, vec![0, 1]);
    check_against_oracle(2, 8, &lists);
    let wide = Lists::from([(9, vec![0, u32::MAX - 1])]);
    check_against_oracle(u32::MAX, 8, &wide);
}

/// Encodes `lists` as consecutive parts split at `cuts` (key positions, ascending).
fn encode_in_parts(universe: u32, block_keys: u32, lists: &Lists, cuts: &[usize]) -> Vec<u8> {
    let entries: Vec<_> = lists.iter().collect();
    let mut bounds = vec![0];
    bounds.extend(cuts.iter().copied().filter(|c| *c <= entries.len()));
    bounds.push(entries.len());
    let parts: Vec<_> = bounds.windows(2).map(|w| &entries[w[0]..w[1]]).collect();
    let sizes: Vec<PartSizes> = parts
        .iter()
        .map(|part| {
            let mut m = PartMeasure::new(universe, block_keys);
            for (key, list) in *part {
                m.push(**key, list.iter().copied());
            }
            m.finish()
        })
        .collect();
    let mut starts = Vec::new();
    let total = plan_parts(block_keys, &sizes, &mut starts);
    // Parts are written in reverse to show they do not depend on each other.
    write_parts(universe, block_keys, total, &starts, |encoders| {
        let mut encoders: Vec<_> = encoders.collect();
        for (part, mut encoder) in parts.iter().zip(encoders.drain(..)).rev() {
            for (key, list) in *part {
                encoder.push(**key, list.iter().copied());
            }
            encoder.finish();
        }
    })
    .unwrap()
}

#[test]
fn parts_encode_byte_for_byte_like_one_encoder() {
    let mut rng = Rng(0x9a27_5e1f);
    for round in 0..60 {
        let block_keys = [1, 2, 8, 16, 32][round % 5];
        let universe = [1, 3, 64, 200, 3000][round % 5];
        let keys = rng.below(300) as usize;
        let key_space = [400, 1 << 20, u64::from(u32::MAX) + 1][round % 3];
        let lists = random_lists(&mut rng, keys, universe, key_space);
        let mut cuts: Vec<usize> = (0..rng.below(12))
            .map(|_| rng.below(keys as u64 + 1) as usize)
            .collect();
        cuts.sort_unstable();
        let expected = encode(universe, block_keys, &lists);
        assert_eq!(
            encode_in_parts(universe, block_keys, &lists, &cuts),
            expected,
            "round {round}"
        );
    }
    // Delta varints of one to five bytes across part and block boundaries.
    let lists: Lists = [
        0u32,
        127,
        128,
        16_511,
        16_512,
        2_113_663,
        270_549_119,
        u32::MAX,
    ]
    .into_iter()
    .map(|k| (k, vec![0, 1]))
    .collect();
    for cuts in [vec![], vec![1], vec![1, 2, 3, 4, 5, 6, 7], vec![3, 3, 5]] {
        for block_keys in [1, 2, 3, 16, 32] {
            assert_eq!(
                encode_in_parts(2, block_keys, &lists, &cuts),
                encode(2, block_keys, &lists)
            );
        }
    }
}

// Byte-level mutations of a small index, one admission rule each.
fn fixture() -> (Vec<u8>, u32) {
    let lists = Lists::from([
        (3, vec![1]),
        (5, vec![0, 2]),
        (9, (0..60).collect()),
        (11, vec![4]),
        (12, vec![1, 3, 5]),
        (20, vec![7]),
        (21, vec![0, 6]),
        (22, vec![2]),
        (30, vec![1, 9]),
    ]);
    (encode(64, 8, &lists), 64)
}

fn rejects(change: impl FnOnce(&mut Vec<u8>)) {
    let (mut bytes, universe) = fixture();
    index(&bytes, universe, 8).validate(1 << 24).unwrap();
    change(&mut bytes);
    let rejected = PostingIndex::open(&bytes, universe, 8)
        .and_then(|index| index.validate(1 << 24))
        .is_err();
    assert!(rejected);
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// A one-key index over `universe` whose key 3 has `postings` postings in the list `descriptor`
/// with `arena` bytes.
fn raw(universe: u32, postings: u64, descriptor: &[u8], arena: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for v in [universe, 1, 8, 0] {
        bytes.extend(v.to_le_bytes());
    }
    bytes.extend((1 + descriptor.len() as u32).to_le_bytes());
    bytes.extend((arena.len() as u32).to_le_bytes());
    bytes.extend(postings.to_le_bytes());
    bytes.extend([3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    bytes.push(0);
    bytes.extend(descriptor);
    bytes.resize(bytes.len().next_multiple_of(8), 0);
    bytes.extend(arena);
    bytes
}

fn raw_rejected(universe: u32, postings: u64, descriptor: &[u8], arena: &[u8]) -> bool {
    let bytes = raw(universe, postings, descriptor, arena);
    PostingIndex::open(&bytes, universe, 8)
        .and_then(|index| index.validate(1 << 24))
        .is_err()
}

const BODY: usize = 32 + 2 * 12;
macro_rules! malformed {
    ($name:ident, $change:expr) => {
        #[test]
        fn $name() {
            rejects($change);
        }
    };
}
malformed!(wrong_universe, |b| put32(b, 0, 65));
malformed!(wrong_block_size, |b| put32(b, 8, 16));
malformed!(key_delta_bytes, |b| {
    let stored = u32::from_le_bytes(b[12..16].try_into().unwrap());
    put32(b, 12, stored + 1);
});
malformed!(length_arithmetic, |b| b.extend([0; 8]));
malformed!(body_length_field, |b| put32(b, 16, 1));
malformed!(key_count_without_postings, |b| {
    b[24..32].fill(0);
});
malformed!(nonzero_padding, |b| {
    let body_len = u32::from_le_bytes(b[16..20].try_into().unwrap()) as usize;
    let end = BODY + body_len;
    assert!(!end.is_multiple_of(8), "fixture has padding");
    b[end] = 1;
});
malformed!(duplicate_key_in_block, |b| {
    // The second key's delta (2) becomes 0.
    b[BODY + 2] = 0;
});
malformed!(block_first_key_disagrees_with_body, |b| {
    // The first key of a block carries delta 0.
    b[BODY] = 1;
});
malformed!(unsorted_block_first_keys, |b| put32(b, 32 + 12, 1));
malformed!(body_tiling_gap, |b| put32(b, 32 + 12 + 4, 1));
malformed!(arena_tiling_gap, |b| put32(b, 32 + 12 + 8, 1));
malformed!(unused_descriptor, |b| {
    // The first descriptor (SINGLE 1) becomes a byte no form takes.
    b[BODY + 1] = 243;
});
malformed!(unused_pair_descriptor, |b| {
    // Key 5's PAIR takes the bytes above the 28-bit pairs.
    assert_eq!(b[BODY + 3], 192);
    b[BODY + 3] = 208;
});
malformed!(list_count_mismatch, |b| {
    // Key 12's short LIST of three ordinals claims four.
    let at = BODY + 13;
    assert_eq!(b[at], 224);
    b[at] = 225;
});
malformed!(list_length_mismatch, |b| {
    let at = BODY + 14;
    assert_eq!(b[at], 3);
    b[at] = 2;
});
malformed!(bitmap_popcount, |b| {
    let at = BODY + 8;
    assert_eq!((b[at], b[at + 1]), (241, 60));
    b[at + 1] = 59;
});
malformed!(bitmap_high_bits, |b| {
    *b = encode(60, 8, &Lists::from([(3, (0..20).collect())]));
    let last = b.len() - 1;
    b[last] |= 0x80;
});
malformed!(list_ordinal_at_universe, |b| {
    *b = encode(64, 8, &Lists::from([(3, vec![1, 5, 63])]));
    let arena = b.len() - 3;
    b[arena + 2] = 58;
});
malformed!(single_ordinal_at_universe, |b| {
    *b = encode(65, 8, &Lists::from([(3, vec![64])]));
    put32(b, 0, 64);
});
malformed!(pair_ordinal_at_universe, |b| {
    *b = encode(65, 8, &Lists::from([(3, vec![0, 64])]));
    put32(b, 0, 64);
});
malformed!(posting_count_mismatch, |b| put32(b, 24, 1));
malformed!(key_above_bound, |b| {
    *b = encode(64, 8, &Lists::from([(1 << 24, vec![1])]));
});

#[test]
fn raw_indexes_are_admitted_only_in_canonical_form() {
    // The canonical forms themselves.
    assert!(!raw_rejected(64, 1, &[5], &[]));
    assert!(!raw_rejected(200, 1, &[128, 150], &[]));
    assert!(!raw_rejected(100_000, 1, &[242, 0xa0, 0x9c, 0x01], &[]));
    assert!(!raw_rejected(64, 2, &[192, 0, 0, 1], &[]));
    assert!(!raw_rejected(64, 3, &[224, 3], &[1, 1, 1]));
    // A SINGLE below 128 in two bytes, below 16,384 in the long form, and a long ordinal's
    // overlong varint.
    assert!(raw_rejected(64, 1, &[128, 5], &[]));
    assert!(raw_rejected(100_000, 1, &[242, 0xa0, 0x1f], &[]));
    assert!(raw_rejected(
        100_000,
        1,
        &[242, 0xa0, 0x9c, 0x81, 0x00],
        &[]
    ));
    // Two ordinals that fit a pair, as a LIST and as a BITMAP.
    assert!(raw_rejected(64, 2, &[240, 2, 2], &[1, 0]));
    assert!(raw_rejected(64, 2, &[241, 2], &[3, 0, 0, 0, 0, 0, 0, 0]));
    // A pair whose second ordinal reaches the universe.
    assert!(raw_rejected(64, 2, &[192, 0, 0, 63], &[]));
    // Three ordinals in the long LIST form, and as a BITMAP larger than their LIST.
    assert!(raw_rejected(64, 3, &[240, 3, 3], &[1, 1, 1]));
    assert!(raw_rejected(64, 3, &[241, 3], &[7, 0, 0, 0, 0, 0, 0, 0]));
    // Nine one-byte ordinals over universe 64 take more than its 8-byte bitmap.
    assert!(!raw_rejected(
        64,
        9,
        &[241, 9],
        &[0xff, 1, 0, 0, 0, 0, 0, 0]
    ));
    assert!(raw_rejected(64, 9, &[230, 9], &[0; 9]));
    // A LIST whose varint overruns its length.
    assert!(raw_rejected(64, 3, &[224, 3], &[1, 1, 0x81]));
}

#[test]
fn every_index_stores_its_key_delta_bytes() {
    let mut rng = Rng(0x51de_c0de);
    for block_keys in [SHARD_BLOCK_KEYS, SEGMENT_BLOCK_KEYS] {
        for keys in [0usize, 1, 31, 32, 33, 500] {
            let lists = random_lists(&mut rng, keys, 40, 1 << 24);
            let mut bytes = encode(40, block_keys, &lists);
            let stored = index(&bytes, 40, block_keys);
            stored.validate(1 << 24).unwrap();
            let deltas: u64 = lists
                .keys()
                .collect::<Vec<_>>()
                .windows(2)
                .map(|w| (64 - u64::from(w[1] - w[0]).leading_zeros() as u64).div_ceil(7))
                .sum();
            assert_eq!(u64::from(stored.key_delta_bytes()), deltas);
            assert_eq!(
                stored.superindex_bound(),
                superindex_bound(keys as u64, deltas)
            );
            // Any other value is rejected.
            put32(&mut bytes, 12, deltas as u32 + 1);
            assert!(index(&bytes, 40, block_keys).validate(1 << 24).is_err());
        }
    }
}

#[test]
fn mutated_indexes_never_read_out_of_bounds() {
    let mut rng = Rng(3);
    let lists = random_lists(&mut rng, 40, 300, 1 << 20);
    let bytes = encode(300, 8, &lists);
    let keys: Vec<u32> = lists.keys().copied().collect();
    let iterations = if cfg!(miri) { 200 } else { 20_000 };
    for _ in 0..iterations {
        let mut bad = bytes.clone();
        for _ in 0..1 + rng.below(3) {
            let at = rng.below(bad.len() as u64) as usize;
            bad[at] = rng.next() as u8;
        }
        let Ok(index) = PostingIndex::open(&bad, 300, 8) else {
            continue;
        };
        let _ = index.validate(1 << 24);
        for (_, list) in index.entries() {
            assert!(list.iter().all(|v| v < 300));
            let mut cursor = list.cursor();
            for target in (0..300).step_by(7) {
                cursor.seek(target);
            }
        }
        for key in keys.iter().step_by(5) {
            if let Some(list) = index.lookup(*key) {
                assert!(list.iter().count() <= 300);
            }
        }
        for _ in index.range(keys[3], keys[30]) {}
    }
}

/// Merges the key sets of `shards` into one segment family, shard `i` as ordinal `i`, and checks
/// that the family takes at most what the shards declare for their keys
/// ([`PostingIndex::superindex_bound`] of each shard's section).
fn assert_merged_within_declared(name: &str, shards: &[Vec<u32>]) {
    let declared: u64 = shards
        .iter()
        .map(|keys| {
            let lists: Lists = keys.iter().map(|k| (*k, vec![0])).collect();
            let bytes = encode(1, SHARD_BLOCK_KEYS, &lists);
            index(&bytes, 1, SHARD_BLOCK_KEYS).superindex_bound()
        })
        .sum();
    let mut merged = Lists::new();
    for (ordinal, keys) in shards.iter().enumerate() {
        for key in keys {
            merged.entry(*key).or_default().push(ordinal as u32);
        }
    }
    let universe = shards.len() as u32;
    let bytes = encode(universe, SEGMENT_BLOCK_KEYS, &merged);
    index(&bytes, universe, SEGMENT_BLOCK_KEYS)
        .validate(1 << 32)
        .unwrap();
    assert!(
        bytes.len() as u64 <= declared,
        "{name}: merged {} > declared {declared}",
        bytes.len()
    );
}

#[test]
fn identical_shards_merge_within_what_they_declare() {
    let mut rng = Rng(0xa11);
    let keys: Vec<u32> = random_lists(&mut rng, 600, 1, 1 << 32)
        .into_keys()
        .collect();
    for n in [2, 33, 300] {
        assert_merged_within_declared(&format!("{n} identical"), &vec![keys.clone(); n]);
    }
}

#[test]
fn interleaved_disjoint_shards_merge_within_what_they_declare() {
    // Shard `i` of `n` holds every `n`th key from `i`: every merged key is a SINGLE, one
    // byte below ordinal 128 and two from 128, and the merged keys are consecutive.
    for n in [33u32, 127, 128, 129] {
        let shards: Vec<Vec<u32>> = (0..n)
            .map(|i| (0..64).map(|j| j * n + i).collect())
            .collect();
        assert_merged_within_declared(&format!("{n} interleaved"), &shards);
    }
    // Shard `i` holds a run of consecutive keys after shard `i - 1`'s: a merged key takes what
    // its shard declares for it, a one-byte gap and, from ordinal 128, a two-byte SINGLE.
    let shards: Vec<Vec<u32>> = (0..300)
        .map(|i| (i * 4096..(i + 1) * 4096).collect())
        .collect();
    assert_merged_within_declared("300 consecutive runs", &shards);
}

#[test]
fn alternating_pairs_and_their_rewrites_merge_within_what_they_declare() {
    // Each segment block of 32 keys is a PAIR of neighbouring shards, the pairs alternating
    // from block to block.
    let n = 64u32;
    let mut shards = vec![Vec::new(); n as usize];
    for key in 0..32 * 4 * n {
        let pair = 2 * ((key / SEGMENT_BLOCK_KEYS) % (n / 2));
        shards[pair as usize].push(key);
        shards[pair as usize + 1].push(key);
    }
    assert_merged_within_declared("alternating pairs", &shards);
    // Removing every other shard and rewriting turns the PAIRs into SINGLEs.
    let kept: Vec<Vec<u32>> = shards.iter().step_by(2).cloned().collect();
    assert_merged_within_declared("alternating pairs rewritten", &kept);
    let kept: Vec<Vec<u32>> = shards.iter().skip(1).step_by(3).cloned().collect();
    assert_merged_within_declared("alternating pairs, a third kept", &kept);
}

#[test]
fn sparse_shards_up_to_the_ordinal_limit_merge_within_what_they_declare() {
    // 16,384 shards: shard `i` holds keys `5i` and `5i + 5`, which it shares with shard
    // `i + 1`, so ordinals up to 16,383 form SINGLEs and PAIRs, and every shard holds one more
    // key whose list is a BITMAP of every shard.
    let n = SHORT_ORDINALS;
    let shards: Vec<Vec<u32>> = (0..n).map(|i| vec![5 * i, 5 * i + 5, 1 << 31]).collect();
    assert_merged_within_declared("sparse 16,384", &shards);
    let kept: Vec<Vec<u32>> = shards.iter().step_by(2).cloned().collect();
    assert_merged_within_declared("sparse 16,384, half kept", &kept);
}

#[test]
fn random_overlapping_shards_merge_within_what_they_declare() {
    let mut rng = Rng(0x0dd5);
    for n in [3usize, 19, 140, 600] {
        for space in [64u64, 4096, 1 << 20] {
            let shards: Vec<Vec<u32>> = (0..n)
                .map(|_| {
                    let keys = rng.below(200) as usize;
                    random_lists(&mut rng, keys.min(space as usize), 1, space)
                        .into_keys()
                        .collect()
                })
                .collect();
            assert_merged_within_declared(&format!("{n} random over {space}"), &shards);
        }
    }
}
