# Engine protocol overview

The engine protocol is the internal gRPC contract between Corfedo Platform and the engine's search nodes and
indexers. This page covers the services, who owns the bindings and which version number changes when. Read it
before you change a `.proto` file or the platform's engine integration.

The engine services are not a public API: SDKs and `corfedo-cli` use the platform's public API only.

## Services

| Service | File | Hosted by | Called by | Calls |
| --- | --- | --- | --- | --- |
| `EngineNodeLifecycle` | `node.proto` | Control | both roles | `RegisterNode`, `Heartbeat`, `StopNode` |
| `EngineFleet` | `fleet.proto` | Control | search nodes | `WatchAssignments`, `ReportReadiness` |
| `BuildCoordinator` | `indexing.proto` | Control | indexers | `ClaimBuilds`, `RenewBuildLease`, `ReportBuildProgress`, `CompleteBuild`, `ListCachePurges` |
| `EngineQuery` | `query.proto` | search nodes | platform Gateways | `Search`, `ModuleStatistics`, `RankModules`, `Tally`, `Hydrate`, `LookupSymbols`, `FindUsages` |
| `EngineContent` | `content.proto` | search nodes | platform Gateways | `ReadFile`, `ListSymbols`, `ListTree`, `ReadChunks` |

`common.proto` and `indexer.proto` hold shared messages. The search listener also serves `grpc.health.v1.Health`,
an inexpensive liveness service. Every connection is mutual TLS between SPIFFE identities; see [identity and
TLS](../operations/identity-and-tls.md). Only the trusted platform supplies resolved tenant and repository
scopes, and an empty repository scope denies access.

[Node lifecycle](node-lifecycle.md) describes the lifecycle and fleet calls, and [builds and
completion](builds-and-completion.md) the build calls.

### Module ranking across nodes

A file's rank depends on the rank of its module, and a node ranks only the modules of the builds a request pins.
When a search's pinned builds are spread over several nodes, the caller ranks the modules first, so that every node
ranks them alike. A search that one node answers needs nothing more and stays one `Search` call.

A group is the pins the caller sends to one node. Send each group the same scope, query and pins in all three
calls:

1. `ModuleStatistics` to every group. Each answers with a statistics part. When no part has terms (every part's
   `document_frequencies` is empty), the query has nothing to rank: skip `RankModules` and send each `Search` an
   empty `module_ranking`.
2. `RankModules` to every group, with the parts of all groups, forwarded unchanged. Each answers with up to
   `MaxRankedModules` modules as order keys. A key names one module, and the repository ID and directory decode
   from it (see `query.proto`).
3. Merge the lists of all groups by order key, compared as unsigned bytes, lowest first, and keep the first
   `MaxRankedModules`. A module's rank is its position in this cut, from 0. Then send `Search` to every group with a
   `module_ranking` of the modules of its own repositories and their ranks, the same on every page.

`ModuleStatistics` and `RankModules` return a complete part or list, never a partial one. Both answer
`missing_builds` when the node does not hold the module index of a pinned build, which includes a node where the
tenant's first loads have not ended, `invalid_query` as `Search` does, and `no_progress` when a step stops on its
budget, step deadline or cancellation. A file `Search` without a supplied ranking answers `missing_builds` the
same way when its query has a module text. A `missing_builds` answer of these three calls comes before the step
spends any work. `RankModules` answers `INVALID_ARGUMENT` for parts that do not belong together, such as parts of
another ranking revision or query, or a repository in two parts, and for more than 10,000 parts or more than
10,000 `names` entries over all parts. `Search` answers `INVALID_ARGUMENT` for a ranking of more than
`MaxRankedModules` modules, a rank of `MaxRankedModules` or more, ranks that do not ascend, a module listed twice
or a module outside its pinned repositories.

Each `SearchPage` states in `module_ranking` which ranking it used: `NODE` for its own, `SUPPLIED` for the
request's, an empty one included. A node that implements only protocol version 1 ignores a supplied ranking. When
you supplied one, drop a page that does not state `SUPPLIED`. A node that serves these calls lists protocol
version 2.

## Binding ownership

The seven files in `proto/corfedo/engine/v1/` are the source of truth for the package `corfedo.engine.v1` and the
C# namespace `Corfedo.Engine.Protocol.V1`. Two bindings are generated from them:

- **Rust.** `corfedo-protocol` is the only crate with a build script that generates code. It holds the
  protobuf DTOs, the gRPC bindings, the descriptor set and validated mappings into domain types. It uses a
  pinned, vendored `protoc`. Domain crates do not depend on protobuf; `corfedo-runtime` and `corfedo-host` map
  DTOs into domain inputs and enforce resource, authorization and lifecycle policy.
  `scripts/check-layout.py` checks both rules.
- **.NET.** `dotnet/Corfedo.Engine.Protocol` compiles the same files into the `Corfedo.Engine.Protocol` package
  for .NET Standard 2.0: messages, gRPC clients and server bases, and `EngineLimits`. Its version is the
  workspace version in `Cargo.toml`. The package is FSL-1.1-ALv2, like the rest of this repository.

Corfedo Platform consumes the package through a pinned `PackageReference` and maps the DTOs to its own operation
contracts. It owns its internal role transports and the public API. The [package
consumer](../../tests/dotnet/Corfedo.Engine.Protocol.Tests/README.md) checks the package the same way, without
proto inputs or project references.

## Versions

Four numbers describe compatibility. Each changes for its own reason, and none follows from another.

| Number | Source | Current | Meaning |
| --- | --- | --- | --- |
| Protocol version | `corfedo_protocol::SEARCH_PROTOCOL_VERSIONS`, `INDEXER_PROTOCOL_VERSIONS` | search 1 and 2, indexer 1 | Wire version, per role. |
| Artifact format | `corfedo_shard::FORMAT_VERSION` | 1 | Layout of persisted artifacts, in `ArtifactReference.format_version`. |
| Build output revision | `corfedo_indexer::OUTPUT_REVISION`, `MIN_READ_OUTPUT_REVISION` | 2, 2 | Which output the same commit and inputs build to. |
| Release | Workspace version in `Cargo.toml` | SemVer | The engine release and the package version. |

**Protocol version and artifact format.** At registration a node lists `supported_protocol_versions` and
`supported_artifact_formats`. Control answers an accepted registration with one `EngineCompatibilitySelection`
(`protocol_version`, `artifact_format`), or rejects it with `UNSUPPORTED_PROTOCOL` or
`UNSUPPORTED_ARTIFACT_FORMAT`. The node checks that the selection is one it implements. A search node refuses an
assigned artifact whose format it does not load. Search version 2 adds the [module ranking
calls](#module-ranking-across-nodes) and the supplied ranking on `Search`. A search node of this release lists 1
and 2, and serves the same calls whichever version Control selects.

**Build output revision.** `OUTPUT_REVISION` is incremented with every change that builds the same commit and
inputs to different artifacts, and with no other change. Such changes include extraction, the credential
catalogue, path trait rules, what file records store, path stems, the names symbols declare, and an artifact kind
or format. `crates/corfedo-indexer/tests/output_revision.rs` fails when its corpus output changes without an
increment. An indexer reports the revision it produces in `IndexerCapabilities.output_revision`, and each
`BuildManifest.output_revision` records it. The platform rebuilds every repository when its target revision
changes.

`MIN_READ_OUTPUT_REVISION` is the oldest output revision whose artifacts this release's search nodes load. It
rises when a release stops reading older output. A search node reports it as
`SearchCapacity.min_output_revision`, Control serves no build below it, and a node that cannot load the oldest
revision Control serves is rejected with `UNSUPPORTED_OUTPUT_REVISION`.
`crates/corfedo-host/tests/search_min_read_output.rs` loads a committed build at this revision.

**Release.** `RegisterNodeRequest.engine_release` carries the release version. Version numbers on the wire and in
persisted formats are independent of it.

## Protocol constants

A limit whose violation would make a node refuse or fail Control's work is either a protocol constant or a
capability the node registers. The C# package ships the constants as `EngineLimits`, and
`crates/corfedo-protocol/tests/parts.rs` checks each against its Rust constant.

| `EngineLimits` | Value | Meaning |
| --- | --- | --- |
| `MaxMessageBytes` | 4 MiB | Encoded bytes of one unary or stream message. |
| `MaxNodeAssignments` | 16,384 | Shard placements a search node may register. |
| `MaxEntryBytes` | 1,000 | Framed bytes of one assignment entry. |
| `PartBytes` | 1 MiB | Encoded bytes of one assignment or readiness part. |
| `MaxParts` | 16 | Parts of one assignment set; any set within `MaxNodeAssignments` fits. |
| `MaxRepositoryNameBytes` | 256 | UTF-8 bytes of a build assignment's repository name. |
| `ShardLoadBytes` | 869,632 | Transient memory of a shard load. |
| `MaxRankedModules` | 100 | Modules of one module ranking list. |

[Memory](../operations/memory.md) explains how the memory constants are charged.

## Test platform

`tests/runtime` holds a controlled platform that implements the Control services for integration tests. It is a
test fixture, not a production placement implementation; production deployments need a platform that implements
the lifecycle, fleet and build services.
