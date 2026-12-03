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
    match index(&bytes, universe, 8).lookup(5).unwrap() {
        PostingList::Single(_) => "single",
        PostingList::Varint { .. } => "list",
        PostingList::Bitmap { .. } => "bitmap",
    }
}

#[test]
fn single_list_and_bitmap_thresholds() {
    assert_eq!(representation(1, &[0]), "single");
    assert_eq!(representation(100_000, &[99_999]), "single");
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
        let block_keys = [1, 2, 8, 16][round % 4];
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
        for block_keys in [1, 2, 3, 16] {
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
malformed!(reserved_header_word, |b| put32(b, 12, 1));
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
malformed!(descriptor_tag_three, |b| {
    // The first descriptor (SINGLE 1 = 0x06) gets tag 3.
    b[BODY + 1] = 0x07;
});
malformed!(overlong_varint, |b| {
    let mut lists = Lists::new();
    lists.insert(3, vec![1]);
    let mut bytes = encode(64, 8, &lists);
    // Descriptor 0x06 re-encoded as two bytes 0x86 0x00 with the length fields fixed.
    let at = 32 + 12;
    bytes.splice(at + 1..at + 2, [0x86, 0x00]);
    put32(&mut bytes, 16, 3);
    bytes.truncate(32 + 12 + 3);
    bytes.resize(48, 0);
    *b = bytes;
});
malformed!(list_should_be_single, |b| {
    *b = encode(64, 8, &Lists::from([(3, vec![1, 2])]));
    // LIST count 2 → count 1 with one list byte.
    let at = 32 + 12 + 1;
    b[at] = 1 << 2;
    b[at + 1] = 1;
    put32(b, 20, 1);
    put32(b, 24, 1);
    b.truncate(b.len() - 1);
});
malformed!(list_should_be_bitmap, |b| {
    // A 9-element LIST over universe 64 is larger than the 8-byte bitmap.
    let mut bytes = Vec::new();
    for v in [64u32, 1, 8, 0] {
        bytes.extend(v.to_le_bytes());
    }
    bytes.extend(3u32.to_le_bytes());
    bytes.extend(9u32.to_le_bytes());
    bytes.extend(9u64.to_le_bytes());
    bytes.extend([7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    bytes.extend([0, 9 << 2, 9]);
    bytes.resize(48, 0);
    bytes.extend([0, 0, 0, 0, 0, 0, 0, 0, 0]);
    *b = bytes;
});
malformed!(bitmap_should_be_list, |b| {
    let mut bytes = Vec::new();
    for v in [64u32, 1, 8, 0, 2, 8] {
        bytes.extend(v.to_le_bytes());
    }
    bytes.extend(2u64.to_le_bytes());
    bytes.extend([7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    bytes.extend([0, (2 << 2) | 1]);
    bytes.resize(48, 0);
    bytes.extend(3u64.to_le_bytes());
    *b = bytes;
});
malformed!(list_count_mismatch, |b| {
    // Key 5's LIST of two ordinals claims three.
    b[BODY + 3] = (3 << 2) as u8;
});
malformed!(list_length_mismatch, |b| {
    b[BODY + 4] = 3;
});
malformed!(list_ordinal_at_universe, |b| {
    *b = encode(64, 8, &Lists::from([(3, vec![1, 63])]));
    let arena = b.len() - 2;
    b[arena + 1] = 62;
});
malformed!(single_ordinal_at_universe, |b| {
    *b = encode(65, 8, &Lists::from([(3, vec![64])]));
    put32(b, 0, 64);
});
malformed!(bitmap_popcount, |b| {
    let bitmap = (BODY..b.len())
        .find(|&i| b[i] == (60 << 2 | 1) as u8)
        .unwrap();
    b[bitmap] = (59 << 2 | 1) as u8;
});
malformed!(bitmap_high_bits, |b| {
    *b = encode(60, 8, &Lists::from([(3, (0..20).collect())]));
    let last = b.len() - 1;
    b[last] |= 0x80;
});
malformed!(posting_count_mismatch, |b| put32(b, 24, 1));
malformed!(key_above_bound, |b| {
    *b = encode(64, 8, &Lists::from([(1 << 24, vec![1])]));
});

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
