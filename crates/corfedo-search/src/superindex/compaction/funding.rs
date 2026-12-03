//! A compaction's commit: its new segments replace its inputs, and the charges that fund them
//! move. Every check runs before any charge moves, so a refused commit changes no charge.
use super::{Merged, Replaced};
use crate::superindex::{Segment, Superindex, segment::one_budget};
use corfedo_model::{MemoryCharge, MemoryClass};

/// Why a compaction is not committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// An input is no longer in the superindex.
    Stale,
    /// The new segments and their slack would exceed the inputs and theirs, or the overlap pool
    /// and managed memory the compaction draws on would not fund the move.
    Unfunded,
    /// Some of the inputs and new segments are charged and others are not, or their charges
    /// belong to different budgets.
    Unaccounted,
}

/// A checked commit: the superindex with the inputs replaced and the charge moves that fund it.
pub(crate) struct Replacement {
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

impl Superindex {
    /// Checks a commit of `outputs`, prepared from an earlier state of this superindex, in place
    /// of `inputs`, with the tenant's `slack`: the inputs are still here, the new segments and
    /// their slack stay within the inputs' and theirs, and, when charged, the overlap pool the
    /// compaction holds takes the inputs and their managed charges and the slack fund the new
    /// segments.
    pub(crate) fn replacement(
        &self,
        inputs: &[Segment],
        outputs: Vec<Merged>,
        slack: Option<&MemoryCharge>,
    ) -> Result<Replacement, Refusal> {
        let inputs = self.resolve(inputs).ok_or(Refusal::Stale)?;
        let replaced = self.replaced(&inputs, outputs).ok_or(Refusal::Stale)?;
        let funded = |index: &Superindex, segments: &[Segment]| -> u64 {
            segments
                .iter()
                .map(|s| s.memory_charge_bytes() + index.slack(s))
                .sum()
        };
        if funded(&replaced.superindex, &replaced.placed) > funded(self, &inputs) {
            return Err(Refusal::Unfunded);
        }
        let funding = funding(&inputs, &replaced, slack)?;
        Ok(Replacement {
            replaced,
            inputs,
            funding,
        })
    }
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
    let needed: u64 = replaced
        .placed
        .iter()
        .map(Segment::memory_charge_bytes)
        .sum();
    let slack = slack.map_or(0, MemoryCharge::bytes);
    if pooled < replaced_bytes || needed > replaced_bytes + slack {
        return Err(Refusal::Unfunded);
    }
    Ok(Funding::Charged)
}

impl Replacement {
    /// Moves the checked charges and returns the new superindex and the tenant's slack after
    /// the move. The checks of [`Superindex::replacement`] make every move succeed.
    pub(crate) fn fund(self, slack: Option<MemoryCharge>) -> (Superindex, Option<MemoryCharge>) {
        let Replacement {
            replaced,
            inputs,
            funding,
        } = self;
        let Replaced {
            superindex,
            placed,
            payloads,
            spares,
        } = replaced;
        match funding {
            Funding::Unmoved => (superindex, slack),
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
                        .split(input.memory_charge_bytes(), MemoryClass::Superindex)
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
                        .split(segment.memory_charge_bytes(), MemoryClass::Superindex)
                        .expect("managed charges fund the new segments");
                    *segment.payload.charge() = Some(funded);
                }
                (superindex, Some(managed))
            }
        }
    }
}
