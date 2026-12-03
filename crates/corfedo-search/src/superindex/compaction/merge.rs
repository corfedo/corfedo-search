//! Merges the families of superindex segments into new families, key range by key range on
//! several threads. Each family is merged twice: a measuring pass sizes every key range as a part
//! of the new family, and a writing pass writes each range into its place of one allocation. Both
//! passes merge a range the same way, so they see the same lists.
//!
//! A range of many segments gathers its `(key, ordinal)` pairs into the thread's sort buffer and
//! sorts them; a range of few segments, or one whose pairs exceed the buffer, is merged with a
//! heap of the segments' next keys. All scratch is allocated before the first pass, so a merge
//! never grows a buffer and its scratch is known before the new families are reserved.
//!
//! The calling thread merges every pass to its end. Each pass adds the extra workers its
//! [`Workers`] grant permits for, and an extra worker returns its permit between ranges while
//! queries wait for compute.
use super::Workers;
use crate::superindex::{
    FAMILIES,
    segment::{FamilyRange, Segment},
};
use corfedo_shard::{
    PartMeasure, PartSizes, PartStart, PostingList, PostingSizes, SEGMENT_BLOCK_KEYS, plan_parts,
    write_parts,
};
use std::{cmp::Reverse, collections::BinaryHeap, sync::Mutex};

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

/// The shape of a merge's scratch, computed from its inputs before anything is allocated:
/// [`Self::scratch_bytes`] is what [`Merger::new`] allocates.
pub(super) struct Plan {
    threads: usize,
    /// One thread's scratch.
    thread_bytes: u64,
    pairs: usize,
    inputs: usize,
    universe: u32,
    ranges: [usize; FAMILIES],
    sample: usize,
}

impl Plan {
    /// The scratch of a merge of `segments` into `universe` shards on up to `threads` threads;
    /// fewer when the scratch of `threads` would take more than half of `reserve`. A merge of
    /// many segments sorts with a buffer of at most a family's postings, and merges with the
    /// heap only when one thread's buffer would take more than half of `reserve`.
    pub(super) fn new(segments: &[Segment], universe: u32, threads: usize, reserve: u64) -> Self {
        let postings = |family: usize| {
            segments
                .iter()
                .map(|s| s.index(family).posting_count())
                .sum::<u64>()
        };
        let heap = (size_of::<Scratch<'_>>()
            + segments.len()
                * (size_of::<(FamilyRange<'_>, PostingList<'_>)>()
                    + size_of::<Reverse<(u32, usize)>>())
            + universe as usize * size_of::<u32>()) as u64;
        let pairs = if segments.len() > HEAP_INPUTS {
            let most = (0..FAMILIES).map(postings).max().unwrap_or(0);
            let pairs = SORT_PAIRS.max(universe as usize).min(most as usize);
            if heap + (pairs * size_of::<u64>()) as u64 <= reserve / 2 {
                pairs
            } else {
                0
            }
        } else {
            0
        };
        let thread_bytes = heap + (pairs * size_of::<u64>()) as u64;
        let threads = threads
            .min(
                (reserve / 2 / thread_bytes)
                    .try_into()
                    .unwrap_or(usize::MAX),
            )
            .max(1);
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
        let sample = if ranges.iter().any(|r| *r > 1) {
            SAMPLE_KEYS + segments.len()
        } else {
            0
        };
        Self {
            threads,
            thread_bytes,
            pairs,
            inputs: segments.len(),
            universe,
            ranges,
            sample,
        }
    }

    pub(super) fn scratch_bytes(&self) -> u64 {
        let ranges: usize = self
            .ranges
            .iter()
            .map(|r| {
                r * (size_of::<(u32, u32)>() + size_of::<PartSizes>() + size_of::<PartStart>())
            })
            .sum();
        self.threads as u64 * self.thread_bytes + (self.sample * size_of::<u32>() + ranges) as u64
    }
}

/// The merge of `segments`. The new ordinal of local ordinal `l` of segment `i` is
/// `remap[offsets[i] + l]`, `u32::MAX` for a shard the merge drops.
pub(super) struct Merger<'a> {
    workers: &'a Workers,
    segments: &'a [Segment],
    remap: &'a [u32],
    offsets: &'a [usize],
    universe: u32,
    scratch: Vec<Scratch<'a>>,
    sample: Vec<u32>,
    /// The ranges each family is split into, at most.
    targets: [usize; FAMILIES],
    ranges: [Vec<(u32, u32)>; FAMILIES],
    parts: [Vec<PartSizes>; FAMILIES],
    starts: [Vec<PartStart>; FAMILIES],
}

impl<'a> Merger<'a> {
    /// Allocates the scratch of `plan`, which runs on `workers`.
    pub(super) fn new(
        plan: Plan,
        workers: &'a Workers,
        segments: &'a [Segment],
        remap: &'a [u32],
        offsets: &'a [usize],
    ) -> Self {
        let mut scratch = Vec::with_capacity(plan.threads);
        scratch.extend((0..plan.threads).map(|_| Scratch {
            pairs: Vec::with_capacity(plan.pairs),
            inputs: Vec::with_capacity(plan.inputs),
            heap: BinaryHeap::with_capacity(plan.inputs),
            list: Vec::with_capacity(plan.universe as usize),
        }));
        Self {
            workers,
            segments,
            remap,
            offsets,
            universe: plan.universe,
            scratch,
            sample: Vec::with_capacity(plan.sample),
            targets: plan.ranges,
            ranges: plan.ranges.map(Vec::with_capacity),
            parts: plan.ranges.map(Vec::with_capacity),
            starts: plan.ranges.map(Vec::with_capacity),
        }
    }

    /// The sizes of the merged `family`, and the places of its ranges for [`Self::write`].
    pub(super) fn measure(&mut self, family: usize) -> PostingSizes {
        self.split(family);
        let Self {
            workers,
            segments,
            remap,
            offsets,
            universe,
            scratch,
            ranges,
            parts,
            starts,
            ..
        } = self;
        let map = Map { remap, offsets };
        let (segments, universe) = (*segments, *universe);
        parts[family].clear();
        parts[family].resize(ranges[family].len(), PartSizes::default());
        let work = Mutex::new(ranges[family].iter().zip(parts[family].iter_mut()));
        run(scratch, workers, |scratch, stop| {
            while !stop()
                && let Some((&(first, last), part)) = next(&work)
            {
                let mut measure = PartMeasure::new(universe, SEGMENT_BLOCK_KEYS);
                merge_range(segments, map, family, first, last, scratch, |key, list| {
                    measure.push(key, list.iter().copied())
                });
                *part = measure.finish();
            }
        });
        plan_parts(SEGMENT_BLOCK_KEYS, &parts[family], &mut starts[family])
    }

    /// Writes the merged `family`, which [`Self::measure`] sized as `sizes`.
    pub(super) fn write(&mut self, family: usize, sizes: PostingSizes) -> Box<[u8]> {
        let Self {
            workers,
            segments,
            remap,
            offsets,
            universe,
            scratch,
            ranges,
            starts,
            ..
        } = self;
        let map = Map { remap, offsets };
        let (segments, universe) = (*segments, *universe);
        write_parts(
            universe,
            SEGMENT_BLOCK_KEYS,
            sizes,
            &starts[family],
            |encoders| {
                let work = Mutex::new(ranges[family].iter().zip(encoders));
                run(scratch, workers, |scratch, stop| {
                    while !stop()
                        && let Some((&(first, last), mut encoder)) = next(&work)
                    {
                        merge_range(segments, map, family, first, last, scratch, |key, list| {
                            encoder.push(key, list.iter().copied())
                        });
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
        let target = self.targets[family];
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

/// Runs `work` on the calling thread with the first scratch, and on an extra worker with each
/// other scratch for which `workers` grant a permit. `work` takes ranges until its `stop`
/// returns true or none remain; the calling thread never stops, so every range is taken.
fn run<'a, F>(scratch: &mut [Scratch<'a>], workers: &Workers, work: F)
where
    F: Fn(&mut Scratch<'a>, &dyn Fn() -> bool) + Sync,
{
    let (first, extra) = scratch.split_first_mut().expect("one thread's scratch");
    if extra.is_empty() {
        return work(first, &|| false);
    }
    std::thread::scope(|scope| {
        for scratch in extra {
            let Some(permit) = workers.permit() else {
                break;
            };
            let work = &work;
            scope.spawn(move || {
                let _permit = permit;
                work(scratch, &|| workers.yields());
            });
        }
        work(first, &|| false);
    });
}

/// Each input's local ordinals mapped to the new segment's.
#[derive(Clone, Copy)]
struct Map<'a> {
    remap: &'a [u32],
    offsets: &'a [usize],
}

impl Map<'_> {
    /// The new ordinal of `local` of input `input`, or none when the merge drops it.
    #[inline]
    fn get(self, input: usize, local: u32) -> Option<u32> {
        let new = self.remap[self.offsets[input] + local as usize];
        (new != u32::MAX).then_some(new)
    }
}

/// Calls `emit` with every key of `family` in `first..=last` and its ascending new ordinals,
/// in key order. Keys whose shards were all dropped are left out.
fn merge_range<'a>(
    segments: &'a [Segment],
    map: Map<'_>,
    family: usize,
    first: u32,
    last: u32,
    scratch: &mut Scratch<'a>,
    mut emit: impl FnMut(u32, &[u32]),
) {
    if segments.len() > HEAP_INPUTS && gather(segments, map, family, first, last, scratch) {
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
        let (range, head) = &mut inputs[i];
        for local in head.iter() {
            if let Some(new) = map.get(i, local) {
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
    segments: &[Segment],
    map: Map<'_>,
    family: usize,
    first: u32,
    last: u32,
    scratch: &mut Scratch<'_>,
) -> bool {
    let pairs = &mut scratch.pairs;
    pairs.clear();
    for (i, segment) in segments.iter().enumerate() {
        for (key, list) in segment.index(family).range(first, last) {
            for local in list.iter() {
                if let Some(new) = map.get(i, local) {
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
