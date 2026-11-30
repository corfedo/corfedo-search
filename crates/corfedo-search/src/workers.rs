//! Bounded intra-query parallelism on one owned thread pool per node.
//!
//! A query scans on its calling thread. Each thread prepares the candidates of a shard
//! when it takes the shard, so no shard is prepared before scoring starts. After each
//! preparation, the mean candidate bytes of the shards prepared so far, times the shards
//! not yet taken plus the one just prepared, estimates the remaining work; while that estimate calls for more
//! threads, the query adds extra workers. An extra worker needs a free pool thread, room
//! under its tenant's cap and a node compute permit, all taken without waiting; a query
//! denied workers finishes on fewer threads with identical results. A worker returns its
//! permit as soon as no shards remain.
use corfedo_model::{TenantId, WorkMeter};
use rayon_core::{Scope, ThreadPool, ThreadPoolBuilder};
use std::{
    collections::HashMap,
    ops::Range,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

/// Takes one node compute permit without waiting. The permit is released when dropped.
pub type PermitSource = Box<dyn Fn() -> Option<Box<dyn Send>> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkerLimits {
    /// Pool threads; each runs one extra worker at a time. Bounds extra workers per node.
    pub threads: usize,
    /// Threads one query scans on, including its calling thread.
    pub query_threads: usize,
    /// Extra workers the running queries of one tenant hold together.
    pub tenant_workers: usize,
    /// Estimated candidate bytes per thread. A query scans on at most
    /// `ceil(remaining bytes / bytes_per_thread)` threads, so a query below this
    /// estimate stays on its calling thread.
    pub bytes_per_thread: u64,
}

impl WorkerLimits {
    pub const DEFAULT_BYTES_PER_THREAD: u64 = 1 << 20;
    pub const DEFAULT_QUERY_THREADS: usize = 8;
    /// Defaults for a node with `compute_slots` concurrent requests: one pool thread
    /// per available core beyond the calling thread, at most one per extra slot; at most
    /// eight threads per query; a tenant holds at most a quarter of the slots as extra
    /// workers, so other tenants' requests keep free slots and memory bandwidth.
    pub fn for_node(compute_slots: usize) -> Self {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        Self {
            threads: cores.min(compute_slots).saturating_sub(1),
            query_threads: Self::DEFAULT_QUERY_THREADS,
            tenant_workers: (compute_slots / 4).max(1),
            bytes_per_thread: Self::DEFAULT_BYTES_PER_THREAD,
        }
    }
}

pub struct WorkerPool {
    /// Taken by [`Self::shutdown`]; queries hold a clone while they scan.
    pool: Mutex<Option<Arc<ThreadPool>>>,
    limits: WorkerLimits,
    permits: PermitSource,
    busy: AtomicUsize,
    tenants: Mutex<HashMap<TenantId, usize>>,
    exited: Arc<(Mutex<usize>, Condvar)>,
}

impl WorkerPool {
    pub fn new(limits: WorkerLimits, permits: PermitSource) -> std::io::Result<Self> {
        let exited = Arc::new((Mutex::new(0), Condvar::new()));
        let pool = if limits.threads == 0 {
            None
        } else {
            let on_exit = exited.clone();
            Some(Arc::new(
                ThreadPoolBuilder::new()
                    .num_threads(limits.threads)
                    .thread_name(|i| format!("search-worker-{i}"))
                    .exit_handler(move |_| {
                        let (count, changed) = &*on_exit;
                        *count.lock().expect("worker exits") += 1;
                        changed.notify_all();
                    })
                    .build()
                    .map_err(std::io::Error::other)?,
            ))
        };
        Ok(Self {
            pool: Mutex::new(pool),
            limits,
            permits,
            busy: AtomicUsize::new(0),
            tenants: Mutex::default(),
            exited,
        })
    }

    pub fn limits(&self) -> WorkerLimits {
        self.limits
    }

    /// Extra workers currently running.
    pub fn busy(&self) -> usize {
        self.busy.load(Ordering::Acquire)
    }

    /// Stops granting extra workers and waits until every pool thread has exited. Call it
    /// after running queries have finished; a query still scanning delays the exit until
    /// it completes.
    pub fn shutdown(&self) {
        let pool = self.pool.lock().expect("worker pool").take();
        drop(pool);
        let (count, changed) = &*self.exited;
        let _exited = changed
            .wait_while(count.lock().expect("worker exits"), |n| {
                *n < self.limits.threads
            })
            .expect("worker exits");
    }

    /// The pool, when it can run extra workers for a query.
    pub(crate) fn fan_out(&self) -> Option<Arc<ThreadPool>> {
        if self.limits.query_threads < 2 {
            return None;
        }
        self.pool.lock().expect("worker pool").clone()
    }

    fn try_worker(&self, tenant: TenantId) -> Option<Worker<'_>> {
        self.busy
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < self.limits.threads).then_some(n + 1)
            })
            .ok()?;
        let mut worker = Worker {
            pool: self,
            tenant: None,
            _permit: None,
        };
        {
            let mut tenants = self.tenants.lock().expect("tenant workers");
            let held = tenants.entry(tenant).or_default();
            if *held >= self.limits.tenant_workers {
                if *held == 0 {
                    tenants.remove(&tenant);
                }
                return None;
            }
            *held += 1;
        }
        worker.tenant = Some(tenant);
        worker._permit = Some((self.permits)()?);
        Some(worker)
    }

    /// Threads wanted for `bytes` of estimated work over `items` unstarted items.
    fn wanted(&self, bytes: u64, items: usize) -> usize {
        let by_bytes = bytes.div_ceil(self.limits.bytes_per_thread.max(1));
        usize::try_from(by_bytes)
            .unwrap_or(usize::MAX)
            .min(self.limits.query_threads)
            .min(items)
    }

    /// Runs `scan` on the calling thread and on extra workers until every item in
    /// `0..items` has been taken. `scan` takes item indices from its [`Items`] argument
    /// until it returns `None`, reports each item's estimated candidate bytes once it has
    /// prepared the item, and returns one partial result per thread, in no particular
    /// order. Every thread meters with a fork of `meter`; the forks are joined into `meter`.
    pub(crate) fn scan<P, F>(
        &self,
        pool: &ThreadPool,
        tenant: TenantId,
        items: usize,
        meter: &mut WorkMeter,
        scan: F,
    ) -> Vec<P>
    where
        P: Send,
        F: Fn(&mut dyn Items, &mut WorkMeter) -> P + Sync,
    {
        if items < 2 {
            return vec![scan(&mut InOrder(0..items), meter)];
        }
        let fanout = Fanout {
            workers: self,
            tenant,
            items,
            next: AtomicUsize::new(0),
            prepared: AtomicUsize::new(0),
            prepared_bytes: AtomicU64::new(0),
            threads: AtomicUsize::new(1),
            scan,
            done: Mutex::default(),
        };
        let mut caller = meter.fork(1).pop().expect("caller fork");
        let partial = pool.in_place_scope(|scope| fanout.run(scope, &mut caller));
        let done = fanout.done.into_inner().expect("worker results");
        let mut partials = Vec::with_capacity(done.len() + 1);
        partials.push(partial);
        let mut forks = Vec::with_capacity(done.len() + 1);
        forks.push(caller);
        for (partial, fork) in done {
            partials.push(partial);
            forks.push(fork);
        }
        meter.join(forks);
        partials
    }
}

/// The items of one scan, as one thread takes them.
pub(crate) trait Items {
    /// The next item no thread has taken, or `None` when every item has been taken.
    fn next(&mut self) -> Option<usize>;
    /// Reports the estimated candidate bytes of the item last taken, computed by `bytes`
    /// when the scan uses estimates, once its candidates are known. May add workers.
    fn prepared(&mut self, bytes: &dyn Fn() -> u64, meter: &WorkMeter);
}

/// Items taken in order by one thread, without estimates.
pub(crate) struct InOrder(pub(crate) Range<usize>);
impl Items for InOrder {
    fn next(&mut self) -> Option<usize> {
        self.0.next()
    }

    fn prepared(&mut self, _: &dyn Fn() -> u64, _: &WorkMeter) {}
}

/// Runs `scan` over the items `0..items` on the calling thread and, when `workers` can fan out,
/// on the extra workers the pool grants. Returns one partial result per thread, in no particular
/// order.
pub(crate) fn scan<P: Send>(
    workers: Option<&WorkerPool>,
    tenant: TenantId,
    items: usize,
    meter: &mut WorkMeter,
    scan: impl Fn(&mut dyn Items, &mut WorkMeter) -> P + Sync,
) -> Vec<P> {
    match workers.and_then(|workers| Some((workers, workers.fan_out()?))) {
        Some((workers, pool)) => workers.scan(&pool, tenant, items, meter, scan),
        None => vec![scan(&mut InOrder(0..items), meter)],
    }
}

/// An extra worker's claim on a pool thread, its tenant's cap and a compute permit.
struct Worker<'p> {
    pool: &'p WorkerPool,
    tenant: Option<TenantId>,
    _permit: Option<Box<dyn Send>>,
}

impl Drop for Worker<'_> {
    fn drop(&mut self) {
        if let Some(tenant) = self.tenant {
            let mut tenants = self.pool.tenants.lock().expect("tenant workers");
            if let Some(held) = tenants.get_mut(&tenant) {
                *held -= 1;
                if *held == 0 {
                    tenants.remove(&tenant);
                }
            }
        }
        self.pool.busy.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Shared state of one query's scan.
struct Fanout<'w, F, P> {
    workers: &'w WorkerPool,
    tenant: TenantId,
    items: usize,
    /// Items taken so far.
    next: AtomicUsize,
    /// Items prepared so far, and their estimated candidate bytes.
    prepared: AtomicUsize,
    prepared_bytes: AtomicU64,
    threads: AtomicUsize,
    scan: F,
    done: Mutex<Vec<(P, WorkMeter)>>,
}

impl<'w, F, P> Fanout<'w, F, P>
where
    P: Send,
    F: Fn(&mut dyn Items, &mut WorkMeter) -> P + Sync,
{
    fn run<'s>(&'s self, scope: &Scope<'s>, meter: &mut WorkMeter) -> P {
        (self.scan)(
            &mut Taker {
                fanout: self,
                scope,
            },
            meter,
        )
    }

    /// Adds workers while the estimated bytes of the items not yet finished call for
    /// more threads. The items not yet finished are the untaken ones and the one just
    /// prepared, which this thread scans next.
    fn grow<'s>(&'s self, scope: &Scope<'s>, bytes: u64, meter: &WorkMeter) {
        let prepared = self.prepared.fetch_add(1, Ordering::AcqRel) as u128 + 1;
        let total = u128::from(self.prepared_bytes.fetch_add(bytes, Ordering::AcqRel) + bytes);
        let unfinished = self.items.saturating_sub(self.next.load(Ordering::Acquire)) + 1;
        let estimate = u64::try_from(total * unfinished as u128 / prepared).unwrap_or(u64::MAX);
        let wanted = self.workers.wanted(estimate, unfinished);
        while self
            .threads
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < wanted).then_some(n + 1)
            })
            .is_ok()
        {
            let Some(worker) = self.workers.try_worker(self.tenant) else {
                self.threads.fetch_sub(1, Ordering::AcqRel);
                break;
            };
            let mut fork = meter.fork(1).pop().expect("worker fork");
            scope.spawn(move |scope| {
                let partial = self.run(scope, &mut fork);
                drop(worker);
                self.threads.fetch_sub(1, Ordering::AcqRel);
                self.done
                    .lock()
                    .expect("worker results")
                    .push((partial, fork));
            });
        }
    }
}

/// One thread's view of a [`Fanout`].
struct Taker<'a, 's, 'w, F, P> {
    fanout: &'s Fanout<'w, F, P>,
    scope: &'a Scope<'s>,
}

impl<F, P> Items for Taker<'_, '_, '_, F, P>
where
    P: Send,
    F: Fn(&mut dyn Items, &mut WorkMeter) -> P + Sync,
{
    fn next(&mut self) -> Option<usize> {
        let i = self.fanout.next.fetch_add(1, Ordering::AcqRel);
        (i < self.fanout.items).then_some(i)
    }

    fn prepared(&mut self, bytes: &dyn Fn() -> u64, meter: &WorkMeter) {
        if self.fanout.threads.load(Ordering::Acquire) < self.fanout.workers.limits.query_threads
            && self.fanout.next.load(Ordering::Acquire) < self.fanout.items
        {
            self.fanout.grow(self.scope, bytes(), meter);
        }
    }
}
