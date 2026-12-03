//! Superindex compaction allocates within its exact reservation, never grows a buffer, allocates
//! nothing when its scratch is refused and retains exactly the charged owners. The test binary
//! owns the global allocator, so it holds a single test.
mod common;
use common::*;
use corfedo_model::*;
use corfedo_search::{
    plan::QueryPlan,
    registry::{Placement, PreparedShard, ShardRegistry},
    superindex::{Overlap, Superindex},
};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
};

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static GROWN: AtomicUsize = AtomicUsize::new(0);

fn grow(bytes: usize) {
    let live = LIVE.fetch_add(bytes, Relaxed) + bytes;
    PEAK.fetch_max(live, Relaxed);
}

// SAFETY: every method forwards to `System` with the caller's arguments unchanged and
// only updates counters, so `System`'s guarantees hold for the returned pointers.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract for `layout`.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            grow(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` was returned by this allocator (that is, `System`) for `layout`.
        unsafe { System.dealloc(ptr, layout) };
        LIVE.fetch_sub(layout.size(), Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: `ptr` was returned by `System` for `layout`; the caller upholds
        // `GlobalAlloc::realloc`'s contract for `new_size`.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            if new_size >= layout.size() {
                GROWN.fetch_add(1, Relaxed);
                grow(new_size - layout.size());
            } else {
                LIVE.fetch_sub(layout.size() - new_size, Relaxed);
            }
        }
        p
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

struct Seed(u64);
impl Seed {
    fn next(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 32) as usize % n
    }
}

fn text(seed: &mut Seed, len: usize) -> String {
    (0..len)
        .map(|_| b"abcdefghij_ XYZ\n"[seed.next(16)] as char)
        .collect()
}

/// A merge's overlap pool: `budget`, without a limit of its own.
fn pool(budget: &MemoryBudget) -> Overlap {
    Overlap {
        budget: Some(budget.clone()),
        limit: u64::MAX,
    }
}

/// The smallest free budget at which `index` compacts.
fn reservation(budget: &MemoryBudget, index: &Superindex) -> u64 {
    let (mut low, mut high) = (0, budget.usage().capacity - budget.usage().used);
    while low < high {
        let free = (low + high) / 2;
        let blocker = budget
            .reserve(
                budget.usage().capacity - budget.usage().used - free,
                MemoryClass::Building,
            )
            .unwrap();
        if index
            .merge(index.segments(), u64::MAX, &pool(budget), 1)
            .is_ok()
        {
            high = free;
        } else {
            low = free + 1;
        }
        drop(blocker);
    }
    low
}

#[test]
fn compaction_allocates_its_exact_reservation_and_retains_the_charged_owners() {
    let mut seed = Seed(0xc0_3ac7);
    let budget = MemoryBudget::new(256 * 1024 * 1024);
    let registry = ShardRegistry::new();
    let fixtures: Vec<_> = (1..=24u64)
        .map(|r| {
            let mut files: Vec<_> = (0..1 + seed.next(6))
                .map(|i| {
                    let len = seed.next(3000);
                    file(&format!("src/f{i}.rs"), &text(&mut seed, len))
                })
                .collect();
            files.push(file("unique.rs", &format!("only{r:04}shard")));
            let mut declared = file("decl.rs", "x");
            declared.symbols.push(symbol(
                &declared,
                &format!("Symbol{r}"),
                corfedo_extract::SymbolType::Class,
                0,
                1,
            ));
            files.push(declared);
            fixture(identity(r, u128::from(r)), 0, 1, files)
        })
        .collect();
    let tokens = registry
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(1).unwrap(),
            fixtures
                .iter()
                .map(|f| Placement {
                    artifact: f.reference.clone(),
                    assignment_revision: AssignmentRevision::new(1).unwrap(),
                })
                .collect(),
        )
        .unwrap();
    let references: Vec<_> = fixtures.iter().map(|f| f.reference.clone()).collect();
    let mut readers: std::collections::BTreeMap<_, _> = fixtures
        .into_iter()
        .map(|f| (f.reference.id(), f.reader))
        .collect();
    for token in &tokens {
        let reader = readers.remove(&token.artifact.id()).unwrap();
        let prepared = PreparedShard::with_memory_charge(
            Arc::try_unwrap(reader).ok().unwrap(),
            budget
                .reserve(4 * 1024 * 1024, MemoryClass::Loading)
                .unwrap(),
        )
        .unwrap();
        registry.install_prepared(token, prepared).unwrap();
    }
    let snapshot = registry.snapshot(tenant());
    let mut index = snapshot.superindex().clone();
    assert_eq!(index.segment_count(), 24);
    let removed: Vec<_> = snapshot
        .active()
        .flat_map(|(_, shards)| shards)
        .filter(|s| s.reference().content().repository_id.get() % 3 == 0)
        .map(|s| (s.ordinal, s.reference().content().repository_id.get()))
        .collect();
    for (ordinal, _) in &removed {
        index.remove(*ordinal).unwrap();
    }

    let reserved = reservation(&budget, &index);
    let used = budget.usage().used;
    let superindex = budget.usage().classes[MemoryClass::Superindex as usize];

    // Without room for its scratch, a merge allocates nothing.
    let free = budget.usage().capacity - used;
    let blocker = budget.reserve(free, MemoryClass::Building).unwrap();
    let base = LIVE.load(Relaxed);
    PEAK.store(base, Relaxed);
    assert!(
        index
            .merge(index.segments(), u64::MAX, &pool(&budget), 1)
            .is_err()
    );
    assert_eq!(PEAK.load(Relaxed), base, "a refused merge allocated");
    drop(blocker);

    let base = LIVE.load(Relaxed);
    PEAK.store(base, Relaxed);
    let grown = GROWN.load(Relaxed);
    let merged = index
        .merge(index.segments(), u64::MAX, &pool(&budget), 1)
        .unwrap()
        .unwrap();
    let peak = PEAK.load(Relaxed) - base;
    let retained = LIVE.load(Relaxed) - base;
    assert_eq!(GROWN.load(Relaxed), grown, "compaction grew a buffer");

    let live = 24 - removed.len();
    let charged = merged.segment().memory_charge_bytes();
    let arc = 2 * std::mem::size_of::<usize>() as u64;
    // The segment's ordinal table, in one allocation with its `Arc` counts, is bookkeeping
    // outside the budget.
    let table = (arc + 4 * live as u64).next_multiple_of(8);
    // The reservation is the larger of the scratch and new segment and the inputs' bytes, which
    // they take in the overlap pool once replaced. Here the new segment is larger than the inputs,
    // which read their keys from their shards, so the heap reaches the reservation.
    let replaced: u64 = index
        .segments()
        .iter()
        .map(|s| s.memory_charge_bytes())
        .sum();
    assert!(replaced <= charged);
    assert_eq!(
        peak as u64,
        reserved + table,
        "peak heap equals the reservation and the ordinal table"
    );
    assert_eq!(retained as u64, charged + arc + table);
    assert_eq!(
        budget.usage().classes[MemoryClass::Superindex as usize],
        superindex + charged
    );
    assert_eq!(budget.usage().used, used + charged);

    let compacted = index.replace(index.segments(), vec![merged]).unwrap();
    assert_eq!(compacted.segment_count(), 1);
    assert_eq!(compacted.len(), live);
    assert_eq!(compacted.segments()[0].shard_ordinals().len(), live);
    let mut meter =
        WorkMeter::new(ExecutionBudget::default(), WorkCancellation::default()).unwrap();
    for (_, repository) in &removed {
        for query in [
            literal_query(&format!("only{repository:04}shard")),
            corfedo_query::SearchAst::Literal {
                text: format!("Symbol{repository}"),
                field: Some(corfedo_query::Field::SymbolName),
                case_mode: corfedo_query::CaseMode::Yes,
            },
        ] {
            let shards = QueryPlan::new(query)
                .unwrap()
                .candidate_shards(&compacted, &mut meter)
                .unwrap();
            assert!((0..compacted.ordinal_universe()).all(|o| !shards.contains(o)));
        }
    }
    for reference in &references {
        let repository = reference.content().repository_id.get();
        if repository % 3 == 0 {
            continue;
        }
        let ordinal = compacted
            .slots()
            .iter()
            .position(|s| *s == Some(reference.id()))
            .unwrap() as u32;
        let shards = QueryPlan::new(literal_query(&format!("only{repository:04}shard")))
            .unwrap()
            .candidate_shards(&compacted, &mut meter)
            .unwrap();
        assert!(shards.contains(ordinal));
        assert!((0..compacted.ordinal_universe()).all(|o| o == ordinal || !shards.contains(o)));
    }
    drop((compacted, index, snapshot, registry));
}
