<!--
SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>

SPDX-License-Identifier: GPL-3.0-or-later
-->

# Architecture

## Crates

- `darwin-proc` contains the FFI declarations, safe kernel queries, locale
  support, signal handling and glibc's regular expression code.
- `procps-core` defines the snapshot model, Darwin mappings, process sources,
  helper protocol and client.
- `procps-helperd` serves read-only requests under launchd.
- `procps` implements the four commands. Private modules share frame inputs,
  clock conversions, sort values, display widths and account lookups. Each tool
  has its own layout and rendering rules.
- `procps-harness` records the results of procps-ng 4.0.8 on Linux and runs the
  same scenarios on Darwin.
- `procps-test-child` supplies controlled macOS processes and typed readiness
  reports for integration tests.

The release packages exclude the harness and the test child.

The `libc` crate already declares `proc_pidinfo`, `proc_pid_rusage`,
`proc_listallpids`, `proc_bsdinfo`, `proc_taskinfo`, `proc_threadinfo`,
`proc_vnodepathinfo`, `rusage_info_v4`, `host_statistics64`, `vm_statistics64`
and `getutxent`. `darwin-proc` adds `kinfo_proc`, `proc_regioninfo`,
`rusage_info_v6`, the thread-ID flavours and a parser for the `KERN_PROCARGS2`
buffer. The layout tests compare selected sizes and offsets with values from a C
program built against the macOS 27 SDK.

## Data model and sources

A `Snapshot` contains an immutable index of processes in strictly increasing PID
order. A separate command selection keeps the requested order and duplicate PIDs
for `ps` quick mode. In contrast, `pgrep` and `pkill` validate the whole `-F`
list before requesting a snapshot and test membership just as for `-p`. Repeated
PIDs cannot cause repeated signals.

A `ProcessIdentity` combines a PID with its unrounded Darwin start time. A
thread's history also depends on the owner's identity. Linux's rounded start
ticks are appropriate for display and selection, not identity checks.

Each record includes its identity. For optional groups, absence means the
request did not ask for a read. A requested `Field<T>` distinguishes an
available value from denial, lack of support and another failure. A zombie can
have resource usage but no task information. Do not collapse these outcomes
before applying the relevant [mapping][mappings].

The printers, sort keys and selectors contribute to a `SnapshotRequest`. For
example, state needs both thread observations and the task-information fallback.
A region walk can return just the requested totals without retaining the list.
The private resident size remains subject to the same checks as region details.
Displaying or sorting by a field can require an expensive read even when another
field is cheap.

[mappings]: mappings.md

```rust
trait ProcessSource {
    fn snapshot(&self, request: &SnapshotRequest) -> Result<Snapshot, SourceError>;
}
```

The three underlying sources implement `ProcessSource`:

- `LocalSource` reads through `darwin-proc` in the current process. Running as
  root, it returns everything that root can read.
- `HelperSource` sends the request to the helper daemon.
- `FixtureSource` returns fixed records for tests.

The tools choose a source with `SourceChoice::choose` (task 3.4). In automatic
mode root reads locally. Other users try the helper if its socket exists and
fall back to local reads on failure. [The helper guide][helper] describes
`PROCPS_DARWIN_SOURCE`, retries and protocol upgrades.

[helper]: helper.md

## Interactive `top`

Batch and interactive mode share request planning, sampling, task ordering and
frame calculations. Batch mode reads synchronously. The interactive loop owns
stdin, terminal modes and output. It polls stdin and two sockets: one for signal
notifications and one for the snapshot worker. Signal handlers record pending
events. The main thread restores stdin before stopping the process and reapplies
the display settings on continuation.

For `L` and `&`, the monitor keeps the last snapshot and its task deltas. It can
reconstruct rows beyond the bottom of the screen without taking another sample.
A change to the request discards that snapshot.

`Y` looks up the process in the last sample. Inspection has its own menu and
viewer. A reader thread collects the file contents or the shell's standard
output while the terminal loop continues to process signals. The shell starts in
a separate process group. The monitor forwards Ctrl-C to that group and waits
for the pipe to close before reaping the shell. The helper takes no part in the
operation.

Each frame requests the union of the visible windows' columns and sort keys. The
sampler advances once, before any window filters or sorts rows. The current
group controls the summary. Each visible group has its own palette and scroll
position. The next group can use any rows left over when a filter or task limit
reduces the height of the previous group.

When stdout is a full pipe, the loop polls for space and defers worker replies
until the pending update drains. It still handles keys and signals. Each write
takes at most `PIPE_BUF` bytes after a readiness check. A second writer may take
the space first, but setting `O_NONBLOCK` would also affect the caller's copies
of stdout. On exit, `top` restores stdin, writes as much of the remaining
display and reset as the pipe accepts straight away, then discards the rest.

The worker selects a source once. Each request includes at most one extra
snapshot for missing session IDs. Only one request can be outstanding. Resize
changes the window generation, so an old reply cannot replace the new window.
Repainting cached lines does not advance the sampler. Quitting closes the
channels without waiting for an uninterruptible kernel call.

## Helper daemon

`procps-helperd` runs as root under launchd with socket activation. launchd
creates the Unix stream socket that the plist's `Sockets` entry specifies, at
`/var/run/procps-helperd.sock`, and the daemon obtains it with
`launch_activate_socket`. launchd starts the daemon on the first connection, and
the daemon exits a set time after it starts or after its last connection closes,
whichever is later, but not while a snapshot is running.

- The daemon only reads. `pkill` and `top` send signals as the invoking user.
  `top` also calls `setpriority(2)` locally. The kernel checks the caller's
  permissions for both operations.
- It identifies each client with `getpeereid` on the connection.
- Before it connects, the client checks that the socket's path is a socket that
  root owns and that has no other links. After it connects, it also checks that
  `getpeereid` reports root, which means that root called `listen` on the
  socket. launchd calls `listen` as root for every job's socket, including a
  user's own launch agent, so `getpeereid` alone cannot tell the helper from
  another job.
- Requests and responses are versioned, length-prefixed and encoded with `serde`
  and `postcard`. The daemon refuses a request above a fixed size or one that
  exceeds a time limit.
- Each record contains the process start time. `pkill` (task 4.4) reads the
  start time again just before `kill(2)` and compares it with the start time in
  the record, to detect a recycled pid.

The access policy follows Linux procfs defaults (no `hidepid`):

- Any user may read identity, command line, state, CPU times, memory sizes and
  page faults, thread lists, scheduling parameters, signal masks, the text, data
  and shared sizes, and the number of open file descriptors. Linux exposes these
  through `/proc/<pid>/stat`, `status`, `cmdline` and `statm`, which every user
  can read, and the number of descriptors as the size of `/proc/<pid>/fd`, which
  every user can read with `stat`.
- Only root, or a caller whose user ID equals the target's real, effective and
  saved user IDs and whose group ID equals the target's real, effective and
  saved group IDs, while the target does not have `P_SUGID` set, may read the
  environment, working directory, file descriptors, disk I/O byte counts,
  instruction, cycle and energy counters, and the memory regions. Linux guards
  the equivalent files (`environ`, `cwd`, `io`, `maps`, `smaps_rollup`) with a
  ptrace read-access check, and lets only the owner list `fd`. This rule models
  the check.

The daemon requires a bounded source. Both collection and the final identity
check share a deadline and memory allowance. The client checks the protocol
version, frame size and decoded record invariants, then checks that the response
matches the request. Missing processes are valid because a process can exit
during collection.

See the [helper policy][policy] and the [roadmap][plan] for field-specific
decisions and benchmarks.

[policy]: helper-security.md
[plan]: ../PLAN.md

## Other implementation choices

- Pattern matching in `pgrep` and `pkill` uses glibc's `regcomp` and `regexec`
  with `REG_EXTENDED`, as procps-ng does. `darwin-proc` compiles glibc 2.44's
  regular expression code from source, for the reasons in `mappings.md`. The
  Rust `regex` crate's syntax differs from POSIX extended regular expressions,
  for example in bracket expressions and back-references.
- `pgrep`, `pkill` and `procps-helperd` parse arguments with `clap`. procps-ng
  parses `pgrep` and `pkill` with `getopt_long`, whose syntax `clap` accepts.
  Unlike procps-ng's `signal_option`, `pkill` must distinguish a signal option
  from an operand or a value (task 4.7). `clap` errors are rendered in
  procps-ng's format with exit status 2.
- `ps` and `top` use parsers ported from procps-ng. `ps` mixes BSD, UNIX and GNU
  forms in one command line, which `clap` cannot express. uutils/procps uses
  `clap` for `ps` and rejects `ps aux`, `ps -u USER`, `ps -s SID` and `--sort`
  as a result. Its table of format specifiers has only their headers, so `ps`
  uses a translation of procps-ng's table, which also has each specifier's width
  and flags, the macros and the AIX descriptors.
- Errors use `thiserror` in every crate. Each binary, or each set of binaries
  that share an entry function, has a top-level error enum, which decides the
  exit status.
- The tools buffer standard output through `procps::output` and call `write(2)`
  directly to detect failures on closed file descriptors. Restore inherited
  state before installing tool-specific signal handlers.
- Library crates are instrumented with `tracing`. The tools install a subscriber
  only when `PROCPS_DARWIN_LOG` is set, so by default they print nothing beyond
  procps-ng's output.

`../AGENTS.md` lists the coding conventions that follow from these choices.
