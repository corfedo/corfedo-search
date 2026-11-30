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
| `EngineQuery` | `query.proto` | search nodes | platform Gateways | `Search`, `Tally`, `Hydrate`, `LookupSymbols`, `FindUsages` |
| `EngineContent` | `content.proto` | search nodes | platform Gateways | `ReadFile`, `ListSymbols`, `ListTree`, `ReadChunks` |

`common.proto` and `indexer.proto` hold shared messages. The search listener also serves `grpc.health.v1.Health`,
an inexpensive liveness service. Every connection is mutual TLS between SPIFFE identities; see [identity and
TLS](../operations/identity-and-tls.md). Only the trusted platform supplies resolved tenant and repository
scopes, and an empty repository scope denies access.

[Node lifecycle](node-lifecycle.md) describes the lifecycle and fleet calls, and [builds and
completion](builds-and-completion.md) the build calls.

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
| Protocol version | `corfedo_protocol::SEARCH_PROTOCOL_VERSIONS`, `INDEXER_PROTOCOL_VERSIONS` | 1 | Wire version, per role. |
| Artifact format | `corfedo_shard::FORMAT_VERSION` | 1 | Layout of persisted artifacts, in `ArtifactReference.format_version`. |
| Build output revision | `corfedo_indexer::OUTPUT_REVISION`, `MIN_READ_OUTPUT_REVISION` | 1, 1 | Which output the same commit and inputs build to. |
| Release | Workspace version in `Cargo.toml` | SemVer | The engine release and the package version. |

**Protocol version and artifact format.** At registration a node lists `supported_protocol_versions` and
`supported_artifact_formats`. Control answers an accepted registration with one `EngineCompatibilitySelection`
(`protocol_version`, `artifact_format`), or rejects it with `UNSUPPORTED_PROTOCOL` or
`UNSUPPORTED_ARTIFACT_FORMAT`. The node checks that the selection is one it implements. A search node refuses an
assigned artifact whose format it does not load.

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
| `ModuleIndexBaseBytes` | 1 MiB | Base slack each module index in service keeps. |
| `ModuleIndexBuildBytes` | 104 MiB | Transient memory of a module index rebuild. |
| `ModuleIndexDecodedPerShareByte` | 3 | Decoded bytes of module records per byte of module share. |

[Memory](../operations/memory.md) explains how the memory constants are charged.

## Test platform

`tests/runtime` holds a controlled platform that implements the Control services for integration tests. It is a
test fixture, not a production placement implementation; production deployments need a platform that implements
the lifecycle, fleet and build services.
