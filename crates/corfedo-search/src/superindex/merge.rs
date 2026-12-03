//! Merges the families of superindex segments into new families, key range by key range on
//! several threads. Each family is merged twice: a measuring pass sizes every key range as a part
//! of the new family, and a writing pass writes each range into its place of one allocation. Both
//! passes merge a range the same way, so they see the same lists.
//!
//! A range of many segments gathers its `(key, ordinal)` pairs into the thread's sort buffer and
//! sorts them; a range of few segments, or one whose pairs exceed the buffer, is merged with a
//! heap of the segments' next keys. All scratch is allocated before the first pass, so a merge
//! never grows a buffer and its scratch is known before the new families are reserved.
use super::{FAMILIES, FamilyRange, Segment};
use corfedo_shard::{
    PartMeasure, PartSizes, PartStart, PostingList, PostingSizes, SEGMENT_BLOCK_KEYS, plan_parts,
    write_parts,
};
use std::{cmp::Reverse, collections::BinaryHeap, sync::Arc, sync::Mutex};

/// Segments up to which a range is merged with the heap: their lists are mostly long, and the
/// heap keeps them whole instead of sorting their ordinals.
const HEAP_INPUTS: usize = 32;
/// Pairs one thread's sort buffer holds (8 MiB).
const SORT_PAIRS: usize = 1 << 20;
/// Ranges are sized to fill about half a sort buffer, so most fit despite sampling error.
const RANGE_PAIRS: u64 = SORT_PAIRS as u64 / 2;
/// The most ranges one family is split into.
const MAX_RANGES: usize = 1 << 14;
/// Block first keys sampled to place range boundaries.
const SAMPLE_KEYS: usize = 1 << 16;

/// One thread's scratch.
struct Scratch<'a> {
    pairs: Vec<u64>,
    inputs: Vec<(FamilyRange<'a>, PostingList<'a>)>,
    heap: BinaryHeap<Reverse<(u32, usize)>>,
    list: Vec<u32>,
}

impl Scratch<'_> {
    fn bytes(&self) -> u64 {
        (self.pairs.capacity() * size_of::<u64>()
            + self.inputs.capacity() * size_of::<(FamilyRange<'_>, PostingList<'_>)>()
            + self.heap.capacity() * size_of::<Reverse<(u32, usize)>>()
            + self.list.capacity() * size_of::<u32>()) as u64
    }
}

/// The merge of `segments`, whose shard ordinals `remap` maps to the new segment's ordinals
/// (`None` drops a shard).
pub(super) struct Merger<'a> {
    segments: &'a [Arc<Segment>],
    remap: &'a [Option<u32>],
    universe: u32,
    scratch: Vec<Scratch<'a>>,
    sample: Vec<u32>,
    ranges: [Vec<(u32, u32)>; FAMILIES],
    parts: [Vec<PartSizes>; FAMILIES],
    starts: [Vec<PartStart>; FAMILIES],
}

impl<'a> Merger<'a> {
    /// Allocates the scratch of a merge on up to `threads` threads; fewer when the scratch of
    /// `threads` would take more than half of `reserve`.
    pub(super) fn new(
        segments: &'a [Arc<Segment>],
        remap: &'a [Option<u32>],
        universe: u32,
        threads: usize,
        reserve: u64,
    ) -> Self {
        let sort = segments.len() > HEAP_INPUTS;
        let pairs = if sort {
            SORT_PAIRS.max(universe as usize)
        } else {
            0
        };
        let thread_bytes = (pairs * size_of::<u64>()
            + segments.len()
                * (size_of::<(FamilyRange<'_>, PostingList<'_>)>()
                    + size_of::<Reverse<(u32, usize)>>())
            + universe as usize * size_of::<u32>()) as u64;
        let threads = threads
            .min(
                (reserve / 2 / thread_bytes.max(1))
                    .try_into()
                    .unwrap_or(usize::MAX),
            )
            .max(1);
        let postings = |family: usize| {
            segments
                .iter()
                .map(|s| s.index(family).posting_count())
                .sum::<u64>()
        };
        // One range on one thread; otherwise enough ranges to balance the threads and to fit the
        // sort buffers.
        let ranges: [usize; FAMILIES] = std::array::from_fn(|family| {
            if threads == 1 {
                1
            } else {
                (postings(family).div_ceil(RANGE_PAIRS) as usize)
                    .max(threads * 4)
                    .min(MAX_RANGES)
            }
        });
        let sampled = ranges.iter().any(|r| *r > 1);
        Self {
            segments,
            remap,
            universe,
            scratch: (0..threads)
                .map(|_| Scratch {
                    pairs: Vec::with_capacity(pairs),
                    inputs: Vec::with_capacity(segments.len()),
                    heap: BinaryHeap::with_capacity(segments.len()),
                    list: Vec::with_capacity(universe as usize),
                })
                .collect(),
            sample: Vec::with_capacity(if sampled {
                SAMPLE_KEYS + segments.len()
            } else {
                0
            }),
            ranges: ranges.map(Vec::with_capacity),
            parts: ranges.map(Vec::with_capacity),
            starts: ranges.map(Vec::with_capacity),
        }
    }

    pub(super) fn scratch_bytes(&self) -> u64 {
        let vecs = |capacity: usize, item: usize| (capacity * item) as u64;
        self.scratch.iter().map(Scratch::bytes).sum::<u64>()
            + vecs(self.scratch.capacity(), size_of::<Scratch<'_>>())
            + vecs(self.sample.capacity(), size_of::<u32>())
            + (0..FAMILIES)
                .map(|f| {
                    vecs(self.ranges[f].capacity(), size_of::<(u32, u32)>())
                        + vecs(self.parts[f].capacity(), size_of::<PartSizes>())
                        + vecs(self.starts[f].capacity(), size_of::<PartStart>())
                })
                .sum::<u64>()
    }

    /// The sizes of the merged `family`, and the places of its ranges for [`Self::write`].
    pub(super) fn measure(&mut self, family: usize) -> PostingSizes {
        self.split(family);
        let Self {
            segments,
            remap,
            universe,
            scratch,
            ranges,
            parts,
            starts,
            ..
        } = self;
        let (segments, remap, universe) = (*segments, *remap, *universe);
        parts[family].clear();
        parts[family].resize(ranges[family].len(), PartSizes::default());
        let work = Mutex::new(ranges[family].iter().zip(parts[family].iter_mut()));
        run(scratch, |scratch| {
            while let Some((&(first, last), part)) = next(&work) {
                let mut measure = PartMeasure::new(universe, SEGMENT_BLOCK_KEYS);
                merge_range(
                    segments,
                    remap,
                    family,
                    first,
                    last,
                    scratch,
                    |key, list| measure.push(key, list.iter().copied()),
                );
                *part = measure.finish();
            }
        });
        plan_parts(SEGMENT_BLOCK_KEYS, &parts[family], &mut starts[family])
    }

    /// Writes the merged `family`, which [`Self::measure`] sized as `sizes`.
    pub(super) fn write(&mut self, family: usize, sizes: PostingSizes) -> Box<[u8]> {
        let Self {
            segments,
            remap,
            universe,
            scratch,
            ranges,
            starts,
            ..
        } = self;
        let (segments, remap, universe) = (*segments, *remap, *universe);
        write_parts(
            universe,
            SEGMENT_BLOCK_KEYS,
            sizes,
            &starts[family],
            |encoders| {
                let work = Mutex::new(ranges[family].iter().zip(encoders));
                run(scratch, |scratch| {
                    while let Some((&(first, last), mut encoder)) = next(&work) {
                        merge_range(
                            segments,
                            remap,
                            family,
                            first,
                            last,
                            scratch,
                            |key, list| encoder.push(key, list.iter().copied()),
                        );
                        encoder.finish();
                    }
                });
            },
        )
        .expect("measured segment sizes")
        .into_boxed_slice()
    }

    /// Splits the key space of `family` into its ranges at quantiles of sampled block first
    /// keys, so that ranges hold about as many blocks.
    fn split(&mut self, family: usize) {
        let ranges = &mut self.ranges[family];
        ranges.clear();
        let target = ranges.capacity();
        let sample = &mut self.sample;
        sample.clear();
        if target > 1 {
            let blocks: u64 = self
                .segments
                .iter()
                .map(|s| u64::from(s.index(family).block_count()))
                .sum();
            let stride = blocks.div_ceil(SAMPLE_KEYS as u64).max(1) as u32;
            for (i, segment) in self.segments.iter().enumerate() {
                let index = segment.index(family);
                // Offsets spread the sampled positions over the segments' blocks.
                let mut block = i as u32 % stride;
                while block < index.block_count() {
                    sample.push(index.block_first_key(block));
                    block += stride;
                }
            }
            sample.sort_unstable();
        }
        let mut first = 0u32;
        for i in 1..target {
            let Some(&boundary) = sample.get(i * sample.len() / target) else {
                break;
            };
            if boundary > first {
                ranges.push((first, boundary - 1));
                first = boundary;
            }
        }
        ranges.push((first, u32::MAX));
    }
}

fn next<T>(work: &Mutex<impl Iterator<Item = T>>) -> Option<T> {
    work.lock().expect("merge work").next()
}

/// Runs `work` once per scratch: on the calling thread for one, else on one thread each.
fn run<'a, F>(scratch: &mut [Scratch<'a>], work: F)
where
    F: Fn(&mut Scratch<'a>) + Sync,
{
    match scratch {
        [one] => work(one),
        many => std::thread::scope(|scope| {
            for scratch in many {
                let work = &work;
                scope.spawn(move || work(scratch));
            }
        }),
    }
}

/// Calls `emit` with every key of `family` in `first..=last` and its ascending new ordinals,
/// in key order. Keys whose shards were all dropped are left out.
fn merge_range<'a>(
    segments: &'a [Arc<Segment>],
    remap: &[Option<u32>],
    family: usize,
    first: u32,
    last: u32,
    scratch: &mut Scratch<'a>,
    mut emit: impl FnMut(u32, &[u32]),
) {
    if segments.len() > HEAP_INPUTS && gather(segments, remap, family, first, last, scratch) {
        scratch.pairs.sort_unstable();
        let mut pairs = scratch.pairs.iter().peekable();
        while let Some(&pair) = pairs.next() {
            let key = (pair >> 32) as u32;
            scratch.list.clear();
            scratch.list.push(pair as u32);
            while let Some(&&next) = pairs.peek()
                && (next >> 32) as u32 == key
            {
                pairs.next();
                if scratch.list.last() != Some(&(next as u32)) {
                    scratch.list.push(next as u32);
                }
            }
            emit(key, &scratch.list);
        }
        return;
    }
    let Scratch {
        inputs, heap, list, ..
    } = scratch;
    inputs.clear();
    heap.clear();
    for (i, segment) in segments.iter().enumerate() {
        let mut range = segment.index(family).range(first, last);
        match range.next() {
            Some((key, head)) => {
                heap.push(Reverse((key, i)));
                inputs.push((range, head));
            }
            None => inputs.push((range, PostingList::Single(0))),
        }
    }
    let mut take = |i: usize, list: &mut Vec<u32>, heap: &mut BinaryHeap<_>| {
        let shards = &segments[i].shards;
        let (range, head) = &mut inputs[i];
        for local in head.iter() {
            if let Some(new) = remap[shards[local as usize] as usize] {
                list.push(new);
            }
        }
        if let Some((key, next)) = range.next() {
            *head = next;
            heap.push(Reverse((key, i)));
        }
    };
    while let Some(Reverse((key, i))) = heap.pop() {
        list.clear();
        take(i, list, heap);
        while let Some(&Reverse((next, j))) = heap.peek()
            && next == key
        {
            heap.pop();
            take(j, list, heap);
        }
        list.sort_unstable();
        list.dedup();
        if !list.is_empty() {
            emit(key, list);
        }
    }
}

/// Gathers the `(key, new ordinal)` pairs of `family` in `first..=last` into the sort buffer;
/// false when they do not fit it.
fn gather(
    segments: &[Arc<Segment>],
    remap: &[Option<u32>],
    family: usize,
    first: u32,
    last: u32,
    scratch: &mut Scratch<'_>,
) -> bool {
    let pairs = &mut scratch.pairs;
    pairs.clear();
    for segment in segments {
        for (key, list) in segment.index(family).range(first, last) {
            for local in list.iter() {
                if let Some(new) = remap[segment.shards[local as usize] as usize] {
                    if pairs.len() == pairs.capacity() {
                        return false;
                    }
                    pairs.push((u64::from(key) << 32) | u64::from(new));
                }
            }
        }
    }
    true
}
