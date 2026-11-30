#[path = "../src/plan/ascii.rs"]
mod ascii;
#[allow(dead_code)]
#[path = "../src/plan/literal.rs"]
mod literal;
#[cfg(feature = "allocation-profile")]
#[path = "../src/measurements.rs"]
pub mod measurements;
use corfedo_model::{ExecutionBudget, PartialReason, WorkCancellation, WorkMeter};
use literal::LiteralMatcher as AsciiSubstring;

fn meter() -> WorkMeter {
    WorkMeter::new(ExecutionBudget::default(), WorkCancellation::default()).unwrap()
}

fn oracle(text: &[u8], needle: &[u8]) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return Some((0, 0));
    }
    text.windows(needle.len())
        .position(|part| part.eq_ignore_ascii_case(needle))
        .map(|start| (start, start + needle.len()))
}

#[test]
fn exhaustive_short_ascii_and_unicode_match_offsets() {
    #[cfg(feature = "allocation-profile")]
    let _source = measurements::SourceGuard::new();
    let mut strings = vec![String::new()];
    let mut level = vec![String::new()];
    for _ in 0..3 {
        level = level
            .iter()
            .flat_map(|s| ["a", "A", "b", "B", "é", "É"].map(|c| format!("{s}{c}")))
            .collect();
        strings.extend(level.clone());
    }
    for needle in &strings {
        let matcher = AsciiSubstring::new_sensitive(needle, false);
        assert!(matcher.memory_usage() >= needle.len());
        for text in &strings {
            assert_eq!(
                matcher.find_from(text.as_bytes(), 0, &mut meter()),
                Some(oracle(text.as_bytes(), needle.as_bytes())),
                "{text:?} / {needle:?}"
            );
        }
    }
}

#[test]
fn chunk_boundaries_keep_first_match_and_utf8_offsets() {
    for needle in [
        "a",
        "aB",
        "InT",
        "->",
        "éAbÉ",
        "abaBaba",
        &format!("{}b", "a".repeat(1023)),
    ] {
        let matcher = AsciiSubstring::new_sensitive(needle, false);
        for offset in [65530, 65535, 65536, 65537, 131071] {
            let mut text = vec![b'x'; offset];
            text.extend_from_slice(needle.to_ascii_uppercase().as_bytes());
            text.extend_from_slice(needle.as_bytes());
            let mut work = meter();
            assert_eq!(
                matcher.find_from(&text, 0, &mut work),
                Some(oracle(&text, needle.as_bytes()))
            );
        }
    }
}

#[test]
fn repetitive_near_matches_remain_linear_and_bounded() {
    let needle = format!("{}b", "a".repeat(1023));
    let matcher = AsciiSubstring::new_sensitive(&needle, false);
    let mut text = vec![b'A'; 4 * 1024 * 1024];
    let mut work = meter();
    assert_eq!(matcher.find_from(&text, 0, &mut work), Some(None));
    assert!(work.summary().work_units <= text.len() as u64 + 64 * 1023);
    text.push(b'B');
    assert_eq!(
        matcher.find_from(&text, 0, &mut meter()),
        Some(Some((text.len() - needle.len(), text.len())))
    );
}

#[test]
fn cancellation_deadline_and_overlap_budget_are_incomplete() {
    let matcher = AsciiSubstring::new_sensitive("ab", false);
    let cancel = WorkCancellation::default();
    let mut work = WorkMeter::new(ExecutionBudget::default(), cancel.clone()).unwrap();
    cancel.cancel();
    assert_eq!(matcher.find_from(b"ab", 0, &mut work), None);
    assert!(
        work.summary()
            .partial_reasons
            .contains(&PartialReason::Cancelled)
    );
    let mut work = WorkMeter::with_deadline(
        ExecutionBudget::default(),
        WorkCancellation::default(),
        std::time::Instant::now(),
    )
    .unwrap();
    assert_eq!(matcher.find_from(b"ab", 0, &mut work), None);
    assert!(
        work.summary()
            .partial_reasons
            .contains(&PartialReason::Deadline)
    );
    let mut work = WorkMeter::new(
        ExecutionBudget {
            max_work_units: 1,
            ..ExecutionBudget::default()
        },
        WorkCancellation::default(),
    )
    .unwrap();
    assert!(work.spend(1));
    assert_eq!(matcher.find_from(&vec![b'a'; 65538], 0, &mut work), None);
    assert!(
        work.summary()
            .partial_reasons
            .contains(&PartialReason::WorkLimit)
    );
}

#[test]
fn greedy_occurrences_are_global_across_windows_for_both_case_modes() {
    for needle in [
        "a",
        "aaa",
        "x_Y",
        "!= NULL",
        "::",
        "aaaaaaa",
        "éAbÉ",
        &format!("{}b", "a".repeat(1023)),
    ] {
        for case in [true, false] {
            let matcher = AsciiSubstring::new_sensitive(needle, case);
            for offset in [0, 65530, 65535, 65536, 131071] {
                let mut text = vec![b'x'; offset];
                for _ in 0..100 {
                    text.extend_from_slice(needle.as_bytes());
                }
                let mut expected = Vec::new();
                let mut start = 0;
                while start + needle.len() <= text.len() {
                    if (case && text[start..start + needle.len()] == *needle.as_bytes())
                        || (!case
                            && text[start..start + needle.len()]
                                .eq_ignore_ascii_case(needle.as_bytes()))
                    {
                        expected.push((start, start + needle.len()));
                        start += needle.len();
                    } else {
                        start += 1;
                    }
                }
                let mut cursor = matcher.occurrences_from(&text, 0);
                let mut actual = Vec::new();
                let mut work = meter();
                while let Some(r) = cursor.next(&mut work).unwrap() {
                    actual.push(r);
                }
                assert_eq!(actual, expected, "{needle} {case} {offset}");
            }
        }
    }
}

/// Leftmost non-overlapping ASCII case-insensitive matches.
fn all_matches(text: &[u8], needle: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0;
    while start + needle.len() <= text.len() {
        if text[start..start + needle.len()].eq_ignore_ascii_case(needle) {
            out.push((start, start + needle.len()));
            start += needle.len();
        } else {
            start += 1;
        }
    }
    out
}

#[test]
fn vector_kernel_equals_scalar_reference_across_vector_boundaries() {
    let alphabet = b"aAbB_ -xX\xc3\xa9\x00\xff`@{[";
    let mut state = 0x9e37_79b9u32;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state as usize
    };
    for round in 0..3000 {
        let len = next() % 300;
        let mut text: Vec<u8> = (0..len)
            .map(|_| alphabet[next() % alphabet.len()])
            .collect();
        let needle: Vec<u8> = if round % 3 == 0 || len < 2 {
            (0..1 + next() % 6)
                .map(|_| alphabet[next() % alphabet.len()])
                .collect()
        } else {
            let start = next() % (len - 1);
            let end = (start + 1 + next() % 40).min(len);
            text[start..end].to_vec()
        };
        // Plant flipped-case copies at vector-boundary offsets.
        for at in [15usize, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128] {
            if at + needle.len() <= text.len() && next() % 2 == 0 {
                for (i, &b) in needle.iter().enumerate() {
                    text[at + i] = if next() % 2 == 0 {
                        b.to_ascii_uppercase()
                    } else {
                        b.to_ascii_lowercase()
                    };
                }
            }
        }
        let kernel = ascii::AsciiSubstring::new(&needle);
        #[cfg(target_arch = "x86_64")]
        let kernels = kernel.x86_variants();
        #[cfg(not(target_arch = "x86_64"))]
        let kernels = [kernel];
        let expected = all_matches(&text, &needle);
        for kernel in &kernels {
            assert_eq!(
                kernel.iter(&text).collect::<Vec<_>>(),
                expected,
                "{text:?} / {needle:?}"
            );
            assert_eq!(kernel.find(&text), expected.first().copied());
            if text.len() >= needle.len() {
                assert_eq!(
                    kernel.scalar(&text, 0, text.len() - needle.len()),
                    expected.first().map(|r| r.0)
                );
            }
        }
    }
}

#[test]
fn a_probe_charges_its_hit_window_up_to_the_match_end() {
    for sensitive in [true, false] {
        let needle = "zqfoo";
        let matcher = AsciiSubstring::new_sensitive(needle, sensitive);
        let mut text = vec![b'x'; 3 * 65536];
        let charged = |text: &[u8], from| {
            let mut probe = meter();
            let found = matcher.probe_from(text, from, &mut probe);
            let mut find = meter();
            assert_eq!(matcher.find_from(text, from, &mut find), found);
            (found, probe.summary().work_units, find.summary().work_units)
        };
        // Without a match every window is charged in full, as by `find_from`.
        let (found, probe, find) = charged(&text, 0);
        assert_eq!(found, Some(None));
        assert_eq!(probe, find);
        assert_eq!(probe, text.len() as u64 + 2 * 4);
        // A match in the first window: its bytes up to the match end.
        text[3000..3005].copy_from_slice(needle.as_bytes());
        let (found, probe, find) = charged(&text, 0);
        assert_eq!(found, Some(Some((3000, 3005))));
        assert_eq!(probe, 3005);
        assert_eq!(find, 65536 + 4);
        // A match in the second window: the first window in full, then up to the match end.
        text[3000..3005].copy_from_slice(b"xxxxx");
        let at = 65536 + 7000;
        text[at..at + 5].copy_from_slice(needle.as_bytes());
        let (found, probe, _) = charged(&text, 0);
        assert_eq!(found, Some(Some((at, at + 5))));
        assert_eq!(probe, 65536 + 4 + 7005);
        // From an offset: the window starts there.
        let (found, probe, _) = charged(&text, 65536 + 1000);
        assert_eq!(found, Some(Some((at, at + 5))));
        assert_eq!(probe, 6005);
    }
}
