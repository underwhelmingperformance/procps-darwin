<!--
SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>

SPDX-License-Identifier: GPL-3.0-or-later
-->

# Verifying a release

Use the flake development shell on arm64 macOS 27. Run `just test` outside a Nix
build as well as `nix flake check`: macOS refuses nested sandboxes in some
builds. The separate CI step runs all seven sandbox scenarios without
`PROCPS_DARWIN_TEST_NIX_BUILD`. A refusal there is a failure.

## Reference and mapping tests

- Use `FixtureSource` for cases that select the whole process table, change an
  identity between reads or lose individual counters. Test complete rows and
  statuses. Use an injected signaller for invalid action requests.
- Use `procps-test-child` for real measurements. Its `sd_notify` report
  describes the attributes of a controlled child. Keep the child's stdin open
  for the measurement. `crates/procps/tests/ps.rs` checks times against
  independent clocks and compares resident sizes of two otherwise similar
  children.
- For a Linux comparison, put a scenario under
  `crates/procps-harness/scenarios/<tool>/`. Restrict the command to the fixture
  session or specific fixture PIDs. The runner checks isolation by comparing
  results with and without decoys. Do not depend on the session leader's state.
  For a tree, follow `top/batch-forest.toml`.
- Run `just harness-generate` with Docker. Review the diff under
  `crates/procps-harness/golden/`, then run
  `cargo test --locked -p procps --test reference`. Keep the Linux outcome even
  when a [documented correction][compatibility] requires a different Darwin
  outcome. `crates/procps/tests/reference.rs` checks both.

[compatibility]: compatibility.md

## Measurement procedure

Build with `cargo build --release --locked -p procps`. Record the revision,
macOS build, hardware, number of processes and approximate load. Use a warm-up
and several samples of each command. Run with the same locale, width and source
before and after a change. For example, in the repository root:

```sh
export LC_ALL=C COLUMNS=80 PROCPS_DARWIN_SOURCE=local
bin=target/release
measure() {
  "$@" >/dev/null || return
  for sample in 1 2 3 4 5; do
    /usr/bin/time -l "$@" >/dev/null
  done
}
measure "$bin/ps" -e -o pid,comm
measure "$bin/ps" aux
measure "$bin/ps" -p "$$" -o pid,trs
measure "$bin/ps" -e -o pid,trs,uss
measure "$bin/pgrep" -x launchd
measure "$bin/pgrep" -f launchd
measure "$bin/top" -b -d 0 -n 3
measure "$bin/top" -b -H -d 0 -n 3
```

Compare median wall and CPU times and peak RSS. The `top` commands include
priming, three snapshots and rendering. To distinguish kernel work from
rendering, time the same renderer separately with fixed process and thread
counts, start order, arguments and deltas. Compare response lengths after
encoding the same fixture with aggregate and detailed requests. On a host with a
matching helper, repeat the live measurements with
`PROCPS_DARWIN_SOURCE=helper`. Record counts and timings only. Do not publish
command lines, environments or debug logs from unrelated processes.

### Local measurements for the first release

The following release builds ran on an M1 Max with macOS 27.0.1, `LC_ALL=C` and
the local source. Each command ran once to warm up and once for the measurement.
The baseline at `011b207` had 1,518 processes and concurrent development work.
The revised build had 1,431 processes. These are individual observations, not
estimates of a repeatable speedup.

| Command                 | Baseline (s) | Revised (s) |
| ----------------------- | -----------: | ----------: |
| `ps -e -o pid,comm`     |         0.03 |        0.01 |
| `ps aux`                |         3.93 |        1.78 |
| `ps -p "$$" -o pid,trs` |         0.03 |        0.01 |
| `ps -e -o pid,trs,uss`  |         9.90 |        5.19 |
| `pgrep -x launchd`      |         0.12 |        0.01 |
| `pgrep -f launchd`      |         0.45 |        0.07 |
| `top -b -d 0 -n 3`      |        15.67 |        5.17 |
| `top -b -H -d 0 -n 3`   |        10.20 |        8.16 |

Peak RSS for the full `trs,uss` listing fell from 111,788,032 to 7,225,344
bytes. The kernel still has to enumerate the regions. In a separate fixture with
50,000 regions, the encoded response took 1,000,138 bytes with details and 75
bytes with totals alone. The live runs did not measure a running helper or
separate collection from rendering.

## Reproducing the README example

With Python 3, VHS, FFmpeg and Chrome available, run `just record-ps`. The
recipe creates a private session of three test processes and checks the
transcript before replacing the GIF. Only the transcript is deterministic.

## Updating the reference

1. Check `nix/harness.nix` and the versions in the locked nixpkgs. Review the
   upstream source, manual and licence for each affected tool before changing
   the reference version. Update the version checks, `PROCPS_NG_VERSION`,
   provenance headers and the release contract together.
2. For a glibc change, compare the vendored sources in
   `crates/darwin-proc/glibc-regex` with the corresponding upstream files,
   preserve local changes and notices, and run `just glibc-ctype`. Review the
   generated table and the regex, locale, width and output tests.
3. Regenerate Linux goldens, check each changed outcome and review each approved
   difference again. Update `REUSE.toml` for imported text. Check `just reuse`,
   `just deny`, `just audit` and the Rust and Nix checks.
4. If a request or response encoding changes, update the helper protocol version
   and the complete pinned frames. Check forced and automatic source behaviour
   against the previous version. Upgrade clients and helper together.

## Installation checks

Build the `installation`, `installed-commands`, `tools-module`, `helper-module`
and `helper-plist` checks under `checks.aarch64-darwin`. Test both package
layouts with controlled `PATH` values. Match the help, version and syntax
messages against the invocation spelling. Never install a helper as a side
effect of running the workspace tests.

On a separately authorised disposable macOS installation, start without an
existing job or socket. Follow the [helper procedure][helper], verify a forced
request for a controlled child, observe idle shutdown and a second activation,
then check version mismatch and upgrade with a matching pair. Confirm removal
restores automatic local operation. Keep the installation and removal logs
separate from the unprivileged verification results.

[helper]: helper.md
