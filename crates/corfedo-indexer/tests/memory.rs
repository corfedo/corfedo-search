mod support;
use corfedo_indexer::*;
use corfedo_model::{MemoryBudget, MemoryClass, MemoryError};
use std::{sync::mpsc, time::Duration};
use support::*;

#[test]
fn budgeted_build_is_identical_and_output_retains_only_publication_charge() {
    let src = tempfile::tempdir().unwrap();
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    write(src.path(), "src/main.rs", "pub fn main() {}\n");
    let plain = build(
        src.path(),
        &options(a.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    let budget = MemoryBudget::new(256 << 20);
    let managed = build_with_memory(
        src.path(),
        &options(b.path()),
        &Cancellation::default(),
        |_| {},
        &budget,
    )
    .unwrap();
    assert_eq!(plain.manifest, managed.manifest);
    assert_eq!(plain.manifest_reference, managed.manifest_reference);
    for ((ar, ap), (br, bp)) in plain.artifacts.iter().zip(&managed.artifacts) {
        assert_eq!(ar, br);
        assert_eq!(std::fs::read(ap).unwrap(), std::fs::read(bp).unwrap());
    }
    let peak = managed.memory_estimate.as_ref().unwrap().peak_bytes;
    assert_eq!(budget.usage().peak, peak);
    assert_eq!(budget.usage().used, managed.memory_charge_bytes());
    assert!(budget.usage().used < peak);
    drop(managed);
    assert_eq!(budget.usage().used, 0);
}

#[test]
fn impossible_build_fails_before_reading_source_or_writing_artifacts() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    write(src.path(), "main.rs", "fn main() {}\n");
    let budget = MemoryBudget::new(INVENTORY_MEMORY_BYTES);
    let error = build_with_memory(
        src.path(),
        &options(dest.path()),
        &Cancellation::default(),
        |p| {
            assert_eq!(p.files_read, 0);
            assert_ne!(p.phase, BuildPhase::Extract);
        },
        &budget,
    )
    .unwrap_err();
    assert_eq!(
        error.downcast_ref::<MemoryError>(),
        Some(&MemoryError::Capacity)
    );
    assert_eq!(std::fs::read_dir(dest.path()).unwrap().count(), 0);
    assert_eq!(budget.usage().used, 0);
}

#[test]
fn cancelled_wait_does_not_extract_and_keeps_other_owners_charged() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    write(src.path(), "main.rs", "fn main() {}\n");
    let budget = MemoryBudget::new(256 << 20);
    let occupied = budget
        .reserve((256 << 20) - INVENTORY_MEMORY_BYTES, MemoryClass::Building)
        .unwrap();
    let cancel = Cancellation::default();
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            build_with_memory(
                src.path(),
                &options(dest.path()),
                &cancel,
                |p| {
                    assert_ne!(p.phase, BuildPhase::Extract);
                    if p.phase == BuildPhase::WaitingMemory {
                        tx.send(()).unwrap();
                    }
                },
                &budget,
            )
        });
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        cancel.cancel();
        assert_eq!(
            worker
                .join()
                .unwrap()
                .unwrap_err()
                .downcast_ref::<MemoryError>(),
            Some(&MemoryError::Cancelled)
        );
    });
    assert_eq!(budget.usage().used, occupied.bytes());
    assert_eq!(std::fs::read_dir(dest.path()).unwrap().count(), 0);
    drop(occupied);
    assert_eq!(budget.usage().used, 0);
}

#[test]
fn concurrent_small_builds_hold_charges_through_cancelled_blocking_work() {
    let src = tempfile::tempdir().unwrap();
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    write(src.path(), "main.rs", "fn main() {}\n");
    let budget = MemoryBudget::new(256 << 20);
    let cancel = Cancellation::default();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let budget_ref = &budget;
        let cancel_ref = &cancel;
        let src_ref = src.path();
        let a_ref = a.path();
        let first = scope.spawn(move || {
            build_with_memory(
                src_ref,
                &options(a_ref),
                cancel_ref,
                |p| {
                    if p.phase == BuildPhase::Extract && p.files_read == 0 {
                        entered_tx.send(p.memory_estimate_bytes).unwrap();
                        release_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                    }
                },
                budget_ref,
            )
        });
        let peak = entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let second = build_with_memory(
            src.path(),
            &options(b.path()),
            &Cancellation::default(),
            |_| {},
            &budget,
        )
        .unwrap();
        assert!(budget.usage().peak >= peak + second.memory_estimate.as_ref().unwrap().peak_bytes);
        cancel.cancel();
        assert_eq!(budget.usage().used, peak + second.memory_charge_bytes());
        release_tx.send(()).unwrap();
        assert!(first.join().unwrap().is_err());
        assert_eq!(budget.usage().used, second.memory_charge_bytes());
        drop(second);
    });
    assert_eq!(budget.usage().used, 0);
}
