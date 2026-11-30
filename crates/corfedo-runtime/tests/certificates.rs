use corfedo_runtime::certificates::days_between;
use std::time::{Duration, UNIX_EPOCH};

#[test]
fn days_round_toward_negative_infinity() {
    let now = UNIX_EPOCH + Duration::from_secs(10 * 86_400);
    assert_eq!(days_between(now, now + Duration::from_secs(86_399)), 0);
    assert_eq!(days_between(now, now + Duration::from_secs(86_400)), 1);
    assert_eq!(days_between(now, now - Duration::from_secs(1)), -1);
}
