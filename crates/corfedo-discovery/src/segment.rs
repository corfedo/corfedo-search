//! Module segments: a payload of terms over local module numbers, shared by snapshots, holding
//! the modules of one or more builds. A payload's charge moves only in [`crate::compaction`].
use corfedo_model::{MemoryCharge, MemoryError};
use corfedo_shard::{MODULE_SEGMENT_FIXED_BYTES, ModuleTerms, ShardReader};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

/// Identifies a loaded partition 0 in a tenant's module index: each install gets a new one, so a
/// reloaded partition 0 is another build than the one it replaces. Keys are not reused within
/// the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BuildKey(u64);

impl BuildKey {
    pub(crate) fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// Identifies a segment's payload, which snapshots share. Identifiers are not reused within the
/// process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SegmentId(u64);

impl SegmentId {
    pub(crate) fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// A build's modules in a segment: they are the segment's modules `base..base + count`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Part {
    pub build: BuildKey,
    pub base: u32,
    pub count: u32,
}

/// A segment's terms and their charge. The charge moves between managed memory, while the
/// payload is in a tenant's current index, and the overlap pool, while it is prepared or
/// replaced.
#[derive(Debug)]
pub(crate) struct Payload {
    pub keys: Keys,
    pub charge: Mutex<Option<MemoryCharge>>,
}

pub(crate) enum Keys {
    /// One build's terms, read from its partition 0's module index.
    Build {
        build: BuildKey,
        reader: Arc<ShardReader>,
    },
    /// A merged term index over the modules of its parts, in part order.
    Merged {
        parts: Box<[Part]>,
        universe: u32,
        term_count: u32,
        blocks: Box<[u8]>,
        body: Box<[u8]>,
        arena: Box<[u8]>,
    },
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Build { build, reader } => f
                .debug_struct("Build")
                .field("build", build)
                .field("artifact", &reader.reference().id())
                .finish(),
            Self::Merged {
                parts, term_count, ..
            } => f
                .debug_struct("Merged")
                .field("parts", &parts.len())
                .field("terms", term_count)
                .finish(),
        }
    }
}

/// Bytes of a payload besides its parts and terms: its owner and its `Arc` counts.
pub(crate) const PAYLOAD_FIXED_BYTES: u64 =
    (std::mem::size_of::<Payload>() + 2 * std::mem::size_of::<usize>()) as u64;
/// Bytes of a part in a merged payload.
pub(crate) const PART_BYTES: u64 = std::mem::size_of::<Part>() as u64;
// A build's share covers a payload's fixed bytes and its part.
const _: () = assert!(PAYLOAD_FIXED_BYTES + PART_BYTES <= MODULE_SEGMENT_FIXED_BYTES);

impl Payload {
    pub fn memory_charge_bytes(&self) -> u64 {
        match &self.keys {
            Keys::Build { .. } => PAYLOAD_FIXED_BYTES,
            Keys::Merged {
                parts,
                blocks,
                body,
                arena,
                ..
            } => {
                PAYLOAD_FIXED_BYTES
                    + parts.len() as u64 * PART_BYTES
                    + (blocks.len() + body.len() + arena.len()) as u64
            }
        }
    }

    /// The payload's charge, which only a compaction's commit moves.
    pub fn charge(&self) -> std::sync::MutexGuard<'_, Option<MemoryCharge>> {
        self.charge.lock().expect("payload charge")
    }

    pub fn with_charge(mut self, mut charge: MemoryCharge) -> Result<Self, MemoryError> {
        charge.shrink(self.memory_charge_bytes())?;
        // Without locking: a platform whose mutex is boxed (macOS) allocates it at the first lock.
        *self.charge.get_mut().expect("payload charge") = Some(charge);
        Ok(self)
    }
}

/// A segment of a tenant's module index: a payload and its identifier.
#[derive(Clone, Debug)]
pub struct Segment {
    pub(crate) id: SegmentId,
    pub(crate) payload: Arc<Payload>,
}

impl Segment {
    /// The one-build segment of a partition 0's module index, which it reads from the shard;
    /// its payload is charged what `charge` returns for its bytes. Its build key is new.
    pub fn build(
        reader: Arc<ShardReader>,
        charge: impl FnOnce(u64) -> Result<Option<MemoryCharge>, MemoryError>,
    ) -> Result<Self, MemoryError> {
        if reader.module_index().is_none() {
            return Err(MemoryError::Unaccounted);
        }
        let mut payload = Payload {
            keys: Keys::Build {
                build: BuildKey::next(),
                reader,
            },
            charge: Mutex::new(None),
        };
        if let Some(charge) = charge(payload.memory_charge_bytes())? {
            payload = payload.with_charge(charge)?;
        }
        Ok(Self {
            id: SegmentId::next(),
            payload: Arc::new(payload),
        })
    }

    /// The bytes the segment's payload is charged: its owner, parts and terms.
    pub fn memory_charge_bytes(&self) -> u64 {
        self.payload.memory_charge_bytes()
    }

    pub fn id(&self) -> SegmentId {
        self.id
    }

    /// Whether the segment reads one build's terms from its shard.
    pub fn is_build(&self) -> bool {
        matches!(self.payload.keys, Keys::Build { .. })
    }

    /// The builds whose modules the segment holds, with their module ranges.
    pub(crate) fn parts(&self) -> Vec<Part> {
        self.each_part().collect()
    }

    /// [`Self::parts`] without allocating.
    pub(crate) fn each_part(&self) -> impl Iterator<Item = Part> + '_ {
        let (one, merged) = match &self.payload.keys {
            Keys::Build { build, reader } => (
                Some(Part {
                    build: *build,
                    base: 0,
                    count: reader.module_index().map_or(0, |m| m.module_count()),
                }),
                &[][..],
            ),
            Keys::Merged { parts, .. } => (None, &parts[..]),
        };
        one.into_iter().chain(merged.iter().copied())
    }

    pub(crate) fn part_count(&self) -> usize {
        match &self.payload.keys {
            Keys::Build { .. } => 1,
            Keys::Merged { parts, .. } => parts.len(),
        }
    }

    /// The segment's term index over its modules.
    pub(crate) fn terms(&self) -> ModuleTerms<'_> {
        match &self.payload.keys {
            Keys::Build { reader, .. } => reader
                .module_index()
                .expect("a partition 0's module index")
                .terms(),
            Keys::Merged {
                universe,
                term_count,
                blocks,
                body,
                arena,
                ..
            } => ModuleTerms::new(*universe, *term_count, blocks, body, arena),
        }
    }

    /// The build key of a one-build segment.
    pub(crate) fn build_key(&self) -> Option<BuildKey> {
        match &self.payload.keys {
            Keys::Build { build, .. } => Some(*build),
            Keys::Merged { .. } => None,
        }
    }

    /// The partition 0 of a one-build segment.
    pub(crate) fn reader(&self) -> Option<&Arc<ShardReader>> {
        match &self.payload.keys {
            Keys::Build { reader, .. } => Some(reader),
            Keys::Merged { .. } => None,
        }
    }
}

/// Whether `charges` all belong to one budget.
pub(crate) fn one_budget(charges: &[&MemoryCharge]) -> bool {
    charges.windows(2).all(|w| w[0].same_budget(w[1]))
}
