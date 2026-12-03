use crate::CompactionError;
use corfedo_model::{MemoryBudget, MemoryCharge, MemoryClass, MemoryError};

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

/// What a compaction holds in the overlap pool across its parts: the larger of what it has
/// allocated, its new segments and the scratch of the part it builds, and the inputs' bytes,
/// which the inputs take in the pool once replaced. The new segments are charged their bytes in
/// the index's memory class; the spare charge holds the rest.
pub struct Held<'a> {
    overlap: &'a Overlap,
    class: MemoryClass,
    /// The inputs' bytes.
    inputs: u64,
    /// The new segments' bytes.
    built: u64,
    /// The bytes held.
    bytes: u64,
    spare: Option<MemoryCharge>,
}

impl<'a> Held<'a> {
    /// Nothing held yet for a compaction of inputs of `inputs` bytes whose new segments are
    /// charged in `class`.
    pub fn new(overlap: &'a Overlap, class: MemoryClass, inputs: u64) -> Self {
        Self {
            overlap,
            class,
            inputs,
            built: 0,
            bytes: 0,
            spare: None,
        }
    }

    pub fn overlap(&self) -> &'a Overlap {
        self.overlap
    }

    /// The inputs' bytes.
    pub fn inputs(&self) -> u64 {
        self.inputs
    }

    /// The new segments' bytes so far.
    pub fn built(&self) -> u64 {
        self.built
    }

    /// Holds at least `bytes`: `OverReserve` above the overlap limit, or the pool's refusal.
    pub fn grow(&mut self, bytes: u64) -> Result<(), CompactionError> {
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
    pub fn build(&mut self, bytes: u64) -> Result<Option<MemoryCharge>, MemoryError> {
        self.built += bytes;
        self.spare
            .as_mut()
            .map(|spare| spare.split(bytes, self.class))
            .transpose()
    }

    /// Releases what no part uses: holds the larger of the new segments and the inputs' bytes
    /// once a segment is built, and nothing before.
    pub fn settle(&mut self) -> Result<(), MemoryError> {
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

    /// The spare: what the replaced inputs take in the pool beyond the new segments, which the
    /// compaction's commit receives with its first new segment.
    pub fn into_spare(self) -> Option<MemoryCharge> {
        self.spare
    }
}
