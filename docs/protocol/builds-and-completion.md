# Builds and completion

This page follows one build attempt through an indexer: claim, checkout, lease renewal, progress, artifact
publication and the durable completion report. Read it when you implement Control's `BuildCoordinator` or need to
know what an indexer guarantees when it fails, restarts or loses Control.

## Claims

Indexers claim attempts; Control never pushes builds. An indexer claims at most its free slots and keeps capacity
for terminal records not yet delivered: running attempts and undelivered records together stay within
`CORFEDO_MAX_PENDING_RESULTS`.

The indexer accepts an assignment only when it has:

- canonical content, build and attempt identities and an exact Git revision (40 or 64 lowercase hex digits);
- a live lease that outlasts two renewal intervals;
- an `https` or `file` clone URL without user information, query or fragment, and an optional fetch ref of at
  most 1,024 bytes that does not start with `-`;
- no credential (an anonymous clone) or an HTTP basic credential for an `https` URL, with an optional expiry;
  without one the credential is usable only while the lease is held;
- valid extraction limits and at most 1,024 exclusion, inclusion and stored-file patterns of at most 4,096 bytes
  each;
- a valid repository name, a configured output backend, a positive `max_output_bytes` and a 32-byte credential
  fingerprint key.

## Checkout

Git fetches the exact commit into a private checkout, detaches `HEAD` and verifies it; the assigned commit stays
authoritative when a branch moves. When the direct fetch fails, a fetch ref is used to obtain older reachable
history. With the [repository cache](../operations/storage.md#indexer-repository-cache) on, the fetch goes
through the tenant repository's cache entry.

Credentials never enter Git arguments, URLs or persistent remote configuration: an isolated credential helper
serves them from private ephemeral files. Git configuration inheritance and hooks are disabled, and cleanup
ownership is set up before Git starts. `CORFEDO_GIT_CA_BUNDLE` adds a PEM CA bundle for private HTTPS Git hosts;
certificate and host name verification stay on, and the path is passed only in Git's environment, never persisted
in the checkout's configuration. Each Git command is bounded by `CORFEDO_GIT_TIMEOUT_MS`. A timeout or
cancellation kills the process group and waits for the child. Workspace cleanup follows every indexing and
publication consumer, including blocking tasks.

## Lease renewal and progress

Lease renewal runs independently of heartbeats and progress reports, at the earlier of `CORFEDO_RENEWAL_MS` and
one third of the remaining lease. The expiry in Control's acknowledgement is authoritative. Each renewal call is
bounded by the known expiry, and a late response cannot reopen it. A refused, revoked or expired lease, or an
expired credential, cancels the attempt and fences its publication and success; the indexer also checks its lease
deadline at publication boundaries.

The builder works from one inventory with the effective exclusions and include overrides. `BuildProgress` carries
the phase and counts of processed files and bytes, extracted symbols and uploaded bytes, under a monotonically
increasing sequence. A report goes out every `CORFEDO_HEARTBEAT_MS` (the configured value, not Control's
acknowledged interval) when the counters differ from the last accepted report. When execution ends the indexer
sends one last report with the final counters and waits for it before it writes the completion, unless the
counters were already accepted or the attempt is cancelled. A failed last report is not retried, so Control may
receive the completion without the final counters. A lease decision other than `ACCEPTED` cancels the attempt.
Successful empty and disabled datasets stay distinct from parser recovery and failure.

Claims, renewals and progress reports retry on the same errors that end a session, a progress report at its next
interval; see [node lifecycle](node-lifecycle.md#losing-and-regaining-control).

## Publication

A build publishes its shards, its credentials dataset and, when dependencies are enabled, its dependencies
dataset first, and its manifest last. The credentials dataset is always published, also when nothing was found or
masking is off. Every object is immutable.

- `max_output_bytes` covers every member and the manifest together. Before any upload the indexer checks the
  member count (at most 4,096 besides the manifest), each object (at most 256 MiB) and the total. Output beyond
  them fails the attempt as `RESOURCE_LIMIT`.
- Engine encoders enforce the dataset and metadata bounds. Storage verifies the streamed bytes against the
  bounded descriptors.
- A publication failure fails the attempt.
- Cancellation can leave immutable, unaccepted objects. Local copies check cancellation between bounded buffers
  and before commit; S3 checks around transfer units, and an already-issued conditional request can finish
  remotely. Such objects grant no activation: only the platform accepts a completion and activates content.

Deployments must enforce finite storage quotas with headroom for interrupted writes.

## Completion

A completion report carries a stable completion UUID and the attempt's original authority. The indexer writes it
to a private checksummed outbox in `CORFEDO_DATA_DIR` and flushes it before sending. One live unacknowledged
report keeps its slot in the `REPORTING` phase; its outbox entry and slot count once against pending capacity.
Startup removes interrupted staging under the exclusive process lock.

At most two reports are in flight, one per record, in order of their due times. Transient errors back off
exponentially from `CORFEDO_RETRY_MS` to 30 seconds, with a stable jitter per report. Lease renewal continues
while a report waits. Once uploads and credential use have finished, credential expiry no longer cancels it.

| Decision | Effect |
| --- | --- |
| `RECEIVED` | Control owns durable processing. This is not validation or publication. The report is retired, renewal stops and the slot is released. |
| `ALREADY_ACCEPTED` | Retired and counted as a completed build. Handed-over reports have their own local diagnostic counter. |
| `REJECTED`, `REVOKED`, `FAILURE_RECORDED`, `FENCED` | Retired. |
| `CONFLICT`, unknown or malformed | Evidence is kept and the indexer stops claiming. |

A fenced renewal alone never retires a report: a lost `RECEIVED` reply is resolved by replaying the exact
completion. After a restart the indexer replays its outbox without renewing the old incarnation's leases, cloning
or uploading. Published objects stay in shared storage after a report is retired.

## Failures

A build that fails reports `BuildFailure` with a kind (`FETCH`, `EXTRACTION`, `STORAGE`, `CANCELLED`,
`RESOURCE_LIMIT`, `INTERNAL`) and diagnostics. A build that cannot fit the indexer's build memory alone reports
`RESOURCE_LIMIT` with `build-resource-budget`; see [memory](../operations/memory.md#indexer-build-memory).

## Repository cache purges

`ListCachePurges` returns the repository cache entries indexers must delete. The feed is the same for every
indexer; see [storage](../operations/storage.md#indexer-repository-cache) for how an indexer applies it.

## Stopping

An indexer sends Control nothing when it stops; see [readiness and
shutdown](../operations/readiness-and-shutdown.md#stopping-an-indexer).
