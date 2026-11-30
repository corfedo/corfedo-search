//! Process configuration, bounded execution and authenticated platform transport.
pub mod certificates;
pub mod compatibility;
pub mod config;
pub mod durable;
pub mod execution;
pub mod identity;
pub mod platform;
pub mod readiness;
pub mod storage;
pub mod tls;
pub use config::*;
pub use execution::*;
pub use platform::*;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessState {
    Running,
    Draining,
    Reregistering,
    Shutdown,
}

/// A monotonic anchor keeps lease expiry independent of later wall-clock adjustments.
#[derive(Clone)]
pub struct Clock {
    wall: SystemTime,
    monotonic: tokio::time::Instant,
}

impl Default for Clock {
    fn default() -> Self {
        Self {
            wall: SystemTime::now(),
            monotonic: tokio::time::Instant::now(),
        }
    }
}

impl Clock {
    pub fn now(&self) -> SystemTime {
        self.wall + self.monotonic.elapsed()
    }

    pub fn remaining(&self, expiry: &prost_types::Timestamp) -> anyhow::Result<Duration> {
        corfedo_model::LeaseExpiry::new(expiry.seconds, expiry.nanos)?;
        (UNIX_EPOCH + Duration::new(expiry.seconds as u64, expiry.nanos as u32))
            .duration_since(self.now())
            .map_err(Into::into)
    }
}

pub fn transient(status: &tonic::Status) -> bool {
    matches!(
        status.code(),
        tonic::Code::Unavailable
            | tonic::Code::DeadlineExceeded
            | tonic::Code::ResourceExhausted
            | tonic::Code::Aborted
    )
}

/// Errors after which a node keeps running and reconnects to Control instead of exiting. A
/// dropped Control connection (a restart, or TLS closed without `close_notify`) ends calls with
/// an h2 error that carries no gRPC status, which tonic reports as `Unknown` or `Internal`; a
/// call cut off by its client timeout reports `Cancelled`. `Unauthenticated` is Control refusing
/// the node's certificate, for example after a revocation: the node stays unready and registers
/// again, so a replaced certificate brings it back without a restart.
pub fn reconnectable(status: &tonic::Status) -> bool {
    transient(status)
        || matches!(
            status.code(),
            tonic::Code::Unknown
                | tonic::Code::Internal
                | tonic::Code::Cancelled
                | tonic::Code::Unauthenticated
        )
}

/// The longest wait between registration attempts after the first ones (unless `retry_ms` is longer).
pub const MAX_RECONNECT_DELAY: Duration = Duration::from_secs(5);

/// Waits between registration attempts with Control: the delay starts at the configured retry
/// interval and doubles up to [`MAX_RECONNECT_DELAY`]. Each wait is its delay shortened by a random
/// share of up to 20 %, so nodes that lost Control together do not register in the same instant.
pub struct Reconnect {
    retry: Duration,
    delay: Duration,
}

impl Reconnect {
    pub fn new(retry: Duration) -> Self {
        Self {
            retry,
            delay: retry,
        }
    }

    /// The next wait; later waits are longer until the cap.
    pub fn next_wait(&mut self) -> Duration {
        let delay = self.delay;
        self.delay = (delay * 2).min(MAX_RECONNECT_DELAY.max(self.retry));
        jittered(
            delay,
            uuid::Uuid::new_v4().as_u128() as f64 / u128::MAX as f64,
        )
    }

    /// Whether a wait was taken since the last reset; the delay starts over at the retry interval.
    pub fn reset(&mut self) -> bool {
        std::mem::replace(&mut self.delay, self.retry) != self.retry
    }
}

fn jittered(delay: Duration, unit: f64) -> Duration {
    delay.mul_f64(1.0 - 0.2 * unit.clamp(0.0, 1.0))
}
