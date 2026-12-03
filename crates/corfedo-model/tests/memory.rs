use corfedo_model::{MemoryBudget, MemoryClass::*, MemoryError};
use std::sync::{Arc, Barrier};

#[test]
fn split_shrink_and_shared_owner_preserve_charges_until_last_drop() {
    let budget = MemoryBudget::new(100);
    let mut peak = budget.reserve(100, Loading).unwrap();
    assert_eq!(
        budget.reserve(101, Loading).unwrap_err(),
        MemoryError::Capacity
    );
    assert_eq!(budget.reserve(1, Loading).unwrap_err(), MemoryError::Busy);
    let reader = Arc::new(peak.split(30, Reader).unwrap());
    let old_request = reader.clone();
    let superindex = peak.split(20, Superindex).unwrap();
    assert_eq!(budget.usage().classes, [50, 30, 20, 0, 0]);
    assert_eq!(
        peak.split(51, Modules).unwrap_err(),
        MemoryError::Underestimated
    );
    assert_eq!(peak.shrink(51).unwrap_err(), MemoryError::Underestimated);
    peak.shrink(10).unwrap();
    assert_eq!(budget.usage().used, 60);
    drop((reader, superindex, peak));
    assert_eq!(budget.usage().used, 30);
    drop(old_request);
    assert_eq!(budget.usage().used, 0);
    assert_eq!(budget.usage().peak, 100);
}

#[test]
fn concurrent_reservations_never_exceed_capacity() {
    let budget = MemoryBudget::new(80);
    let barrier = Arc::new(Barrier::new(16));
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..16)
            .map(|_| {
                let budget = budget.clone();
                let barrier = barrier.clone();
                scope.spawn(move || {
                    barrier.wait();
                    let charge = budget.reserve(10, Building);
                    barrier.wait();
                    assert_eq!(budget.usage().used, 80);
                    barrier.wait();
                    charge.is_ok()
                })
            })
            .collect();
        assert_eq!(
            workers
                .into_iter()
                .map(|t| t.join().unwrap())
                .filter(|ok| *ok)
                .count(),
            8
        );
    });
    assert_eq!(budget.usage().used, 0);
    assert_eq!(budget.usage().peak, 80);
}

#[test]
fn queued_admission_is_fifo_and_cancelled_head_releases_next_waiter() {
    use corfedo_model::WorkCancellation;
    use std::time::{Duration, Instant};
    let budget = MemoryBudget::new(10);
    let occupied = budget.reserve(9, Building).unwrap();
    let cancel = WorkCancellation::default();
    let wait_for = |count| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while budget.usage().waiting != count {
            assert!(Instant::now() < deadline, "waiter did not arrive");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    std::thread::scope(|scope| {
        let head = scope.spawn(|| budget.wait_reserve(10, Building, &cancel));
        wait_for(1);
        let tail = scope.spawn(|| budget.wait_reserve(1, Building, &WorkCancellation::default()));
        wait_for(2);
        assert_eq!(budget.reserve(1, Building).unwrap_err(), MemoryError::Busy);
        cancel.cancel();
        assert_eq!(head.join().unwrap().unwrap_err(), MemoryError::Cancelled);
        let admitted = tail.join().unwrap().unwrap();
        assert_eq!(budget.usage().used, 10);
        assert_eq!(budget.usage().waiting, 0);
        drop(admitted);
    });
    drop(occupied);
    assert_eq!(budget.usage().used, 0);
    assert_eq!(budget.usage().peak, 10);
    assert_eq!(
        budget.wait_reserve(1, Building, &cancel).unwrap_err(),
        MemoryError::Cancelled
    );
    assert_eq!(
        budget
            .wait_reserve(11, Building, &WorkCancellation::default())
            .unwrap_err(),
        MemoryError::Capacity
    );
}

#[test]
fn a_grown_charge_is_admitted_like_a_reservation_and_released_whole() {
    let budget = MemoryBudget::new(100);
    let mut retained = budget.reserve(10, Modules).unwrap();
    let other = budget.reserve(50, Loading).unwrap();
    retained.grow(30).unwrap();
    assert_eq!(retained.bytes(), 40);
    assert_eq!(budget.usage().classes, [50, 0, 0, 40, 0]);
    assert_eq!(retained.grow(11).unwrap_err(), MemoryError::Busy);
    assert_eq!(retained.grow(61).unwrap_err(), MemoryError::Capacity);
    assert_eq!(budget.usage().used, 90);
    drop(other);
    retained.grow(60).unwrap();
    assert_eq!(budget.usage().peak, 100);
    retained.shrink(25).unwrap();
    assert_eq!(budget.usage().used, 25);
    drop(retained);
    assert_eq!(budget.usage().used, 0);
}

#[test]
fn an_absorbed_charge_keeps_the_budget_use_and_takes_the_class_of_its_owner() {
    let budget = MemoryBudget::new(100);
    let mut slack = budget.reserve(10, Superindex).unwrap();
    let pending = budget.reserve(30, Loading).unwrap();
    slack.absorb(pending).unwrap();
    let usage = budget.usage();
    assert_eq!((usage.used, slack.bytes()), (40, 40));
    assert_eq!(usage.classes[Superindex as usize], 40);
    assert_eq!(usage.classes[Loading as usize], 0);
    // A charge of another budget is refused and stays charged there.
    let other = MemoryBudget::new(100);
    assert_eq!(
        slack.absorb(other.reserve(5, Loading).unwrap()),
        Err(MemoryError::Unaccounted)
    );
    assert_eq!(other.usage().used, 0);
    drop(slack);
    assert_eq!(budget.usage().used, 0);
}
