use corfedo_runtime::Compute;
use std::{
    sync::{Arc, Barrier},
    time::{Duration, Instant},
};

#[tokio::test]
async fn saturation_deadline_and_cancellation_retain_running_permits() {
    let compute = Compute::new(1, 1).unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let release = Arc::new(Barrier::new(2));
    let held = release.clone();
    let c = compute.clone();
    let first = tokio::spawn(async move {
        let until = Instant::now() + Duration::from_secs(30);
        c.run(until, until, move |cancel| {
            entered_tx.send(()).unwrap();
            held.wait();
            assert!(cancel.is_cancelled());
            Ok(())
        })
        .await
    });
    entered_rx.await.unwrap();
    let c = compute.clone();
    let second = tokio::spawn(async move {
        let now = Instant::now();
        c.run(now, now, |_| Ok(())).await
    });
    assert_eq!(
        second.await.unwrap().unwrap_err().code(),
        tonic::Code::DeadlineExceeded
    );
    first.abort();
    let _ = first.await;
    let now = Instant::now();
    let expired = compute.run(now, now, |_| Ok(())).await.unwrap_err();
    assert_eq!(expired.code(), tonic::Code::DeadlineExceeded);
    let unblock = tokio::task::spawn_blocking(move || release.wait());
    unblock.await.unwrap();
}

#[tokio::test]
async fn admission_rejects_overflow_without_blocking_queue() {
    let compute = Compute::new(1, 0).unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let release = Arc::new(Barrier::new(2));
    let held = release.clone();
    let c = compute.clone();
    let first = tokio::spawn(async move {
        let until = Instant::now() + Duration::from_secs(30);
        c.run(until, until, move |_| {
            entered_tx.send(()).unwrap();
            held.wait();
            Ok(())
        })
        .await
    });
    entered_rx.await.unwrap();
    let until = Instant::now() + Duration::from_secs(30);
    assert_eq!(
        compute
            .run(until, until, |_| Ok(()))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::ResourceExhausted
    );
    tokio::task::spawn_blocking(move || release.wait())
        .await
        .unwrap();
    first.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn lease_clock_tracks_controlled_monotonic_time() {
    let clock = corfedo_runtime::Clock::default();
    let before = clock.now();
    tokio::time::advance(Duration::from_secs(20)).await;
    assert_eq!(
        clock.now().duration_since(before).unwrap(),
        Duration::from_secs(20)
    );
    let d = before.duration_since(std::time::UNIX_EPOCH).unwrap() + Duration::from_secs(10);
    assert!(
        clock
            .remaining(&prost_types::Timestamp {
                seconds: d.as_secs() as i64,
                nanos: d.subsec_nanos() as i32
            })
            .is_err()
    );
}

#[test]
fn atomic_records_reject_crash_corruption_and_failed_destinations() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("record");
    corfedo_runtime::durable::write_record(&path, b"authority").unwrap();
    assert_eq!(
        corfedo_runtime::durable::read_record(&path, 100).unwrap(),
        b"authority"
    );
    let mut data = std::fs::read(&path).unwrap();
    data.pop();
    std::fs::write(&path, data).unwrap();
    assert!(corfedo_runtime::durable::read_record(&path, 100).is_err());
    assert!(corfedo_runtime::durable::write_record(dir.path(), b"record").is_err());
}

#[tokio::test]
async fn timed_run_reports_queue_behind_a_busy_slot_and_compute_time() {
    let compute = Compute::new(1, 1).unwrap();
    let until = Instant::now() + Duration::from_secs(30);
    let c = compute.clone();
    let first = tokio::spawn(async move {
        c.run_timed(until, until, |_| {
            std::thread::sleep(Duration::from_millis(30));
            Ok(())
        })
        .await
    });
    while compute.activity().0 == 0 {
        tokio::task::yield_now().await;
    }
    let ((), queued) = compute.run_timed(until, until, |_| Ok(())).await.unwrap();
    let ((), running) = first.await.unwrap().unwrap();
    assert!(running.compute >= Duration::from_millis(30));
    assert!(queued.queue >= Duration::from_millis(10));
    assert!(queued.compute < Duration::from_millis(10));
}

#[tokio::test]
async fn a_result_produced_after_the_step_deadline_is_returned_until_the_call_deadline() {
    let compute = Compute::new(1, 0).unwrap();
    let call = Instant::now() + Duration::from_secs(30);
    let step = Instant::now() + Duration::from_millis(500);
    let reasons = compute
        .run(call, step, move |cancel| {
            while Instant::now() < step {
                std::thread::yield_now();
            }
            // The cancellation carries the step deadline: a meter with a later one stops at it.
            let mut meter = corfedo_model::WorkMeter::with_deadline(
                corfedo_model::ExecutionBudget::default(),
                cancel,
                call,
            )
            .unwrap();
            assert!(!meter.spend(0));
            Ok(meter.finish().partial_reasons)
        })
        .await
        .unwrap();
    assert_eq!(reasons, [corfedo_model::PartialReason::Deadline]);
}

#[tokio::test]
async fn a_request_queued_past_its_step_deadline_leaves_the_queue() {
    let compute = Compute::new(1, 1).unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let release = Arc::new(Barrier::new(2));
    let held = release.clone();
    let c = compute.clone();
    let first = tokio::spawn(async move {
        let until = Instant::now() + Duration::from_secs(30);
        c.run(until, until, move |_| {
            entered_tx.send(()).unwrap();
            held.wait();
            Ok(())
        })
        .await
    });
    entered_rx.await.unwrap();
    // The slot stays held, so the request is still queued at its step deadline.
    let error = compute
        .run(
            Instant::now() + Duration::from_secs(30),
            Instant::now() + Duration::from_millis(20),
            |_| Ok(()),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), tonic::Code::DeadlineExceeded);
    assert_eq!(error.message(), "compute queue deadline");
    assert_eq!(compute.activity(), (1, 0));
    tokio::task::spawn_blocking(move || release.wait())
        .await
        .unwrap();
    first.await.unwrap().unwrap();
}
