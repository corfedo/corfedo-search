//! A compaction's commit: its new segments replace its inputs, and the charges that fund them
//! move ([`corfedo_compaction::funding`]). Every check runs before any charge moves, so a
//! refused commit changes no charge.
use super::{Merged, Replaced};
use crate::superindex::{Segment, Superindex, segment::Payload};
use corfedo_compaction::{Charged, Funding, Refusal, fund, funding};
use corfedo_model::{MemoryCharge, MemoryClass};

/// A checked commit: the superindex with the inputs replaced and the charge moves that fund it.
pub(crate) struct Replacement {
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
}

fn payloads(segments: &[Segment]) -> Vec<&Payload> {
    segments.iter().map(|s| &*s.payload).collect()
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
        match funding {
            Funding::Unmoved => (replaced.superindex, slack),
            Funding::Charged => {
                let slack = fund(
                    &payloads(&inputs),
                    &replaced.payloads.iter().map(|p| &**p).collect::<Vec<_>>(),
                    &payloads(&replaced.placed),
                    replaced.spares,
                    slack,
                    MemoryClass::Superindex,
                );
                (replaced.superindex, Some(slack))
            }
        }
    }
}
