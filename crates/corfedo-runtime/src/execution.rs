use corfedo_model::WorkCancellation;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
use tonic::Status;

/// Time a request spent on a compute slot.
#[derive(Clone, Copy, Debug, Default)]
pub struct ComputeTiming {
    /// Admission wait plus blocking-thread start.
    pub queue: Duration,
    /// Run time of the compute closure.
    pub compute: Duration,
}

impl ComputeTiming {
    /// Writes both durations, in microseconds, into a response's execution summary.
    pub fn record(&self, summary: &mut corfedo_protocol::engine::ExecutionSummary) {
        summary.queue_us = self.queue.as_micros() as u64;
        summary.compute_us = self.compute.as_micros() as u64;
    }
}

/// Both waiting requests and running blocking closures consume bounded admission permits.
#[derive(Clone)]
pub struct Compute {
    slots: Arc<Semaphore>,
    admission: Arc<Semaphore>,
    active: Arc<AtomicUsize>,
    idle: Arc<tokio::sync::Notify>,
    capacity: usize,
}

struct CancelOnDrop(WorkCancellation);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl Compute {
    pub fn new(slots: usize, queued: usize) -> anyhow::Result<Self> {
        anyhow::ensure!(
            (1..=256).contains(&slots) && queued <= 4096,
            "compute capacity"
        );
        Ok(Self {
            slots: Arc::new(Semaphore::new(slots)),
            admission: Arc::new(Semaphore::new(slots + queued)),
            active: Arc::default(),
            idle: Arc::default(),
            capacity: slots + queued,
        })
    }

    /// Runs `f` on a compute slot. The wait for a slot ends at the `step` deadline, and `f`
    /// receives a cancellation carrying it, so its work meters stop there. A result `f` returns
    /// after `step` is still returned until the `call` deadline. A `step` after `call` counts as
    /// `call`.
    pub async fn run<T: Send + 'static>(
        &self,
        call: Instant,
        step: Instant,
        f: impl FnOnce(WorkCancellation) -> Result<T, Status> + Send + 'static,
    ) -> Result<T, Status> {
        self.run_timed(call, step, f).await.map(|(value, _)| value)
    }

    /// Runs `f` like [`Self::run`] and also returns how long the request queued and computed.
    pub async fn run_timed<T: Send + 'static>(
        &self,
        call: Instant,
        step: Instant,
        f: impl FnOnce(WorkCancellation) -> Result<T, Status> + Send + 'static,
    ) -> Result<(T, ComputeTiming), Status> {
        let submitted = Instant::now();
        let step = step.min(call);
        let admission = self
            .admission
            .clone()
            .try_acquire_owned()
            .map_err(|_| Status::resource_exhausted("compute admission full"))?;
        let cancel = WorkCancellation::until(step);
        let _guard = CancelOnDrop(cancel.clone());
        let permit = tokio::time::timeout_at(step.into(), self.slots.clone().acquire_owned())
            .await
            .map_err(|_| Status::deadline_exceeded("compute queue deadline"))?
            .map_err(|_| Status::unavailable("compute closed"))?;
        // A request that gets its slot at or after its step deadline does not start.
        if Instant::now() >= step {
            return Err(Status::deadline_exceeded("request deadline"));
        }
        self.active.fetch_add(1, Ordering::AcqRel);
        let active = ActiveGuard {
            active: self.active.clone(),
            idle: self.idle.clone(),
        };
        let span = tracing::Span::current();
        let task = tokio::task::spawn_blocking(move || {
            let _span = span.enter();
            let _permits = (permit, admission, active);
            if cancel.is_cancelled() {
                return Err(Status::cancelled("request cancelled"));
            }
            let started = Instant::now();
            let result = f(cancel.clone());
            let timing = ComputeTiming {
                queue: started - submitted,
                compute: started.elapsed(),
            };
            if cancel.is_cancelled() {
                return Err(Status::cancelled("request cancelled"));
            }
            if Instant::now() >= call {
                return Err(Status::deadline_exceeded("execution deadline"));
            }
            result.map(|value| (value, timing))
        });
        tokio::time::timeout_at(call.into(), task)
            .await
            .map_err(|_| Status::deadline_exceeded("execution deadline"))?
            .map_err(|_| Status::internal("compute task failed"))?
    }

    /// Takes a compute slot without waiting, for an extra worker of a running request.
    /// Fails when every slot is in use or the slots are closed by [`Self::join`].
    pub fn try_acquire_slot(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        self.slots.clone().try_acquire_owned().ok()
    }

    /// Waits in line with requests for a compute slot, for background work that must progress
    /// under load. None once the slots are closed by [`Self::join`].
    pub async fn acquire_slot(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        self.slots.clone().acquire_owned().await.ok()
    }

    /// Requests running on a compute slot, and admitted requests waiting for one.
    pub fn activity(&self) -> (usize, usize) {
        let running = self.active.load(Ordering::Acquire);
        let admitted = self.capacity - self.admission.available_permits();
        (running, admitted.saturating_sub(running))
    }

    pub async fn join(&self) {
        // Closing prevents new waiters; existing blocking closures retain their permits.
        self.admission.close();
        self.slots.close();
        loop {
            let notified = self.idle.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.active.load(Ordering::Acquire) == 0 {
                break;
            }
            notified.await;
        }
    }
}

pub fn deadline<T>(request: &tonic::Request<T>) -> Result<Instant, Status> {
    let duration = match request.metadata().get("grpc-timeout") {
        None => Duration::from_secs(60),
        Some(v) => {
            let s = v
                .to_str()
                .map_err(|_| Status::invalid_argument("grpc timeout"))?;
            if s.len() < 2 || s.len() > 9 {
                return Err(Status::invalid_argument("grpc timeout"));
            }
            let (n, unit) = s.split_at(s.len() - 1);
            let n: u64 = n
                .parse()
                .map_err(|_| Status::invalid_argument("grpc timeout"))?;
            match unit {
                "H" => Duration::from_secs(n.saturating_mul(3600)),
                "M" => Duration::from_secs(n.saturating_mul(60)),
                "S" => Duration::from_secs(n),
                "m" => Duration::from_millis(n),
                "u" => Duration::from_micros(n),
                "n" => Duration::from_nanos(n),
                _ => return Err(Status::invalid_argument("grpc timeout")),
            }
        }
    };
    Ok(Instant::now() + duration.min(Duration::from_secs(60)))
}

struct ActiveGuard {
    active: Arc<AtomicUsize>,
    idle: Arc<tokio::sync::Notify>,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
        self.idle.notify_waiters();
    }
}
