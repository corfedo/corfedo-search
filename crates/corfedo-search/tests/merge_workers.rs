//! A merge's extra workers run only with compute permits and give them back while queries wait;
//! the calling thread finishes every pass, so the merged segment never depends on them.
mod common;
use common::*;
use corfedo_search::superindex::{Overlap, Superindex, Workers};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

/// Permits that count how many were granted and how many are held.
#[derive(Default)]
struct Permits {
    grant: AtomicBool,
    granted: AtomicUsize,
    held: AtomicUsize,
}

struct Permit(Arc<Permits>);
impl Drop for Permit {
    fn drop(&mut self) {
        self.0.held.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Permits {
    fn workers(self: &Arc<Self>, threads: usize, queued: Arc<AtomicBool>) -> Workers {
        let permits = self.clone();
        Workers::with_permits(
            threads,
            Box::new(move || {
                permits.grant.load(Ordering::Acquire).then(|| {
                    permits.granted.fetch_add(1, Ordering::AcqRel);
                    permits.held.fetch_add(1, Ordering::AcqRel);
                    Box::new(Permit(permits.clone())) as Box<dyn Send>
                })
            }),
            Box::new(move || queued.load(Ordering::Acquire)),
        )
    }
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

    // Without a free permit the calling thread merges alone.
    let permits = Arc::new(Permits::default());
    assert_eq!(merge(permits.workers(4, queued.clone())), expected);
    assert_eq!(permits.granted.load(Ordering::Acquire), 0);

    // With free permits extra workers join each pass and return their permits.
    permits.grant.store(true, Ordering::Release);
    assert_eq!(merge(permits.workers(4, queued.clone())), expected);
    let granted = permits.granted.load(Ordering::Acquire);
    assert!(granted >= 3, "{granted}");
    assert_eq!(permits.held.load(Ordering::Acquire), 0);

    // While queries wait, the extra workers give their permits back before taking a range.
    queued.store(true, Ordering::Release);
    assert_eq!(merge(permits.workers(4, queued)), expected);
    assert!(permits.granted.load(Ordering::Acquire) > granted);
    assert_eq!(permits.held.load(Ordering::Acquire), 0);
}
