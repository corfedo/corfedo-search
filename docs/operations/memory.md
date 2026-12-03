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
| Overlap pool | 1/10 of the envelope | Superindex and module index compactions in progress, and the segments they replaced while old requests still read them. |
| Managed memory | the envelope less headroom and the overlap pool | Loads, readers, segments and module indexes. |

The node registers managed memory as `managed_memory_bytes`, and Control admits placements against it using each
artifact's declared `resident_bytes` and the `EngineLimits` load constants. Loads never use the overlap pool, and
compaction never needs free managed memory, so a node whose loads fill managed memory can still compact.

The headroom also covers small registry maps, `Arc` headers, ordinal tables and desired state. Desired state is
up to five copies of an assignment set (assembled, applied, recorded), each at most `max_assignments` × 1,000
bytes. An ordinal table takes about 25 bytes per slot of the tenant's ordinal universe, which publication keeps
below about twice the live shards. Each addition or removal copies the table, and a request keeps its copy, so
the headroom covers one copy of the largest table per concurrent request: about 26 MB at 64 requests and 16,384
slots. On Linux with glibc, allocations of 128 KiB and more get their own mappings, so buffers freed after a load
return to the system.

## Charges

| Owner | Charged bytes |
| --- | --- |
| Shard load | Its `resident_bytes` plus `ShardLoadBytes` (869,632): content budgets of 8 bytes per file (800,000 at 100,000 files), a 4 KiB language key list (1,024 entries) and 64 KiB of fixed state (hashing, UTF-8, section table, posting layouts and encoder, owners). A cached shard needs only the key list and fixed state. |
| Loaded shard | Its reader (`size_of::<ShardReader>()` with its fixed layout) and its superindex share, both declared in `resident_bytes`. The superindex share is the most the shard's keys take in any merged segment. A build's partition 0 also declares its build's module share and keeps it charged while loaded. |
| Module share | Computed from the header of the build's module index (section 12 of its partition 0): 256 bytes, the index's term bytes, 5 bytes per term, 8 bytes per 16 terms, 14 bytes per term list and its posting bytes. It is the most the build's modules take in any merged module segment. |
| Superindex segment | Its struct and encoded posting arrays; a one-shard segment reads its keys from the shard and holds only its struct and language keys. It is charged to managed memory while the tenant's current superindex holds it, and to the overlap pool after a compaction replaced it. |
| Superindex slack | Per tenant, what each segment's live shards declare beyond the segment's bytes. A segment and its slack are charged the larger of two amounts: its live shards' superindex shares, or the segment's bytes. |
| Compaction | In the overlap pool, before writing: the merge scratch, then the larger of two amounts: the new segment (struct and the four posting arrays, sized by a first merge pass) with its `Arc` header and scratch, or the segments it replaces. A rewrite done in parts holds each part beside the parts built before it, and at the end the larger of its new segments and the segment it replaces. |
| Module segment | Its struct; a one-build segment reads the build's module index from the shard, and a merged segment holds its builds' module ranges and its own term index. It is charged like a superindex segment: to managed memory while the tenant's current module index holds it, and to the overlap pool after a compaction replaced it. |
| Module slack | Per tenant, what each module segment's loaded builds declare beyond the segment's bytes. A segment and its slack are charged the larger of the loaded builds' module shares and the segment's bytes. |
| Module compaction | In the overlap pool, before writing: the merge scratch (a stream per input, an entry per build and 32 bytes per module), then the larger of two amounts: the scratch with the new segment, sized by a measuring pass, or the segments it replaces. |

A shard whose reader, superindex share and module share exceed its declaration fails with `load-memory-estimate`:
the declaration needs correcting. Admission checks a partition 0's module index completely; one that is malformed
fails the load with `invalid-artifact`.

## Admission

Memory decides only at admission, before downloading: a reservation holds the load's whole charge, shrinks after
preparation and passes retained charges on without a gap. Queued work is taken by descending charge, so once a
load waits for memory, transfer or disk, smaller loads behind it wait too.

A load that does not fit consumes no attempts and is checked again on every scheduler pass:

- `load-memory-capacity` (`FAILED`): the installed loads' declared bytes and its charge exceed managed memory. It
  loads once removals free room.
- `load-memory-wait`: transient owners hold the memory (running loads, old requests, removed shards' postings and
  removed builds' terms in merged segments). Its transfers do not restart, and the compactor rewrites segments to
  free memory; see [compaction](#compaction).

A new assignment does not enlarge the budget. Publication and removal reserve nothing, so a removal applies at
once on a full node, and a failed admission leaves the published snapshot intact. A removed shard's superindex share
and a removed partition 0's module share are released at once, except the bytes of a merged segment beyond what
its remaining shards or builds declare. Those stay charged until the segment is rewritten. Cancellation does not release a
running blocking owner's reservation. Readers, segments and module indexes keep their charges until their last
owner, possibly an old request, drops. An empty published registry releases its superindex owners; old snapshots
keep theirs.

## Compaction

Compaction runs in its own task, checking every `CORFEDO_COMPACTION_MS`, so loads continue while it builds. It
runs on the node's compute slots; see [RPC execution](rpc-and-telemetry.md). Each segment compaction builds is at
most the segment cap, half the overlap pool, and compaction keeps a tenant in as few segments as that allows. A
tenant's segments are not merged until its first loads, those of the first assignment that places it on the node,
finish; then they are merged right away.
Later, while its shards change, only segments of similar size are merged. Once its shard set has been unchanged
for 5 seconds, its smallest segments are merged up to the cap and segments holding removed shards are rewritten.

Work whose new segment exceeds what its live shards declare or the segment cap, or whose reservation exceeds the
overlap pool, is refused before it allocates the segment, except that such a rewrite is done in smaller parts that
fit. Work whose commit its charges do not fund is refused too. Work that finds the pool or every compute slot in
use waits for a later check. Refused work is not selected again until one of its input segments is gone or loses
shards; a merge of fewer of the same segments may be. A segment left without live shards is dropped when its last
shard is removed. When a load waits for memory, the segments whose bytes exceed what their live shards declare are
rewritten, and their removed shards' postings are released. These rewrites wait in line with calls for a compute
slot.

The same policy compacts each tenant's module index, by its loaded partition 0s instead of shards, with the same
segment cap and overlap pool. A module compaction runs on the thread that holds its compute slot, and a rewrite of
a module segment is never split: it is never larger than the segment it replaces. When a load waits for memory,
module segments are rewritten only when the superindex's rewrites freed nothing, since superindex segments are the
larger and a load that still waits asks again.

## Sizing

Measured on one five-repository tenant of 4.0 GB in 709 shards, a compacted superindex takes 66 MB, about 16 to
24 MB per GB of indexed source (25 MB for Linux, 12 MB for dotnet/runtime); content quadgrams are 98 % of it.
On one tenant of 900 repositories in 3,656 shards (31.8 GiB of shards), the shards declare 1.34 GiB of superindex
share for a compacted superindex of 305 MiB, which one full compaction builds in under 3 seconds on 16 threads of a
Ryzen 7700X.

A tenant whose compacted superindex is larger than the segment cap, a twentieth of the envelope, keeps several
segments, and its searches take longer, since each looks up its keys in every segment. To keep the largest tenant
in one segment, size the envelope at least 20 times its compacted superindex: about 0.3 to 0.5 GB per GB of its
indexed source, or about 6 GiB for the 900-repository tenant above.

The `runtime capacity` log line reports managed charges, the overlap pool's charge and peak, and mapped bytes; see
[telemetry](rpc-and-telemetry.md#telemetry).

## Indexer build memory

`CORFEDO_MAX_BUILD_MEMORY_BYTES` is one working-memory envelope shared by an indexer's running builds. Each build
reserves 8 MiB for its disk-backed inventory scan, then releases it and requests its full extraction and encoding
estimate. The estimate uses source sizes, parser eligibility, path and diagnostic metadata, the partition size
(or the largest text file when that is larger), enabled dataset limits and the module evidence of the searched
text files.

Admission is first in, first out, so larger builds are not bypassed indefinitely. A waiting attempt keeps its
slot and lease, and revocation cancels the wait. A build that cannot fit alone reports `RESOURCE_LIMIT` with
`build-resource-budget`. Blocking work keeps its charge through cancellation until extraction and encoding
return; the publication result keeps a smaller charge until its manifest, references and paths drop. The activity
log reports current and peak estimated bytes and waiting reservations. Git subprocesses, runtime, outbox and
upload buffers, inventory handles and allocator pages need separate headroom, and native parser allocations are
estimated from input sizes.
