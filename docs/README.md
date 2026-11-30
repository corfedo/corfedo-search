# Corfedo Search documentation

These pages describe the engine in this repository: how it is built, the internal protocol it speaks with Corfedo
Platform, and how to run its search nodes and indexers. Build and test commands are in
[CONTRIBUTING.md](../CONTRIBUTING.md#build-and-validation).

## Architecture

- [Architecture](architecture.md): the crates and the path from a checkout to a query answer.

## Engine protocol

- [Overview](protocol/overview.md): services, binding ownership, versions and protocol constants.
- [Node lifecycle](protocol/node-lifecycle.md): registration, heartbeats, assignments and readiness reports.
- [Builds and completion](protocol/builds-and-completion.md): claims, leases, publication and completion
  reports.

## Operations

- [Configuration](operations/configuration.md): every setting of both roles, with defaults and bounds.
- [Identity and TLS](operations/identity-and-tls.md): workload certificates, peers, reloading and expiry
  signals.
- [Storage](operations/storage.md): storage backends, the authority record and the node caches.
- [Memory](operations/memory.md): memory envelopes, charges and admission.
- [Readiness and shutdown](operations/readiness-and-shutdown.md): health checks, readiness probes and stop
  order.
- [RPC execution and telemetry](operations/rpc-and-telemetry.md): compute admission, deadlines, statuses and
  logs.
- [Container image](operations/container.md): running, contents, builds and publication.
