# Architecture

Corfedo Search is a Rust workspace that builds the `corfedo-engine` executable and the `Corfedo.Engine.Protocol`
package. This page maps the crates and follows a repository from checkout to a query answer. Read it first when
you start working in this repository.

## Crates

| Crate | Role |
| --- | --- |
| `corfedo-model` | Validated identities, build attempts, leases, immutable artifact manifests and content pins. |
| `corfedo-query` | Search AST, bounded validation, analysis and normalisation. |
| `corfedo-protocol` | Locally generated engine protobuf DTOs, gRPC bindings, descriptor set and validated domain mappings. |
| `corfedo-tokenizer` | Code, identifier and path analyzers for module evidence and the module ranking. |
| `corfedo-extract` | 23 language walkers, source classification and declaration geometry. |
| `corfedo-deps` | Ecosystem parsers with declared and installed evidence, including Pulumi Git and local package declarations. |
| `corfedo-module-extract` | Structured module metadata from shared source evidence, and the module index a build writes from it. |
| `corfedo-shard` | Deterministic version 1 artifacts, bounded decoding and mmap snapshots. |
| `corfedo-storage` | Confined local storage and optional conditional S3 storage. |
| `corfedo-indexer` | Shared inventory, bounded partitioned builds and `corfedo-index`. |
| `corfedo-scoring` | Pure structural signals and stable lexicographic ranking. |
| `corfedo-compaction` | What the segment merges of the superindex and the module index share: the overlap pool, the charge moves of a commit and the merge threads, which stop on request. |
| `corfedo-search` | Coherent artifact snapshots, bounded matching, pagination and content APIs. |
| `corfedo-discovery` | Per-tenant module indexes of the builds' module index segments, their merges, and the module ranking a search uses. |
| `corfedo-runtime` | Validated settings, trusted clients, durable records and bounded compute. |
| `corfedo-host` | The `corfedo-engine` executable selecting the `search` or `indexer` role. Its `search` module holds assignment reconciliation, the verified cache and gRPC services; its `indexer` module holds Git acquisition, leases and immutable publication. |
| `corfedo-telemetry` | Structured runtime activity and W3C trace propagation. |

`dotnet/Corfedo.Engine.Protocol` is the .NET Standard 2.0 package with the engine messages and gRPC clients and
server bases; see [protocol overview](protocol/overview.md#binding-ownership).

The domain crates, all except `corfedo-protocol`, `corfedo-runtime`, `corfedo-host` and `corfedo-telemetry`, do
not depend on protobuf, gRPC, `corfedo-protocol`, `corfedo-runtime` or `corfedo-host`. `corfedo-runtime` and
`corfedo-host` hold the transport, configuration and process code. `scripts/check-layout.py` enforces these
boundaries.

## From checkout to query

**1. Build assignment.** An indexer claims a build attempt from Control. The assignment names an exact commit, a
lease, clone settings, an extraction policy and an output location. See [builds and
completion](protocol/builds-and-completion.md).

**2. Checkout and extraction.** The indexer fetches the exact commit (`corfedo-host`, optionally through its
repository cache) and `corfedo-indexer` takes one inventory of its files. From that inventory, `corfedo-extract`
parses declarations, `corfedo-deps` reads dependency files, `corfedo-module-extract` collects module evidence and
the credential scan records detected credentials, masking them when the policy asks.

**3. Artifacts.** `corfedo-indexer` cuts the searched files into partitions of bounded size and encodes each as a
shard with `corfedo-shard`: file records, stored content, symbols and posting indexes. Partition 0 also carries
the build's module index: its modules' evidence analyzed once into an inverted index of terms over four fields,
with each module's path, quality, category and field norms. The dependency and credential datasets are separate artifacts. `corfedo-storage`
publishes every artifact immutably to shared storage, then the manifest. The indexer reports completion through a
durable outbox; Control validates the build and decides whether to serve it.

**4. Loaded snapshot.** Control assigns shard placements to search nodes. A search node downloads each shard,
verifies its size and hash, maps it read-only and opens a reader. When every partition of a build is loaded, the
node publishes the build into its tenant's registry snapshot. `corfedo-search` adds each shard to the tenant's
superindex (inverted segments of content quadgrams and tails, symbol-name trigrams and language keys that point
to shards) as a one-shard segment that reads its keys from the shard, and adds each partition 0 to the tenant's
module index in `corfedo-discovery` as a one-build segment that reads the build's module index from the shard.
A background compactor merges both kinds of segments, in tiers of similar size while shards change; each merge
runs in a separate overlap pool of memory and is funded at commit by the segments it replaces and the shares
their shards declare, so a compaction needs no free managed memory. An assignment's desired sets are
staged against the serving registry and committed together. The node reports the placement `READY`. See [node
lifecycle](protocol/node-lifecycle.md).

**5. Query.** A platform Gateway calls the node with a resolved read scope, the exact build pins of the
repositories and a query AST. `corfedo-runtime` admits the call within the node's compute bounds, and
`corfedo-query` validates and normalises the AST. `corfedo-search` selects candidate shards from the superindex,
checks files against the query in the pinned builds, ranks them with `corfedo-scoring` and the module ranking of
`corfedo-discovery`, and returns a bounded page with a continuation. Content calls read files, symbols, trees and
chunks of a pinned build. See [RPC execution](operations/rpc-and-telemetry.md).

A file's score is its trait factor times its module factor times the sum of its evidence for each ranking term. A
declaration or definition of a query word adds to that term's evidence. Test and generated files get a trait factor
of 0.5 each unless the query asks for them, vendored and binary files 0.2 each, and the factors multiply. Files
directly in the best-ranked modules get a module factor above 1. `crates/corfedo-search/src/score.rs` holds the
formula.

Each request keeps the snapshot it started with, so later publications, removals and evictions never change a
running query.
