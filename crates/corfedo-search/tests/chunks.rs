use corfedo_model::ByteRange;
use corfedo_search::chunks::*;
use corfedo_shard::line_offsets;
fn range(a: u64, b: u64) -> ByteRange {
    ByteRange::new(a, b).unwrap()
}

#[test]
fn positional_windows_merge_adjacent_lines_and_keep_every_span() {
    let text = "one\nfoo bar foo\nthree\nfoo\nlast\n";
    let spans = [range(4, 7), range(12, 15), range(22, 25)];
    let p = build_chunks(
        text,
        &line_offsets(text.as_bytes()),
        &spans,
        ChunkOptions {
            context_lines: 1,
            max_chunks: 10,
            max_bytes: 1000,
        },
    )
    .unwrap();
    assert_eq!(p.chunks.len(), 1);
    assert_eq!(p.chunks[0].highlights.len(), 3);
    assert_eq!(p.chunks[0].content, text);
    // Chunk lines are one-based and inclusive.
    assert_eq!((p.chunks[0].start_line, p.chunks[0].end_line), (1, 5));
    for (h, s) in p.chunks[0].highlights.iter().zip(spans) {
        assert_eq!(
            &p.chunks[0].content[h.start() as usize..h.end() as usize],
            &text[s.start() as usize..s.end() as usize]
        );
    }
}

#[test]
fn utf8_windows_byte_alignment_newlines_and_output_limits() {
    for text in ["café needle\nnext\n", "café needle\nnext"] {
        let p = build_chunks(
            text,
            &line_offsets(text.as_bytes()),
            &[range(6, 12)],
            ChunkOptions {
                context_lines: 1,
                max_chunks: 1,
                max_bytes: 100,
            },
        )
        .unwrap();
        assert_eq!(p.chunks[0].content, text);
        assert_eq!(p.chunks[0].highlights, vec![range(6, 12)]);
        let p = build_chunks(
            text,
            &line_offsets(text.as_bytes()),
            &[range(6, 12)],
            ChunkOptions {
                context_lines: 1,
                max_chunks: 1,
                max_bytes: 4,
            },
        )
        .unwrap();
        assert!(p.truncated);
        assert_eq!(p.chunks[0].content, " nee");
        assert_eq!(p.chunks[0].range, range(5, 9));
        assert!(p.chunks[0].cut_before && p.chunks[0].cut_after);
        assert_eq!(p.chunks[0].highlights, vec![range(1, 4)]);
    }
    assert!(build_chunks("é", &[0], &[range(1, 2)], ChunkOptions::default()).is_err());
}

#[test]
fn structural_boundary_transitions() {
    for (s, pos) in [
        ("parseHttp", 5),
        ("HTTPClient", 4),
        ("http_client", 4),
        ("http_client", 5),
        ("foo.bar", 3),
        ("foo.bar", 4),
        ("v2data", 1),
        ("v2data", 2),
        ("hello", 0),
        ("hello", 5),
    ] {
        assert!(boundaries(s.as_bytes(), pos, pos).0, "{s} {pos}");
    }
    assert_eq!(boundaries(b"parsesomething", 0, 5), (true, false));
    assert_eq!(boundaries(b"hello", 3, 3), (false, false));
}

#[test]
fn long_utf8_line_preview_contains_late_match_and_preserves_crlf() {
    let prefix = "é".repeat(50_000);
    let text = format!("{prefix}Client\r\nnext\r\n");
    let start = prefix.len() as u64;
    let page = build_chunks(
        &text,
        &line_offsets(text.as_bytes()),
        &[range(start, start + 6)],
        ChunkOptions {
            context_lines: 1,
            max_chunks: 1,
            max_bytes: 24,
        },
    )
    .unwrap();
    assert!(page.truncated);
    assert_eq!(page.chunks.len(), 1);
    let chunk = &page.chunks[0];
    assert!(chunk.content.len() <= 24);
    assert_eq!(
        chunk.content,
        text[chunk.range.start() as usize..chunk.range.end() as usize]
    );
    assert!(chunk.content.contains("Client\r\n"));
    // A match near the line end starts a quarter of the 24-byte share before it, and the unused bytes
    // go to the context line.
    assert_eq!(chunk.content, "éééClient\r\nnext\r\n");
    assert!(chunk.cut_before && !chunk.cut_after);
    assert_eq!(chunk.highlights.len(), 1);
    let highlight = chunk.highlights[0];
    assert_eq!(
        &chunk.content[highlight.start() as usize..highlight.end() as usize],
        "Client"
    );
    assert_eq!(chunk.range.start() + highlight.start(), start);
    assert_eq!(chunk.range.start() + highlight.end(), start + 6);
}

#[test]
fn chunks_with_multiple_windows_and_empty_matches_are_bounded() {
    let text = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n";
    let p = build_chunks(
        text,
        &line_offsets(text.as_bytes()),
        &[range(0, 1), range(18, 19)],
        ChunkOptions {
            context_lines: 0,
            max_chunks: 1,
            max_bytes: 100,
        },
    )
    .unwrap();
    assert!(p.truncated);
    assert_eq!(p.chunks.len(), 1);
    let p = build_chunks(
        text,
        &line_offsets(text.as_bytes()),
        &[],
        ChunkOptions::default(),
    )
    .unwrap();
    assert_eq!(p.chunks.len(), 1);
    assert!(p.chunks[0].highlights.is_empty());
}

fn options(context_lines: usize, max_chunks: usize, max_bytes: usize) -> ChunkOptions {
    ChunkOptions {
        context_lines,
        max_chunks,
        max_bytes,
    }
}

fn spans_of(text: &str, word: &str) -> Vec<ByteRange> {
    text.match_indices(word)
        .map(|(i, w)| range(i as u64, (i + w.len()) as u64))
        .collect()
}

/// Checks the page invariants; without truncation every match line and its context lines are shown.
fn check(text: &str, spans: &[ByteRange], o: ChunkOptions, page: &ChunkPage) {
    let offsets = line_offsets(text.as_bytes());
    let line = |byte: u64| offsets.partition_point(|v| u64::from(*v) <= byte) - 1;
    let starts_line = |i: usize| offsets.contains(&(i as u32));
    let ends_line = |i: usize| i == text.len() || text.as_bytes()[i - 1] == b'\n';
    assert!(page.chunks.len() <= o.max_chunks);
    assert!(
        page.chunks.iter().map(|c| c.content.len()).sum::<usize>() <= o.max_bytes,
        "{text:?} {spans:?} {o:?} {page:?}"
    );
    for pair in page.chunks.windows(2) {
        assert!(
            pair[0].range.end() < pair[1].range.start(),
            "{text:?} {spans:?} {o:?} {page:?}"
        );
    }
    for c in &page.chunks {
        let (start, end) = (c.range.start() as usize, c.range.end() as usize);
        assert!(end > start);
        assert_eq!(c.content, text[start..end]);
        assert_eq!(c.cut_before, !starts_line(start));
        assert_eq!(c.cut_after, !ends_line(end));
        assert_eq!(c.start_line as usize, line(start as u64) + 1);
        assert_eq!(c.end_line as usize, line(end as u64 - 1) + 1);
        let newlines = c.content[..c.content.len() - usize::from(c.content.ends_with('\n'))]
            .matches('\n')
            .count();
        assert_eq!((c.end_line - c.start_line) as usize, newlines);
        assert!(page.truncated || !c.cut_before && !c.cut_after);
        // A cut line starts at most the 16-byte lead before its first match.
        if c.cut_before {
            assert!(c.highlights.first().is_some_and(|h| h.start() <= 16));
        }
        for h in &c.highlights {
            let absolute = range(c.range.start() + h.start(), c.range.start() + h.end());
            assert!(
                spans
                    .iter()
                    .any(|s| s.start() <= absolute.start() && absolute.end() <= s.end())
            );
        }
    }
    if !page.truncated {
        let shown = |l: usize| {
            let (s, e) = (
                offsets[l] as usize,
                offsets.get(l + 1).map_or(text.len(), |v| *v as usize),
            );
            s == e
                || page
                    .chunks
                    .iter()
                    .any(|c| c.range.start() as usize <= s && e <= c.range.end() as usize)
        };
        let matches: Vec<usize> = if spans.is_empty() {
            vec![0]
        } else {
            spans
                .iter()
                .flat_map(|s| {
                    line(s.start())..=line(s.end().saturating_sub(u64::from(s.end() > s.start())))
                })
                .collect()
        };
        for m in matches {
            for l in
                m.saturating_sub(o.context_lines)..=(m + o.context_lines).min(offsets.len() - 1)
            {
                assert!(shown(l), "line {l} of {text:?}");
            }
        }
    }
}

#[test]
fn later_matches_keep_their_share_and_chunks_hold_whole_lines() {
    let mut text = String::new();
    for i in 0..22 {
        let word = if [0, 2, 4, 5, 7, 8, 14].contains(&i) {
            "query"
        } else {
            "other"
        };
        text.push_str(&format!(
            "    line {i:02} with {word} and some padding text\n"
        ));
    }
    let spans = spans_of(&text, "query");
    let o = options(2, 10, 512);
    let page = build_chunks(&text, &line_offsets(text.as_bytes()), &spans, o).unwrap();
    check(&text, &spans, o, &page);
    assert!(page.chunks.iter().all(|c| !c.cut_before && !c.cut_after));
    let highlighted: usize = page.chunks.iter().map(|c| c.highlights.len()).sum();
    assert_eq!(highlighted, spans.len());
    assert!(
        page.chunks
            .iter()
            .any(|c| c.start_line <= 15 && 15 <= c.end_line)
    );
}

#[test]
fn a_minified_line_is_cut_around_its_match_within_the_budget() {
    let text = format!("{}needle{}", "a".repeat(30_000), "b".repeat(30_000));
    let spans = spans_of(&text, "needle");
    let o = options(2, 10, 512);
    let page = build_chunks(&text, &line_offsets(text.as_bytes()), &spans, o).unwrap();
    check(&text, &spans, o, &page);
    assert!(page.truncated);
    let chunk = &page.chunks[..];
    assert_eq!(chunk.len(), 1);
    assert_eq!(chunk[0].content.len(), 512);
    assert!(chunk[0].cut_before && chunk[0].cut_after);
    assert!(chunk[0].content.contains("needle"));
    assert_eq!(chunk[0].range.start(), 30_000 - 16);
    assert_eq!(chunk[0].highlights, vec![range(16, 22)]);
}

#[test]
fn every_long_match_line_is_shown_at_its_fair_share() {
    let mut text = String::new();
    for i in 0..10 {
        text.push_str(&format!(
            "{}needle{i}{}\nfiller\n",
            "x".repeat(40),
            "y".repeat(3000)
        ));
    }
    let spans = spans_of(&text, "needle");
    let o = options(2, 10, 4096);
    let page = build_chunks(&text, &line_offsets(text.as_bytes()), &spans, o).unwrap();
    check(&text, &spans, o, &page);
    assert!(page.truncated);
    assert_eq!(page.chunks.len(), 10);
    for (i, c) in page.chunks.iter().enumerate() {
        assert!(c.content.contains(&format!("needle{i}")));
        assert!(c.content.len() >= 256);
    }
}

#[test]
fn match_lines_beyond_the_chunk_limit_do_not_shrink_the_shown_lines() {
    // Thirty separate match lines of 120 bytes: only ten chunks are shown, and their lines stay whole
    // although the budget over all thirty would be 68 bytes each.
    let mut text = String::new();
    for i in 0..30 {
        text.push_str(&format!(
            "{} needle {i:02}{}\n",
            "x".repeat(50),
            "y".repeat(59)
        ));
        text.push_str(&"filler\n".repeat(6));
    }
    let spans = spans_of(&text, "needle");
    let o = options(2, 10, 2048);
    let page = build_chunks(&text, &line_offsets(text.as_bytes()), &spans, o).unwrap();
    check(&text, &spans, o, &page);
    assert!(page.truncated);
    assert_eq!(page.chunks.len(), 10);
    assert!(page.chunks.iter().all(|c| !c.cut_before && !c.cut_after));
}

#[test]
fn cuts_fall_on_character_boundaries() {
    for budget in [7, 64, 65, 101] {
        let text = format!("{}needle{}\nnext\n", "é".repeat(200), "ü".repeat(200));
        let spans = spans_of(&text, "needle");
        let o = options(1, 10, budget);
        let page = build_chunks(&text, &line_offsets(text.as_bytes()), &spans, o).unwrap();
        check(&text, &spans, o, &page);
        assert!(page.chunks[0].content.contains("needle") || budget < 64);
    }
}

#[test]
fn crlf_and_missing_final_newline_keep_whole_lines() {
    for text in ["a\r\nneedle\r\nb\r\n", "a\nneedle", "needle"] {
        let spans = spans_of(text, "needle");
        let o = options(1, 10, 100);
        let page = build_chunks(text, &line_offsets(text.as_bytes()), &spans, o).unwrap();
        check(text, &spans, o, &page);
        assert!(!page.truncated);
        assert_eq!(page.chunks.len(), 1);
        assert_eq!(page.chunks[0].content, text);
    }
}

#[test]
fn context_lines_bridge_match_lines_into_one_chunk() {
    let text = "m\na\nb\nc\nm\nd\ne\n";
    let spans = spans_of(text, "m");
    let o = options(2, 1, 100);
    let page = build_chunks(text, &line_offsets(text.as_bytes()), &spans, o).unwrap();
    check(text, &spans, o, &page);
    assert!(!page.truncated);
    assert_eq!(page.chunks.len(), 1);
    assert_eq!(page.chunks[0].content, text);
    // Without the bytes for the lines between them, only the first chunk is kept.
    let o = options(2, 1, 5);
    let page = build_chunks(text, &line_offsets(text.as_bytes()), &spans, o).unwrap();
    check(text, &spans, o, &page);
    assert!(page.truncated);
    assert_eq!(page.chunks.len(), 1);
    assert_eq!(page.chunks[0].start_line, 1);
}

#[test]
fn an_exact_fit_is_not_truncated_and_no_spans_show_the_first_lines() {
    let text = "x\nneedle\ny\n";
    let spans = spans_of(text, "needle");
    let o = options(1, 10, text.len());
    let page = build_chunks(text, &line_offsets(text.as_bytes()), &spans, o).unwrap();
    check(text, &spans, o, &page);
    assert!(!page.truncated);
    assert_eq!(page.chunks[0].content, text);
    let o = options(1, 10, text.len() - 1);
    let page = build_chunks(text, &line_offsets(text.as_bytes()), &spans, o).unwrap();
    check(text, &spans, o, &page);
    assert!(page.truncated);
    let page = build_chunks(
        text,
        &line_offsets(text.as_bytes()),
        &[],
        options(1, 10, 100),
    )
    .unwrap();
    check(text, &[], options(1, 10, 100), &page);
    assert_eq!(
        (page.chunks[0].content.as_str(), page.truncated),
        ("x\nneedle\n", false)
    );
    let page = build_chunks("", &[0], &[], ChunkOptions::default()).unwrap();
    assert!(page.chunks.is_empty() && !page.truncated);
}

#[test]
fn generated_pages_keep_the_chunk_invariants() {
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    for _ in 0..2000 {
        let mut text = String::new();
        for _ in 0..next(12) {
            for _ in 0..next(40) {
                text.push(['a', 'é', 'm', ' ', '😀', 'b'][next(6)]);
            }
            text.push_str(["\n", "\r\n", "\n", "\n"][next(4)]);
        }
        if next(2) == 0 {
            text.push_str("tail m");
        }
        let spans = spans_of(&text, "m");
        let spans: Vec<ByteRange> = spans.into_iter().filter(|_| next(3) == 0).collect();
        let o = options(next(4), 1 + next(5), 1 + next(300));
        let page = build_chunks(&text, &line_offsets(text.as_bytes()), &spans, o).unwrap();
        check(&text, &spans, o, &page);
    }
}
