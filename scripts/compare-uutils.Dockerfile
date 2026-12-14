# SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
#
# SPDX-License-Identifier: GPL-3.0-or-later

FROM rust:1.100-bookworm@sha256:e8e9a26557403bec5a37ba8b0c3f57ec0992f984ade7dee820071ab418a86b85 AS base

# Build the four standalone binaries without access to the harness or corpus.
FROM base AS uutils
RUN apt-get update && apt-get install -y --no-install-recommends libsystemd-dev
WORKDIR /build
ARG REVISION
RUN curl -qfsSL --retry 3 "https://codeload.github.com/uutils/procps/tar.gz/${REVISION}" -o source.tar.gz && \
    tar -xzf source.tar.gz --strip-components=1 && \
    cargo build --locked --release --bins -p uu_ps -p uu_pgrep -p uu_pkill -p uu_top && \
    mkdir /tools && cp target/release/ps target/release/pgrep target/release/pkill target/release/top /tools/ && \
    for tool in ps pgrep pkill top; do cargo pkgid "uu_$tool" || exit 1; done > /versions

FROM base AS harness
WORKDIR /workspace
COPY Cargo.toml Cargo.lock ./
COPY crates crates
RUN cargo build --locked --release -p procps-harness --example compare_uutils

FROM base
COPY --from=harness /workspace/target/release/examples/compare_uutils /compare
COPY --from=uutils /tools /tools
COPY --from=uutils /versions /versions
COPY scenarios /scenarios
COPY golden /golden
