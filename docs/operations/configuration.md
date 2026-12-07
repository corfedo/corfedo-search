# Configuration

This page lists every setting of the `corfedo-engine` executable, with its default and bounds, and how a start
validates them. Read it when you deploy a search node or an indexer or render their environment from an
installer.

## Roles and variables

`corfedo-engine` runs one role per process, selected by subcommand: `search` runs a search node that serves the
platform's search and content calls, and `indexer` runs an indexer that claims build attempts. Both need a
platform that implements the engine's [Control services](../protocol/overview.md#services), Unix process groups,
and a writable private runtime directory per process. The indexer also needs Git on its `PATH`. S3 storage needs
a build with `--features s3` (or `--all-features`); the [container image](container.md) contains such a build.

A role reads its configuration only from `CORFEDO_*` environment variables. The variable of a setting is
`CORFEDO_` and the setting's name in upper case: `max_memory_bytes` is `CORFEDO_MAX_MEMORY_BYTES`. `--log` or
`CORFEDO_LOG` is a tracing filter, `info` by default.

```sh
set -a; . ./search.env; set +a
cargo run --locked -p corfedo-host -- search
```

`search.env` is an env file: one `NAME=value` line per variable, the value unquoted. `set -a` exports what the
shell reads from it, and `docker run --env-file` and a Compose `env_file` read the same lines.

## Validation

- A setting without a default is required. A start without required variables fails and names every missing
  one.
- A variable with an empty value counts as not set: a required one is missing and another one takes its
  default.
- Every `CORFEDO_*` variable must be one the role reads. Any other name fails the start, also with an empty
  value; a search node setting is unknown to an indexer and the reverse. On Kubernetes set
  `enableServiceLinks: false`, because a Service named `corfedo-…` otherwise adds `CORFEDO_…_SERVICE_HOST`
  variables to the pod.
- Numbers are decimal integers, `force_path_style` is `true` or `false`, and lists are comma-separated without
  empty items; spaces around an item are dropped.
- A value that does not parse, a value outside its bounds, a malformed endpoint or SPIFFE ID, a relative path
  and an unsupported storage backend fail the start with the variable's name.
- `platform_endpoint` and `advertised_endpoint` must use HTTPS.

## Shared settings

Both roles read these variables:

| Variable | Default | Meaning |
| --- | --- | --- |
| `CORFEDO_PLATFORM_ENDPOINT` | required | HTTPS endpoint of Control. |
| `CORFEDO_IDENTITY_CERTIFICATE` | required | Absolute path of the node's X.509-SVID; see [identity and TLS](identity-and-tls.md). |
| `CORFEDO_IDENTITY_KEY` | required | Absolute path of the certificate's private key. |
| `CORFEDO_TRUST_BUNDLE` | required | Absolute path of the CA bundle that peer certificates chain to. |
| `CORFEDO_CONTROL_IDS` | required | 1 to 64 SPIFFE IDs accepted as Control. |
| `CORFEDO_ZONE` | none | The node's failure domain, 1 to 64 UTF-8 bytes without control characters. Control spreads replicas across zones. |
| `CORFEDO_DATA_DIR` | required | Absolute path of the process's runtime directory. |
| `CORFEDO_HEARTBEAT_MS` | 1000 | Heartbeat interval until Control's acknowledgement sets one, 10–60000. |
| `CORFEDO_RPC_TIMEOUT_MS` | 15000 | Longest wait for the response headers of one Control call, 10–60000. |
| `CORFEDO_RETRY_MS` | 1000 | First wait before a retry, 10–60000. |
| `CORFEDO_SHUTDOWN_MS` | 10000 | Grace of an indexer's stop, 100–300000. A search node does not use it. |
| `CORFEDO_STORAGE_BACKENDS` | required | Names of 1 to 16 [storage backends](storage.md#storage-backends). |

A runtime directory has an exclusive process lock: never share one between processes, and never delete its
authority or outbox records.

```dotenv
CORFEDO_PLATFORM_ENDPOINT=https://control.example.internal:8444
CORFEDO_IDENTITY_CERTIFICATE=/var/run/corfedo/identity/tls.crt
CORFEDO_IDENTITY_KEY=/var/run/corfedo/identity/tls.key
CORFEDO_TRUST_BUNDLE=/var/run/corfedo/identity/ca.crt
CORFEDO_CONTROL_IDS=spiffe://corfedo.local/profile/combined,spiffe://corfedo.local/profile/control
CORFEDO_ZONE=eu-central-1a
CORFEDO_DATA_DIR=/var/lib/corfedo/node
CORFEDO_STORAGE_BACKENDS=shared
CORFEDO_STORAGE_SHARED_KIND=local
CORFEDO_STORAGE_SHARED_ROOT=/var/lib/corfedo/storage
```

## Search node settings

| Variable | Default | Meaning |
| --- | --- | --- |
| `CORFEDO_LISTEN` | `0.0.0.0:8443` | Socket address of the search listener. |
| `CORFEDO_ADVERTISED_ENDPOINT` | required | HTTPS endpoint Gateways dial; it reaches the listener. |
| `CORFEDO_GATEWAY_IDS` | required | 1 to 64 SPIFFE IDs accepted as callers of the search listener. |
| `CORFEDO_LOADS` | required | Loads that download at once, 1–64. Loads from the node's cache run beside them, up to one per core. |
| `CORFEDO_TRANSFER_BYTES` | required | Bytes that running downloads may transfer together, from 1 byte to 4 GiB, at most `max_memory_bytes` and `max_disk_bytes`. |
| `CORFEDO_MAX_MEMORY_BYTES` | required | Memory envelope of the node; see [memory](memory.md). |
| `CORFEDO_MEMORY_HEADROOM_BYTES` | a third of `max_memory_bytes` | Memory kept for the runtime, queries and the allocator. Together with the [overlap pool](memory.md#search-node-envelope), a tenth of `max_memory_bytes`, it must leave loads some memory. |
| `CORFEDO_MAX_DISK_BYTES` | required | Bytes of the [artifact cache](storage.md#search-node-artifact-cache) under `data_dir`. |
| `CORFEDO_MAX_ASSIGNMENTS` | required | Shard placements of one snapshot, 1–16384. |
| `CORFEDO_COMPUTE_SLOTS` | required | Requests, search workers and compaction workers that compute at once, 1–256; see [RPC execution](rpc-and-telemetry.md). The module ranking calls run on their own ranking slots, one per 8 compute slots and at least one. |
| `CORFEDO_COMPUTE_QUEUE` | 8 | Requests that wait for a compute slot, 0–4096. As many module ranking calls wait for a ranking slot. |
| `CORFEDO_QUERY_THREADS` | 8 | Threads of one search, 1–256. |
| `CORFEDO_TENANT_WORKERS` | a quarter of `compute_slots`, at least 1 | Extra search workers of one tenant, 0–256. |
| `CORFEDO_EVICTION_GRACE_MS` | 1000 | Time an artifact that is no longer assigned stays cached, 0–300000. |
| `CORFEDO_COMPACTION_MS` | 1000 | Interval of the superindex and module index compaction check, 10–60000. |

```dotenv
CORFEDO_ADVERTISED_ENDPOINT=https://search-0.search.corfedo.svc:8443
CORFEDO_GATEWAY_IDS=spiffe://corfedo.local/profile/combined,spiffe://corfedo.local/profile/gateway
CORFEDO_LOADS=4
CORFEDO_TRANSFER_BYTES=536870912
CORFEDO_MAX_MEMORY_BYTES=4294967296
CORFEDO_MAX_DISK_BYTES=17179869184
CORFEDO_MAX_ASSIGNMENTS=1000
CORFEDO_COMPUTE_SLOTS=8
```

## Indexer settings

| Variable | Default | Meaning |
| --- | --- | --- |
| `CORFEDO_SLOTS` | required | Build attempts that run at once, 1–64. |
| `CORFEDO_MAX_BUILD_MEMORY_BYTES` | required | Working memory of all running builds, at least 256 MiB; see [memory](memory.md#indexer-build-memory). |
| `CORFEDO_GIT_TIMEOUT_MS` | required | Bound of one Git command, 100–3600000. |
| `CORFEDO_RENEWAL_MS` | 5000 | Lease renewal interval, 10–60000. |
| `CORFEDO_MAX_PENDING_RESULTS` | 100 | Running attempts and undelivered terminal records together, `slots`–100000. |
| `CORFEDO_GIT_CA_BUNDLE` | Git's default trust store | Absolute path of a PEM CA bundle for private HTTPS Git hosts; it must be an existing file at startup. |
| `CORFEDO_REPOSITORY_CACHE_MAX_BYTES` | no cache | Bytes all cache entries may hold, at least 64 MiB. |
| `CORFEDO_REPOSITORY_CACHE_MIN_FREE_DISK_BYTES` | no cache | Free bytes kept on the cache's filesystem. |
| `CORFEDO_REPOSITORY_CACHE_MAX_IDLE_HOURS` | no cache | Hours after which an unused entry is removed, 1–8760. |

The three repository cache variables are set together or not at all; see [the repository
cache](storage.md#indexer-repository-cache).

```dotenv
CORFEDO_SLOTS=4
CORFEDO_MAX_BUILD_MEMORY_BYTES=536870912
CORFEDO_GIT_TIMEOUT_MS=600000
```

## Related pages

- [Identity and TLS](identity-and-tls.md): certificates, peer IDs and the listener.
- [Storage](storage.md): storage backends and the caches under `data_dir`.
- [Memory](memory.md): how the memory settings are charged.
- [Readiness and shutdown](readiness-and-shutdown.md): health checks and stop order.
- [RPC execution and telemetry](rpc-and-telemetry.md): compute admission, deadlines and logs.
- [Container image](container.md): running the roles in containers.
