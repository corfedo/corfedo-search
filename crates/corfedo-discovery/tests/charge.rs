//! A snapshot's memory charge covers the heap it frees. The test counts allocations with a
//! global allocator, so it is the only test in its binary.
mod common;
use common::*;
use corfedo_discovery::*;
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering},
};

static HEAP: AtomicUsize = AtomicUsize::new(0);
struct Counting;
// SAFETY: every call forwards to the system allocator and only counts the sizes it reports.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's layout is forwarded unchanged.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            HEAP.fetch_add(layout.size(), Ordering::Relaxed);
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
            HEAP.fetch_add(size, Ordering::Relaxed);
            HEAP.fetch_sub(layout.size(), Ordering::Relaxed);
        }
        q
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[test]
fn the_charge_covers_the_heap_a_dropped_snapshot_frees() {
    let repositories = (1..=300)
        .map(|id| {
            let name = format!("organization-{}/repository-{id}", id % 7);
            let modules = (0..id % 4)
                .map(|m| module(id, &format!("src/module-{m}"), "term", 500))
                .collect();
            repository(id, &name, u128::from(id), modules)
        })
        .collect();
    let snapshot = build(repositories, None, &Cancellation::default()).unwrap();
    let charge = snapshot.memory_charge_bytes();
    let held = HEAP.load(Ordering::Relaxed);
    drop(snapshot);
    let freed = held - HEAP.load(Ordering::Relaxed);
    assert!(charge >= freed as u64, "charge {charge} < freed {freed}");
}
