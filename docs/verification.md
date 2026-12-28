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

## Interactive `top`

The Linux reference uses the procps-ng 4.0.8 release archive (tag `v4.0.8`,
commit `6ff6549fe68d1d1211570f0784e29a4de35b478b`). Its SHA-256 is
`sha256-qAmjcaVoo119gnq1hQYeDOo0Sylnw6+GTP09O6PC0LM=`. The nixpkgs build uses
glibc 2.44, `--enable-watch8bit` and `--with-systemd`. The harness removes
`--disable-modern-top` to test the upstream display defaults.

Use the `interactive-*` scenarios under `crates/procps-harness/scenarios/top`.
The harness opens a private PTY with `TERM=xterm-256color`, selects sleeping
fixtures and waits for the expected screen before each input or resize. The
independent `vt100` parser records rows, cell attributes, colours and cursor
state. It checks the screen again at exit. The harness compares the final
termios settings with the original ones. The snapshot masks cover live summary
values, graph fills and the specified volatile columns. The help comparison
substitutes the shorter command list and its cursor position. Batch comparisons
still check bytes.

The sorting and scrolling scenarios check the order of the fixture rows and the
visible columns. In the field editor, the harness waits for a change of text or
attributes after each key. It compares the complete monitor screen on return.
Darwin lists seven extra fields, so separate tests check the editor layout,
focus, move selection and resize behaviour.

The filter scenarios compare compound criteria, Ctrl-O, the idle toggle and
cancellation of the two user prompts. Submitting a user or resetting the window
clears the PID restriction. Unit tests cover those operations so the PTY
scenarios always select only their fixtures.

Two locate scenarios compare 18 screens. They check case, a literal dot,
non-overlapping highlights, repeat at the last match and clearing a search.

Five refusal scenarios send one key (`k`, `r`, `d`, `s` or Ctrl-R) with `-s`, an
explicit fixture PID and a two-frame limit. Each compares the refusal with Linux
and checks that the fixture remains alive. A separate secure session opens help,
returns to the monitor and quits. Unit tests inject the system policy and real
UID, and replace the local identity read, signal and priority calls with test
operations.

Three inspection scenarios compare the prompt without a configuration, the
built-in demo and a secure session with two fixed entries. The harness rejects a
scenario-supplied configuration for `Y`. It generates a private file with a
`printf` command and `/dev/null` for the last case. A separate Darwin PTY test
checks that loading, saving and opening the menu do not run the command. After
selection, Ctrl-C interrupts the child and the viewer shows the output so far.

The alternate-window scenarios use configurations saved on Linux. They check
group selection and visibility, including an empty task area, and how the
windows share the available rows in a batch frame.

The colour scenario records 17 screens, including 12 previews with all five
targets, acceptance and cancellation. The preview uses literal example data, so
even the sample PIDs remain unmasked.

Five display scenarios check 49 screens across changes of CPU and memory layout,
thread mode, command lines, trees, colour and highlights. The thread scenario
hides sleeping rows because thread IDs differ between systems. Short screens
hide volatile processor and memory values during transitions. Unit tests use
fixed readings to check the layouts in full.

Run `cargo test --locked -p procps --test interactive` for restoration on quit,
iteration limits, signals, suspension and continuation, failed writes and a
missing forced helper. The last check requires an absent helper socket. With the
Linux reference, both `TERM=dumb` and `TERM=xterm-256color` allowed redirected
stdout with terminal input. Both rejected non-terminal stdin with
`failed tty get` and status 1.

The `toprc-current-window` and `toprc-option-overrides` scenarios supply
configuration files saved by procps-ng 4.0.8 in private home directories. They
check the selected window, field order, sorting, hidden swap row and option
precedence. The interactive test suite writes Darwin settings, restarts the
monitor and replaces an existing file without a backup.

## Comparing uutils/procps

Generate the Linux goldens and run the Darwin reference tests as above. Then run
the following command twice with Docker. Omit the SHA to refresh the upstream
revision and use the reported SHA to reproduce that run.

```sh
scripts/compare-uutils a4a67722ced448d84f27305344a75a2776d86905 > comparison.tsv
```

The comparison with inspection enabled ran on arm64 macOS 27.0.1 (build
`26A434`). Docker ran on arm64 Linux `7.2.12-orbstack-00394-gbecdd6130068`.
Regenerating the 432 Linux goldens left the files unchanged. All 432 Darwin
reference tests passed with no pending scenarios. A pass includes the
[documented differences][differences].

[differences]: compatibility.md#reference-differences

The comparison builds the four standalone binaries with
`cargo build --locked --release` on arm64 Linux (Debian 12, glibc 2.36, Rust and
Cargo 1.100.1, uutils/procps 0.0.1). It runs the commands as UID 65534 without
capabilities in a private PID namespace. The TSV gives each scenario's
classification and details of mismatches. Compare the first four columns: live
values in failure diagnostics can vary. Both runs gave the following SHA-256 for
the classifications, including the header:

```sh
cut -f1-4 comparison.tsv | shasum -a 256
# 7f6fee8eddcfd1c5018509a7f3c2f54fdb433915e486bd257fe2b3dc231a8f3e  -
```

Two runs agreed on all 432 classifications. Exclude four unscoped `pkill`
invocations from both scores: `help`, `help-after-unsupported-option`,
`no-criteria` and `signal-without-criteria`. On the remaining **428 cases**,
Darwin matched **418** exactly and uutils matched **54**. This measures only
these fixtures, not platform support. The ten Darwin differences comprise the
eight paired outcomes and the extra Darwin fields in `ps L` and `top -O`. Darwin
had no failures or unsupported cases on this corpus. No deliberate uutils
differences were assumed. An explicit rejection of a successful reference
invocation counts as unsupported. Other mismatches, including different error
messages, count as failures.

| Tool    | Feature             | Darwin exact | Deliberate | uutils exact | Unsupported | Failed | Excluded |
| ------- | ------------------- | -----------: | ---------: | -----------: | ----------: | -----: | -------: |
| `pgrep` | diagnostics         |           35 |          0 |            3 |           0 |     32 |        0 |
| `pgrep` | help                |            3 |          0 |            0 |           0 |      3 |        0 |
| `pgrep` | matching-output     |           45 |          0 |           34 |           6 |      5 |        0 |
| `pgrep` | pidfile             |           10 |          0 |            1 |           0 |      9 |        0 |
| `pgrep` | regex               |           30 |          0 |            5 |           1 |     24 |        0 |
| `pkill` | actions             |           14 |          0 |            9 |           5 |      0 |        0 |
| `pkill` | diagnostics         |            5 |          1 |            0 |           0 |      6 |        2 |
| `pkill` | help                |            0 |          0 |            0 |           0 |      0 |        2 |
| `pkill` | pidfile             |            1 |          0 |            0 |           0 |      1 |        0 |
| `ps`    | diagnostics         |           89 |          0 |            0 |           0 |     89 |        0 |
| `ps`    | formatting          |           47 |          0 |            0 |          18 |     29 |        0 |
| `ps`    | help                |           10 |          1 |            0 |           2 |      9 |        0 |
| `ps`    | ordering            |           16 |          0 |            0 |          14 |      2 |        0 |
| `ps`    | selection           |           15 |          0 |            1 |           5 |      9 |        0 |
| `ps`    | threads-signals     |           15 |          5 |            0 |          16 |      4 |        0 |
| `top`   | batch               |           21 |          0 |            0 |          21 |      0 |        0 |
| `top`   | configuration       |            3 |          0 |            0 |           3 |      0 |        0 |
| `top`   | diagnostics         |           22 |          0 |            1 |           0 |     21 |        0 |
| `top`   | help                |            2 |          1 |            0 |           0 |      3 |        0 |
| `top`   | pty                 |           30 |          2 |            0 |          32 |      0 |        0 |
| `top`   | terminal-validation |            5 |          0 |            0 |           0 |      5 |        0 |
| Total   | All                 |          418 |         10 |           54 |         123 |    251 |        4 |

The uutils `top` rejected `-b` in all 21 batch cases and three configuration
cases. It rejected `-1` before the first frame in all 32 PTY cases. Those
results do not test its key handling. The uutils `ps` rejected 14 ordering cases
and 16 thread or signal cases. The uutils `pgrep` matched five of the 30 regular
expression cases.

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

## Reproducing the README examples

Run the [layout example][layout] with the default package and a fresh temporary
directory. On a 120-column, 32-row private PTY, the first run wrote
`procps/top-ngrc` with mode 0600. The second run displayed the saved task areas
without another `A`. Both runs restored the terminal settings. The example sets
`XDG_CONFIG_HOME` to an existing directory. If you supply a different directory,
create it before saving.

[layout]: ../README.md#try-saving-a-layout-without-changing-your-settings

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
