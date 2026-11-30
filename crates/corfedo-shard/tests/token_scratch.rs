//! The key scratch of a field's token entries stays proportional to its distinct keys.
use corfedo_shard::*;
use std::collections::BTreeMap;

fn entries(text: &[u8], scratch: &mut KeyScratch) -> BTreeMap<Vec<u8>, u32> {
    let mut out = BTreeMap::new();
    field_entries(
        text,
        std::iter::once(0..text.len()),
        scratch,
        |at, len, count| {
            let key = text[at as usize..at as usize + len as usize].to_vec();
            assert!(out.insert(key, count).is_none());
        },
    );
    out
}

#[test]
fn scratch_is_bounded_by_the_distinct_keys_of_a_repetitive_text() {
    // Every byte starts a token; the 32 distinct keys are runs of underscores.
    let text = vec![b'_'; 1 << 20];
    let mut scratch = KeyScratch::default();
    let found = entries(&text, &mut scratch);
    assert_eq!(found.len(), 32);
    assert_eq!(found[&vec![b'_'; 32]], (1 << 20) - 31);
    assert_eq!(found.values().map(|c| u64::from(*c)).sum::<u64>(), 1 << 20);
    assert!(scratch.pending_capacity() <= PENDING_KEYS);
    assert!(scratch.distinct_capacity() <= 2 * 64);
}

#[test]
fn merged_keys_equal_a_direct_count() {
    // More distinct keys than one batch, each repeated, in an order that is not sorted.
    let text: String = (0..30_000u32)
        .map(|i| format!("k{} ", (i * 7919) % 12_000))
        .collect();
    let mut expected: BTreeMap<Vec<u8>, u32> = BTreeMap::new();
    token_keys(text.as_bytes(), |start, len| {
        *expected
            .entry(text.as_bytes()[start..start + len].to_vec())
            .or_default() += 1;
    });
    let mut scratch = KeyScratch::default();
    assert_eq!(entries(text.as_bytes(), &mut scratch), expected);
    assert!(scratch.pending_capacity() <= 2 * expected.len().max(PENDING_KEYS));
}
