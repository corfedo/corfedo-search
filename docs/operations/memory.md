# Memory

This page explains how search nodes and indexers budget memory and what happens when it runs out. Read it when
you size nodes or investigate `load-memory-*` and `build-resource-budget` diagnostics.

Both roles account for the memory their owners declare and retain. This is not an RSS or allocator cap: validate
each deployment profile against process RSS, concurrent queries and allocator behavior, and use an OS memory
limit where available.

## Search node envelope

| Part | Size | Use |
| --- | --- | --- |
| `CORFEDO_MAX_MEMORY_BYTES` | configured | The node's admission envelope. |
| Headroom | `CORFEDO_MEMORY_HEADROOM_BYTES`, a third of the envelope by default | Runtime, authority and cache metadata, query work, allocator retention. |
| Compaction reserve | 1/32 of the envelope | Superindex compaction only. |
| Managed memory | the envelope less headroom and reserve | Loads, readers, segments and module indexes. |

The node registers managed memory as `managed_memory_bytes`, and Control admits placements against it using each
artifact's declared `resident_bytes` and the `EngineLimits` load constants. Compaction may also use the reserve,
so a node whose loads fill managed memory can still compact.

The headroom also covers small registry maps, `Arc` headers, ordinal tables and desired state. Desired state is
up to five copies of an assignment set (assembled, applied, recorded), each at most `max_assignments` × 1,000
bytes. An ordinal table takes about 17 bytes per slot of the tenant's ordinal universe, which compaction keeps
below about twice the live shards. Each addition or removal copies the table, and a request keeps its copy, so
the headroom covers one copy of the largest table per concurrent request: about 18 MB at 64 requests and 16,384
slots. On Linux with glibc, allocations of 128 KiB and more get their own mappings, so buffers freed after a load
return to the system.

## Charges

| Owner | Charged bytes |
| --- | --- |
| Shard load | Its `resident_bytes` plus `ShardLoadBytes` (869,632): content budgets of 8 bytes per file (800,000 at 100,000 files), a 4 KiB language key list (1,024 entries) and 64 KiB of fixed state (hashing, UTF-8, section table, posting layouts and encoder, owners). A cached shard needs only the key list and fixed state. |
| Loaded shard | Its reader (`size_of::<ShardReader>()` with its fixed layout) and its one-shard segment, both declared in `resident_bytes`. A build's partition 0 also declares twice its build's module share and keeps that part charged while loaded, without decoding the records. |
| Module share | ⌈3/8 × the build's decoded module records⌉ + 8 KiB, decoded with a 256-byte repository name. |
| Module index rebuild | `ModuleIndexBuildBytes` (104 MiB: the 32 MiB writer arena, index files in flight, segment serialization and queued documents), `ModuleIndexBaseBytes` (1 MiB) of base slack, and the largest `records payload + 3 × module share` among the chosen builds, for decoding one build at a time. At the end the base slack is split from the rebuild's charge. |
| Module index | The module shares its rebuild counted, of every partition 0 it chose (also those left out because their records do not decode), and its base slack. It retains at most those. |
| Module index build | What the build retains as it adds each build's records: compact module records, build pins, repository names and terms, and the index files, counting files still being written at twice their length and map entries at the B-tree's minimum node occupancy. The finished index is charged its records and pins, names, index space usage and ordinal map. |
| Superindex segment | Its struct plus the exact boxed shard-ordinal and encoded posting arrays. |
| Compaction | The new segment (struct, shard ordinals and the four family buffers, sized by a first merge pass), its `Arc` header and the merge scratch, reserved before writing. |

A shard whose reader and segment exceed its declaration fails with `load-memory-estimate`: the declaration needs
correcting. A rebuild leaves out, as `FAILED` with `load-memory-estimate`, a partition 0 whose module share
exceeds half of what it keeps. The builder commits when its open index files hold one writer arena and fails a
rebuild that would retain more than its shares and base slack. A withdrawn partition 0's share stays charged
until an index without its build is in service and the previous one is dropped; a rebuild starts only after that,
so at most two indexes hold a build's share.

## Admission

Memory decides only at admission, before downloading: a reservation holds the load's whole charge, shrinks after
preparation and passes retained charges on without a gap. Queued work is taken by descending charge, so once a
load waits for memory, transfer or disk, smaller loads behind it wait too. One module index rebuild runs per
tenant and takes a load slot. A tenant's first rebuild waits like a load; later rebuilds are still tried, since
they hold no transfer or disk, release withdrawn partition 0s' shares and replace a declared base slack.

A load that does not fit consumes no attempts and is checked again on every scheduler pass:

- `load-memory-capacity` (`FAILED`): the installed loads' declared bytes, each index's base slack and its charge
  exceed managed memory. It loads once removals free room.
- `load-memory-wait`: transient owners hold the memory (running loads and rebuilds, compaction, old requests,
  removed shards' segments). Its transfers do not restart, and the compactor reclaims removed shards' segments.

A new assignment does not enlarge the budget. Publication and removal reserve nothing, so a removal applies at
once on a full node, and a failed admission leaves the published snapshot intact. Cancellation does not release a
running blocking owner's reservation. Readers, segments and module indexes keep their charges until their last
owner, possibly an old request, drops. An empty published registry releases its superindex owners; old snapshots
keep theirs.

## Compaction

Compaction runs in its own task, checking every `CORFEDO_COMPACTION_MS`, so loads continue while it builds. While
a tenant's shards change it merges only similar sizes: segments form tiers of up to 8^k live shards, and the
smallest segments of a tier holding 8 are merged, up to the segment cap. A full compaction, which also drops
removed ordinals, waits until the shard set has been unchanged for 5 seconds or removed ordinals are half the
ordinal universe, and runs only when the tenant's segments fit the cap.

The segment cap is the reserve less the merge scratch, 8 bytes per ordinal. Work whose output exceeds the
one-shard segments its live shards declare, or whose reservation exceeds the reserve, is refused before it
allocates. A refused merge or rewrite is not selected again until its input segments change, and a refused full
compaction not until the tenant's shard set changes. A segment left without live shards is dropped when its last
shard is removed. When a load waits for memory, the compactor rewrites every segment holding removed shards, or
replaces it with one-shard segments of its live shards when the rewrite is refused. A compaction peaks at the new
segment plus scratch while old segments stay charged, including buffers retained by old requests. Merges build
outside node and registry locks and commit onto the current snapshot, skipping a commit whose merged segment with
a live shard is gone; loaded entries and active partitions get the same new ordinals.

## Sizing

Measured on one five-repository tenant of 4.0 GB in 709 shards, a compacted superindex takes 66 MB, about 16 to
24 MB per GB of indexed source (25 MB for Linux, 12 MB for dotnet/runtime); content quadgrams are 98 % of it.
One-shard segments take about 3 bytes per shard key (214 MB for the same tenant), and shards declare them, since
a restart loads every shard as a one-shard segment. A full compaction of that tenant takes 0.5 to 1.0 seconds on
an Apple M4 Pro.

The `runtime capacity` log line reports managed charges and mapped bytes; see
[telemetry](rpc-and-telemetry.md#telemetry).

## Indexer build memory

`CORFEDO_MAX_BUILD_MEMORY_BYTES` is one working-memory envelope shared by an indexer's running builds. Each build
reserves 8 MiB for its disk-backed inventory scan, then releases it and requests its full extraction and encoding
estimate. The estimate uses source sizes, parser eligibility, path and diagnostic metadata, the partition size
(or the largest text file when that is larger), enabled dataset limits and the module records of the searched
text files.

Admission is first in, first out, so larger builds are not bypassed indefinitely. A waiting attempt keeps its
slot and lease, and revocation cancels the wait. A build that cannot fit alone reports `RESOURCE_LIMIT` with
`build-resource-budget`. Blocking work keeps its charge through cancellation until extraction and encoding
return; the publication result keeps a smaller charge until its manifest, references and paths drop. The activity
log reports current and peak estimated bytes and waiting reservations. Git subprocesses, runtime, outbox and
upload buffers, inventory handles and allocator pages need separate headroom, and native parser allocations are
estimated from input sizes.
