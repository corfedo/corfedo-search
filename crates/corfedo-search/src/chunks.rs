//! Source chunks of whole lines with authoritative byte highlights and bounded UTF-8 output.
use crate::SearchError;
use corfedo_model::ByteRange;
#[derive(Debug, Clone, Copy)]
pub struct ChunkOptions {
    pub context_lines: usize,
    pub max_chunks: usize,
    pub max_bytes: usize,
}

impl Default for ChunkOptions {
    fn default() -> Self {
        Self {
            context_lines: 2,
            max_chunks: 10,
            max_bytes: 16 * 1024,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub range: ByteRange,
    pub start_line: u32,
    pub end_line: u32,
    pub content: String,
    pub highlights: Vec<ByteRange>,
    /// The chunk starts after the start of its first line.
    pub cut_before: bool,
    /// The chunk ends before the end of its last line.
    pub cut_after: bool,
}

#[derive(Debug, Clone)]
pub struct ChunkPage {
    pub chunks: Vec<Chunk>,
    pub truncated: bool,
}

pub fn build_chunks(
    content: &str,
    line_offsets: &[u32],
    spans: &[ByteRange],
    options: ChunkOptions,
) -> Result<ChunkPage, SearchError> {
    if content.len() > corfedo_shard::MAX_FILE_CONTENT_BYTES
        || spans.len() > 1000
        || options.context_lines > 1000
        || options.max_chunks == 0
        || options.max_chunks > 100
        || options.max_bytes == 0
        || options.max_bytes > 1024 * 1024
    {
        return Err(SearchError::Invalid("chunk bounds"));
    }
    if line_offsets.is_empty()
        || line_offsets.len() > 1_000_000
        || line_offsets[0] != 0
        || line_offsets.windows(2).any(|v| v[0] >= v[1])
        || line_offsets.iter().any(|v| {
            *v as usize > content.len()
                || !content.is_char_boundary(*v as usize)
                || (*v > 0 && content.as_bytes()[*v as usize - 1] != b'\n')
        })
    {
        return Err(SearchError::Invalid("line offsets"));
    }
    build_bytes(
        content.as_bytes(),
        Lines::Native(line_offsets),
        spans,
        &[],
        options,
    )
}

/// Chunks of a file's content; the lines of `extents` are shown like match lines, without highlights.
pub(crate) fn build_mapped_chunks(
    file: corfedo_shard::FileView<'_>,
    spans: &[ByteRange],
    extents: &[ByteRange],
    options: ChunkOptions,
) -> Result<ChunkPage, SearchError> {
    build_bytes(
        file.content(),
        Lines::Mapped(file.line_offsets()),
        spans,
        extents,
        options,
    )
}

enum Lines<'a> {
    Native(&'a [u32]),
    Mapped(corfedo_shard::layout::U32Slice<'a>),
}

impl Lines<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Native(v) => v.len(),
            Self::Mapped(v) => v.len(),
        }
    }

    fn get(&self, i: usize) -> Option<u32> {
        match self {
            Self::Native(v) => v.get(i).copied(),
            Self::Mapped(v) => v.get(i),
        }
    }

    fn partition_point(&self, predicate: impl Fn(u32) -> bool) -> usize {
        match self {
            Self::Native(v) => v.partition_point(|v| predicate(*v)),
            Self::Mapped(v) => v.partition_point(predicate),
        }
    }
}

/// A match line up to this many bytes stays whole when the budget allows, and a longer line keeps
/// at least this many. Nearly all source lines fit, so most excerpts show no cut line.
const WHOLE_LINE_BYTES: usize = 256;
/// The most bytes a cut match line keeps before its match, so the match stays in view in a narrow row.
const CUT_LEAD_BYTES: usize = 16;
/// Contiguous whole lines, or one cut match line, with the match lines they were grown from.
struct Segment {
    first: usize,
    last: usize,
    start: usize,
    end: usize,
    first_match: usize,
    last_match: usize,
    left_open: bool,
    right_open: bool,
}

/// Chunks of whole lines. Match lines come first, in file order, each taking at most its fair share
/// of the bytes left (the remaining budget over the match lines left, or the whole-line size); a longer
/// line is cut to start a short lead before its first match and end at its share or the line end.
/// Context lines then grow each chunk by one line per distance from its match lines while they fit,
/// joining chunks they bridge; a chunk does not grow past a cut.
fn build_bytes(
    content: &[u8],
    line_offsets: Lines<'_>,
    spans: &[ByteRange],
    extents: &[ByteRange],
    options: ChunkOptions,
) -> Result<ChunkPage, SearchError> {
    // Spans must lie in the content and start and end on UTF-8 character boundaries.
    let boundary =
        |i: usize| i == content.len() || content.get(i).is_some_and(|b| b & 0xc0 != 0x80);
    let mut spans = spans.to_vec();
    spans.sort();
    spans.dedup();
    if spans.iter().any(|r| {
        r.end() > content.len() as u64
            || !boundary(r.start() as usize)
            || !boundary(r.end() as usize)
    }) || extents.iter().any(|r| r.end() > content.len() as u64)
    {
        return Err(SearchError::Invalid("chunk match range"));
    }

    let lines = line_offsets.len();
    let line = |byte: u64| {
        line_offsets
            .partition_point(|o| u64::from(o) <= byte)
            .saturating_sub(1)
    };
    let line_start = |l: usize| line_offsets.get(l).expect("line") as usize;
    let line_end = |l: usize| {
        line_offsets
            .get(l + 1)
            .map_or(content.len(), |v| v as usize)
    };
    let lines_of = |r: &ByteRange| {
        (
            line(r.start()),
            line(r.end().saturating_sub(u64::from(r.end() > r.start()))),
        )
    };

    // Match lines merge into intervals of adjacent lines.
    let mut match_lines: Vec<(usize, usize)> = spans.iter().map(lines_of).collect();
    if !extents.is_empty() {
        match_lines.extend(extents.iter().map(lines_of));
        match_lines.sort_unstable();
    }
    // Without spans the first line stands in for a match.
    let mut intervals: Vec<(usize, usize)> = if match_lines.is_empty() {
        vec![(0, 0)]
    } else {
        vec![]
    };
    for (a, b) in match_lines {
        match intervals.last_mut() {
            Some(last) if a <= last.1 + 1 => last.1 = last.1.max(b),
            _ => intervals.push((a, b)),
        }
    }

    // Take the match lines first, each whole or cut to its share of the remaining budget.
    let mut left: usize = intervals.iter().map(|(a, b)| b - a + 1).sum();
    let mut remaining = options.max_bytes;
    let mut truncated = false;
    let mut segments: Vec<Segment> = vec![];
    let mut next_span = 0;
    let mut chunks = 0;
    'matches: for &(a, b) in &intervals {
        for l in a..=b {
            let (ls, le) = (line_start(l), line_end(l));
            let cap = (remaining / left).max(remaining.min(WHOLE_LINE_BYTES));
            left -= 1;
            let (start, end) = if le - ls <= cap {
                (ls, le)
            } else {
                truncated = true;
                while spans
                    .get(next_span)
                    .is_some_and(|r| (r.start() as usize) < ls)
                {
                    next_span += 1;
                }
                let anchor = spans
                    .get(next_span)
                    .map(|r| r.start() as usize)
                    .filter(|s| *s < le)
                    .unwrap_or(ls);
                let mut start = anchor.saturating_sub(CUT_LEAD_BYTES.min(cap / 4)).max(ls);
                let mut end = (start + cap).min(le);
                while !boundary(start) {
                    start += 1;
                }
                while !boundary(end) {
                    end -= 1;
                }
                if end <= start {
                    break 'matches;
                }
                (start, end)
            };

            // A match line within reach of the previous one's context joins its chunk once the lines
            // between them are taken.
            let joins = segments.last().is_some_and(|s| {
                s.end == start
                    || (s.right_open
                        && start == ls
                        && l - s.last_match <= 2 * options.context_lines + 1)
            });
            if !joins {
                if chunks == options.max_chunks {
                    truncated = true;
                    break 'matches;
                }
                chunks += 1;
            }

            if let Some(last) = segments.last_mut().filter(|s| s.end == start) {
                last.last = l;
                last.end = end;
                last.last_match = l;
                last.right_open = end == le && l + 1 < lines;
            } else {
                segments.push(Segment {
                    first: l,
                    last: l,
                    start,
                    end,
                    first_match: l,
                    last_match: l,
                    left_open: start == ls && l > 0,
                    right_open: end == le && l + 1 < lines,
                });
            }
            remaining -= end - start;
        }
    }
    truncated |= left > 0;

    // Then grow the chunks by context lines, nearest first, on both sides, merging chunks that
    // meet.
    for distance in 1..=options.context_lines {
        let mut i = 0;
        while i < segments.len() {
            // Grow left by the line at this distance.
            // A line another chunk holds is a cut match line, which stops growth.
            if i > 0 && segments[i - 1].last + 1 == segments[i].first {
                segments[i].left_open = false;
            }
            let s = &mut segments[i];
            if s.left_open && s.first_match - (s.first - 1) == distance {
                let l = s.first - 1;
                let (ls, le) = (line_start(l), line_end(l));
                if le - ls <= remaining {
                    remaining -= le - ls;
                    s.first = l;
                    s.start = ls;
                    s.left_open = l > 0;
                    if i > 0 && segments[i - 1].end == ls {
                        let s = segments.remove(i);
                        i -= 1;
                        let previous = &mut segments[i];
                        previous.last = s.last;
                        previous.end = s.end;
                        previous.last_match = s.last_match;
                        previous.right_open = s.right_open;
                    }
                } else {
                    s.left_open = false;
                    truncated = true;
                }
            }

            // Grow right by the line at this distance, merging with each next chunk it reaches.
            loop {
                if i + 1 < segments.len() && segments[i].last + 1 == segments[i + 1].first {
                    segments[i].right_open = false;
                }
                let s = &mut segments[i];
                if !(s.right_open && s.last + 1 - s.last_match == distance) {
                    break;
                }
                let r = s.last + 1;
                let (ls, le) = (line_start(r), line_end(r));
                if le - ls > remaining {
                    s.right_open = false;
                    truncated = true;
                    break;
                }
                remaining -= le - ls;
                s.last = r;
                s.end = le;
                s.right_open = r + 1 < lines;
                if i + 1 == segments.len() || segments[i + 1].start != le {
                    break;
                }
                // The line bridges two chunks; the merged chunk grows from the later one's matches.
                let next = segments.remove(i + 1);
                let s = &mut segments[i];
                s.last = next.last;
                s.end = next.end;
                s.last_match = next.last_match;
                s.right_open = next.right_open;
            }

            i += 1;
        }
    }

    // Context that did not fit leaves apart the match lines it would have joined.
    if segments.len() > options.max_chunks {
        segments.truncate(options.max_chunks);
        truncated = true;
    }

    let chunks = segments
        .into_iter()
        .filter(|s| s.end > s.start)
        .map(|s| {
            let (start, end) = (s.start, s.end);
            let highlights = spans
                .iter()
                .filter(|r| r.start() < end as u64 && r.end() > start as u64)
                .map(|r| {
                    ByteRange::new(
                        r.start().max(start as u64) - start as u64,
                        r.end().min(end as u64) - start as u64,
                    )
                    .expect("relative range")
                })
                .collect();
            Ok(Chunk {
                range: ByteRange::new(start as u64, end as u64)?,
                start_line: line(start as u64) as u32 + 1,
                end_line: line(end as u64 - 1) as u32 + 1,
                content: std::str::from_utf8(&content[start..end])
                    .expect("validated source window")
                    .into(),
                highlights,
                cut_before: start != line_start(s.first),
                cut_after: end != line_end(s.last),
            })
        })
        .collect::<Result<_, SearchError>>()?;

    Ok(ChunkPage { chunks, truncated })
}

/// Structural boundaries include punctuation, identifier transitions and content edges.
pub fn boundaries(content: &[u8], start: usize, end: usize) -> (bool, bool) {
    let at = |pos: usize| {
        if pos == 0 || pos >= content.len() {
            return true;
        }
        let classify = |b: u8| {
            if b.is_ascii_lowercase() {
                1
            } else if b.is_ascii_uppercase() {
                2
            } else if b.is_ascii_digit() {
                3
            } else if b == b'_' {
                4
            } else if b >= 128 {
                5
            } else {
                0
            }
        };
        let (before, next) = (classify(content[pos - 1]), classify(content[pos]));
        (before != next && before != 5 && next != 5)
            || (before == 2
                && next == 2
                && content.get(pos + 1).is_some_and(u8::is_ascii_lowercase))
    };
    (at(start), at(end))
}
