# RPC execution and telemetry

This page describes how a search node admits and bounds query and content calls, which gRPC statuses it returns,
and what the engine logs and traces. Read it when you size a node's compute settings, interpret engine errors in
the platform, or wire engine logs into monitoring.

## Compute admission

Search and content calls share two limits. Admission has `CORFEDO_COMPUTE_SLOTS` + `CORFEDO_COMPUTE_QUEUE`
permits, and every call holds one while it waits and while it runs; a call that finds none is refused with
`RESOURCE_EXHAUSTED`. A call then waits for one of `CORFEDO_COMPUTE_SLOTS` compute slots. Extra search workers
also take compute slots but no admission permits, so while workers hold slots more than `CORFEDO_COMPUTE_QUEUE`
admitted calls can be waiting. A call keeps its permit and slot after the caller cancels, until its
blocking work actually finishes. Every query shape goes through admission.

The module ranking calls `ModuleStatistics` and `RankModules` have their own admission on ranking slots, apart
from the compute slots. A node has one ranking slot per 8 compute slots, rounded down and at least one: 8 compute
slots give 1, 16 give 2 and 256 give 32. No setting changes it. Up to `CORFEDO_COMPUTE_QUEUE` ranking calls wait
for a ranking slot, in arrival order. As with compute admission, a ranking call that finds no place is refused
with `RESOURCE_EXHAUSTED`, and one still waiting at its step deadline fails with `DEADLINE_EXCEEDED`. A ranking
call takes no compute slot and no search worker, so ranking calls run on threads in addition to the compute
slots. On a node whose CPU limit equals `CORFEDO_COMPUTE_SLOTS`, ranking calls share that CPU with compute calls.
Shutdown waits for running ranking calls too.

Each connection to the listener is limited to (`CORFEDO_COMPUTE_SLOTS` + `CORFEDO_COMPUTE_QUEUE`) + (ranking
slots + `CORFEDO_COMPUTE_QUEUE`) concurrent calls, so a connection's compute calls do not hold back its ranking
calls.

The node owns one search worker pool of `min(available parallelism, CORFEDO_COMPUTE_SLOTS) − 1` threads, started
with the node. `CORFEDO_QUERY_THREADS` bounds the threads one search, tally or symbol lookup scans on, including
its request thread. An extra worker holds a compute slot, taken without waiting, so calls and workers share the
`CORFEDO_COMPUTE_SLOTS` bound and a busy node runs queries on fewer threads with identical results.
`CORFEDO_TENANT_WORKERS` bounds the extra workers one tenant's running calls hold together.

Superindex compaction shares the compute slots but takes no admission permits. A compaction starts only on a free
slot, except a rewrite that frees memory a waiting load needs, which waits in line with calls. A compaction adds
workers on free slots: up to every slot until the node is first [loaded](readiness-and-shutdown.md#loaded), and up
to half of them afterwards. Its workers give their slots back while calls wait, but a call can wait for the slot a
compaction started on until that compaction ends; `queue_us` includes that wait.

Calls never take the node's state lock. Each reads a serving view (whether assignments are confirmed, whether the
node is stopping, the search engine and the module indexes in service) through its own lock, held only to clone
an `Arc`. Reconciliation, load publication, module index compactions and shutdown replace the view;
reconciliation does so after its authority record is durable. Shard publication also changes the registry the
view already holds. A call keeps the view it started with.

## Deadlines

A call's deadline is its gRPC timeout, at most 60 seconds, or 60 seconds without one. Its step deadline is the
earlier of that and its execution budget's deadline counted from receipt, so it includes the wait for a compute
slot and preparation. The call's work meters end at the step deadline. Search, tally, module ranking,
declaration lookup and usage responses produced at the step deadline are still returned until the call's
deadline; other calls end at the step deadline.

Cancellation and deadlines reach search, hydration and paged content work, and fixed-size file reads are
bracketed by cancellation checks. Transport messages and encoded responses are limited to 4 MiB in addition to
each call's own output bounds. Responses report partial execution in `ExecutionSummary.partial_reasons` (for
example `DEADLINE` or `WORK_LIMIT`) when they are returned before the transport deadline. Search and tally pages,
steps and no-progress answers also report `queue_us`, the wait for admission and a compute slot plus the start of
the blocking thread, and `compute_us`, the run time on the slot. The module ranking calls report `queue_us` and
`compute_us` in their results and no-progress answers, for a ranking slot.

## Statuses

Search, tally and the module ranking calls answer an invalid query and pinned builds the node does not hold with
the successful response variants `invalid_query` and `missing_builds`. The module ranking calls, and a file search
that ranks modules itself because the caller supplied no ranking, also answer `missing_builds` until the tenant's
first loads on the node have ended. Symbol lookup and usages also answer them as typed results, and content reads
report a `ReadStatus` such as `NOT_FOUND` or `STALE_PIN`. Other failures are gRPC statuses:

| Status | Cause |
| --- | --- |
| `INVALID_ARGUMENT` | Invalid input, including an invalid continuation. |
| `PERMISSION_DENIED` | An empty or denied scope, or a continuation whose scope changed. |
| `UNAVAILABLE` | Assignments not confirmed, the node is stopping, or pinned builds are missing in a call without a typed result for them. |
| `FAILED_PRECONDITION` | A continuation of a stale snapshot. |
| `RESOURCE_EXHAUSTED` | Compute admission or ranking admission is full, or an encoded response exceeds 4 MiB. |
| `DEADLINE_EXCEEDED` | The step deadline passed before a compute or ranking slot was free, or the call deadline passed. |
| `CANCELLED` | The call was cancelled. |
| `INTERNAL` | The compute task failed. |

Adapters validate the mapping from transport to domain types off the async runtime and keep the library's
matching, ranking, continuation, hydration and scope rules.

## Telemetry

Both roles write JSON events to standard output, filtered by `CORFEDO_LOG`. OpenTelemetry resources carry the
service name `corfedo-search` or `corfedo-indexer`, and W3C trace context crosses gRPC calls and blocking
compute. The executable installs no remote trace or metrics exporter; exporting is a deployment integration.
Secrets, Git standard error and DTOs that carry credentials are never logged.

At the default `info` level a search node logs:

- its start (`search node started`), with the effective capacity configuration, `ranking_slots` included;
- every failed load: node, kind, tenant, artifact, assignment revision, attempt, failure code and error chain, as
  `WARN` when retried and `ERROR` when terminal;
- memory capacity rejections, with the required charge, the declared bytes and the managed memory;
- recovery after a failed attempt;
- refused assignment snapshots with their cause.

The `runtime capacity` line is logged every 5 seconds on its own timer and skipped while a publication holds the
node's state. It reports admission, load reservations, cache and draining state and memory. Admission reports
the calls running and waiting: `corfedo_active_requests` and `corfedo_queued_requests` for the compute slots,
`corfedo_active_ranking_requests` and `corfedo_queued_ranking_requests` for the ranking slots. Memory lists managed
charges by category (loading, reader, superindex, modules, building), headroom, and the
[overlap pool](memory.md#search-node-envelope)'s charge and its peak since the process started. These are charges,
not sampled RSS.
`corfedo_mapped_bytes` reports file mappings of readers and old requests, outside managed memory; unlinked
mappings stay resident until those readers finish. Encoded artifact sizes and transfer reservations are reported
separately.

An indexer logs its occupancy, active attempt phases, terminal counters, current and peak estimated build memory
and waiting reservations. Both roles log [certificate expiry](identity-and-tls.md#expiry-signals) events.
