//! Compactions: merges of segments and rewrites of one segment without its removed shards. A
//! compaction reserves its scratch and new segments in the overlap pool before it allocates them;
//! its commit replaces its inputs and moves the charges ([`funding`]).
use super::{
    DEAD, FAMILIES, Ordinals, Superindex,
    segment::{Globals, PAYLOAD_FIXED_BYTES, Payload, Segment, SegmentId},
};
use crate::PermitSource;
use corfedo_model::{ArtifactId, MemoryBudget, MemoryCharge, MemoryClass, MemoryError};
use corfedo_shard::{PostingSizes, SEGMENT_BLOCK_KEYS};
use std::{collections::BTreeMap, ops::Range, sync::Arc};

mod funding;
mod merge;
pub(crate) use funding::Refusal;
use merge::Merger;

/// Why a compaction was not prepared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CompactionError {
    /// The new segment would be larger than what its live shards declare for their keys.
    #[error("merged segment exceeds what its shards declare for their keys")]
    OverBound,
    /// The new segment would be larger than the segment cap.
    #[error("merged segment exceeds the segment cap")]
    OverCap,
    /// The merge scratch, the new segments and the inputs they replace would exceed the overlap
    /// pool's limit.
    #[error("compaction exceeds the overlap pool")]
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

/// A segment a compaction prepared: its payload and the global ordinals of its shards in the
/// superindex it was prepared from, whose ordinal table it keeps, so that
/// [`Superindex::replace`] finds its shards in a later state. Its payload is charged to the
/// overlap pool. The first segment of a compaction holds its spare: what the replaced inputs take
/// in the pool beyond the new segments.
#[derive(Debug)]
pub struct Merged {
    segment: Segment,
    base: Arc<Ordinals>,
    spare: Option<MemoryCharge>,
}

impl Merged {
    pub fn segment(&self) -> &Segment {
        &self.segment
    }
}

/// The overlap pool a compaction reserves its scratch and new segments in, the most it holds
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

    /// The most bytes a compaction holds in the pool at once.
    pub fn limit(&self) -> u64 {
        self.limit
    }

    /// The largest segment a compaction builds.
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

/// The threads a merge runs on: the calling thread, which the caller provides, and up to
/// `threads − 1` extra workers. Without permits every extra worker runs; with them, an extra
/// worker runs only with a permit taken without waiting, and returns it between key ranges
/// while `queued` reports that queries wait for compute.
pub struct Workers {
    threads: usize,
    permits: Option<(PermitSource, Queued)>,
}

/// Whether queries wait for compute.
type Queued = Box<dyn Fn() -> bool + Send + Sync>;

impl Workers {
    /// Up to `threads` threads, the extra ones with permits of `permits`.
    pub fn with_permits(threads: usize, permits: PermitSource, queued: Queued) -> Self {
        Self {
            threads: threads.max(1),
            permits: Some((permits, queued)),
        }
    }

    /// The most threads a merge runs on, which its scratch is sized for.
    pub fn threads(&self) -> usize {
        self.threads
    }

    /// A permit for one more extra worker; a unit permit without permits.
    fn permit(&self) -> Option<Box<dyn Send>> {
        match &self.permits {
            Some((permits, _)) => permits(),
            None => Some(Box::new(())),
        }
    }

    /// Whether extra workers return their permits.
    fn yields(&self) -> bool {
        self.permits.as_ref().is_some_and(|(_, queued)| queued())
    }
}

/// Up to `threads` threads, without permits.
impl From<usize> for Workers {
    fn from(threads: usize) -> Self {
        Self {
            threads: threads.max(1),
            permits: None,
        }
    }
}

/// What a compaction holds in the overlap pool across its parts: the larger of what it has
/// allocated, its new segments and the scratch of the part it builds, and the inputs' bytes,
/// which the inputs take in the pool once replaced. The new segments are charged their bytes;
/// the spare charge holds the rest.
struct Held<'a> {
    overlap: &'a Overlap,
    /// The inputs' bytes.
    inputs: u64,
    /// The new segments' bytes.
    built: u64,
    /// The bytes held.
    bytes: u64,
    spare: Option<MemoryCharge>,
}

impl<'a> Held<'a> {
    fn new(overlap: &'a Overlap, inputs: u64) -> Self {
        Self {
            overlap,
            inputs,
            built: 0,
            bytes: 0,
            spare: None,
        }
    }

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

    /// Charges a new segment of `bytes`, which the held bytes cover, from the spare.
    fn build(&mut self, bytes: u64) -> Result<Option<MemoryCharge>, MemoryError> {
        self.built += bytes;
        self.spare
            .as_mut()
            .map(|spare| spare.split(bytes, MemoryClass::Superindex))
            .transpose()
    }

    /// Releases what no part uses: holds the larger of the new segments and the inputs' bytes
    /// once a segment is built, and nothing before.
    fn settle(&mut self) -> Result<(), MemoryError> {
        let bytes = if self.built == 0 {
            0
        } else {
            self.built.max(self.inputs)
        };
        if bytes < self.bytes {
            if let Some(spare) = &mut self.spare {
                spare.shrink(spare.bytes() - (self.bytes - bytes))?;
            }
            self.bytes = bytes;
        }
        Ok(())
    }

    /// Attaches the spare to the first new segment; without one the spare is released.
    fn attach(self, outputs: &mut [Merged]) {
        if let Some(first) = outputs.first_mut() {
            first.spare = self.spare;
        }
    }
}

impl Superindex {
    /// Merges `inputs`, segments of this superindex, into one segment over their live shards
    /// on `workers`, or none when no shard is live. Its local ordinals follow the shards' global
    /// ordinals. The merge scratch is reserved in `overlap` before it is allocated; a sizing pass
    /// computes the exact encoded sizes; the overlap pool is reserved up to the larger of the
    /// scratch and new segment and the inputs' bytes, which the inputs take there once replaced;
    /// the writing pass fills buffers of exactly the measured sizes. The new segment must stay
    /// within `bound` bytes and the overlap pool's cap, and the reservations within its limit;
    /// the inputs stay charged to their owners.
    pub fn merge(
        &self,
        inputs: &[Segment],
        bound: u64,
        overlap: &Overlap,
        workers: impl Into<Workers>,
    ) -> Result<Option<Merged>, CompactionError> {
        let mut held = Held::new(
            overlap,
            inputs.iter().map(Segment::memory_charge_bytes).sum(),
        );
        let mut merged: Vec<Merged> = self
            .merge_part(inputs, ALL, bound, &workers.into(), &mut held)?
            .into_iter()
            .collect();
        held.attach(&mut merged);
        Ok(merged.pop())
    }

    /// [`Self::merge`] of the live shards of `inputs` whose global ordinals are in `part`, within
    /// what the compaction's earlier parts hold.
    fn merge_part(
        &self,
        inputs: &[Segment],
        part: Range<u32>,
        bound: u64,
        workers: &Workers,
        held: &mut Held<'_>,
    ) -> Result<Option<Merged>, CompactionError> {
        let overlap = held.overlap;
        let selected = |o: &u32| self.is_live(*o) && part.contains(o);
        let live = inputs
            .iter()
            .flat_map(|s| s.globals.as_slice())
            .filter(|o| selected(o))
            .count();
        if live == 0 {
            return Ok(None);
        }
        let locals: usize = inputs.iter().map(|s| s.globals.as_slice().len()).sum();
        let room = overlap.limit.saturating_sub(held.built);
        let (plan, scratch) = self.merge_scratch(inputs, live, workers.threads(), room);
        // The payload's `Arc` counts are allocated with it and charged with the scratch.
        let scratch = scratch + ARC_COUNTS;
        held.grow(held.built + scratch)?;
        let mut ordinals: Vec<u32> = Vec::with_capacity(live);
        ordinals.extend(
            inputs
                .iter()
                .flat_map(|s| s.globals.as_slice().iter().copied())
                .filter(selected),
        );
        ordinals.sort_unstable();
        let mut remap: Vec<u32> = Vec::with_capacity(locals);
        let mut offsets: Vec<usize> = Vec::with_capacity(inputs.len());
        for segment in inputs {
            offsets.push(remap.len());
            remap.extend(
                segment
                    .globals
                    .as_slice()
                    .iter()
                    .map(|o| ordinals.binary_search(o).map_or(DEAD, |local| local as u32)),
            );
        }
        let mut merger = Merger::new(plan, workers, inputs, &remap, &offsets);
        #[cfg(feature = "allocation-profile")]
        let started = std::time::Instant::now();
        let sizes: [PostingSizes; FAMILIES] = std::array::from_fn(|family| merger.measure(family));
        #[cfg(feature = "allocation-profile")]
        crate::measurements::update(|c| {
            c.compaction_sizing_ns += started.elapsed().as_nanos() as u64
        });
        let mut family_bytes = 0u64;
        for sizes in &sizes {
            family_bytes += sizes
                .section_len(SEGMENT_BLOCK_KEYS)
                .ok_or(MemoryError::Capacity)? as u64;
        }
        let payload_bytes = PAYLOAD_FIXED_BYTES + family_bytes;
        if payload_bytes > bound {
            return Err(CompactionError::OverBound);
        }
        if payload_bytes > overlap.cap {
            return Err(CompactionError::OverCap);
        }
        // Until the scratch is released the compaction holds it beside the new segments, then
        // the larger of the new segments and the inputs' bytes.
        held.grow((held.built + scratch + payload_bytes).max(held.inputs))?;
        #[cfg(feature = "allocation-profile")]
        let started = std::time::Instant::now();
        let families: [Box<[u8]>; FAMILIES] =
            std::array::from_fn(|family| merger.write(family, sizes[family]));
        #[cfg(feature = "allocation-profile")]
        crate::measurements::update(|c| {
            c.compaction_writing_ns += started.elapsed().as_nanos() as u64
        });
        let mut payload = Payload::encoded(live as u32, families);
        debug_assert_eq!(payload.memory_charge_bytes(), payload_bytes);
        if let Some(charge) = held.build(payload_bytes)? {
            payload = payload.with_charge(charge)?;
        }
        let segment = Segment {
            id: SegmentId::next(),
            payload: Arc::new(payload),
            globals: Globals::Many(Arc::from(&ordinals[..])),
        };
        drop(merger);
        drop((ordinals, remap, offsets));
        held.settle()?;
        Ok(Some(Merged {
            segment,
            base: self.ordinals.clone(),
            spare: None,
        }))
    }

    /// The merge plan of `inputs`, segments of this superindex, and the scratch [`Self::merge`]
    /// reserves for it: the live ordinals, each local ordinal's new one, the inputs' offsets
    /// into those and the merger's scratch.
    fn merge_scratch(
        &self,
        inputs: &[Segment],
        live: usize,
        threads: usize,
        reserve: u64,
    ) -> (merge::Plan, u64) {
        let locals: usize = inputs.iter().map(|s| s.globals.as_slice().len()).sum();
        let plan = merge::Plan::new(inputs, live as u32, threads, reserve);
        let scratch = (live * size_of::<u32>()
            + locals * size_of::<u32>()
            + inputs.len() * size_of::<usize>()) as u64
            + plan.scratch_bytes();
        (plan, scratch)
    }

    /// An estimate of what [`Self::merge`] of `inputs`, segments of this superindex, on up to
    /// `threads` threads within `reserve` reserves: its scratch and a new segment of the inputs'
    /// [`Segment::merge_bytes`], or the inputs' bytes when they are more. The merge measures its
    /// segment and checks the reservation before it builds the segment.
    pub fn merge_reservation_bytes(&self, inputs: &[Segment], threads: usize, reserve: u64) -> u64 {
        let live = inputs.iter().map(|s| self.live_shards(s)).sum();
        let (_, scratch) = self.merge_scratch(inputs, live, threads, reserve);
        let keys: u64 = inputs.iter().map(Segment::merge_bytes).sum();
        let replaced: u64 = inputs.iter().map(Segment::memory_charge_bytes).sum();
        (scratch + PAYLOAD_FIXED_BYTES + keys + ARC_COUNTS).max(replaced)
    }

    /// `segment`, a segment of this superindex, rewritten over its live shards on `workers`
    /// like [`Self::merge`], each new segment within what its shards declare and the overlap
    /// pool's cap. A rewrite refused for its bound, the cap or the overlap limit is split in two
    /// by global ordinal, and each half is rewritten the same way, so the new segments replace
    /// `segment` together. The parts share one reservation: each part is reserved beside what the
    /// earlier parts hold, and the compaction holds the larger of its new segments and the bytes
    /// `segment` takes in the overlap pool once replaced.
    pub fn rewrite(
        &self,
        segment: &Segment,
        overlap: &Overlap,
        workers: impl Into<Workers>,
    ) -> Result<Vec<Merged>, CompactionError> {
        let mut live: Vec<u32> = (segment.globals.as_slice().iter().copied())
            .filter(|o| self.is_live(*o))
            .collect();
        live.sort_unstable();
        let mut outputs = vec![];
        let inputs = std::slice::from_ref(segment);
        let mut held = Held::new(overlap, segment.memory_charge_bytes());
        self.rewrite_part(inputs, &live, &workers.into(), &mut held, &mut outputs)?;
        held.attach(&mut outputs);
        Ok(outputs)
    }

    fn rewrite_part(
        &self,
        inputs: &[Segment],
        live: &[u32],
        workers: &Workers,
        held: &mut Held<'_>,
        outputs: &mut Vec<Merged>,
    ) -> Result<(), CompactionError> {
        let (Some(first), Some(last)) = (live.first(), live.last()) else {
            return Ok(());
        };
        let bound = live
            .iter()
            .map(|o| self.ordinals.declared[*o as usize])
            .sum();
        let part = *first..*last + 1;
        match self.merge_part(inputs, part, bound, workers, held) {
            Ok(merged) => outputs.extend(merged),
            Err(
                CompactionError::OverBound
                | CompactionError::OverCap
                | CompactionError::OverReserve,
            ) if live.len() > 1 => {
                // The refused part's reservation is released before its halves are built.
                held.settle()?;
                let (a, b) = live.split_at(live.len() / 2);
                self.rewrite_part(inputs, a, workers, held, outputs)?;
                self.rewrite_part(inputs, b, workers, held, outputs)?;
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }

    /// This superindex with `inputs` replaced by `outputs`, at the first input's place, or none
    /// when an input is no longer present or appears twice. The outputs' shards take their
    /// ordinals in this superindex, found through the inputs' shards; a shard removed since the
    /// outputs were prepared keeps its postings in them and stays masked, or is `u32::MAX` once
    /// renumbered. An output without live shards is left out. The new segments keep their
    /// charges; the compaction's spare is released.
    pub fn replace(&self, inputs: &[Segment], outputs: Vec<Merged>) -> Option<Self> {
        self.replaced(inputs, outputs).map(|r| r.superindex)
    }

    /// [`Self::replace`], with the outputs' payloads, the segments placed and the spare.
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
        let current: BTreeMap<ArtifactId, u32> = positions
            .iter()
            .flat_map(|&p| self.segments[p].globals.as_slice().iter().copied())
            .filter(|o| self.is_live(*o))
            .map(|o| (self.ordinals.slots[o as usize].expect("live shard"), o))
            .collect();
        let mut placed = Vec::with_capacity(outputs.len());
        let mut payloads = Vec::with_capacity(outputs.len());
        let mut spares = vec![];
        for Merged {
            mut segment,
            base,
            spare,
        } in outputs
        {
            spares.extend(spare);
            payloads.push(segment.payload.clone());
            if !Arc::ptr_eq(&base, &self.ordinals) {
                let ordinal = |o: &u32| {
                    base.slots
                        .get(*o as usize)
                        .copied()
                        .flatten()
                        .and_then(|id| current.get(&id).copied())
                        .unwrap_or(DEAD)
                };
                segment.globals = match &segment.globals {
                    Globals::Single(o) => Globals::Single(ordinal(o)),
                    Globals::Many(ordinals) => {
                        Globals::Many(ordinals.iter().map(ordinal).collect())
                    }
                };
            }
            if self.live_shards(&segment) > 0 {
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
            superindex: Self {
                ordinals: self.ordinals.clone(),
                segments,
            },
            placed,
            payloads,
            spares,
        })
    }
}

/// A superindex with a compaction's inputs replaced; see [`Superindex::replace`].
struct Replaced {
    superindex: Superindex,
    /// The new segments it holds.
    placed: Vec<Segment>,
    /// Every new segment's payload, also those left out without live shards.
    payloads: Vec<Arc<Payload>>,
    spares: Vec<MemoryCharge>,
}

/// Every global ordinal.
const ALL: Range<u32> = 0..u32::MAX;
/// A payload's `Arc` counts, allocated with it.
const ARC_COUNTS: u64 = 2 * size_of::<usize>() as u64;
