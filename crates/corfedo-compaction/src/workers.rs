use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// Takes one compute permit without waiting, none when every permit is taken. The permit is
/// released when dropped.
pub type PermitSource = Box<dyn Fn() -> Option<Box<dyn Send>> + Send + Sync>;

/// Whether queries wait for compute.
pub type Queued = Box<dyn Fn() -> bool + Send + Sync>;

/// The threads a merge runs on, and when it stops: the calling thread, which the caller
/// provides, and up to `threads − 1` extra workers. Without permits every extra worker runs;
/// with them, an extra worker runs only with a permit taken without waiting, and returns it
/// between units of work while `queued` reports that queries wait for compute. A merge checks
/// [`Self::stopped`] between its units of work and ends with
/// [`crate::CompactionError::Stopped`].
pub struct Workers {
    threads: usize,
    permits: Option<(PermitSource, Queued)>,
    stop: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// Set once `stop` returned true, so that a merge that saw the stop keeps seeing it.
    stopped: AtomicBool,
}

impl Workers {
    /// Up to `threads` threads, the extra ones with permits of `permits`.
    pub fn with_permits(threads: usize, permits: PermitSource, queued: Queued) -> Self {
        Self {
            threads: threads.max(1),
            permits: Some((permits, queued)),
            stop: None,
            stopped: AtomicBool::new(false),
        }
    }

    /// These workers, stopping the merge once `stop` returns true.
    pub fn until(mut self, stop: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.stop = Some(Arc::new(stop));
        self
    }

    /// The most threads a merge runs on, which its scratch is sized for.
    pub fn threads(&self) -> usize {
        self.threads
    }

    /// Whether the merge is to stop; once true, true from then on.
    pub fn stopped(&self) -> bool {
        if self.stopped.load(Ordering::Acquire) {
            return true;
        }
        let stopped = self.stop.as_ref().is_some_and(|stop| stop());
        if stopped {
            self.stopped.store(true, Ordering::Release);
        }
        stopped
    }

    /// A permit for one more extra worker; a unit permit without permits.
    fn permit(&self) -> Option<Box<dyn Send>> {
        match &self.permits {
            Some((permits, _)) => permits(),
            None => Some(Box::new(())),
        }
    }

    /// Whether extra workers return their permits.
    fn yields(&self) -> bool {
        self.permits.as_ref().is_some_and(|(_, queued)| queued())
    }
}

/// Up to `threads` threads, without permits.
impl From<usize> for Workers {
    fn from(threads: usize) -> Self {
        Self {
            threads: threads.max(1),
            permits: None,
            stop: None,
            stopped: AtomicBool::new(false),
        }
    }
}

/// Runs `work` on the calling thread with the first scratch, and on an extra worker with each
/// other scratch for which `workers` grant a permit. `work` takes units of work until its
/// `yields` returns true or none remain; the calling thread never yields, so every unit is
/// taken.
pub fn run<S: Send, F>(scratch: &mut [S], workers: &Workers, work: F)
where
    F: Fn(&mut S, &dyn Fn() -> bool) + Sync,
{
    let (first, extra) = scratch.split_first_mut().expect("one thread's scratch");
    if extra.is_empty() {
        return work(first, &|| false);
    }
    std::thread::scope(|scope| {
        for scratch in extra {
            let Some(permit) = workers.permit() else {
                break;
            };
            let work = &work;
            scope.spawn(move || {
                let _permit = permit;
                work(scratch, &|| workers.yields());
            });
        }
        work(first, &|| false);
    });
}
