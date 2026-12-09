//! YAML inputs built to exhaust a reader fail like any unparsable file, quickly and within bounded memory. This test
//! binary counts its heap, so it holds a single test.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use corfedo_deps::{DepRegistry, FileOutcome, Isolated};

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

struct Counting;

// SAFETY: every method forwards to `System` with the caller's arguments unchanged and only updates counters, so
// `System`'s guarantees hold for the returned pointers.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract for `layout`.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            PEAK.fetch_max(
                CURRENT.fetch_add(layout.size(), Relaxed) + layout.size(),
                Relaxed,
            );
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` was returned by this allocator (that is, `System`) for `layout`.
        unsafe { System.dealloc(ptr, layout) };
        CURRENT.fetch_sub(layout.size(), Relaxed);
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const MIB: usize = 1 << 20;

/// Extracts one file and returns its failure, the time it took and the heap it grew by at most.
fn refused(
    path: &str,
    content: &str,
) -> (Option<(FileOutcome, Option<&'static str>)>, Duration, usize) {
    let registry = DepRegistry::new();
    let base = CURRENT.load(Relaxed);
    PEAK.store(base, Relaxed);
    let started = Instant::now();
    let result = registry
        .extract_file(path, content, &Isolated)
        .unwrap()
        .result;
    let elapsed = started.elapsed();
    let grown = PEAK.load(Relaxed) - base;
    (result.err().map(|f| (f.outcome, f.code)), elapsed, grown)
}

#[test]
fn abusive_yaml_is_refused_quickly_within_bounded_memory() {
    let syntax = Some((FileOutcome::Malformed, Some("syntax")));

    // 100,000 nested flow sequences.
    let deep = format!(
        "packages: {{}}\nx: {}{}\n",
        "[".repeat(100_000),
        "]".repeat(100_000)
    );
    let (failure, elapsed, grown) = refused("Pulumi.yaml", &deep);
    assert_eq!(failure, syntax);
    assert!(
        elapsed < Duration::from_secs(5) && grown < 16 * MIB,
        "{elapsed:?}, {grown} bytes"
    );

    // A 100,000-item sequence aliased 1,000 times: 100 million nodes once expanded.
    let wide = format!(
        "a: &a [{}]\nb: [{}]\n",
        vec!["x"; 100_000].join(","),
        vec!["*a"; 1000].join(",")
    );
    let (failure, elapsed, grown) = refused("pubspec.yaml", &wide);
    assert_eq!(failure, syntax);
    assert!(
        elapsed < Duration::from_secs(30) && grown < 512 * MIB,
        "{elapsed:?}, {grown} bytes"
    );

    // A file of the maximum size made of mappings of null to null, `[:,:,…]`: over twelve million nodes.
    let dense = format!(
        "[{}]",
        ":,".repeat(corfedo_deps::MAX_DEPENDENCY_FILE_BYTES / 2 - 1)
    );
    let (failure, elapsed, grown) = refused("pubspec.yaml", &dense);
    assert_eq!(failure, syntax);
    assert!(
        elapsed < Duration::from_secs(30) && grown < 384 * MIB,
        "{elapsed:?}, {grown} bytes"
    );

    // A pnpm lockfile of the maximum size made of document markers stops at the third document.
    let markers = "---\n".repeat(corfedo_deps::MAX_DEPENDENCY_FILE_BYTES / 4 - 1);
    let (failure, elapsed, grown) = refused("pnpm-lock.yaml", &markers);
    assert_eq!(failure, Some((FileOutcome::Malformed, Some("structure"))));
    assert!(
        elapsed < Duration::from_secs(5) && grown < 16 * MIB,
        "{elapsed:?}, {grown} bytes"
    );
}
