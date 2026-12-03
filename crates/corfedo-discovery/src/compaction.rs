//! Module index compactions: merges of segments and rewrites of one segment without the builds
//! that are no longer loaded. A compaction reserves its scratch and new segment in the overlap
//! pool before it allocates them; its commit replaces its inputs and moves the charges. Every
//! check runs before any charge moves, so a refused commit changes no charge.
use crate::{
    index::DiscoverySnapshot,
    segment::{Keys, PART_BYTES, PAYLOAD_FIXED_BYTES, Part, Payload, Segment, SegmentId},
};
use corfedo_compaction::{Charged, Funding, Held, fund, funding, run};
pub use corfedo_compaction::{CompactionError, Overlap, Refusal, Workers};
use corfedo_model::{MemoryCharge, MemoryClass, MemoryError};
use corfedo_shard::{
    MODULE_FIELDS, MODULE_TERM_LIMIT, MODULE_TERM_PART_BYTES, ModuleEntries, ModuleEntry,
    ModuleTermEncoder, ModuleTermPart, ModuleTermStart, plan_module_parts, write_module_parts,
};
use std::{
    cmp::Ordering,
    sync::{Arc, Mutex},
};

/// A segment a compaction prepared, charged to the overlap pool, with its spare: what the
/// replaced inputs take in the pool beyond the new segment.
#[derive(Debug)]
pub struct Merged {
    segment: Segment,
    spare: Option<MemoryCharge>,
}

impl Merged {
    pub fn segment(&self) -> &Segment {
        &self.segment
    }
}

/// Scratch per input of a merge thread: its term scan with the scan's and its own term buffer,
/// and its heap and group slots.
const STREAM_BYTES: u64 = (std::mem::size_of::<Stream<'static>>()
    + 2 * MODULE_TERM_LIMIT
    + 2 * std::mem::size_of::<usize>()) as u64;
/// Key ranges per merge thread, so that threads that join late or yield still find work and a
/// stop is seen between ranges.
const RANGES_PER_THREAD: usize = 8;
/// The most key ranges of a merge.
const MAX_RANGES: usize = 1024;
/// Block first terms sampled to place range boundaries.
const SAMPLE_KEYS: usize = 4096;

/// The shape of a merge's scratch, computed before anything is allocated.
struct Plan {
    threads: usize,
    ranges: usize,
    /// Every thread's scratch.
    threads_bytes: u64,
    /// The rest: the layout, the new part list, the ranges and their parts, starts and sample.
    shared_bytes: u64,
}

impl Plan {
    /// The scratch of a merge of `inputs` with `loaded` loaded builds of `universe` modules on
    /// up to `threads` threads; fewer when their scratch would take more than half of
    /// `reserve`.
    fn new(inputs: &[Segment], loaded: usize, universe: u32, threads: usize, reserve: u64) -> Self {
        let blocks: u64 = inputs
            .iter()
            .map(|s| u64::from(s.terms().block_count()))
            .sum();
        // One thread's streams, heap, group, term and lists over the universe, and the previous
        // term of the part encoder it holds.
        let thread = inputs.len() as u64 * STREAM_BYTES
            + 2 * MODULE_TERM_LIMIT as u64
            + MODULE_FIELDS as u64 * u64::from(universe) * 8
            + std::mem::size_of::<Thread<'static>>() as u64;
        let threads = (1..=threads.max(1))
            .rev()
            .find(|t| *t == 1 || *t as u64 * thread <= reserve / 2)
            .unwrap_or(1);
        let ranges = (threads * RANGES_PER_THREAD)
            .min(MAX_RANGES)
            .min(blocks.max(1) as usize);
        let entries: u64 = inputs.iter().map(|s| s.part_count() as u64).sum();
        let shared_bytes = entries * std::mem::size_of::<(Part, Option<u32>)>() as u64
            + inputs.len() as u64 * std::mem::size_of::<Vec<(Part, Option<u32>)>>() as u64
            + loaded as u64 * std::mem::size_of::<Part>() as u64
            + ranges as u64
                * (std::mem::size_of::<ModuleTermPart>() as u64
                    + MODULE_TERM_PART_BYTES
                    + std::mem::size_of::<ModuleTermStart>() as u64
                    + std::mem::size_of::<Range<'static>>() as u64)
            + SAMPLE_KEYS as u64 * std::mem::size_of::<&[u8]>() as u64;
        Self {
            threads,
            ranges,
            threads_bytes: threads as u64 * thread,
            shared_bytes,
        }
    }

    fn scratch_bytes(&self) -> u64 {
        self.threads_bytes + self.shared_bytes
    }
}

/// A key range of a merge: from its first term (the start when none) up to its end
/// (exclusive; the end of the term space when none).
type Range<'a> = (Option<&'a [u8]>, Option<&'a [u8]>);

/// One input's terms during a merge of a key range.
struct Stream<'a> {
    entries: ModuleEntries<'a>,
    key: Vec<u8>,
    entry: ModuleEntry<'a>,
    /// The input's parts: each loaded one with its base in the new segment.
    parts: &'a [(Part, Option<u32>)],
}

impl Stream<'_> {
    /// Moves to the next term below `end`; false at the end.
    fn advance(&mut self, end: Option<&[u8]>) -> bool {
        match self.entries.next() {
            Some((key, entry)) if end.is_none_or(|end| key < end) => {
                self.key.clear();
                self.key.extend_from_slice(key);
                self.entry = entry;
                true
            }
            _ => false,
        }
    }
}

/// One merge thread's scratch.
struct Thread<'a> {
    streams: Vec<Stream<'a>>,
    heap: Vec<usize>,
    group: Vec<usize>,
    key: Vec<u8>,
    lists: [Vec<(u32, u32)>; MODULE_FIELDS],
    /// The first error of the thread's ranges.
    failed: Option<MemoryError>,
}

impl DiscoverySnapshot {
    /// Merges `inputs`, segments of this index, into one segment of their loaded builds on
    /// `workers`, or none when they have none. The builds keep their order: the inputs' order,
    /// then each input's. The scratch is reserved in `overlap` before it is allocated; a
    /// measuring pass sizes each key range of the new term index; the overlap pool is reserved
    /// up to the larger of the scratch and new segment and the inputs' bytes, which the inputs
    /// take there once replaced; the writing pass fills each range's place in buffers of
    /// exactly the measured sizes. The new segment must stay within what its builds declare
    /// and the overlap pool's cap. A merge stopped by `workers` ends before its writing pass.
    /// A rewrite is a merge of one segment.
    pub fn merge(
        &self,
        inputs: &[Segment],
        overlap: &Overlap,
        workers: impl Into<Workers>,
    ) -> Result<Option<Merged>, CompactionError> {
        let workers = workers.into();
        let mut held = Held::new(
            overlap,
            MemoryClass::Modules,
            inputs.iter().map(Segment::memory_charge_bytes).sum(),
        );
        // Everything the merge allocates besides its new segment is reserved first.
        let (loaded, universe) = self.loaded_parts(inputs);
        let universe = u32::try_from(universe).map_err(|_| MemoryError::Capacity)?;
        if loaded == 0 {
            return Ok(None);
        }
        let plan = Plan::new(inputs, loaded, universe, workers.threads(), overlap.limit());
        let scratch = plan.scratch_bytes();
        held.grow(scratch)?;
        let mut parts = Vec::with_capacity(loaded);
        let mut layout: Vec<Vec<(Part, Option<u32>)>> = Vec::with_capacity(inputs.len());
        let mut universe = 0u32;
        for segment in inputs {
            let mut own = Vec::with_capacity(segment.part_count());
            for part in segment.each_part() {
                if self.is_loaded(&part) {
                    own.push((part, Some(universe)));
                    parts.push(Part {
                        build: part.build,
                        base: universe,
                        count: part.count,
                    });
                    universe = universe
                        .checked_add(part.count)
                        .ok_or(MemoryError::Capacity)?;
                } else {
                    own.push((part, None));
                }
            }
            layout.push(own);
        }
        let ranges = ranges(inputs, plan.ranges);
        let mut threads: Vec<Thread<'_>> = (0..plan.threads)
            .map(|_| Thread {
                streams: Vec::with_capacity(inputs.len()),
                heap: Vec::with_capacity(inputs.len()),
                group: Vec::with_capacity(inputs.len()),
                key: Vec::with_capacity(MODULE_TERM_LIMIT),
                lists: std::array::from_fn(|_| Vec::with_capacity(universe as usize)),
                failed: None,
            })
            .collect();
        let bound: u64 = inputs.iter().map(|s| self.live_declared(s)).sum();
        let mut term_parts: Vec<ModuleTermPart> = Vec::with_capacity(ranges.len());
        term_parts.resize_with(ranges.len(), ModuleTermPart::default);
        {
            let work = Mutex::new(ranges.iter().zip(term_parts.iter_mut()));
            run(&mut threads, &workers, |thread, yields| {
                while !yields()
                    && !workers.stopped()
                    && thread.failed.is_none()
                    && let Some((range, part)) = next(&work)
                {
                    let mut encoder = ModuleTermEncoder::measure_part(part);
                    if let Err(error) = merge_range(inputs, &layout, *range, thread, &mut encoder) {
                        thread.failed = Some(error);
                    }
                    encoder.finish_part();
                }
            });
        }
        // A measure that stopped sized only some ranges.
        if workers.stopped() {
            return Err(CompactionError::Stopped);
        }
        if let Some(error) = threads.iter().find_map(|t| t.failed) {
            return Err(error.into());
        }
        let mut starts = Vec::with_capacity(ranges.len());
        let sizes =
            plan_module_parts(&term_parts, &mut starts).map_err(|_| MemoryError::Unaccounted)?;
        let payload_bytes = PAYLOAD_FIXED_BYTES
            + parts.len() as u64 * PART_BYTES
            + sizes.block_bytes()
            + sizes.body
            + sizes.arena;
        if payload_bytes > bound {
            return Err(CompactionError::OverBound);
        }
        if payload_bytes > overlap.cap() {
            return Err(CompactionError::OverCap);
        }
        held.grow((scratch + payload_bytes).max(held.inputs()))?;
        if workers.stopped() {
            return Err(CompactionError::Stopped);
        }
        let (blocks, body, arena) = write_module_parts(sizes, &term_parts, &starts, |encoders| {
            let work = Mutex::new(ranges.iter().zip(encoders));
            // Every range is written: the calling thread takes what the others leave.
            run(&mut threads, &workers, |thread, yields| {
                while !yields()
                    && let Some((range, mut encoder)) = next(&work)
                {
                    if let Err(error) = merge_range(inputs, &layout, *range, thread, &mut encoder) {
                        thread.failed = Some(error);
                    }
                    encoder.finish_part();
                }
            });
        })
        .map_err(|_| MemoryError::Unaccounted)?;
        if let Some(error) = threads.iter().find_map(|t| t.failed) {
            return Err(error.into());
        }
        drop(threads);
        drop(layout);
        let mut payload = Payload {
            keys: Keys::Merged {
                parts: parts.into_boxed_slice(),
                universe,
                term_count: sizes.terms,
                blocks: blocks.into_boxed_slice(),
                body: body.into_boxed_slice(),
                arena: arena.into_boxed_slice(),
            },
            charge: Mutex::new(None),
        };
        debug_assert_eq!(payload.memory_charge_bytes(), payload_bytes);
        if let Some(charge) = held.build(payload_bytes)? {
            payload = payload.with_charge(charge)?;
        }
        // What stays held: the inputs' bytes beyond the new segment.
        held.settle()?;
        let spare = held.into_spare();
        Ok(Some(Merged {
            segment: Segment {
                id: SegmentId::next(),
                payload: Arc::new(payload),
            },
            spare,
        }))
    }

    /// The overlap reservation [`Self::merge`] of `inputs` on up to `threads` threads within
    /// `reserve` needs at most: its scratch and a new segment of what the inputs' loaded builds
    /// declare, or the inputs' bytes when they are more.
    pub fn merge_reservation_bytes(&self, inputs: &[Segment], threads: usize, reserve: u64) -> u64 {
        let (loaded, universe) = self.loaded_parts(inputs);
        let universe = u32::try_from(universe).unwrap_or(u32::MAX);
        let scratch = Plan::new(inputs, loaded, universe, threads, reserve).scratch_bytes();
        let declared: u64 = inputs.iter().map(|s| self.live_declared(s)).sum();
        let replaced: u64 = inputs.iter().map(Segment::memory_charge_bytes).sum();
        (scratch + declared).max(replaced)
    }

    /// The loaded builds of `inputs` and their modules.
    fn loaded_parts(&self, inputs: &[Segment]) -> (usize, u64) {
        (inputs.iter().flat_map(Segment::each_part))
            .filter(|p| self.is_loaded(p))
            .fold((0, 0), |(n, modules), p| {
                (n + 1, modules + u64::from(p.count))
            })
    }

    /// Checks a commit of `outputs`, prepared from an earlier state of this index, in place of
    /// `inputs`, with the tenant's `slack`: the inputs are still here, the new segments and
    /// their slack stay within the inputs' and theirs, and, when charged, the overlap pool the
    /// compaction holds takes the inputs and their managed charges and the slack fund the new
    /// segments.
    pub fn replacement(
        &self,
        inputs: &[Segment],
        outputs: Vec<Merged>,
        slack: Option<&MemoryCharge>,
    ) -> Result<Replacement, Refusal> {
        let inputs = self.resolve(inputs).ok_or(Refusal::Stale)?;
        let replaced = self.replaced(&inputs, outputs).ok_or(Refusal::Stale)?;
        let funded = |index: &DiscoverySnapshot, segments: &[Segment]| -> u64 {
            segments
                .iter()
                .map(|s| s.memory_charge_bytes() + index.slack(s))
                .sum()
        };
        if funded(&replaced.index, &replaced.placed) > funded(self, &inputs) {
            return Err(Refusal::Unfunded);
        }
        let funding = funding(
            &payloads(&inputs),
            &replaced.payloads.iter().map(|p| &**p).collect::<Vec<_>>(),
            &payloads(&replaced.placed),
            &replaced.spares,
            slack,
        )?;
        Ok(Replacement {
            replaced,
            inputs,
            funding,
        })
    }

    /// This index with `inputs` replaced by the outputs at the first input's place, or none
    /// when an input is no longer present or appears twice. An output without loaded builds is
    /// left out.
    fn replaced(&self, inputs: &[Segment], outputs: Vec<Merged>) -> Option<Replaced> {
        let index = self.positions();
        let mut positions = Vec::with_capacity(inputs.len());
        for input in inputs {
            positions.push(*index.get(&input.id())?);
        }
        positions.sort_unstable();
        if positions.windows(2).any(|w| w[0] == w[1]) {
            return None;
        }
        let first = *positions.first()?;
        let mut placed = vec![];
        let mut payloads = vec![];
        let mut spares = vec![];
        for Merged { segment, spare } in outputs {
            spares.extend(spare);
            payloads.push(segment.payload.clone());
            if self.live_builds(&segment) > 0 {
                placed.push(segment);
            }
        }
        let mut segments = Vec::with_capacity(self.segments.len() + placed.len());
        let mut replaced = positions.iter().copied().peekable();
        for (i, segment) in self.segments.iter().enumerate() {
            if i == first {
                segments.extend(placed.iter().cloned());
            }
            if replaced.next_if_eq(&i).is_none() {
                segments.push(segment.clone());
            }
        }
        Some(Replaced {
            index: self.with_segments(segments),
            placed,
            payloads,
            spares,
        })
    }
}

/// Up to `count` key ranges that split the terms of `inputs` into runs of about as many blocks,
/// at quantiles of sampled block first terms; they cover the term space in order.
fn ranges(inputs: &[Segment], count: usize) -> Vec<Range<'_>> {
    let blocks: u64 = inputs
        .iter()
        .map(|s| u64::from(s.terms().block_count()))
        .sum();
    let stride = blocks.div_ceil(SAMPLE_KEYS as u64).max(1) as u32;
    let mut sample: Vec<&[u8]> = Vec::with_capacity(SAMPLE_KEYS);
    for (i, segment) in inputs.iter().enumerate() {
        let terms = segment.terms();
        // Offsets spread the sampled positions over the segments' blocks.
        let mut block = i as u32 % stride;
        while block < terms.block_count() && sample.len() < SAMPLE_KEYS {
            if let Some(key) = terms.first_key(block) {
                sample.push(key);
            }
            block += stride;
        }
    }
    sample.sort_unstable();
    sample.dedup();
    let mut ranges = Vec::with_capacity(count.max(1));
    let mut first: Option<&[u8]> = None;
    for i in 1..count {
        let Some(&boundary) = sample.get(i * sample.len() / count) else {
            break;
        };
        if first.is_none_or(|f| boundary > f) {
            ranges.push((first, Some(boundary)));
            first = Some(boundary);
        }
    }
    ranges.push((first, None));
    ranges
}

fn next<T>(work: &Mutex<impl Iterator<Item = T>>) -> Option<T> {
    work.lock().expect("merge work").next()
}

/// Merges the terms of `inputs` in `range` into `encoder`: per term, in term order, the lists of
/// the inputs that hold it, in input order, with the modules of loaded builds renumbered by
/// `layout` and the others left out.
fn merge_range<'a>(
    inputs: &'a [Segment],
    layout: &'a [Vec<(Part, Option<u32>)>],
    (first, end): Range<'_>,
    thread: &mut Thread<'a>,
    encoder: &mut ModuleTermEncoder<'_>,
) -> Result<(), MemoryError> {
    let Thread {
        streams,
        heap,
        group,
        key,
        lists,
        ..
    } = thread;
    streams.clear();
    heap.clear();
    for (segment, parts) in inputs.iter().zip(layout) {
        let terms = segment.terms();
        let mut stream = Stream {
            entries: match first {
                Some(first) => terms.entries_from(first),
                None => terms.entries(),
            },
            key: Vec::with_capacity(MODULE_TERM_LIMIT),
            entry: ModuleEntry::default(),
            parts,
        };
        // A range starts at its first term: the block's earlier terms belong to the range before.
        let mut live = stream.advance(end);
        while live && first.is_some_and(|first| stream.key.as_slice() < first) {
            live = stream.advance(end);
        }
        if live {
            heap.push(streams.len());
        }
        streams.push(stream);
    }
    let less =
        |streams: &[Stream<'_>], a: usize, b: usize| match streams[a].key.cmp(&streams[b].key) {
            Ordering::Equal => a < b,
            order => order == Ordering::Less,
        };
    heapify(heap, |a, b| less(streams, a, b));
    while let Some(&top) = heap.first() {
        key.clear();
        key.extend_from_slice(&streams[top].key);
        group.clear();
        while let Some(&top) = heap.first() {
            if streams[top].key != *key {
                break;
            }
            group.push(pop(heap, |a, b| less(streams, a, b)));
        }
        // The heap pops equal terms in input order.
        for list in lists.iter_mut() {
            list.clear();
        }
        for &i in group.iter() {
            let stream = &streams[i];
            for (field, list) in stream.entry.lists.iter().enumerate() {
                let Some(list) = list else {
                    continue;
                };
                let mut part = 0;
                for (module, frequency) in list.postings() {
                    while part < stream.parts.len()
                        && stream.parts[part].0.base + stream.parts[part].0.count <= module
                    {
                        part += 1;
                    }
                    if let Some((p, Some(base))) = stream.parts.get(part) {
                        lists[field].push((base + (module - p.base), frequency));
                    }
                }
            }
        }
        if lists.iter().any(|l| !l.is_empty()) {
            encoder
                .push(key, std::array::from_fn(|f| lists[f].as_slice()))
                .map_err(|_| MemoryError::Unaccounted)?;
        }
        for &i in group.iter() {
            if streams[i].advance(end) {
                push(heap, i, |a, b| less(streams, a, b));
            }
        }
    }
    Ok(())
}

fn heapify(heap: &mut [usize], less: impl Fn(usize, usize) -> bool) {
    for i in (0..heap.len() / 2).rev() {
        sift_down(heap, i, &less);
    }
}

fn sift_down(heap: &mut [usize], mut i: usize, less: &impl Fn(usize, usize) -> bool) {
    loop {
        let (l, r) = (2 * i + 1, 2 * i + 2);
        let mut smallest = i;
        if l < heap.len() && less(heap[l], heap[smallest]) {
            smallest = l;
        }
        if r < heap.len() && less(heap[r], heap[smallest]) {
            smallest = r;
        }
        if smallest == i {
            return;
        }
        heap.swap(i, smallest);
        i = smallest;
    }
}

fn pop(heap: &mut Vec<usize>, less: impl Fn(usize, usize) -> bool) -> usize {
    let top = heap.swap_remove(0);
    sift_down(heap, 0, &less);
    top
}

fn push(heap: &mut Vec<usize>, item: usize, less: impl Fn(usize, usize) -> bool) {
    heap.push(item);
    let mut i = heap.len() - 1;
    while i > 0 {
        let parent = (i - 1) / 2;
        if !less(heap[i], heap[parent]) {
            break;
        }
        heap.swap(i, parent);
        i = parent;
    }
}

/// An index with a compaction's inputs replaced.
struct Replaced {
    index: DiscoverySnapshot,
    /// The new segments it holds.
    placed: Vec<Segment>,
    /// Every new segment's payload, also those left out without loaded builds.
    payloads: Vec<Arc<Payload>>,
    spares: Vec<MemoryCharge>,
}

/// A checked commit: the index with the inputs replaced and the charge moves that fund it.
pub struct Replacement {
    replaced: Replaced,
    inputs: Vec<Segment>,
    funding: Funding,
}

impl Charged for Payload {
    fn charge(&self) -> std::sync::MutexGuard<'_, Option<MemoryCharge>> {
        Payload::charge(self)
    }

    fn memory_charge_bytes(&self) -> u64 {
        Payload::memory_charge_bytes(self)
    }
}

fn payloads(segments: &[Segment]) -> Vec<&Payload> {
    segments.iter().map(|s| &*s.payload).collect()
}

impl Replacement {
    /// Moves the checked charges and returns the new index and the tenant's slack after the
    /// move. The checks of [`DiscoverySnapshot::replacement`] make every move succeed.
    pub fn fund(self, slack: Option<MemoryCharge>) -> (DiscoverySnapshot, Option<MemoryCharge>) {
        let Replacement {
            replaced,
            inputs,
            funding,
        } = self;
        match funding {
            Funding::Unmoved => (replaced.index, slack),
            Funding::Charged => {
                let slack = fund(
                    &payloads(&inputs),
                    &replaced.payloads.iter().map(|p| &**p).collect::<Vec<_>>(),
                    &payloads(&replaced.placed),
                    replaced.spares,
                    slack,
                    MemoryClass::Modules,
                );
                (replaced.index, Some(slack))
            }
        }
    }
}
