use corfedo_runtime::{MAX_RECONNECT_DELAY, Reconnect};
use std::time::Duration;

fn within(wait: Duration, delay: Duration) -> bool {
    wait <= delay && wait >= delay.mul_f64(0.8)
}

#[test]
fn reconnect_waits_double_to_the_cap_within_the_jitter_range() {
    for _ in 0..200 {
        let mut reconnect = Reconnect::new(Duration::from_secs(1));
        assert!(!reconnect.reset());
        for delay in [1, 2, 4, 5, 5, 5].map(Duration::from_secs) {
            let wait = reconnect.next_wait();
            assert!(within(wait, delay), "{wait:?} for {delay:?}");
        }
        assert!(reconnect.reset());
        assert!(within(reconnect.next_wait(), Duration::from_secs(1)));
    }
    assert_eq!(MAX_RECONNECT_DELAY, Duration::from_secs(5));
}

#[test]
fn jitter_varies_the_waits() {
    let waits: std::collections::HashSet<_> = (0..50)
        .map(|_| Reconnect::new(MAX_RECONNECT_DELAY).next_wait())
        .collect();
    assert!(waits.len() > 1);
}

#[test]
fn retry_interval_longer_than_the_cap_is_kept() {
    let mut reconnect = Reconnect::new(Duration::from_secs(8));
    for _ in 0..3 {
        assert!(within(reconnect.next_wait(), Duration::from_secs(8)));
    }
}
