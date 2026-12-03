//! Module index compactions: merges of segments and rewrites of one segment without the builds
//! that are no longer loaded. A compaction reserves its scratch and new segment in the overlap
//! pool before it allocates them; its commit replaces its inputs and moves the charges. Every
//! check runs before any charge moves, so a refused commit changes no charge.
use crate::{
    index::DiscoverySnapshot,
    segment::{
        Keys, PART_BYTES, PAYLOAD_FIXED_BYTES, Part, Payload, Segment, SegmentId, one_budget,
    },
};
use corfedo_model::{MemoryBudget, MemoryCharge, MemoryClass, MemoryError};
use corfedo_shard::{
    MODULE_FIELDS, MODULE_TERM_LIMIT, ModuleEntries, ModuleEntry, ModuleTermEncoder,
};
use std::{
    cmp::Ordering,
    sync::{Arc, Mutex},
};

/// Why a compaction was not prepared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CompactionError {
    /// The new segment would be larger than what its loaded builds declare.
    #[error("merged module segment exceeds what its builds declare")]
    OverBound,
    /// The new segment would be larger than the segment cap.
    #[error("merged module segment exceeds the segment cap")]
    OverCap,
    /// The merge scratch, the new segment and the inputs it replaces would exceed the overlap
    /// pool's limit.
    #[error("module compaction exceeds the overlap pool")]
    OverReserve,
    #[error(transparent)]
    Memory(#[from] MemoryError),
}

impl CompactionError {
    /// Whether the same work would be refused again: only memory other owners hold passes.
    pub fn refused(self) -> bool {
        !matches!(self, Self::Memory(MemoryError::Busy))
    }
}

/// The overlap pool a compaction reserves its scratch and new segment in, the most it holds
/// there at once, and the largest segment it builds. Without a budget nothing is charged.
#[derive(Clone, Debug)]
pub struct Overlap {
    budget: Option<MemoryBudget>,
    limit: u64,
    cap: u64,
}

impl Overlap {
    /// The pool `budget`, of which a compaction may hold all, with segments of up to `cap` bytes.
    pub fn new(budget: MemoryBudget, cap: u64) -> Self {
        Self {
            limit: budget.usage().capacity,
            budget: Some(budget),
            cap,
        }
    }

    /// Nothing charged; a compaction holds at most `limit` bytes and builds segments of up to
    /// `cap` bytes.
    pub fn limited(limit: u64, cap: u64) -> Self {
        Self {
            budget: None,
            limit,
            cap,
        }
    }

    /// Nothing charged, without limit or cap.
    pub fn unlimited() -> Self {
        Self::limited(u64::MAX, u64::MAX)
    }

    pub fn limit(&self) -> u64 {
        self.limit
    }

    pub fn cap(&self) -> u64 {
        self.cap
    }

    fn reserve(&self, bytes: u64, class: MemoryClass) -> Result<Option<MemoryCharge>, MemoryError> {
        self.budget
            .as_ref()
            .map(|b| b.reserve(bytes, class))
            .transpose()
    }
}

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

/// What a compaction holds in the overlap pool: the larger of what it has allocated, its new
/// segment and its scratch, and the inputs' bytes, which the inputs take in the pool once
/// replaced.
struct Held<'a> {
    overlap: &'a Overlap,
    inputs: u64,
    bytes: u64,
    spare: Option<MemoryCharge>,
}

impl Held<'_> {
    /// Holds at least `bytes`: `OverReserve` above the overlap limit, or the pool's refusal.
    fn grow(&mut self, bytes: u64) -> Result<(), CompactionError> {
        if bytes <= self.bytes {
            return Ok(());
        }
        if bytes > self.overlap.limit {
            return Err(CompactionError::OverReserve);
        }
        if let Some(charge) = self
            .overlap
            .reserve(bytes - self.bytes, MemoryClass::Loading)?
        {
            match &mut self.spare {
                Some(spare) => spare.absorb(charge)?,
                None => self.spare = Some(charge),
            }
        }
        self.bytes = bytes;
        Ok(())
    }
}

/// Scratch per input of a merge: its term scan with the scan's and its own term buffer, its
/// heap and group slots and its part list's header.
const STREAM_BYTES: u64 = (std::mem::size_of::<Stream<'static>>()
    + 2 * MODULE_TERM_LIMIT
    + 2 * std::mem::size_of::<usize>()
    + std::mem::size_of::<Vec<(Part, Option<u32>)>>()) as u64;

/// What a merge of `inputs` with `loaded` loaded builds of `universe` modules allocates besides
/// its new segment's buffers: per input [`STREAM_BYTES`], an entry per part, the new segment's
/// part list, one list of `(module, frequency)` per field over the universe, the current term
/// and the encoder's previous term.
fn merge_scratch(inputs: &[Segment], loaded: usize, universe: u32) -> u64 {
    let entries: u64 = inputs.iter().map(|s| s.part_count() as u64).sum();
    inputs.len() as u64 * STREAM_BYTES
        + entries * std::mem::size_of::<(Part, Option<u32>)>() as u64
        + loaded as u64 * std::mem::size_of::<Part>() as u64
        + MODULE_FIELDS as u64 * u64::from(universe) * 8
        + 2 * MODULE_TERM_LIMIT as u64
}

/// One input's terms during a merge.
struct Stream<'a> {
    entries: ModuleEntries<'a>,
    key: Vec<u8>,
    entry: ModuleEntry<'a>,
    /// The input's parts: each loaded one with its base in the new segment.
    parts: &'a [(Part, Option<u32>)],
}

impl Stream<'_> {
    /// Moves to the next term; false at the end.
    fn advance(&mut self) -> bool {
        match self.entries.next() {
            Some((key, entry)) => {
                self.key.clear();
                self.key.extend_from_slice(key);
                self.entry = entry;
                true
            }
            None => false,
        }
    }
}

impl DiscoverySnapshot {
    /// Merges `inputs`, segments of this index, into one segment of their loaded builds, or none
    /// when they have none. The builds keep their order: the inputs' order, then each input's.
    /// The scratch is reserved in `overlap` before it is allocated; a measuring pass computes
    /// the exact encoded sizes; the overlap pool is reserved up to the larger of the scratch
    /// and new segment and the inputs' bytes, which the inputs take there once replaced; the
    /// writing pass fills buffers of exactly the measured sizes. The new segment must stay
    /// within what its builds declare and the overlap pool's cap. A rewrite is a merge of one
    /// segment.
    pub fn merge(
        &self,
        inputs: &[Segment],
        overlap: &Overlap,
    ) -> Result<Option<Merged>, CompactionError> {
        let mut held = Held {
            overlap,
            inputs: inputs.iter().map(Segment::memory_charge_bytes).sum(),
            bytes: 0,
            spare: None,
        };
        // Everything the merge allocates besides its new segment is reserved first.
        let (loaded, universe) = self.loaded_parts(inputs);
        let universe = u32::try_from(universe).map_err(|_| MemoryError::Capacity)?;
        if loaded == 0 {
            return Ok(None);
        }
        let scratch = merge_scratch(inputs, loaded, universe);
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
        let bound: u64 = inputs.iter().map(|s| self.live_declared(s)).sum();
        let mut lists: [Vec<(u32, u32)>; MODULE_FIELDS] =
            std::array::from_fn(|_| Vec::with_capacity(universe as usize));
        let mut measure = ModuleTermEncoder::measure();
        merge_terms(inputs, &layout, &mut measure, &mut lists)?;
        let sizes = measure.sizes();
        let payload_bytes = PAYLOAD_FIXED_BYTES
            + parts.len() as u64 * PART_BYTES
            + sizes.block_bytes()
            + sizes.body
            + sizes.arena;
        if payload_bytes > bound {
            return Err(CompactionError::OverBound);
        }
        if payload_bytes > overlap.cap {
            return Err(CompactionError::OverCap);
        }
        held.grow((scratch + payload_bytes).max(held.inputs))?;
        let mut write = ModuleTermEncoder::write(sizes).map_err(|_| MemoryError::Capacity)?;
        merge_terms(inputs, &layout, &mut write, &mut lists)?;
        drop(lists);
        drop(layout);
        let (blocks, body, arena) = write.finish();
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
        let mut spare = held.spare.take();
        if let Some(spare) = &mut spare {
            payload = payload.with_charge(spare.split(payload_bytes, MemoryClass::Modules)?)?;
            // What stays held: the inputs' bytes beyond the new segment.
            spare.shrink(held.inputs.saturating_sub(payload_bytes))?;
        }
        Ok(Some(Merged {
            segment: Segment {
                id: SegmentId::next(),
                payload: Arc::new(payload),
            },
            spare,
        }))
    }

    /// The overlap reservation [`Self::merge`] of `inputs` needs at most: its scratch and a
    /// new segment of what the inputs' loaded builds declare, or the inputs' bytes when they are
    /// more.
    pub fn merge_reservation_bytes(&self, inputs: &[Segment]) -> u64 {
        let (loaded, universe) = self.loaded_parts(inputs);
        let universe = u32::try_from(universe).unwrap_or(u32::MAX);
        let scratch = merge_scratch(inputs, loaded, universe);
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
        let funding = funding(&inputs, &replaced, slack)?;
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

/// Merges the terms of `inputs` into `encoder`: per term, in term order, the lists of the
/// inputs that hold it, in input order, with the modules of loaded builds renumbered by
/// `layout` and the others left out.
fn merge_terms(
    inputs: &[Segment],
    layout: &[Vec<(Part, Option<u32>)>],
    encoder: &mut ModuleTermEncoder,
    lists: &mut [Vec<(u32, u32)>; MODULE_FIELDS],
) -> Result<(), MemoryError> {
    let mut streams: Vec<Stream<'_>> = inputs
        .iter()
        .zip(layout)
        .map(|(segment, parts)| Stream {
            entries: segment.terms().entries(),
            key: Vec::with_capacity(MODULE_TERM_LIMIT),
            entry: ModuleEntry::default(),
            parts,
        })
        .collect();
    let mut heap: Vec<usize> = Vec::with_capacity(streams.len());
    for (i, stream) in streams.iter_mut().enumerate() {
        if stream.advance() {
            heap.push(i);
        }
    }
    let less =
        |streams: &[Stream<'_>], a: usize, b: usize| match streams[a].key.cmp(&streams[b].key) {
            Ordering::Equal => a < b,
            order => order == Ordering::Less,
        };
    heapify(&mut heap, |a, b| less(&streams, a, b));
    let mut group: Vec<usize> = Vec::with_capacity(streams.len());
    let mut key: Vec<u8> = Vec::with_capacity(MODULE_TERM_LIMIT);
    while let Some(&top) = heap.first() {
        key.clear();
        key.extend_from_slice(&streams[top].key);
        group.clear();
        while let Some(&top) = heap.first() {
            if streams[top].key != key {
                break;
            }
            group.push(pop(&mut heap, |a, b| less(&streams, a, b)));
        }
        // The heap pops equal terms in input order.
        for list in lists.iter_mut() {
            list.clear();
        }
        for &i in &group {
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
                .push(&key, std::array::from_fn(|f| lists[f].as_slice()))
                .map_err(|_| MemoryError::Unaccounted)?;
        }
        for &i in &group {
            if streams[i].advance() {
                push(&mut heap, i, |a, b| less(&streams, a, b));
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

/// Why a compaction is not committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// An input is no longer in the index.
    Stale,
    /// The new segments and their slack would exceed the inputs and theirs, or the overlap pool
    /// and managed memory the compaction draws on would not fund the move.
    Unfunded,
    /// Some of the inputs and new segments are charged and others are not, or their charges
    /// belong to different budgets.
    Unaccounted,
}

/// A checked commit: the index with the inputs replaced and the charge moves that fund it.
pub struct Replacement {
    replaced: Replaced,
    inputs: Vec<Segment>,
    funding: Funding,
}

/// How a commit moves charges.
enum Funding {
    /// The new segments move to managed memory, funded by the inputs' charges and the tenant's
    /// slack, and the inputs move to the overlap pool the compaction reserved for them, so old
    /// snapshots that still hold them use no managed memory.
    Charged,
    /// Nothing is charged, or the compaction built no segment: no charge moves, and the inputs
    /// keep their charges until old snapshots drop them.
    Unmoved,
}

/// How the commit of `replaced` in place of `inputs` is funded.
fn funding(
    inputs: &[Segment],
    replaced: &Replaced,
    slack: Option<&MemoryCharge>,
) -> Result<Funding, Refusal> {
    if replaced.payloads.is_empty() {
        return Ok(Funding::Unmoved);
    }
    let outputs: Vec<_> = replaced.payloads.iter().map(|p| p.charge()).collect();
    let held: Vec<_> = inputs.iter().map(|s| s.payload.charge()).collect();
    let charged = |guards: &[std::sync::MutexGuard<'_, Option<MemoryCharge>>]| {
        guards.iter().filter(|g| g.is_some()).count()
    };
    match (charged(&outputs), charged(&held)) {
        (0, 0) if replaced.spares.is_empty() => return Ok(Funding::Unmoved),
        (o, i) if o == outputs.len() && i == held.len() => {}
        _ => return Err(Refusal::Unaccounted),
    }
    let pool: Vec<&MemoryCharge> = (outputs.iter().filter_map(|g| g.as_ref()))
        .chain(&replaced.spares)
        .collect();
    let managed: Vec<&MemoryCharge> = (held.iter().filter_map(|g| g.as_ref()))
        .chain(slack)
        .collect();
    if !one_budget(&pool) || !one_budget(&managed) {
        return Err(Refusal::Unaccounted);
    }
    let replaced_bytes: u64 = inputs.iter().map(Segment::memory_charge_bytes).sum();
    let pooled: u64 = pool.iter().map(|c| c.bytes()).sum();
    let needed: u64 = (replaced.placed.iter())
        .map(Segment::memory_charge_bytes)
        .sum();
    let slack = slack.map_or(0, MemoryCharge::bytes);
    if pooled < replaced_bytes || needed > replaced_bytes + slack {
        return Err(Refusal::Unfunded);
    }
    Ok(Funding::Charged)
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
        let Replaced {
            index,
            placed,
            payloads,
            spares,
        } = replaced;
        match funding {
            Funding::Unmoved => (index, slack),
            Funding::Charged => {
                let mut pool = (payloads.iter().filter_map(|p| p.charge().take()))
                    .chain(spares)
                    .reduce(|mut pool, charge| {
                        pool.absorb(charge).expect("one overlap budget");
                        pool
                    })
                    .expect("charged new segments");
                let mut managed = slack;
                for input in &inputs {
                    let moved = pool
                        .split(input.memory_charge_bytes(), MemoryClass::Modules)
                        .expect("the pool holds the inputs' bytes");
                    let old = input
                        .payload
                        .charge()
                        .replace(moved)
                        .expect("charged input");
                    match &mut managed {
                        Some(managed) => managed.absorb(old).expect("one managed budget"),
                        None => managed = Some(old),
                    }
                }
                drop(pool);
                let mut managed = managed.expect("charged inputs");
                for segment in &placed {
                    let funded = managed
                        .split(segment.memory_charge_bytes(), MemoryClass::Modules)
                        .expect("managed charges fund the new segments");
                    *segment.payload.charge() = Some(funded);
                }
                (index, Some(managed))
            }
        }
    }
}
