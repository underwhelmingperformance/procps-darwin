# SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
#
# SPDX-License-Identifier: GPL-3.0-or-later

fmt:
    nix fmt

build:
    cargo build --locked --workspace

clippy:
    cargo clippy --locked --workspace --all-targets -- --deny warnings
    cargo clippy --locked -p procps-harness --all-targets --target aarch64-unknown-linux-gnu -- --deny warnings

test:
    cargo test --locked --workspace

doc:
    RUSTDOCFLAGS="--deny warnings" cargo doc --locked --workspace --no-deps

deny:
    cargo deny check bans licenses sources

audit:
    cargo audit

reuse:
    reuse lint

[positional-arguments]
harness-generate *ARGS:
    scripts/harness-generate "$@"

record-ps:
    cargo build --locked -p procps --bin ps --bin procps-test-child
    scripts/record-ps

helper-plist:
    install -m 644 "$(nix build --no-link --print-out-paths .#helper-plist)" \
      packaging/launchd/io.github.underwhelmingperformance.procps-helperd.plist

glibc-ctype:
    install -m 644 "$(nix build --no-link --print-out-paths .#glibc-ctype)" \
      crates/procps/src/ps/glibc_ctype.rs

check: audit
    nix flake check
