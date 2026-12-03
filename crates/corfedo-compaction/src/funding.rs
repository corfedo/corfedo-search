//! A compaction's commit: its new segments replace its inputs, and the charges that fund them
//! move. Every check runs before any charge moves, so a refused commit changes no charge.
use corfedo_model::{MemoryCharge, MemoryClass};
use std::sync::MutexGuard;

/// A segment payload as a commit moves its charge.
pub trait Charged {
    /// The payload's charge, none when nothing is charged.
    fn charge(&self) -> MutexGuard<'_, Option<MemoryCharge>>;
    /// The bytes the payload is charged.
    fn memory_charge_bytes(&self) -> u64;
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

/// How a commit moves charges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Funding {
    /// The new segments move to managed memory, funded by the inputs' charges and the tenant's
    /// slack, and the inputs move to the overlap pool the compaction reserved for them, so old
    /// snapshots that still hold them use no managed memory.
    Charged,
    /// Nothing is charged, or the compaction built no segment: no charge moves, and the inputs
    /// keep their charges until old snapshots drop them.
    Unmoved,
}

/// Whether `charges` belong to one budget.
pub fn one_budget(charges: &[&MemoryCharge]) -> bool {
    charges.windows(2).all(|w| w[0].same_budget(w[1]))
}

/// How the commit of a compaction is funded: `inputs` are the replaced segments' payloads,
/// `outputs` every new segment's payload, `placed` those of the new segments the index holds
/// (the others hold no live shard or build), `spares` the compaction's spare charges and
/// `slack` the tenant's.
pub fn funding<P: Charged>(
    inputs: &[&P],
    outputs: &[&P],
    placed: &[&P],
    spares: &[MemoryCharge],
    slack: Option<&MemoryCharge>,
) -> Result<Funding, Refusal> {
    if outputs.is_empty() {
        return Ok(Funding::Unmoved);
    }
    let new: Vec<_> = outputs.iter().map(|p| p.charge()).collect();
    let held: Vec<_> = inputs.iter().map(|p| p.charge()).collect();
    let charged = |guards: &[MutexGuard<'_, Option<MemoryCharge>>]| {
        guards.iter().filter(|g| g.is_some()).count()
    };
    match (charged(&new), charged(&held)) {
        (0, 0) if spares.is_empty() => return Ok(Funding::Unmoved),
        (o, i) if o == new.len() && i == held.len() => {}
        _ => return Err(Refusal::Unaccounted),
    }
    let pool: Vec<&MemoryCharge> = (new.iter().filter_map(|g| g.as_ref()))
        .chain(spares)
        .collect();
    let managed: Vec<&MemoryCharge> = (held.iter().filter_map(|g| g.as_ref()))
        .chain(slack)
        .collect();
    if !one_budget(&pool) || !one_budget(&managed) {
        return Err(Refusal::Unaccounted);
    }
    let replaced: u64 = inputs.iter().map(|p| p.memory_charge_bytes()).sum();
    let pooled: u64 = pool.iter().map(|c| c.bytes()).sum();
    let needed: u64 = placed.iter().map(|p| p.memory_charge_bytes()).sum();
    let slack = slack.map_or(0, MemoryCharge::bytes);
    if pooled < replaced || needed > replaced + slack {
        return Err(Refusal::Unfunded);
    }
    Ok(Funding::Charged)
}

/// Moves the charges of a commit that [`funding`] found `Charged`, with the same arguments,
/// and returns the tenant's slack after the move: the new payloads' charges and the spares
/// pool the inputs' bytes, which the inputs take there; the inputs' charges and the slack fund
/// the placed segments in `class`, and the rest is the slack.
pub fn fund<P: Charged>(
    inputs: &[&P],
    outputs: &[&P],
    placed: &[&P],
    spares: Vec<MemoryCharge>,
    slack: Option<MemoryCharge>,
    class: MemoryClass,
) -> MemoryCharge {
    let mut pool = (outputs.iter().filter_map(|p| p.charge().take()))
        .chain(spares)
        .reduce(|mut pool, charge| {
            pool.absorb(charge).expect("one overlap budget");
            pool
        })
        .expect("charged new segments");
    let mut managed = slack;
    for input in inputs {
        let moved = pool
            .split(input.memory_charge_bytes(), class)
            .expect("the pool holds the inputs' bytes");
        let old = input.charge().replace(moved).expect("charged input");
        match &mut managed {
            Some(managed) => managed.absorb(old).expect("one managed budget"),
            None => managed = Some(old),
        }
    }
    drop(pool);
    let mut managed = managed.expect("charged inputs");
    for segment in placed {
        let funded = managed
            .split(segment.memory_charge_bytes(), class)
            .expect("managed charges fund the new segments");
        *segment.charge() = Some(funded);
    }
    managed
}
