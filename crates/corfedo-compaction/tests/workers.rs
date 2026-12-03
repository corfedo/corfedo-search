use corfedo_compaction::{CompactionError, Workers, run};
use corfedo_model::MemoryError;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

#[test]
fn workers_stop_once_their_condition_holds() {
    let flag = Arc::new(AtomicBool::new(false));
    let workers = Workers::from(2).until({
        let flag = flag.clone();
        move || flag.load(Ordering::Relaxed)
    });
    assert!(!workers.stopped());
    flag.store(true, Ordering::Relaxed);
    assert!(workers.stopped());
    flag.store(false, Ordering::Relaxed);
    assert!(workers.stopped(), "a seen stop holds");
    assert!(!Workers::from(2).stopped());
}

#[test]
fn a_stopped_or_busy_compaction_is_not_refused() {
    assert!(!CompactionError::Stopped.refused());
    assert!(!CompactionError::Memory(MemoryError::Busy).refused());
    assert!(CompactionError::OverCap.refused());
    assert!(CompactionError::Memory(MemoryError::Capacity).refused());
}

#[test]
fn run_takes_every_unit_on_the_calling_thread_and_the_permitted_workers() {
    let units = Mutex::new(0..1000u32);
    let done = AtomicUsize::new(0);
    let permits = Arc::new(AtomicUsize::new(1));
    let workers = Workers::with_permits(
        4,
        Box::new({
            let permits = permits.clone();
            move || {
                permits
                    .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
                    .ok()
                    .map(|_| Box::new(()) as Box<dyn Send>)
            }
        }),
        Box::new(|| false),
    );
    let mut scratch = vec![0u32; workers.threads()];
    run(&mut scratch, &workers, |taken, yields| {
        while !yields()
            && let Some(_) = units.lock().unwrap().next()
        {
            *taken += 1;
            done.fetch_add(1, Ordering::Relaxed);
        }
    });
    assert_eq!(done.load(Ordering::Relaxed), 1000);
    assert_eq!(scratch.iter().sum::<u32>(), 1000);
    // One permit: the calling thread and one extra worker, the other scratch unused.
    assert_eq!(scratch[2..], [0, 0]);
}
