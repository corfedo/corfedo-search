# Node lifecycle

This page describes how a node registers with Control and keeps its session, and how a search node receives
assignments and reports readiness. Read it when you implement Control's side of the protocol or need to know what
a node does when Control is unreachable or sends something the node refuses.

## Registration

A node's stable ID comes from its [workload certificate](../operations/identity-and-tls.md). Each process creates
a new UUID incarnation and uses it in every call: registration, heartbeats, the assignment watch, claims,
renewals and readiness reports.

Registration is the only place a node states what it can do. A limit whose violation would make the node refuse
or fail Control's work is either a [protocol constant](overview.md#protocol-constants) or a capability in
`RegisterNodeRequest`. Both roles report protocol versions, artifact formats, storage backends, release and
`zone`. A search node adds `SearchCapacity`, which Control admits placements against:

| Field | Value |
| --- | --- |
| `managed_memory_bytes` | The memory loads may use; see [memory](../operations/memory.md). |
| `max_disk_bytes` | `CORFEDO_MAX_DISK_BYTES`. |
| `max_concurrent_loads` | `CORFEDO_LOADS`. |
| `max_assignments` | `CORFEDO_MAX_ASSIGNMENTS`. |
| `max_artifact_bytes` | The smaller of `CORFEDO_TRANSFER_BYTES` and the 256 MiB artifact bound. |
| `min_output_revision` | The oldest build output revision the node loads; see [versions](overview.md#versions). |

An indexer reports `slots`, `max_build_memory_bytes`, its repository `cache_id` and the `output_revision` it
produces. A registered incarnation cannot change its capabilities: Control fences a re-registration of the same
incarnation with another request. Control must keep snapshot, routing and assignment revisions durable across
leader changes and reconnects.

## Heartbeats and calls

Control's acknowledgement sets the heartbeat interval, validated at 10 to 60,000 ms; until then the node uses
`CORFEDO_HEARTBEAT_MS`. A search node sends its first heartbeat right after an accepted registration, or one
interval later when Control accepted no heartbeat in the previous session. An indexer's heartbeat carries its
occupied slots and the phase of each active build.

Connecting to Control (name resolution, TCP and TLS) is given up after 5 s, or after `CORFEDO_RPC_TIMEOUT_MS`
when that is shorter; the retry opens a new connection. `CORFEDO_RPC_TIMEOUT_MS` bounds the wait for response
headers on an open connection and is sent as the call's deadline. It does not bound the response body.

## Losing and regaining Control

A transient status, `Unauthenticated` (for example after a revocation) or a dropped connection that ends a call
without a gRPC status (`UNKNOWN`, `INTERNAL`, `CANCELLED`) ends the session. The node is unready and registers
again, waiting `CORFEDO_RETRY_MS` first and doubling up to 5 s (or up to `CORFEDO_RETRY_MS` when that is longer).
Each wait is shortened by a random share of up to 20 % so that nodes do not register in the same instant.
Meanwhile a search node keeps serving its loaded artifacts, and an indexer keeps its active attempts and durable
reports.

## Assignments

A search node reads its full desired state from `WatchAssignments`. The watch carries authentication but no unary
deadline; its establishment is bounded separately, and reconnecting it does not reset the heartbeat schedule.
Watch reading, serial reconciliation and readiness reporting run independently of heartbeats and are joined at
shutdown and re-registration.

A set arrives as `AssignmentPart`s 0 to `part_count` − 1 in order and takes effect at its last part. Part 0 drops
an incomplete set. A part that breaks the placement rule or the order refuses the set as `invalid-assignment`,
and the node waits for the next part 0.

The node validates a whole snapshot before its authority changes; an identical replay at the same revision
changes nothing. It refuses the whole snapshot for a conflicting snapshot at the same revision, an older revision
or a stale placement (`stale-assignment`), more entries than `CORFEDO_MAX_ASSIGNMENTS` (`assignment-capacity`), a
duplicate entry, partitions of one build that disagree, parts out of order, or an authority record over 64 MiB
(`authority-capacity`). The node then keeps serving what it holds, logs the cause, and reports `refusal` (the
revision and a diagnostic code) until it accepts a later snapshot.

A problem with one entry refuses only that entry: a malformed entry, a format or size beyond `max_artifact_bytes`
(`artifact-limits`), a storage backend the node lacks (`storage-backend`), or another reference under an artifact
ID the node holds (`invalid-assignment`). The entry reports `FAILED` with the code. A build loads only with all
its partitions: the other partitions of a build with a refused partition are refused with its code, and when a
snapshot omits one of a build's declared partitions, the partitions that are present are refused with
`invalid-assignment`. Control does not move refused entries.

A placement kept identical from the accepted snapshot stays valid. Any other placement needs an assignment
revision after the accepted snapshot's revision and at most the incoming one: Control writes a changed
placement's assignment revision as the snapshot revision it moves the node to. A node can hold several builds of
one repository at their own assignment revisions. The accepted snapshot is kept in the node's [authority
record](../operations/storage.md#authority-record).

## Readiness reports

A placement is `LOADING`, `READY` or `FAILED`. A readiness entry echoes the placement's artifact ID and
assignment revision, never its full reference. `READY` means that this artifact, at this assignment revision, is
published and serves requests that pin its build; a build is published only with all its partitions. How loads
run and publish is described in [loads and
publication](../operations/readiness-and-shutdown.md#loads-and-publication). After a process start a tenant's
placements stay `LOADING` until the loads of its first snapshot have ended (installed, failed or withdrawn) and
its module index built from them is in service, so a restart reports a tenant ready once, not build by build.
Later placements are ready when loaded. Partition 0 placements also carry the tenant's module index state:

- while the first rebuild is refused (`load-memory-capacity`) or fails, they report `FAILED` with its code;
- while a later rebuild is refused for capacity, loaded ones whose build the index in service lacks report
  `FAILED` with `load-memory-capacity`;
- module records that do not decode report `invalid-artifact`, and records above their declared module share
  `load-memory-estimate`.

A placement whose own load failed reports that failure. Reports carry diagnostic codes and retry disposition,
never backend errors.

A search node sends a full report when its session starts and when its readiness changes, as one client-streaming
`ReportReadiness` call in parts of at most 1 MiB, each entry whole in one part. Control applies it when the
stream ends. While readiness still equals the last accepted report, each heartbeat carries that report's
generation, which renews freshness. A heartbeat that finds changed readiness carries generation 0 and triggers a
new report. When the call fails with an error that ends a session (see [losing and regaining
Control](#losing-and-regaining-control)), or Control answers generation 0 with `incarnation_accepted` set, the
report is sent again at the next heartbeat. An answer with `incarnation_accepted` unset, or any other error,
fails the control session, and the node stops as described in [readiness and
shutdown](../operations/readiness-and-shutdown.md#stopping-a-search-node). During a publication the heartbeat
keeps the last generation, and the publication signals the change when it finishes.

## Stopping

A search node calls `StopNode` when it stops; an indexer sends nothing. Control never asks a node to stop. See
[readiness and shutdown](../operations/readiness-and-shutdown.md).
