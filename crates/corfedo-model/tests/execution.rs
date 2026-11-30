use corfedo_model::*;
use std::time::{Duration, Instant};
#[test]
fn reservations_deadlines_and_cancellation_are_distinct() {
    let budget = ExecutionBudget {
        deadline_ms: 1000,
        max_work_units: 10,
    };
    let cancel = WorkCancellation::default();
    let mut m = WorkMeter::new(budget, cancel.clone()).unwrap();
    assert!(m.spend(8));
    assert!(!m.spend(3));
    assert_eq!(m.summary().work_units, 8);
    assert_eq!(m.summary().partial_reasons, vec![PartialReason::WorkLimit]);
    cancel.cancel();
    assert!(!m.spend(0));
    assert!(
        m.summary()
            .partial_reasons
            .contains(&PartialReason::Cancelled)
    );
    let mut m = WorkMeter::with_deadline(
        budget,
        WorkCancellation::default(),
        Instant::now() - Duration::from_secs(1),
    )
    .unwrap();
    assert!(!m.spend(0));
    assert_eq!(m.summary().partial_reasons, vec![PartialReason::Deadline]);
}

#[test]
fn deadline_is_detected_within_bounded_unmetered_work() {
    let budget = ExecutionBudget {
        deadline_ms: 60_000,
        max_work_units: u64::MAX >> 34,
    };
    let meter = |ms| {
        WorkMeter::with_deadline(
            budget,
            WorkCancellation::default(),
            Instant::now() + Duration::from_millis(ms),
        )
        .unwrap()
    };
    let pause = || std::thread::sleep(Duration::from_millis(30));
    // Small reservations: at most 63 calls succeed after expiry.
    let mut m = meter(10);
    assert!(m.spend(1));
    pause();
    let late = (0..1000).take_while(|_| m.spend(1)).count();
    assert!(late < 64, "{late} calls succeeded after the deadline");
    assert_eq!(m.summary().partial_reasons, vec![PartialReason::Deadline]);
    assert!(!m.spend(0), "expiry is permanent");
    // A large reservation reads the clock before its operation.
    let mut m = meter(10);
    assert!(m.spend(1));
    pause();
    assert!(!m.spend(1024));
    // The call after a large reservation reads the clock after its operation.
    let mut m = meter(10);
    assert!(m.spend(1));
    assert!(m.spend(4096));
    pause();
    assert!(!m.spend(0));
    // Units accumulate across small reservations.
    let mut m = meter(10);
    assert!(m.spend(1));
    for _ in 0..4 {
        assert!(m.spend(300));
    }
    pause();
    assert!(!m.spend(0));
}

#[test]
fn bounded_canonical_cursor_encoding() {
    for position in [
        CursorPosition::Symbols(u32::MAX),
        CursorPosition::Tree {
            directory: true,
            path: "a/界|b".into(),
        },
    ] {
        let value = ReadCursor {
            intent: [1; 32],
            scope: [2; 32],
            snapshot: [3; 32],
            position,
        };
        let bytes = encode_cursor(&value).unwrap();
        assert_eq!(decode_cursor(&bytes).unwrap(), value);
        for end in 0..bytes.len() {
            assert_eq!(
                decode_cursor(&bytes[..end]),
                Err(ContinuationError::Invalid)
            );
        }
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert_eq!(decode_cursor(&trailing), Err(ContinuationError::Invalid));
        for (offset, byte) in [(0, 0), (0, 2), (1, 0), (1, 4)] {
            let mut corrupt = bytes.clone();
            corrupt[offset] = byte;
            assert_eq!(decode_cursor(&corrupt), Err(ContinuationError::Invalid));
        }
    }
    let mut value = ReadCursor {
        intent: [0; 32],
        scope: [0; 32],
        snapshot: [0; 32],
        position: CursorPosition::Tree {
            directory: false,
            path: "x".into(),
        },
    };
    let mut bytes = encode_cursor(&value).unwrap();
    *bytes.last_mut().unwrap() = 255;
    assert_eq!(decode_cursor(&bytes), Err(ContinuationError::Invalid));
    value.position = CursorPosition::Tree {
        directory: false,
        path: "x".repeat(MAX_CURSOR_BYTES),
    };
    assert!(encode_cursor(&value).is_err());
    assert!(decode_cursor(&vec![0; MAX_CURSOR_BYTES + 1]).is_err());
}

#[test]
fn digest_domains_have_stable_binary_golden_values() {
    for (domain, expected) in [
        (
            "scope-v1",
            [
                187, 109, 66, 215, 240, 249, 62, 9, 25, 103, 172, 106, 190, 167, 237, 107, 102, 38,
                95, 21, 173, 38, 145, 113, 207, 166, 225, 45, 188, 195, 46, 1,
            ],
        ),
        (
            "builds-v1",
            [
                52, 160, 12, 67, 79, 51, 133, 254, 244, 22, 133, 61, 197, 174, 181, 48, 47, 128,
                215, 20, 62, 228, 129, 7, 77, 73, 170, 9, 1, 236, 154, 140,
            ],
        ),
        (
            "symbols-intent-v1",
            [
                217, 182, 242, 10, 135, 251, 240, 56, 181, 242, 118, 32, 27, 230, 204, 139, 28,
                223, 60, 198, 62, 236, 37, 233, 174, 167, 46, 211, 43, 180, 167, 155,
            ],
        ),
        (
            "tree-intent-v1",
            [
                210, 4, 75, 21, 168, 219, 126, 153, 204, 96, 231, 92, 127, 228, 204, 63, 248, 28,
                76, 77, 137, 197, 181, 2, 23, 120, 2, 41, 147, 60, 34, 153,
            ],
        ),
    ] {
        assert_eq!(
            digest(domain, |w| {
                w.string("界|");
                w.u64(u64::MAX);
            }),
            expected
        );
    }
}

#[test]
fn forked_meters_share_the_remaining_units_and_join_their_summaries() {
    let budget = ExecutionBudget {
        deadline_ms: 1000,
        max_work_units: 100_000,
    };
    let mut parent = WorkMeter::new(budget, WorkCancellation::default()).unwrap();
    assert!(parent.spend(1_000));
    let mut forks = parent.fork(2);
    // A worker joining later forks from a running fork and shares the same units.
    let late = forks[1].fork(1);
    forks.extend(late);
    let mut spent = 0;
    for step in 0..60_000 {
        let i = step % 3;
        if forks[i].spend(1 + i as u64) {
            spent += 1 + i as u64;
        }
    }
    assert!(spent <= 99_000);
    // Unspent drawn chunks stop the shared limit at most one chunk per fork early.
    assert!(spent > 99_000 - 3 * 4_096);
    assert!(forks.iter().any(|f| {
        f.summary()
            .partial_reasons
            .contains(&PartialReason::WorkLimit)
    }));
    let large = forks[0].spend(99_000);
    assert!(!large);
    parent.join(forks);
    assert_eq!(parent.summary().work_units, 1_000 + spent);
    assert_eq!(
        parent.summary().partial_reasons,
        vec![PartialReason::WorkLimit]
    );

    let cancel = WorkCancellation::default();
    let parent = WorkMeter::new(budget, cancel.clone()).unwrap();
    let mut forks = parent.fork(2);
    assert!(forks[1].spend(10));
    cancel.cancel();
    assert!(!forks[0].spend(0) && !forks[1].spend(0));
}

#[test]
fn held_units_are_kept_from_spending_and_forks_until_released() {
    let budget = ExecutionBudget {
        deadline_ms: 1000,
        max_work_units: 10_000,
    };
    let mut m = WorkMeter::new(budget, WorkCancellation::default()).unwrap();
    assert!(m.spend(1_000));
    assert!(m.hold(4_000));
    assert_eq!(m.remaining(), 5_000);
    let mut forks = m.fork(2);
    let spent: u64 = forks
        .iter_mut()
        .map(|f| (0..10_000).take_while(|_| f.spend(1)).count() as u64)
        .sum();
    assert_eq!(spent, 5_000);
    m.join(forks);
    assert!(!m.spend(1));
    assert_eq!(m.summary().partial_reasons, vec![PartialReason::WorkLimit]);
    m.release(4_000);
    assert!(m.spend(4_000));
    assert_eq!(m.summary().work_units, 10_000);

    let mut m = WorkMeter::new(budget, WorkCancellation::default()).unwrap();
    assert!(!m.hold(10_001));
    assert_eq!(m.summary().partial_reasons, vec![PartialReason::WorkLimit]);
    assert!(m.spend(10_000));
}

#[test]
fn units_released_to_complete_a_result_are_spent_after_the_deadline() {
    let budget = ExecutionBudget {
        deadline_ms: 1000,
        max_work_units: 10_000,
    };
    let mut m =
        WorkMeter::with_deadline(budget, WorkCancellation::default(), Instant::now()).unwrap();
    assert!(m.hold(3_000));
    assert!(!m.spend(1));
    m.release_to_complete(3_000);
    // Only the released units.
    assert!(!m.spend(3_001));
    assert!(m.spend(2_000) && m.spend(1_000));
    assert!(!m.spend(1));
    assert_eq!(m.summary().work_units, 3_000);
    assert_eq!(m.summary().partial_reasons, vec![PartialReason::Deadline]);

    // Cancellation stops the completion.
    let cancel = WorkCancellation::default();
    let mut m = WorkMeter::with_deadline(budget, cancel.clone(), Instant::now()).unwrap();
    assert!(m.hold(500));
    m.release_to_complete(500);
    assert!(m.spend(100));
    cancel.cancel();
    assert!(!m.spend(100));
    assert_eq!(m.summary().work_units, 100);
    assert_eq!(
        m.summary().partial_reasons,
        vec![PartialReason::Deadline, PartialReason::Cancelled]
    );
}

#[test]
fn refunded_units_leave_the_total_and_can_be_spent_again() {
    let budget = ExecutionBudget {
        deadline_ms: 1000,
        max_work_units: 10_000,
    };
    let mut m = WorkMeter::new(budget, WorkCancellation::default()).unwrap();
    assert!(m.spend(6_000));
    m.refund(5_000);
    assert_eq!(m.summary().work_units, 1_000);
    assert_eq!(m.remaining(), 9_000);
    // The limit applies to net units: 1,000 + 9,000 fills it exactly.
    assert!(m.spend(9_000));
    assert!(!m.spend(1));
    assert_eq!(m.summary().work_units, 10_000);
    assert_eq!(m.summary().partial_reasons, vec![PartialReason::WorkLimit]);
    m.refund(2_000);
    assert!(m.spend(2_000));
    assert!(!m.spend(1));
    assert_eq!(m.summary().work_units, 10_000);
    // A refund never takes the total below zero.
    let mut m = WorkMeter::new(budget, WorkCancellation::default()).unwrap();
    assert!(m.spend(10));
    m.refund(10);
    assert_eq!(m.summary().work_units, 0);
    assert!(m.spend(10_000));
}

#[test]
fn a_fork_refund_returns_units_to_the_shared_pool_and_the_join_reports_net_units() {
    let budget = ExecutionBudget {
        deadline_ms: 1000,
        max_work_units: 100_000,
    };
    let mut parent = WorkMeter::new(budget, WorkCancellation::default()).unwrap();
    assert!(parent.spend(1_000));
    let mut forks = parent.fork(2);
    assert!(forks[0].spend(70_000));
    assert_eq!(forks[1].remaining(), 29_000);
    forks[0].refund(60_000);
    assert_eq!(forks[0].summary().work_units, 10_000);
    // The fork keeps one chunk of the refund and returns the rest to the pool.
    assert_eq!(forks[0].remaining(), 89_000);
    assert_eq!(forks[1].remaining(), 89_000 - 4_096);
    assert!(forks[1].spend(84_904));
    assert!(!forks[1].spend(1));
    assert!(forks[0].spend(4_096));
    assert!(!forks[0].spend(1));
    parent.join(forks);
    assert_eq!(parent.summary().work_units, 100_000);
    assert_eq!(
        parent.summary().partial_reasons,
        vec![PartialReason::WorkLimit]
    );
    parent.refund(500);
    assert_eq!(parent.summary().work_units, 99_500);
    assert!(parent.spend(500));
    assert!(!parent.spend(1));
}

#[test]
fn a_refund_on_a_fork_of_a_fork_is_joined_into_the_original_meter() {
    let budget = ExecutionBudget {
        deadline_ms: 1000,
        max_work_units: 100_000,
    };
    let mut parent = WorkMeter::new(budget, WorkCancellation::default()).unwrap();
    assert!(parent.spend(1_000));
    let forks = parent.fork(1);
    let mut late = forks[0].fork(1);
    assert!(late[0].spend(50_000));
    late[0].refund(40_000);
    assert_eq!(late[0].summary().work_units, 10_000);
    // 40,000 unspent: the late fork keeps one chunk and returns 35,904 to the shared pool.
    assert_eq!(forks[0].remaining(), 49_000 + 35_904);
    assert_eq!(late[0].remaining(), 4_096 + 49_000 + 35_904);
    parent.join(forks);
    parent.join(late);
    assert_eq!(parent.summary().work_units, 11_000);
    assert_eq!(parent.remaining(), 89_000);
    assert!(parent.spend(89_000));
    assert!(!parent.spend(1));
}

#[test]
fn a_fork_refund_returns_only_refunded_units_to_the_pool() {
    let budget = ExecutionBudget {
        deadline_ms: 1000,
        max_work_units: 100_000,
    };
    let parent = WorkMeter::new(budget, WorkCancellation::default()).unwrap();
    let mut forks = parent.fork(2);
    assert!(forks[0].spend(1));
    assert!(forks[0].hold(10_000));
    let shared = forks[1].remaining();
    assert_eq!(shared, 100_000 - 10_001);
    forks[0].release(10_000);
    assert!(forks[0].spend(100));
    forks[0].refund(100);
    // Of 10,000 unspent units only the 100 refunded go back; released units stay.
    assert_eq!(forks[1].remaining(), shared + 100);
    assert_eq!(forks[0].remaining(), 9_900 + shared + 100);
    // With units held, a refund leaves the held units with the fork.
    assert!(forks[0].hold(9_000));
    assert!(forks[0].spend(899));
    forks[0].refund(899);
    assert_eq!(forks[1].remaining(), shared + 100);
    forks[0].release(9_000);
    assert!(forks[0].spend(9_899));
    assert_eq!(forks[0].summary().work_units, 9_900);
}
