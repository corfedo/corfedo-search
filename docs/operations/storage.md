# Storage

This page covers where the engine keeps data: the shared storage backends that hold build artifacts, and the
search node's and indexer's records and caches under `CORFEDO_DATA_DIR`. Read it when you configure local or S3
storage or size and maintain the disks of engine nodes.

## Storage backends

Indexers publish artifacts to shared storage and search nodes download them from it. `CORFEDO_STORAGE_BACKENDS`
lists the node's backends by name, and artifact references carry that name, never credentials or roots. A name is
1 to 128 ASCII letters, digits, `_` and `-`.

A backend's settings are the variables `CORFEDO_STORAGE_<NAME>_<SETTING>`, where `<NAME>` is the backend name in
upper case with `-` as `_`: the backend `shared` reads `CORFEDO_STORAGE_SHARED_KIND`, and `my-store` reads
`CORFEDO_STORAGE_MY_STORE_KIND`. Names that differ only in letter case or in `-` and `_` share variables, so a
list with two such names, or one name twice, fails the start. A storage variable of a backend the list does not
name is unknown, and a setting of the other kind fails the start.

| Setting | Kind | Default | Meaning |
| --- | --- | --- | --- |
| `KIND` | both | required | `local` or `s3`. |
| `ROOT` | `local` | required | Absolute path of the storage root. |
| `BUCKET` | `s3` | required | Bucket name, 3 to 63 lower-case letters, digits, `.` and `-`. |
| `REGION` | `s3` | required | Region, 1 to 64 UTF-8 bytes. |
| `PREFIX` | `s3` | empty | Key prefix, so several namespaces can share a bucket. At most 512 bytes of `/`-separated components that are not empty, `.` or `..`, without control characters, `\` or `:`; `installation/` with a trailing `/` is refused. |
| `ENDPOINT` | `s3` | the AWS endpoint of the region | An S3-compatible service; plain HTTP only on loopback. |
| `FORCE_PATH_STYLE` | `s3` | `false` | Path-style addressing, which most self-hosted stores need. |
| `CREDENTIALS_FILE` | `s3` | the default AWS credential chain | Absolute path of a credential file. |

```dotenv
CORFEDO_STORAGE_BACKENDS=shared
CORFEDO_STORAGE_SHARED_KIND=s3
CORFEDO_STORAGE_SHARED_BUCKET=corfedo-artifacts
CORFEDO_STORAGE_SHARED_PREFIX=installation
CORFEDO_STORAGE_SHARED_REGION=eu-central-1
CORFEDO_STORAGE_SHARED_CREDENTIALS_FILE=/etc/corfedo/s3-credentials.json
```

An `s3` backend needs an executable built with the `s3` feature. The credential file is JSON with `access_key`,
`secret_key` and an optional `session_token`. It is read at start, so rotating it needs a restart. Without a file
the default AWS credential chain applies: environment, web identity, container and instance metadata. The
platform reads the same values from its `Storage` settings, so a deployment renders one storage block into both.

Metadata calls use three SDK attempts, a 30-second operation timeout, 10-second attempt and read timeouts and a
3-second connect timeout. An upload or download may take 30 seconds plus one second per MiB of the object, and a
download whose body delivers nothing for 30 seconds is retried.

## Authority record

A search node's `authority.pb` in `CORFEDO_DATA_DIR` is one checksummed, versioned protobuf message, synced
before serving changes. It holds the accepted assignment snapshot, sorted by artifact ID, and the identity of
every other artifact the node holds: cached, awaiting deletion, loading, or named by a refused entry with other
content. An identity is dropped with the first accepted snapshot after the node let go of the artifact; a later
reference is downloaded and verified against its own checksum, so rebuilds do not accumulate identities. The
record is bounded at 64 MiB.

A corrupt record fails startup and is never reset silently. After a restart the node rebuilds its verified cache
but serves nothing until a snapshot for its new incarnation confirms authority. Search placements have no fence:
after a Control database restore, reset the search nodes' data directories.

## Search node artifact cache

The cache holds shards only, within `CORFEDO_MAX_DISK_BYTES`.

**Downloads.** Each download uses its own staging file and verifies the exact size and SHA-256. The node closes
the write handle, syncs the data and sets mode `0o444`, then admits the shard: its hash, identity and every
record and posting invariant. The data is renamed to a unique committed generation, and its provenance record is
persisted and the directory synced. A shard is hashed once, at admission. Before publication the loader opens the
shard (identity, records, strings and posting headers); equality of source and index is the builder's contract.

**Immutability.** Committed data is never opened for writing or truncated, and eviction only unlinks generations.
Readers own read-only file mappings, and an unlinked file stays valid until its last reader, also one held by an
old request, drops. External tools must not modify, truncate or rewrite cache files in place: that can cause an
access fault (`SIGBUS`) in the node.

**Recovery.** At start the node checks each committed record against its provenance (file type, size, container
bounds and identity record) without hashing. It removes records that fail or are of another kind, interrupted
staging and orphan files, and keeps provenance without opening readers. Cache records grant no serving authority
and cannot override the authority record.

**Eviction.** An artifact that is no longer assigned stays cached for `CORFEDO_EVICTION_GRACE_MS`. Grace eviction
rechecks the current assignment and detaches obsolete generations in batches of at most 32. Each batch syncs the
metadata removal before deleting data, then syncs the data removal. Deletion and directory syncs run outside the
serving-state lock. A re-added artifact never reuses a detached generation. Cleanup errors are logged and retried
on the next scheduler tick. Load preparations hold their cache files until opening finishes.

**Disk accounting.** Each running load reserves the cache bytes its downloads add, and a shard load also reserves
its bytes against `CORFEDO_TRANSFER_BYTES`. The disk budget counts committed generations, detached generations
until their deletion is durable and in-flight reservations. When the budget is full, grace eviction can delay a
replacement.

## Indexer repository cache

With its three `CORFEDO_REPOSITORY_CACHE_*` variables set, an indexer keeps one shallow repository per tenant
repository under `data_dir/repos`. Without any of them every build fetches into an empty private repository, and
a start with only some of them fails.

```dotenv
CORFEDO_REPOSITORY_CACHE_MAX_BYTES=21474836480
CORFEDO_REPOSITORY_CACHE_MIN_FREE_DISK_BYTES=10737418240
CORFEDO_REPOSITORY_CACHE_MAX_IDLE_HOURS=720
```

A cached build locks its entry, fetches the exact commit with `--depth=1` into `refs/corfedo/next`, and writes
its tree into the build's own checkout through a private index. The entry has no working tree, and its `HEAD`
never moves. The fetch contacts the remote with the assignment's credential even when the commit is already
cached. After a successful build the commit becomes `refs/corfedo/last`, which later fetches advertise so the
remote sends only the difference, and unreachable objects are pruned. When the direct fetch fails and the
assignment names a fetch ref, the build uses a private repository and the entry stays unchanged.

Entries are evicted whole, least recently used first, when the cache exceeds
`CORFEDO_REPOSITORY_CACHE_MAX_BYTES`, when the filesystem has less than
`CORFEDO_REPOSITORY_CACHE_MIN_FREE_DISK_BYTES` free, or after `CORFEDO_REPOSITORY_CACHE_MAX_IDLE_HOURS` without
use. An entry in use is skipped. Startup removes Git lock files and unfinished entries.

`data_dir/repos/cache-id` names the cache; a new or wiped directory gets a new ID. The indexer reports it as
`IndexerCapabilities.cache_id` (empty without a cache), and Control prefers that indexer for later builds of the
repositories it built.

**Purges.** With the cache on, the indexer polls `ListCachePurges` on its heartbeat interval while registered,
also while all slots are busy or it is draining. It deletes the listed entries (every entry of the tenant when no
repository is given), waiting for entries in use, and then stores the last applied sequence in
`data_dir/repos/purge-position`. A cache without a position stores the feed's latest sequence. When Control
reports the position as expired, every entry is deleted, the cache ID stays and the latest sequence becomes the
position. A page with `more` set is followed at once by the next call; a failure that ends the session is retried
on the next interval.
