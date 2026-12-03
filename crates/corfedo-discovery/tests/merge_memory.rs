//! A merge reserves in the overlap pool at least what it allocates: the heap's peak during a
//! merge, on one thread or several, stays within the pool's peak.
mod common;
use common::*;
use corfedo_discovery::{index::DiscoverySnapshot, *};
use corfedo_model::MemoryBudget;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};

/// Counts the bytes allocated by this test binary, which runs one test.
struct Counting;
static LIVE: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicIsize = AtomicIsize::new(0);
#[global_allocator]
static ALLOC: Counting = Counting;

// SAFETY: every call is forwarded to the system allocator with its own arguments.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's layout is passed on unchanged.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            let bytes = layout.size() as isize;
            PEAK.fetch_max(LIVE.fetch_add(bytes, Relaxed) + bytes, Relaxed);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size() as isize, Relaxed);
        // SAFETY: `ptr` was allocated by `System` with `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

fn heap_and_pool_peaks(index: &DiscoverySnapshot, threads: usize) -> (u64, u64) {
    let pool = MemoryBudget::new(64 << 20);
    let overlap = Overlap::new(pool.clone(), 64 << 20);
    let baseline = LIVE.load(Relaxed);
    PEAK.store(baseline, Relaxed);
    let merged = index
        .merge(index.segments(), &overlap, threads)
        .unwrap()
        .unwrap();
    let heap = (PEAK.load(Relaxed) - baseline) as u64;
    drop(merged);
    (heap, pool.usage().peak)
}

#[test]
fn a_merge_allocates_within_its_reservation() {
    // Many inputs of one module each.
    let many = snapshot(
        (1..=128)
            .map(|i| repository(i, "acme/repo", 1, vec![module(i, "src", "alpha", 0)]))
            .collect(),
    );
    // Few inputs with many modules and long lists.
    let wide = snapshot(
        (1..=3)
            .map(|i| {
                let modules = (0..2_000)
                    .map(|m| module(i, &format!("src/m{m:04}"), "alpha", 0))
                    .collect();
                repository(i, "acme/repo", 1, modules)
            })
            .collect(),
    );
    // Many terms over few inputs, which split into many key ranges.
    let terms = snapshot(
        (1..=4)
            .map(|i| {
                let modules = (0..1_500)
                    .map(|m| {
                        let text = format!("alpha{m} beta{} gamma{}", m % 97, m * i % 389);
                        module(i, &format!("src/m{m:04}"), &text, 0)
                    })
                    .collect();
                repository(i, "acme/repo", 1, modules)
            })
            .collect(),
    );
    // Two inputs of many short lists, whose part encoders outweigh their postings.
    let ranges = snapshot(
        (1..=2)
            .map(|i| {
                let modules = (0..4_000)
                    .map(|m| module(i, &format!("src/m{m:04}"), &format!("k{m}"), 0))
                    .collect();
                repository(i, "acme/repo", 1, modules)
            })
            .collect(),
    );
    for index in [many, wide, terms, ranges] {
        for threads in [1, 4, 32] {
            let (heap, pool) = heap_and_pool_peaks(&index, threads);
            assert!(
                heap <= pool,
                "{threads} threads: heap peak {heap} above the reserved {pool}"
            );
        }
    }
}
