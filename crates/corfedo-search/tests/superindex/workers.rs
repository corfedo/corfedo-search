//! A merge's extra workers run only with compute permits and give them back while queries wait;
//! the calling thread finishes every pass, so the merged segment never depends on them.
use crate::common::*;
use corfedo_search::superindex::{Overlap, Superindex, Workers};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

/// Workers with permits of `permits`, which count each time a worker consults `queued`.
fn workers(
    permits: &Arc<Permits>,
    threads: usize,
    queued: &Arc<AtomicBool>,
    consulted: &Arc<AtomicUsize>,
) -> Workers {
    let (queued, consulted) = (queued.clone(), consulted.clone());
    Workers::with_permits(
        threads,
        permits.source(),
        Box::new(move || {
            consulted.fetch_add(1, Ordering::AcqRel);
            queued.load(Ordering::Acquire)
        }),
    )
}

fn index() -> Superindex {
    let mut seed = Seed(0x0d4);
    let mut index = Superindex::default();
    for r in 0..48u64 {
        let text: String = (0..2000)
            .map(|_| b"abcdefghijklmnop_ XYZ\n"[seed.next(22)] as char)
            .collect();
        let f = fixture(
            identity(r + 1, u128::from(r)),
            0,
            1,
            vec![
                file("src/a.rs", &text),
                file("b.rs", &format!("only{r:03}")),
            ],
        );
        index
            .insert(
                f.reference.id(),
                corfedo_search::superindex::Segment::single(f.reader),
            )
            .unwrap();
    }
    index
}

#[test]
fn extra_workers_need_permits_and_return_them_while_queries_wait() {
    let index = index();
    let merge = |workers: Workers| {
        index
            .merge(index.segments(), u64::MAX, &Overlap::unlimited(), workers)
            .unwrap()
            .unwrap()
            .segment()
            .clone()
    };
    let expected = merge(Workers::from(1));
    let queued = Arc::new(AtomicBool::new(false));
    let consulted = Arc::new(AtomicUsize::new(0));
    let permits = Arc::new(Permits::default());

    // Without a free permit the calling thread merges alone.
    permits.deny.store(true, Ordering::Release);
    assert_eq!(merge(workers(&permits, 4, &queued, &consulted)), expected);
    assert_eq!(permits.granted.load(Ordering::Acquire), 0);

    // With free permits extra workers join each pass and return their permits.
    permits.deny.store(false, Ordering::Release);
    assert_eq!(merge(workers(&permits, 4, &queued, &consulted)), expected);
    let granted = permits.granted.load(Ordering::Acquire);
    assert!(granted >= 3, "{granted}");
    assert_eq!(permits.held.load(Ordering::Acquire), 0);

    // While queries wait, each extra worker checks the queue before it takes a range and
    // returns its permit instead.
    queued.store(true, Ordering::Release);
    consulted.store(0, Ordering::Release);
    assert_eq!(merge(workers(&permits, 4, &queued, &consulted)), expected);
    let joined = permits.granted.load(Ordering::Acquire) - granted;
    assert!(joined > 0);
    assert_eq!(consulted.load(Ordering::Acquire), joined);
    assert_eq!(permits.held.load(Ordering::Acquire), 0);
}

#[test]
fn a_stopped_merge_ends_without_a_segment_and_holds_nothing() {
    let index = index();
    let pool = corfedo_model::MemoryBudget::new(1 << 30);
    let overlap = Overlap::new(pool.clone(), u64::MAX);
    let error = index
        .merge(
            index.segments(),
            u64::MAX,
            &overlap,
            Workers::from(2).until(|| true),
        )
        .unwrap_err();
    assert_eq!(error, corfedo_search::superindex::CompactionError::Stopped);
    assert!(!error.refused());
    assert_eq!(pool.usage().used, 0);
    // A merge that stops after its first measured family ends the same way.
    let calls = Arc::new(AtomicUsize::new(0));
    let stop = {
        let calls = calls.clone();
        move || calls.fetch_add(1, Ordering::AcqRel) > 0
    };
    let error = index
        .merge(
            index.segments(),
            u64::MAX,
            &overlap,
            Workers::from(1).until(stop),
        )
        .unwrap_err();
    assert_eq!(error, corfedo_search::superindex::CompactionError::Stopped);
    assert_eq!(pool.usage().used, 0);
}
