<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/corfedo-logo-dark.svg">
    <img src="docs/images/corfedo-logo-light.svg" alt="Corfedo" width="280">
  </picture>
</p>

<h1 align="center">Corfedo Search</h1>

<p align="center">
  <a href="https://github.com/corfedo/corfedo-search/actions/workflows/ci.yml"><img src="https://github.com/corfedo/corfedo-search/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-FSL--1.1--ALv2-blue.svg" alt="License: FSL-1.1-ALv2"></a>
  <a href="https://docs.corfedo.ai/"><img src="https://img.shields.io/badge/docs-docs.corfedo.ai-783B56.svg" alt="Documentation"></a>
</p>

<p align="center"><strong>The search engine behind Corfedo: one query across all your repositories.</strong></p>

[Corfedo](https://corfedo.ai) is a self-hosted code search and AI service. It indexes the repositories you choose
across your code hosts and answers searches and questions across them, for people and coding agents.
This repository holds its search engine, which indexes each repository at a commit and answers the searches and
code reads behind the web app, Corfedo AI, the API and MCP. It is one component of a Corfedo installation, next to
[Corfedo Platform](https://github.com/corfedo/corfedo-platform). To run Corfedo, start with
[Set up Corfedo](https://docs.corfedo.ai/get-started/).

<p align="center">
  <a href="https://demo.corfedo.ai"><img src="https://img.shields.io/badge/Try_it_on_the_live_demo-demo.corfedo.ai-783B56?style=for-the-badge" alt="Try it on the live demo: demo.corfedo.ai"></a>
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/search-hero-dark.png">
  <img src="docs/images/search-hero.png" alt="A search for backoff jitter -file:test on the live demo finds 16,429 files in 581 repositories. The matches are counted by repository and owner on the left, and jitter.go from dapr/dapr shows its matching lines on the right.">
</picture>

## What the engine gives you

- [One search across every repository you index](https://docs.corfedo.ai/use/search/). Ranking boosts files that declare
  a name you typed and lowers tests, generated and vendored code. A query that asks for tests or generated code
  does not lower them.
- Words, exact phrases and regular expressions, with filters for language, path and symbol names. Repository and
  owner filters come with Corfedo Platform. See the [search syntax](https://docs.corfedo.ai/reference/search-syntax/).
- [Symbols and usages](https://docs.corfedo.ai/use/code/): where a name is declared and where it is used.
- File reads at the indexed commit. Links to lines name their commit, so they never show different code.
- [Packages each repository uses](https://docs.corfedo.ai/use/security/dependencies/), read from its manifests and
  lockfiles with the declared and the resolved versions. Corfedo Platform answers which repositories use a package.
- [Credential masking](https://docs.corfedo.ai/workspace/privacy/credential-masking/), on by default: recognized
  tokens, keys and passwords are masked before the repository is indexed.

## For developers

The `corfedo-engine` executable runs as an indexer, which fetches a repository at a commit and publishes its index,
or as a search node, which loads those indexes and answers the platform's calls.
[`Corfedo.Engine.Protocol`](https://www.nuget.org/packages/Corfedo.Engine.Protocol) is the NuGet package with the
internal gRPC contract between the engine and Corfedo Platform. It is FSL-1.1-ALv2, like the rest of this repository.

<a href="https://www.nuget.org/packages/Corfedo.Engine.Protocol"><img src="https://img.shields.io/nuget/v/Corfedo.Engine.Protocol.svg?label=Corfedo.Engine.Protocol" alt="Corfedo.Engine.Protocol on NuGet"></a>

[Documentation index](docs/README.md) · [Architecture](docs/architecture.md) ·
[Protocol overview](docs/protocol/overview.md) · [Contributing](CONTRIBUTING.md)

## License

Corfedo is Fair Source software licensed under the Functional Source License,
Version 1.1, ALv2 Future License (FSL-1.1-ALv2). See [LICENSE](LICENSE) and
[NOTICE](NOTICE).

You may inspect, modify, redistribute and self-host the software for purposes
permitted by the license, including internal commercial use. Competing Use,
as defined in the license, is prohibited during the FSL period.

Each version becomes available under Apache-2.0 on the second anniversary of
the date it is made available. During that period, the software is Fair Source,
rather than OSI-approved Open Source. Contact the Corfedo maintainers for
commercial licensing questions.
