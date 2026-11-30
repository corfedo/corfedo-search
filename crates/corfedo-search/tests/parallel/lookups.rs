use crate::support::*;
use corfedo_extract::SymbolType;
use corfedo_model::*;
use corfedo_query::*;
use corfedo_search::*;
use std::{
    sync::{Arc, Condvar, Mutex, atomic::Ordering},
    time::{Duration, Instant},
};

const WORDS: &[&str] = &[
    "task_struct",
    "Task_Struct",
    "return",
    "spin_lock",
    "kmalloc",
    "HttpClient",
    "public class",
    "colour",
    "color",
    "\n",
    " ",
    "(x);",
];
const SYMBOLS: &[&str] = &["Client", "HttpClient", "client_new", "Clientele", "run"];

/// Four repositories with three or four partitions each; every partition has one file
/// with declarations.
fn engine() -> SearchEngine {
    let engine = SearchEngine::new();
    let mut seed = Seed(0x9a7a_11e1);
    let mut fixtures = Vec::new();
    for repo in 1..=4u64 {
        let partitions = 3 + (repo % 2) as u32;
        for partition in 0..partitions {
            let mut files: Vec<_> = (0..12)
                .map(|i| {
                    let text: String = (0..seed.next(40))
                        .map(|_| WORDS[seed.next(WORDS.len())])
                        .collect();
                    let dir = ["src", "tests", "vendor", "docs"][seed.next(4)];
                    file(&format!("{dir}/p{partition}/f{i}.c"), &text)
                })
                .collect();
            let names: Vec<_> = (0..1 + seed.next(SYMBOLS.len()))
                .map(|_| (SYMBOLS[seed.next(SYMBOLS.len())], SymbolType::Class))
                .collect();
            files.push(declarations(&format!("src/p{partition}/decl.rs"), &names));
            fixtures.push(fixture(
                identity(repo, u128::from(repo)),
                partition,
                partitions,
                files,
            ));
        }
    }
    install(&engine, &fixtures, 1);
    engine
}

/// A symbol lookup of every declaration whose name starts with a capital, over every build.
fn lookup(engine: &SearchEngine) -> SymbolLookupRequest {
    let search = request(engine, SearchAst::MatchAll);
    SymbolLookupRequest {
        scope: search.scope,
        builds: search.builds,
        name: PreparedQuery::new(SearchAst::Filter(FilterAst::SymbolName(
            SymbolNameMatcher::Regex {
                pattern: "^[A-Z]".into(),
                case_mode: CaseMode::Yes,
            },
        )))
        .unwrap(),
        kind: None,
        path: None,
        language: None,
        page_size: 3,
        max_file_bytes: SearchOptions::default().max_file_bytes,
        budget: search.budget,
        after: None,
    }
}

fn run_lookup(
    engine: &SearchEngine,
    request: SymbolLookupRequest,
    cancellation: Cancellation,
    deadline: Instant,
    workers: Option<&WorkerPool>,
) -> SymbolLookupPage {
    engine
        .lookup_symbols_with_workers(request, cancellation, deadline, workers)
        .unwrap()
}

/// What does not depend on the worker count.
fn observable(page: &SymbolLookupPage) -> impl PartialEq + std::fmt::Debug {
    (
        page.hits
            .iter()
            .map(|h| (h.rank.clone(), h.target.clone()))
            .collect::<Vec<_>>(),
        page.totals.clone(),
        page.has_more,
        page.execution.complete(),
        page.execution.artifacts_examined,
    )
}

#[test]
fn symbol_lookups_do_not_depend_on_worker_count() {
    let engine = engine();
    let permits = Arc::new(Permits::default());
    let pools: Vec<_> = [2, 4, 16].map(|n| pool(n, &permits)).into();
    let base = lookup(&engine);
    let matchers = [
        SymbolNameMatcher::Equals {
            text: "Client".into(),
            case_mode: CaseMode::Yes,
        },
        SymbolNameMatcher::Contains {
            text: "client".into(),
            case_mode: CaseMode::No,
        },
        SymbolNameMatcher::Regex {
            pattern: "^[A-Z]".into(),
            case_mode: CaseMode::Yes,
        },
        SymbolNameMatcher::Equals {
            text: "absent".into(),
            case_mode: CaseMode::Auto,
        },
    ];
    for matcher in matchers {
        for page_size in [1, 3, MAX_PAGE_SIZE] {
            let lookup = SymbolLookupRequest {
                name: PreparedQuery::new(SearchAst::Filter(FilterAst::SymbolName(matcher.clone())))
                    .unwrap(),
                page_size,
                ..base.clone()
            };
            let deadline = Instant::now() + Duration::from_secs(30);
            let sequential = engine
                .lookup_symbols_until(lookup.clone(), Cancellation::default(), deadline)
                .unwrap();
            assert!(sequential.execution.complete(), "{matcher:?}");
            // The page after the first one's last hit.
            let next = SymbolLookupRequest {
                after: sequential.hits.last().map(|hit| hit.rank.clone()),
                ..lookup.clone()
            };
            let second = engine
                .lookup_symbols_until(next.clone(), Cancellation::default(), deadline)
                .unwrap();
            assert_eq!(second.totals, sequential.totals, "{matcher:?}");
            for pool in &pools {
                for (request, expected) in [(&lookup, &sequential), (&next, &second)] {
                    let parallel = run_lookup(
                        &engine,
                        request.clone(),
                        Cancellation::default(),
                        deadline,
                        Some(pool),
                    );
                    assert_eq!(
                        observable(&parallel),
                        observable(expected),
                        "{matcher:?} {page_size} {:?}",
                        pool.limits()
                    );
                }
            }
        }
    }
    assert!(permits.granted.load(Ordering::Acquire) > 0);
    assert_eq!(permits.held.load(Ordering::Acquire), 0);
}

#[test]
fn fan_out_is_gated_by_candidate_bytes_and_bounded_by_caps() {
    let engine = engine();
    let deadline = Instant::now() + Duration::from_secs(30);
    let expected = run_lookup(
        &engine,
        lookup(&engine),
        Cancellation::default(),
        deadline,
        None,
    );
    let with = |limits: WorkerLimits, permits: &Arc<Permits>| {
        let pool = WorkerPool::new(limits, permits.source()).unwrap();
        let page = run_lookup(
            &engine,
            lookup(&engine),
            Cancellation::default(),
            deadline,
            Some(&pool),
        );
        assert_eq!(observable(&page), observable(&expected), "{limits:?}");
        assert_eq!(permits.held.load(Ordering::Acquire), 0);
        assert_eq!(pool.busy(), 0);
    };
    let limits = WorkerLimits {
        threads: 8,
        query_threads: 8,
        tenant_workers: 8,
        bytes_per_thread: 1,
    };
    // The fixture's candidate bytes stay below the default gate: no worker is requested.
    let permits = Arc::new(Permits::default());
    with(
        WorkerLimits {
            bytes_per_thread: WorkerLimits::DEFAULT_BYTES_PER_THREAD,
            ..limits
        },
        &permits,
    );
    assert_eq!(permits.granted.load(Ordering::Acquire), 0);
    // A tenant without worker allowance and a single-threaded query take no permit.
    for capped in [
        WorkerLimits {
            tenant_workers: 0,
            ..limits
        },
        WorkerLimits {
            query_threads: 1,
            ..limits
        },
    ] {
        let permits = Arc::new(Permits::default());
        with(capped, &permits);
        assert_eq!(permits.granted.load(Ordering::Acquire), 0, "{capped:?}");
    }
    // Workers per query stay within the query, tenant and node caps.
    for (capped, most) in [
        (
            WorkerLimits {
                query_threads: 3,
                ..limits
            },
            2,
        ),
        (
            WorkerLimits {
                tenant_workers: 1,
                ..limits
            },
            1,
        ),
        (
            WorkerLimits {
                threads: 2,
                ..limits
            },
            2,
        ),
    ] {
        let permits = Arc::new(Permits::default());
        for _ in 0..20 {
            with(capped, &permits);
        }
        assert!(permits.granted.load(Ordering::Acquire) > 0, "{capped:?}");
        assert!(
            permits.max_held.load(Ordering::Acquire) <= most,
            "{capped:?}"
        );
    }
    // A busy node grants no permits: the query finishes on its own thread.
    let permits = Arc::new(Permits::default());
    permits.deny.store(true, Ordering::Release);
    with(limits, &permits);
    assert_eq!(permits.granted.load(Ordering::Acquire), 0);
}

#[test]
fn parallel_workers_share_the_work_limit_and_cancellation() {
    let engine = engine();
    let permits = Arc::new(Permits::default());
    let pool = pool(4, &permits);
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut all = lookup(&engine);
    all.page_size = MAX_PAGE_SIZE;
    let complete = run_lookup(
        &engine,
        all.clone(),
        Cancellation::default(),
        deadline,
        None,
    );
    assert!(complete.execution.complete());
    let needed = complete.execution.work_units;
    for workers in [None, Some(&pool)] {
        let mut limited = all.clone();
        limited.budget.max_work_units = needed / 2;
        let page = run_lookup(&engine, limited, Cancellation::default(), deadline, workers);
        assert!(
            page.execution
                .partial_reasons
                .contains(&PartialReason::WorkLimit)
        );
        assert!(page.execution.work_units <= needed / 2);
        assert!(page.totals.declarations < complete.totals.declarations);

        let cancellation = Cancellation::default();
        cancellation.cancel();
        let page = run_lookup(&engine, all.clone(), cancellation, deadline, workers);
        assert!(
            page.execution
                .partial_reasons
                .contains(&PartialReason::Cancelled)
        );
        assert_eq!(page.totals, DeclarationTotals::default());

        let page = run_lookup(
            &engine,
            all.clone(),
            Cancellation::default(),
            Instant::now(),
            workers,
        );
        assert!(
            page.execution
                .partial_reasons
                .contains(&PartialReason::Deadline)
        );
    }
}

#[test]
fn shutdown_lets_a_running_parallel_query_finish_and_stops_the_pool_threads() {
    let engine = engine();
    let deadline = Instant::now() + Duration::from_secs(30);
    let expected = run_lookup(
        &engine,
        lookup(&engine),
        Cancellation::default(),
        deadline,
        None,
    );
    // The first permit is granted; the second request waits until the drain has
    // started and is then refused, as compute slots are after admission stops.
    let draining = Arc::new((Mutex::new(false), Condvar::new()));
    let asked = Arc::new((Mutex::new(0usize), Condvar::new()));
    let source: PermitSource = {
        let (draining, asked) = (draining.clone(), asked.clone());
        Box::new(move || {
            let n = {
                let mut n = asked.0.lock().unwrap();
                *n += 1;
                asked.1.notify_all();
                *n
            };
            if n == 1 {
                return Some(Box::new(()) as Box<dyn Send>);
            }
            let started = draining
                .1
                .wait_while(draining.0.lock().unwrap(), |d| !*d)
                .unwrap();
            drop(started);
            None
        })
    };
    let pool = WorkerPool::new(
        WorkerLimits {
            threads: 3,
            query_threads: 4,
            tenant_workers: 3,
            bytes_per_thread: 1,
        },
        source,
    )
    .unwrap();
    std::thread::scope(|scope| {
        let running = scope.spawn(|| {
            run_lookup(
                &engine,
                lookup(&engine),
                Cancellation::default(),
                deadline,
                Some(&pool),
            )
        });
        // The query is scanning with one extra worker and asking for another; a further
        // request may already be pending, and the first worker may have run out of shards.
        drop(
            asked
                .1
                .wait_while(asked.0.lock().unwrap(), |n| *n < 2)
                .unwrap(),
        );
        let busy = pool.busy();
        // Release the waiting requests before asserting, so a failure cannot hang the scope.
        *draining.0.lock().unwrap() = true;
        draining.1.notify_all();
        assert!(busy >= 1, "a pending request holds a pool thread");
        pool.shutdown();
        let running = running.join().unwrap();
        assert_eq!(observable(&running), observable(&expected));
    });
    assert_eq!(pool.busy(), 0);
    // After shutdown queries run on the calling thread with identical results.
    let page = run_lookup(
        &engine,
        lookup(&engine),
        Cancellation::default(),
        deadline,
        Some(&pool),
    );
    assert_eq!(observable(&page), observable(&expected));
}
