# syntax=docker/dockerfile:1.27@sha256:ecfaec9ed6d810b56388c508f4121597bfbba70d41a6dfeee4d8cad5f295fc32
#
# Corfedo engine image: one `corfedo-engine` binary running the `search` or
# `indexer` role. Builds natively for the target platform; CI builds linux/amd64
# and linux/arm64 on matching runners and publishes a multi-architecture index.
#
#   docker build -t corfedo-search .
#   docker run --rm --env-file search.env -v /etc/corfedo:/etc/corfedo:ro corfedo-search search
#
# Corfedo Search is Fair Source software licensed under FSL-1.1-ALv2.
# LICENSE, NOTICE and third-party notices are shipped in /usr/share/licenses/corfedo-engine.

ARG RUST_VERSION=1.98.1
ARG DEBIAN_RELEASE=trixie

# --- Toolchain and build tools -------------------------------------------------
FROM rust:${RUST_VERSION}-slim-${DEBIAN_RELEASE}@sha256:4cd829461bd5c4d511c32e269da9cb8929223b666519d8004e35fc8d1d771ab7 AS chef
ARG RUST_VERSION
# Use the image toolchain directly; rust-toolchain.toml pins the same release
# but also requests developer components that the image build does not need.
ENV RUSTUP_TOOLCHAIN=${RUST_VERSION} \
    CARGO_INCREMENTAL=0 \
    CARGO_TERM_COLOR=never
# C/C++ compilers build tree-sitter grammars, ring and aws-lc.
# Debian stable packages are not version-pinned so security updates apply.
# hadolint ignore=DL3008
RUN apt-get update \
 && apt-get install -y --no-install-recommends g++ make \
 && rm -rf /var/lib/apt/lists/*
RUN cargo install --locked cargo-chef@0.1.78 \
 && cargo install --locked --features cli cargo-about@0.9.2
WORKDIR /src

# --- Dependency recipe (changes only when manifests or the lockfile change) ---
FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

# --- Build -------------------------------------------------------------------
FROM chef AS builder
ARG CARGO_FEATURES=s3
COPY --from=planner /src/recipe.json recipe.json
RUN cargo chef cook --release --locked --recipe-path recipe.json \
      --package corfedo-host --features "${CARGO_FEATURES}"
COPY . .
RUN cargo build --release --locked --package corfedo-host --features "${CARGO_FEATURES}" \
 && install -D -m 0755 target/release/corfedo-engine /out/corfedo-engine \
 && install -D -m 0644 LICENSE /out/licenses/LICENSE \
 && install -D -m 0644 NOTICE /out/licenses/NOTICE \
 && cargo about generate --locked --fail \
      --config packaging/about.toml \
      --manifest-path crates/corfedo-host/Cargo.toml \
      --features "${CARGO_FEATURES}" \
      --output-file /out/licenses/THIRD-PARTY-LICENSES \
      packaging/third-party-licenses.hbs \
 && /out/corfedo-engine --version

# --- Runtime -----------------------------------------------------------------
FROM debian:${DEBIAN_RELEASE}-slim@sha256:a99cfc517144bc59b1978475ec53b46ecabec7e43635402ee5b77cc54cd1b20a AS runtime
ARG VERSION=dev
ARG REVISION=unknown
LABEL org.opencontainers.image.title="corfedo-search" \
      org.opencontainers.image.description="Corfedo engine: search and indexer roles" \
      org.opencontainers.image.source="https://github.com/corfedo/corfedo-search" \
      org.opencontainers.image.vendor="Corfedo" \
      org.opencontainers.image.licenses="FSL-1.1-ALv2" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}"
# ca-certificates: native TLS roots for platform, S3 and Git HTTPS.
# git: repository acquisition in the indexer role.
# tini: PID 1 that forwards signals and reaps Git helper processes.
# hadolint ignore=DL3008
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates git tini \
 && rm -rf /var/lib/apt/lists/* \
 && groupadd --system --gid 10001 corfedo \
 && useradd --system --uid 10001 --gid corfedo --home-dir /var/lib/corfedo \
      --no-create-home --shell /usr/sbin/nologin corfedo \
 && install -d -o corfedo -g corfedo -m 0700 /var/lib/corfedo
COPY --from=builder /out/corfedo-engine /usr/local/bin/corfedo-engine
COPY --from=builder /out/licenses/ /usr/share/licenses/corfedo-engine/
USER 10001:10001
WORKDIR /var/lib/corfedo
ENV CORFEDO_LOG=info
# The search role's conventional TLS listener; the indexer role has none.
EXPOSE 8443
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/corfedo-engine"]
CMD ["--help"]
