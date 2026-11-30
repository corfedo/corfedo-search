//! Building a snapshot from module records stays within its retained budget and build envelope,
//! however often the identifiers occur. The test counts allocations with a global allocator, so
//! it is the only test in its binary.
mod common;
use common::*;
use corfedo_discovery::{index::*, *};
use corfedo_model::*;
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering},
};

static HEAP: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
fn grow(size: usize) {
    let now = HEAP.fetch_add(size, Ordering::Relaxed) + size;
    PEAK.fetch_max(now, Ordering::Relaxed);
}

struct Counting;
// SAFETY: every call forwards to the system allocator and only counts the sizes it reports.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's layout is forwarded unchanged.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            grow(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        // SAFETY: `p` was allocated by `alloc` with this layout.
        unsafe { System.dealloc(p, layout) };
        HEAP.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, p: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: `p` was allocated by this allocator with `layout`.
        let q = unsafe { System.realloc(p, layout, size) };
        if !q.is_null() {
            grow(size);
            HEAP.fetch_sub(layout.size(), Ordering::Relaxed);
        }
        q
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[test]
fn identifier_counts_do_not_grow_the_build() {
    // Four 39-byte identifiers a million times each: 156 MB of text if each occurrence were
    // written out.
    let mut m = module(1, "src", "alpha", 500);
    m.identifiers = (b'a'..=b'd')
        .map(|c| (char::from(c).to_string().repeat(39), 1_000_000))
        .collect();
    let payload = serde_json::to_vec(
        &serde_json::json!({ "repository_name": "acme/counts", "modules": [m] }),
    )
    .unwrap();
    let share = module_records_resident_bytes(&payload).unwrap();
    let budget = module_index_budget([share]);
    let envelope = module_index_envelope([(payload.len() as u64, share)]);
    let baseline = HEAP.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let records = ModuleRecords::decode(&payload, repo(1)).unwrap();
    let mut builder =
        SnapshotBuilder::for_records(tenant(), Some(budget as usize), &Cancellation::default())
            .unwrap();
    builder
        .add_records(BuildPin::from(&content(1, 1)), records)
        .unwrap();
    let snapshot = builder.finish().unwrap();
    let peak = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
    assert!(
        peak <= budget + envelope,
        "peak {peak} > {}",
        budget + envelope
    );
    let mut meter = WorkMeter::new(ExecutionBudget::default(), Cancellation::default()).unwrap();
    let ranking = snapshot
        .rank_modules(&scope(&[1]), &"a".repeat(39), false, &mut meter)
        .unwrap();
    assert_eq!(
        ranking,
        ModuleRanking::Ranked(vec![ModuleKey {
            repository_id: repo(1),
            directory: "src".into(),
        }])
    );
}
