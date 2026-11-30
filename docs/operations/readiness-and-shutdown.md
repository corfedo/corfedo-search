# Readiness and shutdown

This page describes how to probe an engine process, how a search node loads and publishes its assignments, and
what happens when a process stops. Read it when you set up health checks, readiness probes, rolling restarts or
termination grace periods.

## Ready

A process is ready while it holds a current Control registration, its workload identity loads and chains to its
trust bundle, and no [checked certificate](identity-and-tls.md#expiry-signals) fails. It publishes its readiness
as `readiness.json` in `CORFEDO_DATA_DIR`.

`corfedo-engine ready` prints that file as JSON, naming each failing certificate, and exits with status 1 when
the process is not ready. It reads only `CORFEDO_DATA_DIR`, so it runs in the role's container with the role's
environment and serves as the health check of both roles:

```yaml
healthcheck:
  test: ["CMD", "corfedo-engine", "ready"]
```

Readiness never affects liveness: an expired certificate does not stop the process, because a restart cannot fix
it. The search listener's `grpc.health.v1.Health` service is a separate, inexpensive liveness check behind the
same TLS; placement readiness is the [readiness report](../protocol/node-lifecycle.md#readiness-reports) the node
sends Control.

## Loads and publication

A search node loads the shards of its accepted assignment snapshot; see [node
lifecycle](../protocol/node-lifecycle.md#assignments). A load is queued, running, retrying, installed or failed.
An unchanged reference keeps its load, attempt count, retry deadline and verified partitions across snapshots,
and a superseded running load ends with its original cancellation and revision. Transient storage or preparation
failures stop after three attempts; invalid artifacts and `load-memory-estimate` fail at once. A newer assignment
can schedule fresh work, and an unrelated snapshot keeps terminal failures. Late completions, retries and
evictions cannot restore removed state or erase a newer placement. Load count, reserved encoded bytes, desired
queue length, cache bytes and compute admission have independent bounds, and a load larger than its byte
reservation is rejected before scheduling. [Memory](memory.md#admission) describes when a load waits for memory.

Publication runs off the async runtime under one check of current authority. Loads that finish during a
publication are published together in the next one, as one registry snapshot per tenant; a registry failure fails
the tenant's whole batch. A publication forks the registry snapshot, copying only its shards' builds and sharing
unchanged readers and immutable segments, so its cost follows the batch. One-shard segments are prepared before
publication takes its locks. New complete builds validate cross-partition paths, and unchanged builds reuse their
validated totals. There is no publication latency promise.

Only a complete set of a build's partitions becomes active. A node holds exactly the builds its desired set
lists, and requests select one by pin. A repository whose desired set holds only a new build is unavailable until
that build is complete; running requests keep their old snapshots.

## Loaded

A search node is also loaded, `loaded` in `readiness.json`, once Control accepted a readiness report in which no
placement of the first assignment snapshot the node accepted since its start is still loading. A placement is not
loading when:

- its load failed, or a later snapshot withdrew it;
- it reports `LOADING` while every load it waits for has ended: its own, those of the other shards of its build
  and its tenant's first module index, as when another shard of its build failed.

A partition 0 placement that reports `FAILED` for its tenant's first module index is still loading while that
rebuild is retried. Before the first snapshot the node is not loaded; with a snapshot without placements it is
loaded at the next accepted report. A loaded node stays loaded until its process ends, also without a Control
registration and through the loads of later snapshots. An indexer is never loaded.

`corfedo-engine ready --loaded` exits with status 0 only for a node that is ready and loaded, so it fails again
while a loaded node is not ready. It is the readiness probe of a rolling restart: the next node restarts once
this one has loaded its assignments again. Callers find a node through Control's routing, not through this probe.

```yaml
readinessProbe:
  exec:
    command: ["corfedo-engine", "ready", "--loaded"]
```

## Stopping a search node

SIGINT and SIGTERM stop the process. A search node stops in this order:

1. Its control session ends: no heartbeat, assignment or readiness report follows, and the node is not ready.
2. It calls `StopNode`, bounded as a whole (connection and response) by `CORFEDO_RPC_TIMEOUT_MS`. Control then
   stops routing to the node. The listener still accepts and serves requests, because callers route to the node
   until they have Control's update.
3. Open `grpc.health.v1.Health/Watch` streams end, the listener stops accepting, and running requests end.
   Their own deadlines bound this step; the stop has no other deadline.
4. Loads stop, compute admission closes, and the search worker pool stops and its threads exit.
5. The process exits.

A `StopNode` call that fails, times out or is refused changes nothing in this order: Control then learns of the
stop from the missing heartbeats. The node keeps its cache and its accepted snapshot for the next start. A node
whose control session or load scheduler failed stops the same way. Control never asks a node to stop.

Set a search node's termination grace above `CORFEDO_RPC_TIMEOUT_MS` plus the longest request deadline, which is
at most 60 seconds ([deadlines](rpc-and-telemetry.md#deadlines)). `CORFEDO_SHUTDOWN_MS` does not apply to it.

## Stopping an indexer

An indexer moves explicitly between running, draining, re-registering and shutdown. SIGINT or SIGTERM starts
draining: it stops new claims while running attempts keep renewing their leases, also across a re-registration.
After `CORFEDO_SHUTDOWN_MS` the indexer cancels and joins the remaining work and persists terminal state.

The indexer sends Control nothing when it stops: Control sees the missing heartbeats, and the attempts' leases
expire. The final replay of completion reports respects the shutdown deadline and cancels outstanding report
calls; pending reports stay durable in the outbox for the next start. A storage or filesystem failure, or a stuck
kernel I/O operation, can delay joining. A workspace is never deleted while a consumer of it is alive.

Set an indexer's termination grace above `CORFEDO_SHUTDOWN_MS`.
