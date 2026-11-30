# Contributing

Contributions require the
[Corfedo Contributor License Agreement](https://gist.github.com/corfedo-ww/c7a7fd0138769a1050c1eae4c447e449).
CLA Assistant asks you to accept it on your first pull request. You keep the copyright in your contribution, and the
agreement lets Corfedo release it under FSL-1.1-ALv2, Apache-2.0 and commercial licenses.

The [organization contributing guide](https://github.com/corfedo/.github/blob/main/CONTRIBUTING.md) covers pull
requests and AI-assisted contributions. The [documentation index](docs/README.md) explains the architecture, the
engine protocol and operations.

## Build and validation

Toolchains are pinned in `rust-toolchain.toml` and `global.json`. Rust uses a pinned, vendored `protoc`
executable; a system `protoc` installation is optional. NuGet uses the configured public feed for generation and
runtime dependencies. The scripts need Python 3.11 or newer.

```sh
cargo fmt --all --check -- --config error_on_line_overflow=true
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo build --workspace --locked
cargo test --workspace --locked
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo build --workspace --all-features --locked
cargo test --workspace --all-features --locked
python3 scripts/check-layout.py
python3 scripts/check-version.py
python3 scripts/check-package.py
```

- `check-layout.py` checks protocol schema ownership and that domain crates stay free of protobuf and runtime
  dependencies.
- `check-version.py` checks the workspace version, that the package consumer and its lock pin it, and, on a tag
  build, that the tag is `v<version>`.
- `check-package.py` builds the NuGet package, restores it into an external consumer with a fresh package cache,
  validates both wire directions and verifies generated service paths. Its temporary lock pins the current
  packed candidate's content hash while preserving the committed third-party dependency locks.

Some tests need more than the toolchains:

- Tests that start a search node or a fake platform need the `openssl` executable: they generate a temporary CA
  and workload certificates and connect over mutual TLS.
- Indexer HTTPS integration tests need Git with `http-backend`. They serve a loopback Git repository and verify
  real authenticated fetches without remote credentials.
- S3 tests use a controlled local HTTP backend and dummy credentials. They also run against a real S3-compatible
  server when `CORFEDO_TEST_S3_ENDPOINT`, `CORFEDO_TEST_S3_ACCESS_KEY` and `CORFEDO_TEST_S3_SECRET_KEY` are set.

## Versions and releases

`workspace.package.version` in `Cargo.toml` sets every Rust package version and the NuGet package version. When you
change the version or the package dependencies, update the package consumer and refresh its restore lock with
`python3 scripts/check-package.py --update-lock`.

The CI workflow (`.github/workflows/ci.yml`) tests the engine, checks the protocol package and builds the image on pull
requests, pushes to `main` and manual runs. The release workflow (`.github/workflows/release.yml`) runs on a
`v<version>` tag. It publishes the protocol package to nuget.org and GitHub Packages and the engine image to GHCR.
