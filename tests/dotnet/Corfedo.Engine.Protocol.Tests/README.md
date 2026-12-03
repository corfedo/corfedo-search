# Engine package consumer

A standalone .NET 10 console conformance check using a normal pinned dependency:

```xml
<PackageReference Include="Corfedo.Engine.Protocol" Version="[0.0.3]" />
<PackageReference Include="Grpc.Net.Client" Version="[2.84.0]" />
```

It needs the compiled package and its runtime dependencies. It has no proto
inputs, generation tools, project references or paths to search/platform source.
`python3 scripts/check-package.py` copies it outside the repository, restores
from an isolated local package feed/cache, builds it and runs its conformance checks.

The package gate also starts a temporary Rust node with a multi-shard fixture.
The packaged .NET client makes authenticated HTTP/2 gRPC search, tally and
hydrate requests, traverses every page with explicit build pins, and checks
source content, a text query, tally counts and steps, read results, no-progress
results and scope errors. The node exits when the consumer finishes.

The check constructs an independent C# wire corpus, compares Rust-produced
messages with those expectations, writes C# messages for Rust verification and
checks generated client service paths and server bases. It covers UUIDs, the
full uint64 repository range, build attempts, lease timestamps/tokens, artifact
hashes, structured ASTs, optional presence, unknown enums, terminal outcomes,
worker activity and fleet assignment and readiness parts.

Platform adapters map engine DTOs into C# application contracts handled through
Mediator. This dependency belongs only to the platform's engine integration;
public SDKs and the public CLI consume the public API contracts.
