<!--
SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>

SPDX-License-Identifier: GPL-3.0-or-later
-->

# procps-darwin plan

## Goal and scope

Reimplement `ps`, `top`, `pgrep` and `pkill` from [procps-ng] 4.0.7 for macOS.
The command lines and output should match procps-ng wherever macOS provides the
underlying data, so that scripts and habits from Linux work unchanged.

- Language: Rust, in a Cargo workspace.
- Licence: GPL-3.0-or-later. procps-ng is GPL-2.0-or-later (its library is
  LGPL-2.1-or-later), so its code can be translated into this project. Before
  any code is ported, its file's licence header is checked, as `AGENTS.md`
  describes.
- Target: macOS 27 on arm64. Other macOS versions and architectures are out of
  scope until someone needs them.
- Installation: the binaries use the procps names (`ps`, `top`, `pgrep`,
  `pkill`) and go in a directory that precedes `/bin` and `/usr/bin` in `PATH`.
  Scripts that call `/bin/ps` or `/usr/bin/top` by absolute path keep Apple's
  versions.
- Privileges: an optional root helper daemon supplies data that macOS withholds
  from unprivileged processes. The tools work without it, with reduced data.
- Darwin extensions: `ps` and `top` gain extra fields for data that only macOS
  has, such as physical footprint and energy.

Out of scope for this slice: the other procps-ng programs (`free`, `kill`,
`pidof`, `pidwait`, `pmap`, `pwdx`, `skill`, `snice`, `slabtop`, `sysctl`,
`tload`, `uptime`, `vmstat`, `w`, `watch`, `hugetop`), psmisc, and Linux
support. `pidwait` shares its implementation with `pgrep` in procps-ng and would
be a small follow-up.

[uutils/procps] is an active Rust rewrite of procps-ng. Its tools read `/proc`,
so on macOS most of them fail: `ps` and `pidof` panic, `pgrep` matches no
processes, and `sysctl` exits with "currently only supports Linux". This project
is separate and is designed around the Darwin APIs. uutils/procps uses the MIT
licence, so its code can still be reused here with attribution.

[procps-ng]: https://gitlab.com/procps-ng/procps
[uutils/procps]: https://github.com/uutils/procps

## Audit: macOS tools compared with procps-ng 4.0.7

Each of the four tools is missing procps-ng options on macOS, and several option
letters have different meanings. All four therefore stay in scope.

The macOS side of this audit comes from the man pages and the binaries on macOS
27.0 (build 26A428). The procps-ng side comes from the 4.0.7 man pages.

### pgrep and pkill

Apple's `pgrep` and `pkill` come from FreeBSD. This is their usage text, and the
man page also documents `-a` and `-I`:

```text
usage: pgrep [-Lfilnoqvx] [-d delim] [-F pidfile] [-G gid]
             [-P ppid] [-U uid] [-g pgrp] [-t tty] [-u euid]
             pattern ...
```

| Status on macOS   | procps-ng options                                                                                                                                                                                  |
| ----------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Same meaning      | `-d`, `-F`, `-f`, `-G`, `-g`, `-i`, `-L`, `-n`, `-o`, `-P`, `-t`, `-U`, `-u`, `-v`, `-x`, `-<signal>` (pkill)                                                                                      |
| Different meaning | `-a` (procps: print the full command line; macOS: include ancestors), `-l` (procps: PID and process name; macOS: with `-f`, the full argument list), `-q` (procps: `sigqueue` value; macOS: quiet) |
| Missing           | `-A`, `-c`, `-e`, `-H`, `-m`, `-O`, `-p`, `-Q`, `-r`, `-s`, `-w`, `--signal`, `--cgroup`, `--env`, `--ns`, `--nslist`, `--quiet`, every other long option, `-h`, `-V`                              |
| macOS only        | `-I` (confirm before signalling)                                                                                                                                                                   |

Two behaviours also differ. By default, macOS excludes all of `pgrep`'s
ancestors from the matches, whereas procps-ng excludes only `pgrep` itself and
excludes ancestors only with `-A`. macOS accepts several patterns, and procps-ng
accepts one; task 0.3 confirms this against a real procps-ng.

### ps

Apple's `ps` is BSD `ps` with Apple changes. `ps -L` lists 88 keywords;
procps-ng's man page documents 153 format specifiers.

- Missing on macOS: every GNU long option (`--pid`, `--ppid`, `--sid`, `--tty`,
  `--user`, `--group`, `--sort`, `--forest`, `--format`, `--headers`,
  `--no-headers`, `--cols`, `--lines`, `--deselect`, `--cumulative`, `--help`,
  `--info`, `--version`), `-N`, `-q`, `-s`, `-F`, `-H` and BSD `f` (forest),
  `-y`, `-P`, the thread displays `-L`, `-T`, `H` and `m`, the BSD selectors `T`
  and `r`, the modifiers `k`, `n` and `c`, the formats `s`, `v` and `X`, and the
  `PS_FORMAT` and `PS_PERSONALITY` environment variables.
- Option letters with a different meaning: `-C` (procps: select by command name;
  macOS: raw CPU calculation), `-L` (procps: show threads; macOS: list
  keywords), `-T` (procps: show threads; macOS: select processes on this
  terminal), `-M` (procps: security label; macOS: show threads), and `-m`
  (procps: show threads after processes; macOS: sort by memory).
- Keywords with a different meaning: `stime` (procps: start time; macOS: system
  CPU time), `sess` (procps: session ID; macOS: session pointer), and `cpu`
  (procps: processor that the process last ran on; macOS: short-term CPU usage
  factor).
- Apple-only keywords include `pagein`, `nvcsw`, `nivcsw`, `msgsnd`, `msgrcv`,
  `inblk`, `oublk`, `utime` and `xstat`.

### top

Apple's `top` has its own command line, screen layout and interactive commands.
None of procps-ng's options (`-A`, `-b`, `-c`, `-d`, `-E`, `-e`, `-H`, `-h`,
`-i`, `-n`, `-O`, `-o`, `-p`, `-S`, `-s`, `-U`, `-u`, `-V`, `-w`, `-1` and their
long forms) has the procps-ng meaning on macOS, except that `-U` filters by user
in both. Letters such as `-c`, `-d`, `-e`, `-n`, `-o`, `-s`, `-S` and `-u` mean
something else. Apple's `top` has no batch mode with procps-ng's output format
(its `-l` logging mode prints a different format), and it does not read `toprc`.

### How Apple's tools get other users' data

`/bin/ps` and `/usr/bin/top` are setuid root and have the private entitlement
`com.apple.system-task-ports.read`. `/usr/bin/pgrep` is not setuid; it has the
entitlement `com.apple.sysmond.client` and asks the `sysmond` daemon for process
data. Third-party binaries cannot obtain either entitlement. A root helper
daemon, similar in role to `sysmond`, is therefore the way for this project to
show the same data to unprivileged users.

## What macOS exposes

These results come from probe programs run as an unprivileged user on macOS 27.0
against the caller's own shell, `launchd` (pid 1, root), `mds` (root) and
`WindowServer` (`_windowserver`).

| Call                                                                                                                                               | Caller's own process                                                                                                                              | Another user's process                                                                                                                                                                                                                               |
| -------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `sysctl` `KERN_PROC` (`struct kinfo_proc`)                                                                                                         | Succeeds                                                                                                                                          | Succeeds. pid, ppid, pgid, tpgid, terminal device, real, effective and saved IDs, nice, priority, `p_stat`, `p_flag`, start time, 16-character `p_comm`, caught and ignored signal masks. `p_pctcpu`, `p_estcpu`, `p_rtime` and `p_uticks` are zero. |
| `proc_pidinfo` `PROC_PIDT_SHORTBSDINFO`                                                                                                            | Succeeds                                                                                                                                          | Succeeds                                                                                                                                                                                                                                             |
| `proc_pidpath`                                                                                                                                     | Succeeds                                                                                                                                          | Succeeds                                                                                                                                                                                                                                             |
| `getsid`, `getpriority`                                                                                                                            | Succeed                                                                                                                                           | Succeed                                                                                                                                                                                                                                              |
| `kqueue` `EVFILT_PROC` `NOTE_EXIT`                                                                                                                 | Succeeds                                                                                                                                          | Succeeds                                                                                                                                                                                                                                             |
| `proc_pidinfo` `PROC_PIDTBSDINFO`, `PROC_PIDTASKINFO`, `PROC_PIDLISTTHREADS`, `PROC_PIDVNODEPATHINFO`, `PROC_PIDLISTFDS`, `PROC_PIDREGIONPATHINFO` | Succeed                                                                                                                                           | Fail with `EPERM`                                                                                                                                                                                                                                    |
| `proc_pid_rusage`                                                                                                                                  | Succeeds                                                                                                                                          | Fails with `EPERM`                                                                                                                                                                                                                                   |
| `sysctl` `KERN_PROCARGS2` (argv and environment)                                                                                                   | Succeeds. macOS 27 withholds the environment of Apple's platform binaries, and possibly of other processes, from every process except themselves. | Fails with `EINVAL`, even with a buffer of `kern.argmax` bytes                                                                                                                                                                                       |
| `task_name_for_pid`                                                                                                                                | Succeeds                                                                                                                                          | Fails                                                                                                                                                                                                                                                |
| `task_for_pid`                                                                                                                                     | Fails with `KERN_FAILURE` for `/bin/zsh`, a platform binary                                                                                       | Fails                                                                                                                                                                                                                                                |

Without root or the helper, `ps` can therefore show identity, scheduling and
start-time columns for every process, but CPU time, memory, threads, command
arguments, environment, working directory and file descriptors only for the
caller's own processes.

Run as root, the same probe succeeded against `launchd` and `WindowServer`,
which are SIP-protected platform binaries. Every `proc_pidinfo` flavour in the
table, `proc_pid_rusage`, `KERN_PROCARGS2` and `task_name_for_pid` returned
data. Only `task_for_pid` still failed with `KERN_FAILURE`. Root therefore needs
no entitlement to read the data that these tools display, and the helper can
supply every column that Apple's `ps` and `top` show.

`kernel_task` (pid 0) is the exception, even for root. `proc_pidpath` fails with
`ESRCH`, `KERN_PROCARGS2` with `EINVAL`, and `PROC_PIDREGIONPATHINFO` and
`PROC_PIDLISTFDS` with `EPERM`. Its identity, CPU, memory, thread and working
directory data are readable. Task 2.3 decides how `args` and the size columns
appear for it.

No design here depends on task ports. All per-process data comes from
`proc_pidinfo`, `proc_pid_rusage` and `sysctl`.

System-wide data for the `top` summary is available without privileges:
`vm.loadavg`, `kern.boottime`, `hw.memsize`, `host_statistics64` with
`HOST_VM_INFO64` (the counters that `vm_stat` prints), `vm.swapusage`,
`host_processor_info` (per-CPU user, system, idle and nice ticks), and `utmpx`
for the user count.

## Linux concepts with no macOS equivalent

- cgroups, namespaces, SELinux and other LSM labels, capabilities
- systemd units, slices, seats and login sessions; autogroups
- OOM score and adjustment, NUMA nodes, hugetlb pages, LXC and Docker container
  names
- `wchan`, the processor that a task last ran on (`psr`, top's `P`), filesystem
  user and group IDs
- CPU time categories `wa`, `hi`, `si` and `st`; the `buffers` memory figure
- `sigqueue(3)` and `process_mrelease(2)`

Some concepts exist on macOS in a different form and need a documented mapping:
process state letters, the `buff/cache` and `avail` memory figures, proportional
set size, scheduling policy names and the `f` flags column.

## Compatibility rules

1. Where macOS provides the data, output matches procps-ng 4.0.7 byte for byte:
   headers, column widths, alignment, number and time formats, error messages
   and exit codes.
2. When a value exists on macOS but the caller is not permitted to read it, the
   column shows `-`.
3. A `ps` format specifier or `top` field for a concept that macOS lacks is
   accepted and shows `-`. Scripts that request such a column keep working.
4. A selection or action option for a concept that macOS lacks (`--cgroup`,
   `--ns`, `--nslist`, `-m`/`--mrelease`, `-q`/`--queue`) is rejected with exit
   status 2 and a message saying that macOS does not support it. Treating it as
   matching every process or no process would make `pkill` signal the wrong
   processes.
5. Darwin extensions use new specifier and field names. A new name must not
   coincide with a procps-ng name or with an Apple `ps` keyword that has a
   different meaning.
6. `docs/mappings.md` lists every approximation, with the Darwin source of the
   value and how it differs from Linux.
7. Messages are in English. procps-ng and glibc translate their messages for the
   locale. The tools always print the messages that procps-ng prints in the C
   locale.

## Architecture

### Crates

| Crate            | Contents                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `darwin-proc`    | FFI declarations that the `libc` crate lacks, and safe readers for processes, threads, memory regions and system statistics. It also compiles glibc's regular expression code, sets locales as glibc reads their names, sends and catches signals, breaks times down into calendar fields, and restores the state that Rust's runtime changes at start-up. Errors distinguish a process that has exited, a denied read, and an unsupported call. |
| `procps-core`    | Domain model, the `ProcessSource` trait and its implementations, the helper protocol and client, procps-ng's escaping, and formatting helpers (times, sizes, terminal names, cached user and group names).                                                                                                                                                                                                                                       |
| `procps-helperd` | The root helper daemon.                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `procps`         | The `ps`, `top`, `pgrep` and `pkill` binaries.                                                                                                                                                                                                                                                                                                                                                                                                   |

The `libc` crate (0.2.189) already declares `proc_pidinfo`, `proc_pid_rusage`,
`proc_listallpids`, `proc_bsdinfo`, `proc_taskinfo`, `proc_threadinfo`,
`proc_vnodepathinfo`, `rusage_info_v4`, `host_statistics64`, `vm_statistics64`
and `getutxent`. `darwin-proc` adds `kinfo_proc`, `proc_regionwithpathinfo`,
`rusage_info_v6`, the thread-ID flavours and a parser for the `KERN_PROCARGS2`
buffer. Tests check each added struct's size against the SDK header.

### Data model and sources

Each process record has its identity, which a source always reads, and field
groups: arguments, environment, usage (CPU time, memory and I/O), threads,
memory regions, file descriptors and working directory. Every value apart from
the `kinfo_proc` record is a `Field<T>`, or for the usage group three of them
and for the regions and descriptors groups two each. A `Field<T>` is available,
denied, unsupported on macOS for that process, or failed for another reason. The
formatter decides how each case is shown, following the compatibility rules.

A `SnapshotRequest` lists the field groups that the caller needs.
`ps -o pid,comm` therefore never reads arguments or walks memory regions, and
`top` walks memory regions only when a displayed field needs them.

```rust
trait ProcessSource {
    fn snapshot(&self, request: &SnapshotRequest) -> Result<Snapshot, SourceError>;
}
```

There are three implementations:

- `LocalSource` reads through `darwin-proc` in the current process. Running as
  root, it returns everything that root can read.
- `HelperSource` sends the request to the helper daemon.
- `FixtureSource` returns fixed records for tests.

The binaries choose a source once at start-up. They use `LocalSource` when the
effective user is root, `HelperSource` when the helper's socket exists, and
`LocalSource` otherwise. `HelperSource` uses the socket only if it passes the
checks below. An environment variable forces a particular source for debugging
and tests.

### Helper daemon

`procps-helperd` runs as root under launchd with socket activation. launchd
creates the Unix stream socket that the plist's `Sockets` entry specifies, at
`/var/run/procps-helperd.sock`, and the daemon obtains it with
`launch_activate_socket`. launchd starts the daemon on the first connection, and
the daemon exits a set time after it starts or after its last connection closes,
whichever is later, but not while a snapshot is running.

- The daemon only reads. It never sends signals: `pkill` calls `kill(2)` as the
  invoking user, so the kernel's permission checks still apply.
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

Task 3.2 records where each Darwin extension field falls.

### Other implementation choices

- Pattern matching in `pgrep` and `pkill` uses glibc's `regcomp` and `regexec`
  with `REG_EXTENDED`, as procps-ng does. `darwin-proc` compiles glibc 2.44's
  regular expression code from source, for the reasons in `docs/mappings.md`.
  The Rust `regex` crate's syntax differs from POSIX extended regular
  expressions, for example in bracket expressions and back-references.
- `top` draws the screen itself on top of `crossterm` for raw mode, the
  alternate screen and resize events. procps-ng's layout rules are ported
  directly, and a widget library would add a layout model that has to be worked
  around.
- `pgrep`, `pkill` and `procps-helperd` parse arguments with `clap`. procps-ng
  parses `pgrep` and `pkill` with `getopt_long`, whose syntax `clap` accepts.
  `pkill` first removes the first argument of the form `-<signal>`, as
  procps-ng's `signal_option` does. `clap` errors are rendered in procps-ng's
  format with exit status 2.
- `ps` and `top` use parsers ported from procps-ng. `ps` mixes BSD, UNIX and GNU
  forms in one command line, which `clap` cannot express. uutils/procps uses
  `clap` for `ps` and rejects `ps aux`, `ps -u USER`, `ps -s SID` and `--sort`
  as a result. Its table of format specifiers has only their headers, so `ps`
  uses a translation of procps-ng's table, which also has each specifier's width
  and flags, the macros and the AIX descriptors.
- Errors use `thiserror` in every crate. Each binary, or each set of binaries
  that share an entry function, has a top-level error enum, which decides the
  exit status.
- The tools buffer standard output as C does, through `procps::output`, which
  calls `write(2)` itself. They keep the `SIGPIPE` disposition that they
  inherit, so a closed pipe terminates them silently as it terminates procps-ng,
  unless the parent ignores `SIGPIPE`.
- Library crates are instrumented with `tracing`. The tools install a subscriber
  only when `PROCPS_DARWIN_LOG` is set, so by default they print nothing beyond
  procps-ng's output.

`AGENTS.md` lists the coding conventions that follow from these choices.

## Tasks

Phases 0 to 2 come first. After that, phase 3 (helper) and phase 4 (`pgrep` and
`pkill`) can proceed in parallel; both are needed before phases 5 and 6 are
complete, but `ps` and `top` can start against `LocalSource`.

Each task follows red/green TDD where the change allows it, and is done only
when `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and
`cargo test` pass.

### Phase 0: groundwork

#### 0.1 Data-availability spike (done)

`docs/darwin-data.md` records the results: group lists, pending and blocked
signals, `processor_set_statistics`, `PROC_PIDTHREADID64INFO` and the region
walk, each as an unprivileged user and as root.

#### 0.2 Repository scaffolding (done)

The Cargo workspace has the four crates, with strict lints in
`[workspace.lints]`: `gifopt`'s clippy settings, plus `allow_attributes`,
`allow_attributes_without_reason`, `undocumented_unsafe_blocks`, `missing_docs`,
`unsafe_code` and `unsafe_op_in_unsafe_fn`. `clippy.toml` makes the `cargo`
lints check the unpublished crates. The flake builds the workspace with crane
and checks it with clippy, the tests, the documentation build, `cargo deny`,
`cargo audit`, treefmt and `reuse lint`. The justfile has `build`, `clippy`,
`test`, `doc`, `deny`, `audit`, `reuse`, `fmt` and `check` recipes. `cargo-deny`
allows only licences that a dependency needs and that are compatible with
GPL-3.0-or-later. CI publishes the flake's packages and dependency builds to a
cupboard binary cache, then runs the flake checks on macOS, as `docs/ci.md`
describes.

#### 0.3 procps-ng reference harness (done)

`crates/procps-harness` runs reference scenarios. A scenario in
`scenarios/<tool>/<name>.toml` declares fixture processes with known names and
one command. A fixture can also start extra threads (for `pgrep -w`), set
variables in its environment (for `--env`) and catch signals (for `-H`). The
harness records the exit status, standard output and standard error, and whether
each fixture is still running, was killed or was stopped. For a running fixture,
it also records the signals that the fixture's handlers caught. `pkill`
scenarios can therefore check which processes received a signal. Each pid in the
output is replaced by its name: a fixture's name, `{session}` or `{command}`.

Each run starts a session leader with `setsid`, and the leader starts the
fixtures and then the command, so all of them are in one new session. The
command selects only processes in that session, for example with `pgrep -s 0`.
The runner also starts a decoy for each fixture, with the same name, outside the
session. A command that signals a decoy fails the run, and generation runs each
scenario with and without decoys and rejects it if the outcomes differ. Runs are
therefore independent, and the tests run them in parallel. When the leader exits
or stops, or a timeout passes, the runner sends `SIGKILL` to the leader and to
its process group.

A fixture reports that it is ready once its extra threads have started, and its
main thread then blocks in a read of standard input. Receiving `ready` therefore
does not show that the fixture's threads are asleep. The process that started
the fixture, the leader or the runner, reads the state of each of the fixture's
threads, from `/proc` on Linux and with darwin-proc on macOS, and reads them
again after a yield of the processor until every thread sleeps. Linux can report
another thread's context switches through `perf_event_open`, but a switch can be
a brief wait, so the harness would still have to read the state afterwards.
macOS has no unprivileged interface that reports them.

When the leader starts the command, the harness has seen every thread of each
fixture in state `S`. After that, an extra thread, which blocks every signal,
wakes only for a spurious return from `park`. The main thread wakes for a
signal, or when its standard input closes after the command has finished.
Scenarios can therefore show the states of fixtures and of their threads.

The harness does not wait for the session leader to sleep. In the reference
container, the leader was often in state `R` when the command read it, so a
scenario must not show the leader's state.

The leader and the fixtures run from copies of the host binary, one for each
process name. A runner and its clones share the copies, and the copies are
deleted when the last clone is dropped. macOS assesses an executable file before
the first process from it starts, and the process waits for the result. The
unified log suggests that deleting a file during its assessment can crash
syspolicyd. Before a run first uses a copy, the runner therefore starts the copy
as a fixture on macOS and waits until it reports that it is ready. After a
successful preparation, the assessment has ended before any run starts the copy,
so a run that ends early cannot leave an assessment in progress when the copies
are deleted, and later runs start the copy without a new assessment. If a
preparation times out, its assessment can still be in progress when the copies
are deleted. This preparation happens once for each process name, and a failed
preparation fails every run that needs the name with the same error.

The runner made a new copy for each run until a run of the flake's `tests` check
failed. The log showed syspolicyd looking up a deleted copy and crashing less
than half a second later, and six runs then waited until their limits. The
copies cannot be hard links to the host: when a hard link to an executable file
is deleted, macOS can kill a process that is starting from the same file under
another name.

Output that depends on processes outside the session, such as `ps -e` and bare
`ps`, cannot be checked this way; it belongs in `FixtureSource` tests, or in a
later harness feature that keeps only the session's rows.

`top`'s summary area shows the time, the load and the system's processors and
memory, and its memory and user columns differ between Linux and macOS. A
scenario's `[mask]` table makes the session leader replace them on standard
output before it masks the pids. `top-summary = "collapsed"` replaces each run
of summary lines in a frame with one `[top summary]` line.
`top-summary = "labels"` keeps only the labels of each line, such as `%Cpu(s):`
and `MiB Mem :`, which show the layout that `-1` and `-E` choose. Both keep the
line of task or thread counts. A scenario that selects only the session's
processes can compare those counts, because the fixtures stay in the states that
the scenario gives them. `top-columns` lists column headers, and each character
of those columns becomes `*` in every row. A masked column's range starts one
character after the end of the previous header and ends one character before the
start of the next header. The headers do not mark the edges of the cells, so the
range also covers the end of the previous cell when that cell's header is
justified to the left, and the start of the next cell when that cell's header is
justified to the right. The scenarios therefore mask only columns whose
neighbours' values are no wider than their headers.

The command's environment contains `PATH`, `HOME`, `LC_ALL=C` and `TZ=UTC`. A
scenario's `[environment]` table adds other variables, such as
`POSIXLY_CORRECT`, and can replace `TZ`. When the table sets `LANG` or an `LC_`
variable, the harness leaves out `LC_ALL=C`, which would override it. The table
must not set `PATH` or `HOME`, because the harness needs them to find the tools
and to give each run an empty home directory.

In the container, glibc has its built-in `C` and `POSIX` locales and the
`C.UTF-8` locale that nixpkgs compiles into its output, and no time zone files.
procps-ng would fall back to `C` for any other locale, and would read a time
zone name such as `Europe/London` as UTC, so the golden file would record output
for a different setting. The table therefore accepts only those three locales,
and the name `C.utf8`, which glibc and the tools read as `C.UTF-8`. For `TZ` it
accepts only `UTC` and the POSIX `TZ` strings that glibc and macOS read in the
same way, which `scenario.rs` describes.

Masking replaces a pid with a name but leaves the spaces before it, so the
harness gives every masked process a five-digit pid. It starts processes until
the pid counter reaches 10000, and restarts a run whose pids fall outside 10000
to 99999 or are out of order.

`just harness-generate` runs every scenario against procps-ng 4.0.7 from
nixpkgs, built with procps-ng's default `top`, in a `nixos/nix` container. The
container presents a `pid_max` of 100000, which matches Darwin's pid range, and
runs each scenario's processes as `nobody`. It writes
`golden/<tool>/<name>.toml` and removes golden files that no scenario has. The
`reference` test in the `procps` package runs the same scenarios against this
project's binaries, one test per scenario, and compares the results with the
golden files. A scenario marked `pending` is expected to differ until its tool
is implemented. Its test fails when the scenario matches, so that the mark is
removed.

The flake's `tests` check builds from a source that includes the golden files
and the scenarios, so the flake checks run the comparison too. User and group
names, and uids, are not masked yet; the first `ps` scenario with user columns
needs that.

### Phase 1: Darwin data layer (`darwin-proc`)

#### 1.1 FFI additions (done with 1.2)

The FFI declarations listed under Architecture are in `ffi.rs`, with tests that
compare their sizes and field offsets with the SDK. Each task adds the
declarations that it uses, so every declaration has a caller. The workspace
denies `unsafe_code`, and `darwin-proc` opts out at its root.

#### 1.2 Process enumeration and identity (done)

`ProcessInfo` decodes `kinfo_proc`, read for every process with one
`kern.proc.all` sysctl or for one process with `kern.proc.pid`. `Pid` has
`executable_path` (`proc_pidpath`) and `session` (`getsid`). Errors distinguish
an exited process, a denied read, and data that the kernel does not provide for
a live process, such as `kernel_task`'s executable path.

#### 1.3 Arguments and environment (done)

`Pid::arguments` parses `KERN_PROCARGS2` into the executable path, argv and
environment. Unit tests use byte buffers in the layouts that macOS 27 returns,
including truncated buffers and buffers from processes that have overwritten
their arguments. When another process reads the arguments of an Apple platform
binary such as `/bin/cat`, macOS 27 returns its arguments but not its
environment, even if both processes belong to the same user. Other processes may
be treated the same way. If such a process has an empty `argv[0]`, the kernel
also returns its first environment string. macOS returns the whole environment
of an ad hoc signed program to any process of the same user. macOS 26, which CI
uses, returns the environment of platform binaries too.

#### 1.4 CPU, memory and threads (done)

`Pid::task_info` reads `PROC_PIDTASKINFO`, `Pid::resource_usage` reads
`proc_pid_rusage` with `RUSAGE_INFO_V6`, and `Pid::threads` reads each thread
with `PROC_PIDTHREADID64INFO`, using the IDs that the private
`PROC_PIDLISTTHREADIDS` lists. `PROC_PIDTASKINFO` and `proc_pid_rusage` report
CPU time in Mach absolute time, whose unit is 125/3 nanoseconds on Apple
silicon, while `PROC_PIDTHREADID64INFO` reports nanoseconds. macOS reports 0 for
every thread's sleep time.

#### 1.5 Memory region walk (done)

`Pid::regions` calls `proc_pidinfo` with `PROC_PIDREGIONINFO` repeatedly, from
address 0. It returns each region's address and size, protection, share mode,
user tag, memory object ID, reference count and flags, and its resident, swapped
and dirtied sizes in bytes. Task 2.3 decides which of the sizes that `ps` and
`top` show come from the regions.

The kernel counts the private and shared resident pages in its own 16 KiB pages.
It reports the other page counts in the smaller of the caller's and the target's
page sizes. No call reports another process's page size, so `darwin-proc`
converts every page count with the caller's. On Apple silicon every arm64
process has 16 KiB pages. Only an x86_64 program running under Rosetta can have
4 KiB pages, and its `resident`, `shared_now_private`, `swapped_out` and
`dirtied` sizes are then four times too large.

For each region that has a memory object, the kernel visits every page and
checks whether it is resident. A resident page costs much more to visit than a
page that is not resident, so a walk takes time mostly in proportion to the
process's resident memory. A walk of every process that an unprivileged user can
read, 817 processes with 1.28 million regions in total, took 3.7 seconds. A walk
of an OrbStack helper alone, with 4,831 regions and 1.6 GiB resident, took 860
ms. A walk of a Chrome renderer with 199,201 regions and 330 MiB resident took
130 ms.

#### 1.6 Other per-process data (done)

`Pid::working_directory` reads `PROC_PIDVNODEPATHINFO`, and
`Pid::file_descriptors` lists the open descriptors with `PROC_PIDLISTFDS`. Both
calls fail with `EPERM` for another user's process and for `kernel_task`, so the
helper has to read the working directory and descriptors of other users'
processes. `Terminal::name` finds a terminal's name in `/dev` with `devname_r`.
`Uid` and `Gid` look up names from IDs and IDs from names with `getpwuid_r`,
`getgrgid_r`, `getpwnam_r` and `getgrnam_r`. Each lookup is an IPC call to
`opendirectoryd`, so `procps-core` should cache the names.

#### 1.7 System statistics (done)

`Host` reads the load averages with `getloadavg`, the boot time from
`kern.boottime`, the memory from `hw.memsize` and `host_statistics64`, the swap
space from `vm.swapusage`, each processor's ticks with `host_processor_info`,
the task and thread totals with `processor_set_statistics`, and the number of
login sessions from the login records. Any user can read all of them. The Mach
calls return a `kern_return_t`, which `Error::Mach` reports.

### Phase 2: core model (`procps-core`)

#### 2.1 Domain model (done)

`procps-core` has `Field<T>`, the `FieldGroup`s, `SnapshotRequest`, and the
`Snapshot`, `Process` and `System` records. The records contain the
`darwin-proc` types, so the model does not repeat their fields. A value of
`None` in a record means that the request did not ask for its group.

CPU time and memory form one `Usage` group, because both come from
`PROC_PIDTASKINFO` and `proc_pid_rusage`, which need the same permission. For a
zombie only `proc_pid_rusage` succeeds, and procps-ng shows a zombie's CPU time,
so the group keeps a separate `Field` for each call. Task 3.2 splits the result
of `proc_pid_rusage` into two fields, so the group has three. To let `top`
measure the interval between two snapshots, a snapshot also records the time
since boot from `mach_continuous_time`. Unlike the wall clock, which can be set
backwards, the time since boot never decreases.

#### 2.2 Sources (done)

`ProcessSource`, `LocalSource` and `FixtureSource`. `LocalSource` leaves out a
process that exits while `LocalSource` reads it, and turns every other
`darwin-proc` error into a `Field`: denied, unsupported, or failed with a logged
warning. It reads `KERN_PROCARGS2` once when a request asks for both arguments
and environment. macOS 27 withholds the environment of a platform binary from
other processes, and returns no strings in its place, or only the first string
if the binary's `argv[0]` is empty. `LocalSource` therefore reports another
process's environment as denied when the environment has no strings, or has one
string and the process's `argv[0]` is empty, even if that is the real
environment. A `FixtureSource` reports a requested group that its fixture lacks
as unsupported.

#### 2.3 Linux mappings (done)

Implement and document in `docs/mappings.md`:

- State letters and modifiers (done). With neither the threads nor the task
  information, the state letter is `-`.
- Priority and nice scales for `pri`, `PR` and `NI` (done).
- Scheduling policy names (done).
- Bits of the `f` column, where a Darwin flag has the same meaning (done).
- Memory summary figures (done). `buff/cache` is file-backed pages plus
  purgeable pages, which matches Activity Monitor's "Cached Files", and `avail`
  is free, file-backed and purgeable pages together. XNU counts the speculative
  pages as file-backed too, so they are not added again. procps-ng computes
  `used` as the total minus the available memory, so `free`, `used` and
  `buff/cache` do not add up to the total.
- CPU states (done): Darwin counts all user-mode time as user time and reports
  no nice ticks, so `ni` shows `0.0` and `us` includes the time of niced
  processes.
- The sizes for `trs`, `drs`, `size` and `sz` (done). procps-ng computes `trs`
  and `drs` from the virtual size and the bounds of the code segment in
  `/proc/<pid>/stat`, not from the memory regions. `size` is `VmData` plus
  `VmStk` from `/proc/<pid>/status`, in KiB, and `sz` is the virtual size in
  pages. Darwin does not report the code segment's bounds, so `trs` counts the
  executable regions that are not submaps, which leaves out the shared cache,
  and `size` counts the private writable regions that are not submaps.
- Proportional set size (done): Darwin does not report how many processes share
  each page, so `pss` shows `-`. `uss` is the private resident memory.
- The command-name length (done): the tools cut `p_comm` to Linux's 15 bytes, so
  `pgrep` matches and warns as on Linux.
- How `args` is shown when the arguments are denied (done). procps-ng shows
  `[comm]` when it cannot read `/proc/<pid>/cmdline`, for any reason, so a
  denied command line shows `[comm]` as on Linux.
- What `kernel_task` shows in the `exe` column and the size columns (done): `-`
  for the executable and the region columns, and `[kernel_task]` for its command
  line.

### Phase 3: privileged helper

#### 3.1 Protocol (done)

Request and response types, a version check, framing and size limits, with
round-trip tests. `darwin-proc` derives `serde`'s traits behind its `serde`
feature, which `procps-core` enables, so `procps-core`'s records need no
separate wire types. Paths use `serde`'s encoding of an `OsString`, because
`serde` cannot serialise a `PathBuf` that is not valid UTF-8.

A message is a big-endian `u16` protocol version, a big-endian `u32` length and
a body encoded with `postcard`. The tools and the helper are built together, so
the protocol has one version and no negotiation. A receiver checks the version
before it decodes the body, because `postcard`'s encoding does not describe
itself. `VERSION` must increase whenever the encoding changes. A test compares
fixed messages, which use every enum variant, with their encoding in the current
version. It fails when a field or variant is added, removed or moved, but not
when an enum variant is added at the end. When the versions differ, the helper
replies with a refusal whose header has the helper's version. A request body can
have at most 1 MiB, and a response body at most 256 MiB. The receiver checks the
length before it reads the body, and the body's buffer grows only as the bytes
arrive.

#### 3.2 Access policy (done)

The rules under Architecture, including a decision for each Darwin extension
field. `helper::Caller` contains the user and group IDs from `getpeereid`.
`Caller::redact` replaces each private value that the caller may not read with
`Field::Denied`. XNU sets `P_SUGID` when a process changes its credentials or
executes a set-user-ID or set-group-ID program, and clears it when the process
executes another program. Linux makes a process that has done either of the
first two things not dumpable.

Linux also lets a process read its own private values. The helper does not,
because it knows the client's process ID only from when the client connected. A
client could pass the connection to a child and then execute a setuid program,
and the exception would then give the child the setuid program's private values.
A setuid-root client passes as root, so the difference affects only clients that
fail the check for themselves: those with mixed IDs or with `P_SUGID` set.

The source reads a process's credentials before its private values, and the
process can execute a set-user-ID program, or exit and have its process ID
reused, in between. `Caller::redact` therefore reads the identities again after
the snapshot, and passes on private values only if the caller may read the
process at both readings and its start time is the same. A set-user-ID program
that resets all its IDs to the user's and then executes another program between
the two readings leaves the process looking unchanged, because that exec clears
`P_SUGID`. `docs/helper-security.md` documents that limit.

`proc_pid_rusage` returns the disk I/O counts with the CPU time and memory, so
`darwin-proc` splits the disk I/O counts, with the instruction, cycle and energy
counters, into `ResourceCounters`, which only the owner and root may read. The
disk counts correspond to `/proc/<pid>/io`. Linux has no cumulative per-process
instruction or cycle count, and opening a performance counter for a process
needs a ptrace read-access check. Linux has no per-process energy count. The
rest of `ResourceUsage` goes to every user. The runnable time, which includes
the running time, corresponds to `sum_exec_runtime` plus `run_delay` in
`/proc/<pid>/schedstat`, and the wired size, footprint and page-ins to the sizes
and faults in `status` and `stat`. The CPU times and page-ins of the children
that the process has reaped correspond to `cutime`, `cstime` and `cmajflt` in
`stat`. The wakeups have no Linux counterpart, and reveal no more than the CPU
time.

The helper withholds the list of open file descriptors, because Linux lets only
the owner list `/proc/<pid>/fd`. It sends their number to every user. Linux 6.2
and later report the number as the size of that directory, which `stat` returns
to every user, and procps-ng's `fds` column reads it there.

The memory regions go only to the owner and root, as `maps` and `smaps_rollup`
do on Linux. `RegionTotals` goes to every user, as the text and data sizes in
`statm` do. `top`'s `CODE` and `DATA` fields and `ps`'s `size` use the totals.
`ps`'s `trs` and `drs` come from `start_code` and `end_code` in
`/proc/<pid>/stat`, which Linux hides from a caller that fails the ptrace
read-access check. For such a process, procps-ng shows `trs` as 0 and `drs` as
the whole virtual size. Task 5.4 applies `Caller::may_read_private` to reproduce
that output.

The resident anonymous, resident file-backed and compressed memory from
`task_info` with `TASK_VM_INFO` go to every user, as `RssAnon`, `RssFile` and
`VmSwap` in `/proc/<pid>/status` do.

The `PROC_PIDTASKINFO` counters go to every user. The faults, page-ins and
context switches correspond to counts in `stat` and `status`. Linux has no
per-process count of Mach messages or system calls, and those counts reveal no
more than the CPU time. Thread names, states and priorities go to every user, as
`/proc/<pid>/task` does. The executable path and the session go to every user,
because macOS gives them to every user without the helper. Linux guards
`/proc/<pid>/exe` with the ptrace read-access check, so task 5.4 shows `-` in
`ps`'s `exe` column where Linux would.

#### 3.3 Daemon (done)

Socket activation, `getpeereid`, request handling through `LocalSource`, time
limits, idle exit and logging. An integration test runs the daemon unprivileged
on a temporary socket to exercise the transport. The daemon replies with a
`Refusal` when it cannot take the snapshot, runs out of time, would send a
response larger than `Response::LIMIT`, or is too busy.

`darwin-proc` declares `launch_activate_socket`, which the `libc` crate lacks,
and reads the peer of a connection with `getpeereid` and `LOCAL_PEERPID`. The
daemon takes its socket from the `Listeners` entry in the `Sockets` dictionary
of its launchd property list, or, in tests, binds the path that `--socket`
gives. It exits 60 seconds (the default of `--idle-timeout`) after it starts or
after its last connection closes, whichever is later, but not while a snapshot
is running (task 3.7).

The daemon serves each connection on its own thread and keeps at most 256
connections open, 64 of them for one user. Like dbus-daemon's
`max_connections_per_user` and systemd's `MaxConnections=`, these limits only
protect the daemon from running out of descriptors and memory, and normal use
never reaches them. launchd's default soft limit of 256 open files is below what
the connection limits need, so the daemon raises its soft limit to 320, within
the hard limit. The work is limited separately. The daemon has one worker for
each processor, and each worker takes one snapshot at a time. A request that
finds every worker busy waits in a fair queue: when a worker becomes free, the
request whose user has the fewest snapshots running goes next. One user who
sends many requests therefore delays mostly their own. `Refusal::Busy` goes to a
connection beyond the connection limits, and to a request that waits for a
worker beyond its snapshot time limit or gets one with less than half that limit
left. A snapshot that starts so late would probably reach the limit, keep the
worker from other requests until then, and end in `Refusal::TimedOut`.

A client has 1 second to send its request. The helper then has 10 seconds (the
default of `--time-limit`), including any wait for a worker, to read the process
data, and the client has another 10 seconds to receive the response. Each read
and write gets the time that remains as its socket timeout, so a tool that sends
its request one byte at a time cannot keep the connection open beyond the
request's 1-second limit. The response has its own time limit so that the helper
can still refuse a request that used up its time limit. The helper sends
`Refusal::TimedOut` when the time limit passes, even while a single read from
the kernel keeps the snapshot running, as task 3.7 describes. A connection's own
reads and writes can still get stuck, so a watchdog stops the daemon when a
connection runs 30 seconds beyond its time limits, and launchd starts a new one
for the next connection.

The daemon logs JSON to standard error at the level that `PROCPS_DARWIN_LOG`
sets, or `info`. At `info` and above, it logs its start and stop, and errors
that a client cannot cause. Any user can send requests as fast as the daemon
answers them, and an event for each would let that user fill the disk. Each
snapshot that the daemon sends, each refusal that a client causes, each request
that it cannot read or that the client abandons, and each value that it cannot
read from a process therefore log at `debug`. The daemon logs the cause of a
`Refusal::Failed` as an error. Any user can start a process and then delete its
executable, and reading that process's executable path then fails. In task 3.5
the property list sets `StandardErrorPath` so that launchd writes the log to a
file, and newsyslog rotates the file.

#### 3.4 Client (done)

`HelperSource`, source selection at start-up, the checks of the socket's path
and peer, and the override variable.

`HelperSource` connects to `/var/run/procps-helperd.sock`. Before it connects,
it checks that the path is a socket that root owns and that has no other links,
so that a symbolic or hard link to another socket fails. After it connects, it
checks that `getpeereid` reports root, which means that root called `listen` on
the socket. `docs/helper-security.md` describes what the checks leave open. The
whole exchange has a 30-second deadline. The defaults of the helper's time
limits add up to 21 seconds, so the tool receives the helper's response or
refusal before its own time runs out. Every error becomes `SourceError::Helper`.
When the helper refuses a request and closes the connection while the tool is
still writing it, the write fails with `EPIPE` or `ENOTCONN`, and the tool then
reads the refusal.

`SourceChoice::choose` decides the source, and the tools will call it at
start-up. `PROCPS_DARWIN_SOURCE` forces a source when it is `local` or `helper`,
an empty value counts as unset, and any other value is an error. When the
variable forces the helper, the tool returns the helper's errors and does not
read process data itself, so those errors are visible when debugging the helper.
Root reads process data itself. A user other than root reads through the helper
when its socket exists, and reads process data itself when the helper fails.
After an error that the helper would repeat, such as an untrusted socket or
another protocol version, the tool reads every later snapshot itself, so `top`
does not wait for a failing helper on each refresh. When a tool reads process
data itself, it shows `-` for each value that macOS withholds from other users'
processes, including values that Linux shows to every user.

#### 3.5 Packaging (done)

The launchd plist, a nix-darwin module that installs the daemon's launchd job,
and install and uninstall instructions for users without nix-darwin.

`nix/helper.nix` defines the launchd job once. The nix-darwin module,
`darwinModules.default`, installs the job with the packaged binary when
`services.procps-helperd.enable` is set. For an installation without nix-darwin,
`just helper-plist` writes the standalone job to `packaging/launchd/`. The
standalone job runs `/usr/local/libexec/procps-helperd`. `docs/helper.md`
describes both installations and how to remove them.

One flake check compares the committed property list with the generated one.
Another evaluates the module in a nix-darwin system. It compares the module's
job with the standalone job, apart from the program arguments, checks that the
module's job runs the packaged binary, compares the newsyslog rule, and checks
that the activation script sets the log's mode.

launchd creates the socket at `/var/run/procps-helperd.sock` with mode 0666,
because every user's tools connect to it and `connect(2)` needs write permission
on the socket. macOS empties `/var/run` at boot, so a directory for the socket
would have to be created again at every boot before launchd binds the socket.
Apple's own launchd sockets, such as `syslog` and `mDNSResponder`, are directly
in `/var/run`.

A root-owned directory would have stopped processes other than root from
creating a file at the socket's path. `/var/run` has no sticky bit, so a process
running as a member of the `daemon` group can remove or replace the socket at
any time. The client refuses a path that is not a socket that root owns with one
link, and the tools then read process data themselves. `docs/helper-security.md`
describes what such a process can still do.

The helper logs to `/var/log/procps-helperd.log`. At the `debug` level, which an
administrator can turn on, the log records every request with the client's user,
and errors during a connection record the client's user at the default level.
Both installations therefore create it as `root:admin` with mode 0640 before
launchd starts the helper. launchd would otherwise create it with mode 0644. A
newsyslog rule in `packaging/newsyslog/` rotates the log at 1 MiB and keeps five
old logs. The `B` flag stops newsyslog from writing a plain-text line into the
JSON log.

The helper receives the log only as its standard error, which launchd opens, so
the helper cannot reopen the log after a rotation. A helper that tools such as
`top` keep busy never reaches its idle time. After it has run for an hour, the
helper therefore exits at the next check that finds no open connection and no
running snapshot, and launchd starts a new helper, with the new log, for the
next connection. The listener checks when a client connects, before it accepts
the connection, and at least once a second. A listener that accepted first would
always find an open connection while clients keep arriving. Compressing a
rotated log would delete the file that an old helper still writes to, so the
rule does not compress rotated logs.

#### 3.6 Threat model (done)

`docs/helper-security.md` covering untrusted local clients, denial of service
through expensive requests, information disclosure under the access policy, pid
reuse, processes that change their credentials while the helper reads them, and
spoofed sockets. Task 3.3 leaves two costs for it to document. A user can keep
workers busy with requests that walk every process's memory regions, and the
fair queue limits the delay that this causes other users but not the processor
time. Each connection keeps its whole snapshot and the encoding in memory until
it has sent the response. Task 3.7 bounds the snapshot's size. A user who keeps
the helper busy makes it refuse other users with `Busy`, and those users' tools
then read process data themselves. A tool that reads process data itself cannot
read other users' arguments, because macOS withholds them. What `pgrep -f` and
`pkill -f` can match for those users therefore changes from one run to the next.
A timeout or `Busy` does not make a tool stop using the helper, so a helper
whose connections get stuck costs `top` up to 30 seconds on each refresh.

#### 3.7 Bounded snapshots (done)

Any user controls the cost of every snapshot that includes their processes. A
process can split its memory into millions of regions, and a walk of its regions
visits each one. When a request asks for the code and data totals, which every
user receives, the helper walks the regions of every process that the request
selects, whoever sent the request. Without a way to stop a snapshot, one request
could keep a worker for longer than the watchdog allows. The watchdog then stops
the helper and drops every user's connections. Such a request could also make
the helper keep gigabytes in memory.

`ProcessSource::snapshot_within` takes a `Budget`: a deadline and a limit on the
snapshot's estimated size in memory. `LocalSource` checks the budget before and
after each process, and after each memory region, which it reads through
`darwin-proc`'s `RegionWalk`. It stops with `SourceError::TimedOut` or
`SourceError::TooLarge` when the snapshot reaches a limit. `Source` and
`HelperOrLocal` pass the budget on. `HelperSource` and `FixtureSource` use the
default implementation, which ignores it. The helper gives each snapshot the
rest of the request's time limit and `Response::LIMIT` as its budget, and
refuses the request with `Refusal::TimedOut` or `Refusal::ResponseTooLarge` when
the snapshot reaches a limit. Each memory region counts as 96 bytes in the
estimate, about twice its encoded size, so a snapshot with about 2.8 million
regions is refused although its encoding would fit. The budget applies to an
estimate, so the helper still checks the encoding's size before it sends the
response.

The budget cannot interrupt a single read from the kernel. Reading one memory
region takes time in proportion to the region's size, even when little of it is
resident, and a review measured 65 seconds for a 64 TiB private file mapping
with one page touched. The helper therefore takes each snapshot on a thread of
its own and answers the client with `Refusal::TimedOut` when the time limit
passes. The thread keeps its worker until the snapshot finishes, so a process
with such a mapping costs a worker for each request that selects it, for as long
as the read takes. A helper that exits cannot finish until the read returns, and
launchd runs only one instance of a job, so no request would be served until
then. The helper therefore does not exit at its idle time or after an hour while
a snapshot runs. So a read that never returns keeps the helper running with one
worker fewer.

Without a budget, a request for the regions of a process with three million
regions took 9.9 seconds and produced a response of about 132 MiB. With a
1-second time limit the helper now refuses the request after 1.0 seconds. With
the default 10-second limit, it refuses the request at the memory limit after
1.4 seconds.

### Phase 4: pgrep and pkill

#### 4.1 Option parsing (done)

Parse every procps-ng 4.0.7 option, including `-<signal>`, `--signal`, combined
short options and long options. Reference scenarios cover usage text, error
messages and exit codes (0 for a match, 1 for no match, 2 for a syntax error, 3
for a fatal error).

`procps::pgrep::Options::parse` reads the command line into typed options.
`pkill` first removes the first argument of the form `-<signal>`, as procps-ng's
`signal_option` does.

`clap` checks the syntax, and returns the values grouped by option, not in
command-line order. procps-ng handles each option as `getopt_long` returns it,
so the parser replays each occurrence in command-line order through a port of
procps-ng's option loop. The first failure then decides the error, and `-h` or
`-V` takes effect where it appears. The replay sorts the occurrences by their
positions, so it needs the position of every occurrence. With
`ArgAction::Count`, `clap` keeps only the last position, so each flag uses
`ArgAction::Append`.

`clap`'s error messages are not glibc's. When `clap` rejects a command line, the
parser scans the arguments as glibc's `getopt_long` does, to find the first
error and glibc's message for it. The tool prints the message prefixed with
`argv[0]`, and the message contains the original bytes of the arguments.
`getopt_long` returns each option before the error to procps-ng's loop, which
handles it before `getopt_long` reports the error, so the parser replays those
options first. An option such as `-h` or an invalid list then ends the loop
before the error is reported.

One table lists every option with its short form in each tool, and both the
`clap` command and the scanner are built from it. The options are in the order
of procps-ng's `longopts`, because glibc lists the possibilities of an ambiguous
abbreviation in that order. With `POSIXLY_CORRECT` set, the options end at the
first operand, as in glibc. Before `clap` runs, `detach_equals_values` moves a
value such as the `=x` of `-d=x` into an argument of its own, because `clap`
would drop the `=`.

The pid file of `-F` is read where procps-ng reads it, after the checks of `-L`
without `-F` and of `-F` with `-p`, and before the checks of `--quiet` and the
pattern. An error in reading the pid file therefore comes before the errors of
those later checks.

Numbers are read as procps-ng reads them. Numeric list elements are read with
`strict_atol`'s limits. Signal numbers, given as `-<signal>` or with `--signal`,
are read with a reimplementation of C's `strtol`. A value of `--signal` that
starts with a digit but is not a signal, and the value of `-O`, are read as
glibc's `atoi` reads them, which truncates the number to an `int`.

`--cgroup`, `--ns` and `--nslist`, `pkill`'s `-q` and `-m`, and the names of
Linux signals that Darwin lacks are handled as procps-ng handles them. After
procps-ng's checks, the parser records the first of these options that is still
in effect, and the tools refuse it with status 2 where procps-ng would start to
select processes. procps-ng compiles the pattern there first, so a regex error
comes before the refusal. `--ns` with a pid that `atoi` reads as 0 is not
refused, because procps-ng's case for `--ns` then falls through to the case for
`-r` and uses the argument as the list of run states. `pgrep` accepts `--queue`,
`--mrelease` and `--echo` and ignores them, as procps-ng does.

A later `--signal` replaces a Linux signal, as it replaces any signal. `pkill`
applies `-<signal>` before every `--signal`, wherever `-<signal>` appears.
`pgrep` ignores the signal unless `-H` is given. The names of Darwin's `SIGEMT`
and `SIGINFO` are signals only as values of `--signal`, because procps-ng on
Linux reads `pkill -emt` as `-e -m -t`.

A signal number keeps Darwin's meaning, so `pkill -10` sends Darwin's signal 10,
`SIGBUS`, whereas on Linux it sends `SIGUSR1`. A user on macOS finds signal
numbers in macOS's `kill -l` and `<signal.h>`, so the tools use Darwin's
numbering. Signal names mean the same on both systems, and `docs/mappings.md`
lists the numbers that refer to the same signal on both. Darwin has no signals
from 32 to 64, which are Linux's real-time signals, so the tools refuse those
numbers with status 2, as they refuse the names of real-time signals.

`-V` prints `<program> from procps-darwin <version> (procps-ng 4.0.7)`, so the
output does not claim to be procps-ng.

As in procps-ng, the name that a tool was run as decides its behaviour: `pkill`
or `lt-pkill` selects `pkill`'s behaviour, and any other name selects `pgrep`'s.
This project does not implement procps-ng's `pidwait`, which runs under the name
`pidwait` or `lt-pidwait`. The name is the bytes of `argv[0]` after its last
`/`. procps-ng's own messages begin with that name, and glibc's getopt messages
begin with the whole `argv[0]`, both with their bytes unchanged.

Standard output is line-buffered on a terminal and fully buffered otherwise, and
standard error is unbuffered, as in C. When a write to standard output fails,
the tool prints `<program>: write error` and exits with status 1, as procps-ng's
`close_stdout` does. The message ends with a description of the error when the
final flush fails. It also ends with `Bad file descriptor` when standard input
and standard output were both closed at start-up. procps-ng's standard output
descriptor then stays closed, so `fclose` fails, unless a pid file that `-F`
opened by its path has taken that descriptor. When a write to standard error
fails, the tool exits with status 1.

Rust's runtime changes two things before `main` runs: it opens `/dev/null` in
place of a standard stream that is closed, and it ignores `SIGPIPE`. procps-ng
keeps both as it inherits them. A constructor in `darwin-proc` records them
first. At start-up, the tools restore the `SIGPIPE` disposition, and a standard
output or standard error that was closed becomes `/dev/null` opened for reading
only, so that writes to it fail and `pgrep -h >&-` exits with status 1, as
procps-ng does. procps-ng's `main` calls `epoll_create` before anything else, so
its epoll descriptor takes the lowest standard descriptor that was closed, and
writes to that stream fail with `EINVAL`. The tools fail those writes with
`EINVAL` too, so `pgrep -h >&-` prints `write error: Invalid argument`, and
`pgrep -h >&- <&-` prints `write error: Bad file descriptor`. `pgrep -F` gives
Linux's errors for the path of a descriptor that was closed at start-up, such as
`/dev/stdin` after `<&-` or `/dev/fd/3` after `3>&-`: `ENXIO` for the epoll
descriptor, which takes the lowest closed descriptor, and `ENOENT` for a
descriptor that stays closed. With `SIGPIPE` inherited as ignored, a write to a
closed pipe fails with `EPIPE`, which the tools do not report, and otherwise
`SIGPIPE` ends them.

#### 4.2 Matching (done)

Match by pattern, `-f`, `-i`, `-x`, `-v`, `-u`, `-U`, `-G`, `-g`, `-P`, `-s`,
`-t`, `-p`, `-F`, `-L`, `-r`, `-H` (from the caught-signal mask), `-O`, `--env`,
`-n`, `-o` and `-A`, excluding the tool's own process.

`procps::pgrep` ports procps-ng's `select_procs`. It takes a single snapshot of
all processes. The snapshot includes the arguments only for `-f` and `-a`, the
environment only for `--env`, and the threads only for `-w` and `-r`. `-r` needs
the threads because they decide the state. The selection applies the filters in
procps-ng's order, matches the pattern, and keeps one task for `-n` or `-o`,
with procps-ng's tie-break on the task's ID. Like procps-ng, it compares start
times, and computes the elapsed time for `-O`, in clock ticks since boot, at 100
ticks a second.

The pattern is matched against the command name, or with `-f` the command line,
as procps-ng shows them. `procps-core` ports the escaping of `library/escape.c`,
and the construction of the command line in `library/readproc.c`
(`read_unvectored` and `fill_cmdline_cvt`). The escaping and `regcomp` depend on
the locale's character encoding, so `pgrep` sets the locale from the environment
before it compiles the pattern. It calls `darwin_proc::set_locale`, which sets
the calling thread's locale from the environment as procps-ng's
`setlocale(LC_ALL, "")` sets the process's locale. The call fails as a whole
when the environment sets any category to a locale that does not exist, and the
locale then stays C. `darwin_proc::set_locale` reads locale names as glibc reads
them, so `C.utf8` is C.UTF-8 and `en_US` is an ISO 8859-1 locale. glibc's regex
code, compiled outside glibc, has no collation rules of its own. It reads only
the name of the `LC_COLLATE` locale, to reject a range with a multi-byte end in
glibc's locales without collation rules. `docs/mappings.md` describes the
resulting differences in ranges and equivalence classes.

Linux does not expose a process with pid 0 in `/proc`, so procps-ng never lists
one. The selection therefore leaves out `kernel_task`, which has pid 0 on
Darwin.

`pgrep` prints the pids with the delimiter, or their number with `-c`, and
nothing with `--quiet`. If no process matches, it prints procps-ng's warning
when `-f` is not given and the pattern is longer than 15 bytes without a `|` or
`[`.

#### 4.3 Output (done)

Implement the output options `-l`, `-a`, `-Q` and `-w`. `-w` lists 64-bit Darwin
thread IDs in place of Linux TIDs; document this in `docs/mappings.md`.

`pgrep` prints each pid, or with `-w` each thread ID, followed for `-l` by the
name and for `-a` by the command line, as procps-ng's `output_strlist` does.
With `-l` or `-a`, `-Q` quotes the name, or each argument of the command line,
as procps-ng's `shell_quote_vector` does. The text after the ID is cut to 131071
bytes: procps-ng's buffer has 128 KiB, and the last byte is the NUL.
`procps-core` builds the argument vector as procps-ng's `CMDLINE_V` item does.
The vector contains only `-` when the process has no arguments or the source
could not read them.

Linux calls each thread a task, and with `-w`, `pgrep` lists the threads as
tasks. `LinuxTask`, which gives each task's ID, name and state, is in
`procps-core`, so `ps -L` can use it too. `docs/mappings.md` describes how
Darwin's threads map to Linux's.

#### 4.4 Signals (done)

Send the signal with `kill(2)`. Task 4.1 parses the signal names and numbers for
Darwin's signal set, which has `SIGINFO` and `SIGEMT` and no real-time signals.
Report failures in procps-ng's format, and with `-e` report each signal that
`pkill` sends. Just before signalling, read each process's start time again and
skip a process whose start time has changed, because its pid now belongs to
another process.

`pkill` sends each signal with `darwin_proc::Pid::send_signal`, as the invoking
user, so the kernel's permission checks apply. `kill(2)` reads 0 as the caller's
process group, -1 as every process that the caller may signal, and other
negative pids as process groups, so `send_signal` refuses pids of 0 and below.
`kernel_task` has pid 0, and the selection leaves it out. `pkill` ignores a
process that has exited, prints `killing pid <pid> failed: <description>` for
any other failure, prints each signalled process with `-e`, and exits with
status 0 if `kill(2)` succeeded for any process. With `-c`, it prints the number
of selected processes after the lines of `-e`.

The read of each start time before the signal is the only read of process data
that does not go through `ProcessSource`. It always asks the local kernel,
because `kill(2)` acts on the processes that the kernel has at that moment.
Tests replace the read and the signal through the `Signaller` trait.

#### 4.5 Unsupported options (done)

`-m`, `-q`, `--cgroup`, `--ns` and `--nslist` exit with status 2 as described
under compatibility rules. Task 4.1 implements the refusal.

#### 4.6 Tests (done)

Reference scenarios through the harness, and macOS integration tests that start
children with known arguments, environment, process group, session and
pseudo-terminal.

The reference scenarios of tasks 4.1 to 4.4 compare `pgrep` and `pkill` with
procps-ng. `crates/procps/tests/pgrep.rs` runs both tools against children on
the live system. The tests select children with `pgrep` by command line,
environment, process group, parent, session, terminal, age and start order, and
run `pkill` with a signal and `-e`. The age test also selects launchd by its
pid. Each child is the test binary itself, running an ignored test with a marker
argument that no other process uses: the test binary's pid followed by a
counter. A child that starts children of its own gives them its marker followed
by a counter. The environment and age tests, and the process group test for
`-P`, also run a query that must select no process. The process group, session
and start-order tests check that a query selects some of their children and
leaves out the others. The process group and session tests start two children in
one process group or session. A child reports on standard output that it is
ready. The tests wait for that report, and for the end of a child, with
`poll(2)` and a deadline, and they do not sleep for a fixed time or poll the
process table. The only system tool that they start is `sandbox-exec`. The
`pkill` test starts its child and `pkill` in a sandbox that lets them signal
only the processes in the sandbox, so a selection bug cannot signal the user's
other processes. macOS refuses to apply that sandbox under some sandbox
profiles, including the profile that Nix applies to each build on macOS, even
with `sandbox = false`. When `sandbox-exec` is refused for that reason in the
Nix build of the tests, and the test's real group is `nixbld`, the default value
of Nix's `build-users-group` when Nix runs as root, the test runs `pkill`
without a sandbox of its own. Nix sends `SIGKILL` to the processes of a build
user before it starts a build as that user. macOS can also start processes for a
build user during a build, such as a `distnoted` agent, and a selection bug
could kill them. The test accepts that, because no person uses a build user's
account. Otherwise the test sends signal 0 to every process except the test
binary, its ancestors and its descendants. It ignores the processes that run the
test binary with a marker of the test run. It also ignores a process that is
exiting, which includes a zombie. A zombie accepts signal 0 from every process,
even from a sandbox, and the kernel discards every signal to a process that is
exiting. In this fallback, the test runs `pkill` without a sandbox of its own
only if the check finds no other process that accepts the signal. The check does
not probe the ancestors. When other processes of the user accept the signal, the
test fails and lists them. Further tests run the fallback in an outer sandbox
that confines signals, and under which macOS refuses the test's sandbox. They
run it alone, with an orphaned process of the test run, and with an orphaned
process of no run. They also check, in a sandbox, that the process that runs
`pkill` fails before it runs `pkill` when its parent is in its sandbox or when
`PROCPS_DARWIN_TEST_CONFINEMENT` is missing or has an unknown value. macOS
refuses their sandboxes in a Nix build, so they run only outside Nix.
`nix/checks.nix` sets `PROCPS_DARWIN_TEST_NIX_BUILD` for the tests. A refusal
skips a scenario only when that variable is set, and otherwise fails the test.
The variable also lets the `pkill` test skip its check of the process table, as
described above.

For the session and terminal test, the child calls `setsid`, opens a
pseudo-terminal with rustix, and makes it its controlling terminal. It then
starts a member of its session in a new process group, and reports the
terminal's name and the member's pid. For the environment test, the child must
also not be an Apple platform binary such as `/bin/sleep`: macOS 27 withholds
the environment of an Apple platform binary from every other process, but gives
the environment of an ad hoc signed program, such as the test binary, to the
other processes of the same user. `pgrep` has no option that selects by nice
value, so the nice-value test moves to task 5.8.

### Phase 5: ps

#### 5.1 Option parsing (done)

Port procps-ng's parser, including the UNIX, BSD and GNU syntaxes, the rules for
mixing them, and the warning for `ps -aux`. Support the default personality
first and the other `PS_PERSONALITY` values after the rest of phase 5.

`procps::ps` translates `src/ps/parser.c`, and the parts of `global.c`,
`select.c`, `sortformat.c`, `help.c` and `display.c` that parse the command line
or handle options such as `--help`, with which procps-ng exits before it lists
processes. The parser produces typed options: the selection, the columns and
sort keys, the thread display, the process tree, the header and the screen size.
Tasks 5.2 to 5.6 select, sort and print processes from them.

procps-ng parses the command line in up to two passes. The first pass reads an
argument that is a dash followed by a letter, such as `-ef`, as UNIX options,
and reads BSD options, long options and the trailing pids, such as `-123` for a
process group, as they are. When the first pass fails, procps-ng resets its
state and parses the whole command line again, now reading an argument that is a
dash followed by a letter as BSD options. `ps -aux` is therefore `ps aux` when
no user is called `x`. An error in a format or sort list, in the predefined
formats or in the selection options also makes a pass fail, so each pass reads
the format and sort lists, builds the formats and checks the selection options.
The parser uses the specifier table from `src/ps/output.c` for that, with each
specifier's header, width and flags. If the BSD pass also fails, `ps` reports
the first pass's error. A personality that forces BSD syntax skips the first
pass, and `ps` then reports the BSD pass's error. procps-ng 4.0.7 prints no
warning for `ps -aux`, although its FAQ still describes one.

The parser keeps procps-ng's quirks where the reference harness shows them.
procps-ng writes its message for the first unknown specifier of the run into a
static buffer of 80 bytes, so the message is cut to 79 bytes, and every later
unknown specifier gets the same message. When the parser uses `PS_FORMAT` and
its value is not a valid format list, procps-ng warns with the error, and for an
unknown specifier the error is the saved message. `-D` reads on after its value,
so the rest of `-Dabc` is read as options too. procps-ng computes the screen
size and warns about a small screen when it starts, and again when it resets its
state for the BSD pass. The warning therefore comes twice whenever the BSD pass
runs, including with a personality that skips the first pass. BSD's `T`, and `t`
without a list, select the terminal of `ps` itself, which task 5.2 reads. An
argument that starts with `--` and a non-ASCII letter is a long option only in a
locale where glibc's `iswalpha` accepts the letter. `docs/mappings.md` describes
how the tools approximate glibc's classes.

The parser applies every personality that procps-ng knows, because
`set_personality` only sets flags and the names of macros for the predefined
formats. An unknown name selects the defaults, as in procps-ng. The scenarios
check the parser's errors with the `bsd` personality, and the output of the
other personalities needs the formatter of task 5.3.

Every error exits with status 1, as in procps-ng. No selection option of `ps` is
for a Linux concept. `-M`, `Z` and `--context` add columns, which task 5.4 shows
as `-`. `-V` prints `ps from procps-darwin <version> (procps-ng 4.0.7)`, as
`pgrep -V` does. `--info` prints procps-ng's debugging information, with
Darwin's values, and leaves out the line with the versions of glibc and gcc.

procps-ng's `ps` has no epoll descriptor, so with standard output closed it
reports `write error: Bad file descriptor`. `procps::output::Output::new` gives
`ps` C's streams without the epoll behaviour of `pgrep`, which
`Output::with_epoll_descriptor` keeps.

procps-ng's `main` also installs a handler for most signals, and `ps` installs
the same one with `darwin_proc::catch_signals`. `SIGPIPE` makes `ps` exit with
status 0, even when the parent ignores the signal, and `SIGHUP` makes it exit
with status 1. `SIGUSR1` and `SIGUSR2` make it print the signal's number and
name and exit with status 1. `SIGTERM` ends it silently. For each other signal
that has the handler, `ps` prints the signal's number and name and asks for a
bug report. It then restores the signal's default action and sends the signal to
itself, and exits with status 1 if it continues after that. `SIGTTIN`, the only
stop signal with the handler, stops it until `SIGCONT` unless its process group
is orphaned, and on Darwin the default action of `SIGIO` discards the signal.
`SIGINT`, `SIGQUIT`, `SIGKILL`, `SIGSTOP`, `SIGCONT`, `SIGTSTP`, `SIGTTOU`,
`SIGPROF`, `SIGWINCH`, `SIGURG` and `SIGCHLD` have no handler.
`docs/mappings.md` describes the differences on Darwin.

The reference scenarios in `scenarios/ps/` check the usage text, `ps L`, and the
errors and warnings of the parser.

#### 5.2 Process selection (done)

Select processes with `-A`, `-e`, `-a`, `-d`, `-N`, `T`, `r`, `x`, `-C`, `-G`,
`-g`, `-p`, `-q`, `-s`, `-t`, `-u`, `-U`, `--ppid` and the other long forms.

`ps` ports procps-ng's `want_this_proc` from `select.c`. `-A`, `-e` and BSD's
`ax` select every process. Otherwise, the selection options without values
(`-a`, `-d` and BSD's `a`, `x` and `g`) have tests, which apply when one of
those options was given, and also when no selection list was given. A process is
accepted if it passes those tests or if one of the lists matches it. Without any
selection option, the tests accept the processes that have the effective user ID
of `ps` and its controlling terminal, and in BSD syntax those that have its
effective user ID and any terminal. BSD's `r` then keeps only the accepted
processes that are running or in an uninterruptible wait, and `-N` inverts the
result.

`ps` first takes a snapshot of every process's identity, from which the
selection decides whether it may select each process. If the columns, the sort
keys or BSD's `r` need more than the identity, a second snapshot reads that
data, only for the processes that the selection may select, because a walk of
every process's memory regions takes seconds. The selection is then applied
again to the second snapshot's record of each process. The row shows that
record, so every row satisfies the selection, as in procps-ng. A process that
exits between the two snapshots is left out, and so is one whose start time
shows that another process has taken its pid. Without a sort key, `ps` lists the
processes in ascending order of pid, as Linux's `/proc` lists them. For `-q`,
and for a `-p` that procps-ng reads directly, `ps` lists the processes in the
order of the list, once for each time that the list has a pid, as procps-ng's
`procps_pids_select` reads them. The default selection and BSD's `T` compare
each process's terminal with the terminal in the first snapshot's record of `ps`
itself.

Linux does not show its idle tasks, which have pid 0, in `/proc`, so procps-ng
never lists a process with pid 0. `ps` leaves out `kernel_task`, which has pid 0
on Darwin, as `pgrep` does. A script that passed the output of `ps -e -o pid=`
to `kill` would otherwise signal its own process group. `-s` and the session
columns take a zombie's session from another process in its process group, as
`pgrep -s` does, because Darwin's `getsid` fails for a zombie. The first
snapshot has every process, so this also works for `-p` and `-q`. The test of
`-a` and `-d` for session leaders uses `EPROC_SLEADER`, which also decides the
`s` in the `stat` column.

Unit tests check every selection against snapshots from `FixtureSource`,
including processes whose real, effective and saved IDs differ. The reference
scenarios check the selections that a command can limit to its session: `-s`,
`--sid`, `-g` with sessions, trailing sessions, process groups and pids,
`--ppid`, `-p`, `-q`, BSD's `p`, BSD's `r` with `-p`, and the header and exit
status 1 when no process is selected. The default selection, `-a`, `-d`, `-e`,
`-N`, `-t`, `-u`, `-U`, `-G`, `-C`, `T`, `a` and `x` select processes outside
the session, so only unit tests check them. BSD's `r` with a selection of the
whole session would depend on whether the session leader is running when `ps`
reads it.

#### 5.3 Format engine (done)

Format lists, custom headers (`=`), widths (`:`), sorting (`--sort`, `k`),
`PS_FORMAT`, and the predefined formats (`-f`, `-F`, `-l`, `-j`, `j`, `l`, `s`,
`u`, `v`, `X`, `-y`).

`ps` ports `show_one_proc` and `check_header_width` from `output.c`, and
`check_headers` and the sorting of `fancy_spew` from `display.c`. Each column
starts where procps-ng starts it. A value that is wider than its column moves
the rest of the line to the right, and the padding before later columns takes
the difference back, with at most 144 spaces before a column. A column without a
width limit, such as `args`, is cut to its width unless it is the last column,
which has the rest of the line. procps-ng tries the screen's width and each
multiple of it as the width of the line, and stops at the first that fits the
columns or that reaches 65536 columns. procps-ng computes the room of the last
column in unsigned arithmetic, so a last column that starts past the end of the
line has the whole output buffer, and one that starts exactly at the end keeps
only its first byte. A signal mask has 16 digits when the line has room for
them, and 8 otherwise. With `--delimiter`, one byte separates the columns,
without padding. The header is printed once, never, or with `--headers` at the
top of each screen. With a single header, procps-ng leaves it out when every
specifier's header is empty. When no process is selected, `ps` prints the
header, unless the options leave it out, and exits with status 1.

Each specifier in the table of `output.c` specifies the function that prints its
value and the item of procps-ng's process library that it sorts by. `Printer`
and `Item` translate those functions and items, and their variants have
procps-ng's names. A column's text is escaped as the `escape_str` of `output.c`
escapes it, into the column's screen cells. In a UTF-8 locale, `escape_str` uses
glibc's `iswprint` and `wcwidth`, and Darwin's classes and widths differ from
glibc's. `ps` therefore uses tables from glibc 2.44's locale data, which
`scripts/generate-glibc-ctype` converts into
`crates/procps/src/ps/glibc_ctype.rs`. The reference container uses the glibc of
the flake's nixpkgs. `just glibc-ctype` runs the script on that glibc's source,
with nixpkgs' patches applied, and writes the file. The flake's `glibc-ctype`
check fails when the committed file differs from that output. The tables contain
Unicode's data, so the file has Unicode's copyright and licence. User and group
names are cached as procps-ng's `pwcache` caches them. When a name is too wide
for its column, procps-ng takes the column's width in cells as a position in the
escaped name's bytes and looks at the byte in the last position. If that byte is
below 127, the column shows the bytes before it, followed by `+`. Otherwise the
column shows the ID.

The parser reverses the keys of each sort list, and `ps` applies the keys in
that order, each with a stable sort. The last key applied is the most
significant, so the first key of `--sort` decides the order, and processes that
every key finds equal keep the order in which `ps` read them. Text sorts by its
bytes, as `strcoll` sorts it in the C locale, and terminal names sort as glibc's
`strverscmp` sorts them. A value that the source could not read sorts as a value
lower than every other value: first in ascending order and last in descending
order.

The second snapshot contains only the field groups that the columns, the sort
keys and the selection need: the arguments for `args` and `cmd`, the threads for
the state, the usage for CPU time, memory sizes and the scheduling columns, the
regions for `trs`, `drs` and `size`, and the system statistics for `%mem`.

This task implements the specifiers of every predefined format of every
personality, the identity, terminal, time, memory and scheduling columns, the
columns for Linux concepts that macOS lacks, which show `-`, and procps-ng's
placeholders and test specifiers. It also implements the modifiers that the
printers and the layout read: BSD's `c` and `n`, the header options, `w`, `ww`,
`--cols`, `--rows`, `COLUMNS` and `LINES`. Tasks 5.4 to 5.6 added the rest:
specifiers and sort keys with new data, the thread displays and process trees,
and the modifiers `e`, `S`, `--cumulative` and `--signames`. Until then, `ps`
refused each of these with status 1 and a message that said which feature was
missing. A zombie shows 0 for its sizes and one thread, as procps-ng shows them.
Darwin does not report a zombie's scheduling policy, and Linux reports the
policy that the process had before it exited, so the class `TS` of a zombie is
an approximation, which is right for most processes.

The reference scenarios check the default formats in UNIX and BSD syntax, `-j`,
`-c`, the `bsd` personality, `-O`, BSD's `O`, a macro, the identity, terminal,
state, priority, time, command and flag columns, placeholders, `--date-format`,
headers, widths, a last column without room and one past the end of the line,
the limit on padding, `--cols`, `COLUMNS`, `w`, `--delimiter`, `--no-headers`,
BSD's `h`, `--headers` and sorting, including by start time, elapsed time and
command line. The formats `-f`, `-F`, `-l`, `u`, `v`, `s`, `j` and `l` show user
IDs, start times, memory sizes or signal masks, which differ between the
reference container and macOS, so unit tests check them. A signal mask differs
because its bits use Darwin's signal numbers. `X` shows the start of the stack
(`stackp`), the stack pointer (`esp`) and the instruction pointer (`eip`), which
procps-ng prints as hexadecimal numbers. This port prints zeros in `esp` and
`eip`, as procps-ng does, and in `stackp` it prints `-` for a process that it
may read and that has memory, where procps-ng prints the real start of the
stack. `X` therefore has only unit tests too.

On a system with 1100 processes, release builds took these times:

| Command                             | Before two snapshots | With two snapshots  |
| ----------------------------------- | -------------------- | ------------------- |
| `ps -e`, `ps -e -o pid,stat`        | 0.03 to 0.2 seconds  | 0.03 to 0.2 seconds |
| `ps v` (23 rows)                    | 4.4 seconds          | 0.14 seconds        |
| `ps -o pid,trs --ppid <pid>`        | 4.5 seconds          | 0.01 seconds        |
| `ps -o pid,trs -p <pid> --sort pid` | 4.6 seconds          | 0.01 seconds        |
| `ps -e -o pid,trs`, `ps xv`         | 3.6 to 4.3 seconds   | 3.6 seconds         |

A listing of `trs`, `drs` or `size` for most processes still walks most
processes' memory regions. procps-ng computes `trs` from the bounds of the code
segment in `/proc/<pid>/stat`. The first executable region of a Darwin process
outside the submaps is usually the main executable's `__TEXT` segment, which
corresponds to that segment, and a few `PROC_PIDREGIONINFO` calls could find it.
That would change the meaning of `trs` that task 2.3 chose, and the region
totals that the helper sends and that `top`'s `CODE` field uses, so it is left
to task 5.4, which applies the rule for private values to `trs` and `drs`.

#### 5.4 Format specifiers (done)

All 153 specifiers, grouped by data source as in the appendix, plus the Darwin
extensions. For a process whose private values the caller may not read, by the
rule in `Caller::may_read_private`, `trs` is 0, `drs` is the virtual size,
`stackp` is 0 and `exe` is `-`, as on Linux.

The Darwin extensions are `arch`, `csw`, `cycles`, `energy`, `footprint`,
`instrs`, `maxfootprint` and `wired`, which `docs/mappings.md` describes. `arch`
shows `x86_64` for a process under Rosetta, so it also says whether the process
runs under Rosetta. Under compatibility rule 5, no name is one of procps-ng's
specifiers or a keyword of Apple's `ps`. `csw`, `cycles` and `instrs` are the
names that Apple's `top` gives the same values. No name is longer than 12 bytes,
so `ps L` shows each name in full. `ps L` lists the extensions after procps-ng's
specifiers. The reference test reads the golden file of `list-specifiers` and
appends the extensions' lines to the expected output, so it still compares every
line that procps-ng prints.

Task 5.3 implements most specifiers, and this task adds the rest: `environ`,
`exe`, `fds`, `lim`, `supgid`, `supgrp`, `uss`, `rbytes`, `wbytes` and `cuc`.
This task also implements their sort keys, and the sort keys of the placeholders
`vm_data`, `vm_exe`, `vm_lib`, `vm_stack`, `vm_lock`, `m_resident`, `m_share`,
`resident` and `cutime`. `docs/mappings.md` records the Darwin source of each
value. `lim` shows `-`, because no call reads another process's resource limits.
The placeholders `vm_data`, `vm_stack`, `vm_lib` and `m_share` give every
process the same value. A reference scenario checks the headers and widths of
the new columns. Their values differ between the reference container and macOS,
so unit tests check them. The new text columns, `environ`, `exe` and `supgrp`,
pass through the escaping, which stops at the first NUL, so no cell contains a
NUL, as task 5.3 assumes.

`trs` keeps the meaning that task 2.3 gave it, the executable regions outside
the submaps. The helper sends that size in its region totals, and the plan for
`top`'s `CODE` field uses the same total. Counting only the main executable's
`__TEXT` segment would be closer to Linux's code segment. Task 5.4 keeps the
current mapping, and task 6.3 reconsiders the meanings of `trs` and the planned
`CODE` field together.

`esp` and `eip`, two of the address columns of `X`, show 0 for every process.
`stackp` shows 0 when the access policy denies `ps` access to the process's
private values or when the process has no memory, and `-` otherwise. procps-ng
shows the same zeros on Linux, as `docs/mappings.md` explains. `ps` does not
read live registers, although a task port would give them: Linux shows 0 for a
task that is not exiting or dumping core, so live registers would differ from
procps-ng's output for almost every process. No call reports the start of the
main thread's stack, so `stackp` stays `-` for a process that `ps` may read and
that has memory.

#### 5.5 Threads and forest (done)

`-L`, `-T`, `H`, `m`, `-m`, `--forest`, `-H` and `f`.

`ps` ports the loops of procps-ng's `simple_spew` and `fancy_spew`. `-L`, `-T`
and `H` give a row for each thread, and `m` and `-m` a row for each process
followed by a row for each of its threads. In that combined listing, a process's
row shows `-` in each column that procps-ng's table marks as a thread's, and a
thread's row shows `-` in each column for the whole process. `simple_spew` sorts
the tasks of the combined listing by process ID. The sort options are applied in
`fancy_spew`, which reads the threads only for `H`, so a sorted listing with
`-L`, `-T`, `m` or `-m` has a row for each process. The rows use the threads of
`LinuxTask`, which `pgrep -w` uses too. A listing with rows of threads always
requests the threads group, and a listing of processes requests it when a
column, a sort key or BSD's `r` needs the state of the threads.

A listing with rows of threads applies the selection to each task, so `-C`
compares a thread's own name. In the combined listing, the first task of a
process that the selection selects gives the process's row, and that task and
the later threads of the process give thread rows without a further check of the
selection. When that first task is not the main thread, procps-ng 4.0.7 prints
the process's row again and again, and never finishes the listing. The loop of
thread rows in `simple_spew` starts at the selected task and compares the task's
thread ID with its process ID before it moves on. The two differ, so the loop
ends at once, and the selection checks the same task again. `ps` deliberately
prints the process's row once and then the thread rows. procps-ng never finishes
such a listing, so unit tests check this case.

A selection by command name needs the names of the threads, which the identity
snapshot does not have. When the rows show threads and the selection has `-C`,
the first snapshot therefore also reads the threads of every process, unless
`-A`, `-e` or BSD's `ax` accepts every task anyway. The second snapshot then
reads the other requested data only for the processes that have at least one
task that the selection may select, and keeps their threads from the first
snapshot. A process that has become a zombie by the second snapshot keeps its
start time, so it stays a candidate, but it does not keep its threads, because a
zombie has none on Darwin. When the second snapshot read every requested group
for every process, `ps -L -C zsh -o pid,lwp,trs` walked the memory regions of
about 1150 processes and took 4.0 seconds in a debug build. It now takes 72 ms.

With rows of threads, repetitions of a pid next to each other in `-q` give one
listing of the process's threads, because procps-ng's `simple_nexttid` reads the
threads of a process again only after another process. Another process that
exists between the repetitions makes procps-ng list the threads again. For a
list such as `A,X,A`, where X does not exist, procps-ng 4.0.7 crashes with
`SIGSEGV`: the failed opening of X's `task` directory sets `taskdir` to `NULL`,
but leaves `taskdir_user` set to A, so the second A calls `readdir(NULL)`. `ps`
deliberately lists A's threads once, and a unit test checks it.

A thread's row shows its own state, CPU time, scheduling policy and priority, as
Linux reads them from `/proc/<pid>/task/<tid>`, and `docs/mappings.md` lists
what Darwin lacks for a thread: page faults, a nice value of its own and a start
time. Without root or the helper, Darwin withholds another user's threads, and
`ps -L` shows one row for such a process, with the pid in the `lwp` column.

The process trees port `prep_forest_sort`, `show_forest`, `show_tree` and
`forest_helper`. The tree sorts by the keys of `--sort`, or by start time, and
then by the parent's pid. It looks for roots from the last process to the first,
so the trees are in the reverse of the order that the sort gives their roots.

The reference scenarios compare each thread option, the combined listings, a
quick listing and the sorted listings, and each tree option, a sorted tree and a
tree of several roots, with procps-ng. The thread IDs differ between Linux and
Darwin, so the scenarios leave out the `lwp`, `tid` and `spid` columns, and unit
tests check them. The scenarios for `H`, `-L`, `-T` and `m` show the state of
each thread, which is `S` for every fixture thread. Unit tests check other
states, such as `R` for a running thread.

#### 5.6 Output modifiers (done)

`c`, `e`, `n`, `S`, `h`, `--headers`, `--no-headers`, `w`, `ww`, `--cols`, and
the `COLUMNS` and `LINES` environment variables. Task 5.3 implements all of them
except `e` and `S`, and this task adds those two and `--signames`.

`e` adds the environment after the command in the command columns, as
procps-ng's `pr_cmd_or_cmdline` does, when the column has more than one cell
left and the environment is readable. `S` and `--cumulative` add the CPU time of
reaped children to `bsdtime`, `%cpu`, `c` and `cp`, and their page-ins to
`maj_flt`, from `ri_child_user_time`, `ri_child_system_time` and
`ri_child_pageins`. `time` keeps the process's own time, as in procps-ng 4.0.7.
`proc_pid_rusage` does not report the other faults of a process's children, so
`min_flt` shows `-` with these options. `--signames` shows the names of the
signals in `caught` and `ignored`, from the table that `pkill` reads, in the
order of Darwin's numbers. procps-ng also makes each mask column at least 27
cells wide and replaces its flags with `CF_UNLIMITED`, so the column is aligned
on the left. The new flags no longer say whether a process's row or a thread's
row shows the column, so with `m` or `-m` and a mask column, procps-ng reports a
bug, and `ps` reports the same bug. The reference scenarios compare each option
with procps-ng. The fixtures have no reaped children, so unit tests check the
cumulative values.

#### 5.7 Test program

A small program for the integration tests to start as a child, so that each
attribute that a test checks is one that the test sets. The test binary is a
poor child for `ps`'s numeric columns: its memory includes libtest and every
test in the file, and its command line includes libtest's arguments.

The program's code is in a library crate, `procps-test-child`. The `procps`
package has a binary of the same name, whose `main` calls the library. Cargo
sets `CARGO_BIN_EXE_<name>` for an integration test only for the binaries of the
test's own package. A dependency on another package's binary needs artifact
dependencies, which are available only on nightly. The flake package installs
only the programs in its list, so it does not install the test program.

The program's options set its number of threads, its nice value, its CPU time
and its memory. For CPU time, the program spins until `getrusage` reports the
requested time. For memory, it allocates the requested number of MiB and writes
to every page. The program then blocks reading standard input, so it sleeps, and
it exits when standard input closes. A child therefore exits when its test drops
it or when the test process dies.

The program reports that it is ready with systemd's `sd_notify` protocol. The
test binds a Unix datagram socket in a temporary directory with mode 0700, so
only processes of the same user can send to it, and passes the socket's path in
`NOTIFY_SOCKET`. The program sends `READY=1` once it has set itself up. The same
message has a `KEY=value` line for each fact that the test checks, such as the
program's thread ids and the nice value that `setpriority` set. macOS does not
attach credentials to unconnected datagrams, so the test cannot check which
process sent a message. A datagram socket gives no end of file when the child
exits early, so the test waits on a kqueue for three events: the socket becoming
readable, the child's exit (`EVFILT_PROC` with `NOTE_EXIT`) and a deadline
(`EVFILT_TIMER`). `sun_path` has 104 bytes on macOS, and Rust's `bind` keeps one
of them for the terminating NUL, so the socket's path can have at most 103
bytes. The test returns an error that gives the path when the path is longer.

The tests in `pgrep.rs` and `locale.rs`, and the tests of `darwin-proc`, can
move to the program in a later change. The reference harness keeps its own
fixtures, because golden files record the fixtures' command lines and the
fixtures also run in the Linux container.

#### 5.8 Tests

Reference scenarios for each predefined format and modifier, and integration
tests that start the test program as a child and check what `ps` reports for it.

A test checks the nice value and the number of threads exactly, and stops a
child with `SIGSTOP` to check its state. It reads its own clock before and after
it starts the child, and again before and after it runs `ps`. The first pair of
readings bounds the start time, and the two pairs together bound the elapsed
time.

`ps` truncates the user time and the system time to 100 Hz ticks separately
before it adds them, so the total can be up to two ticks short. A child that
spins until `getrusage` reports 1.1 seconds therefore shows one second in the
columns of CPU time, such as `TIME`. `%CPU` divides the CPU time by the elapsed
time. `ps` computes the elapsed time from the start time and the time of the
snapshot, which it truncates to ticks separately, so the result can be up to one
tick longer or shorter than the true elapsed time. The test computes the bounds
of `%CPU` from the bounds of both times, with allowances for each truncation and
for rounding in the output.

dyld and libSystem make a process's RSS vary. The memory test compares the RSS
of a child that has written N MiB with the RSS of a child that has written none.
Measurements made when the test is written decide its tolerance.

The tests do not compare `ps` with `/bin/ps`. A comparison with values read
through `darwin-proc` would compare `darwin-proc` with itself, because `ps`
reads its values through `darwin-proc`. The tests compare the values that `ps`
reports with the attributes that the test gave the child.

### Phase 6: top's batch mode

#### 6.1 Sampling (done)

Periodic snapshots and the per-interval deltas for `%CPU` and the page faults,
with thread mode and the Irix and Solaris CPU modes.

`procps::top` translates the parts of procps-ng's `src/top/top.c` that refresh
the tasks, the processors and the memory, and the history that `library/pids.c`
keeps for its deltas. `top` takes a snapshot through `ProcessSource` at each
refresh, as procps-ng reads `/proc`. It reads once before the first frame and
waits 200 milliseconds, so that the first frame has deltas, as procps-ng does.
The first read asks only for the times, the faults and the system statistics,
which the deltas need, so a field such as `CODE` does not make `top` walk the
memory regions twice. The history is keyed by each task's ID, as procps-ng keys
it, and keeps threads apart from processes, because a Darwin thread's ID is not
a pid. As in procps-ng, a task that the previous refresh did not see counts all
its ticks, and none of its faults. `%CPU` divides a task's ticks by the seconds
since the previous refresh, measured with the snapshots' time since boot, and in
Solaris mode also by the number of processors. procps-ng reads `/proc/meminfo`
again only when three seconds have passed by the wall clock since it last read
it. `top` reads the memory and swap figures in every snapshot, and updates the
figures that the frames show only every three seconds, so the frames show the
same values as procps-ng's. Reading the figures takes about 4 microseconds,
which does not justify a separate request to the helper. procps-ng 4.0.7's `top`
has no I/O deltas, so `top` has none either. The tests replace the source and
the waits, so they need no sleeps.

#### 6.2 Summary area (done)

Uptime and load, task and thread counts by state, CPU lines (`us`, `sy`, `ni`
and `id` from Darwin ticks; `wa`, `hi`, `si` and `st` show `0.0`), per-CPU
lines, the memory and swap lines using the 2.3 mapping, and the bar and block
graph modes.

`top` translates `summary_show`, its helpers and `show_special`, which removes
the formatting directives and cuts each line to the screen's width. procps-ng's
defaults without a `toprc`, which the reference harness also uses, give each
processor its own summary entry, print two entries side by side on each line,
and draw block graphs, which are spaces in batch mode. `-1` combines every
processor into one entry, and then each entry has a line of its own, as
procps-ng's `wins_stage_2` decides. `toprc` and interactive commands, which
tasks 8.2 and 8.5 add, can show numbers without graphs or bar graphs, combine
several processors into one entry, and print three or four entries on one line.
Unit tests check the numbers, the bar graphs, the combined processors and three
entries on one line.

procps-ng 4.0.7's `top` can show only the performance cores or only the
efficiency cores, with the interactive `5` command or the `core_types` setting
of `toprc`. Batch mode has no option for it, and `-1` turns it off, so `top`
does not read core types yet. Task 8.5 adds the command, with a source in
`darwin-proc`. On Apple silicon, each processor's entry in IOKit's device tree,
`IODeviceTree:/cpus/cpu<N>`, has its `logical-cpu-id` and a `cluster-type`, so
the cores can be told apart without the hyper-threads that procps-ng's library
looks for. The cluster types are not only `E` and `P`, because hwloc's Darwin
code also recognises `M`. Task 8.5 must decide how each cluster type maps to
procps-ng's performance and efficiency cores.

#### 6.3 Fields and sorting (done)

Every procps-ng field with its Darwin source, `-` for concepts that macOS lacks,
and the Darwin extensions from 5.4.

`top` translates `task_show` and the formatting functions that it calls, and
sorts as `procps_pids_sort` does, with a stable sort by the item of the sort
field. The forest view sorts by start time and puts each child after its parent,
as `forest_begin` does. `docs/mappings.md` lists each field's Darwin source. The
Darwin fields are `ARCH`, `CSW`, `CYCLES`, `ENERGY`, `FOOT`, `INSTRS` and
`MAXFOOT`. `top`'s field names are its column headers, so they are short, and
none is a procps-ng field name. `RSlk` shows the wired size, so `top` has no
`WIRED` field. `RSan`, `RSfd`, `SWAP` and `USED` come from `task_info` with
`TASK_VM_INFO`, which gives a task's anonymous, file-backed and compressed
memory. Darwin keeps no total of a task's shared memory, so `RSsh` and `SHR`
show `-`.

`CODE` and `ps`'s `trs` keep the meaning that task 2.3 gave `trs`: the
executable regions outside the submaps. Linux's code size in `statm` is the main
executable's code, so the executable's `__TEXT` segment would be closer for a
program that loads libraries outside the shared cache. The helper already sends
the totals of the executable and private writable regions to every user, and
`CODE`, `DATA`, `trs` and `size` all use them, so the two tools agree. A
separate size for `__TEXT` would need another value in the helper's protocol.

#### 6.4 Batch mode (done)

`-b` with all command-line options (`-n`, `-d`, `-p`, `-u`, `-U`, `-o`, `-O`,
`-w`, `-H`, `-i`, `-c`, `-S`, `-E`, `-e`, `-1`, `-s`, `-A`), verified through
the reference harness where the output allows it. Batch mode comes before
interactive mode because scripts depend on its exact output.

`top` reads its command line with a translation of glibc 2.44's `getopt_long`
and of procps-ng's `parse_args`. When `getopt_long` gives an option no argument,
`parse_args` takes the next argument as the option's value if that argument does
not start with `-`. The errors exit with status 1 and procps-ng's messages.
`top` does not read `toprc` yet (task 8.2) or `/etc/toprc` (task 8.9), so it
starts from procps-ng's defaults, as procps-ng does without those files. `-A`
restores those defaults, and keeps the effect of `-b`, `-H` and `-s` earlier in
its cluster, because procps-ng keeps those settings outside `Rc`.

`-h`, `-V` and `-O` work without `-b`. A command that would show the tasks
without `-b` exits with status 1, as procps-ng's interactive mode does when it
cannot start.

- procps-ng's `setupterm` exits silently when `TERM` is unset, when ncurses
  finds no usable terminfo entry for it, and when the entry is generic (`gn`) or
  a hard copy (`hc`). Its message is lost, because procps-ng has redirected
  standard error to `/dev/null` by then. `top` exits silently in the same cases.
  It searches `TERMINFO`, `~/.terminfo`, `TERMINFO_DIRS` and
  `/usr/share/terminfo`, in ncurses' order, and reads at most the 32769 bytes of
  each candidate file that ncurses reads. It reads the header and the standard
  capabilities of an entry in terminfo's compiled format with the reads of
  ncurses 6.6's `_nc_read_termtype`, which accept a short name field and a
  missing padding byte. It does not check the extended capabilities, read hashed
  databases or accept a description encoded in `TERMINFO`, and it tries both the
  letter and the hexadecimal subdirectory of each directory.
- When standard input is not a terminal, procps-ng prints `failed tty get`, and
  so does `top`.
- Otherwise `top` prints a message that interactive mode is not implemented yet.

In batch mode, `top` ignores `SIGHUP`, as procps-ng does. procps-ng's handler
for `SIGINT`, `SIGTERM` and the other signals that end `top` writes the output
that `top` has buffered before it exits. `top` exits from its handler without
writing it, for the reasons that `docs/mappings.md` gives for `ps`. procps-ng
duplicates standard error at start-up, and the duplicate takes the lowest closed
descriptor. When only standard output is closed, `top` therefore writes its
output to standard error and exits with status 0. When standard input is closed
too, the duplicate takes descriptor 0, standard output stays closed, and `top`
reports a write error with status 1. `top` duplicates standard error in the same
way, and its write errors start with `argv[0]`, as procps-ng's `close_stdout`
messages do.

When `TIOCGWINSZ` on standard output reports positive numbers of rows and
columns, batch mode uses that number of columns. Otherwise it takes the width
that curses gives the `dumb` terminal: a positive `COLUMNS`, then a positive
number of columns from `TIOCGWINSZ`, then 80 columns. The width is then limited
to 3 to 512 columns. `-w` sets the width, or without a number reads `COLUMNS`
and `LINES`.

The reference scenarios in `scenarios/top/` check the usage text, the field
names, the errors, interactive mode's failures, and frames of the scenario's
processes with masks. The frames check the task counts, the column header and
the unmasked columns for the default fields, two frames, the forest view,
command names, sorting by pid and by command, narrow and wide lines, `COLUMNS`
with and without `-w`, `LINES`, the idle filter and threads. With
`top-summary = "labels"`, they check the summary lines that `-1` and `-E`
choose. The other columns and the rest of the summary differ between Linux and
macOS, so the harness cannot check the values of `-e` and `-S`. Unit tests check
those, the summary area, the fields, the user filters of `-u` and `-U`, which
cannot select only the scenario's processes, and whole frames against
`FixtureSource`. An integration test checks that batch mode ignores `SIGHUP`.

### Phase 7: installation and the documentation of `ps`

`ps`, `pgrep` and `pkill` are complete, and `top` has its batch mode, so this
phase comes before interactive `top`. The tools can then be in daily use while
phase 8 is written.

#### 7.1 Installation

The flake has a package, which installs only the programs in its list, and an
app for each tool. Its nix-darwin module, `darwinModules.default`, has a
`services.procps-helperd.enable` option that runs the helper with launchd. This
task adds an overlay, and an option in the nix-darwin module that installs the
tools.

#### 7.2 Documentation of `ps`

A man page for `ps`, adapted from procps-ng's, with a section on the differences
from Linux. A README that covers installation, the helper and its access policy,
`ps`, and a summary of `docs/mappings.md`.

Recordings made with `vhs` show `ps` in the README. Each recording has a `.tape`
file, and a `just` recipe regenerates every recording. The recordings show
children of the test program from task 5.7, started in a session of their own,
and select them by session. They therefore show the same processes on every
machine and none of the recording user's own processes. Each image has an entry
in `REUSE.toml`.

### Phase 8: interactive `top`

Each task adds a group of commands to the interactive display. Configuration is
the second task, so that the later tasks can save the settings of their commands
with `W`, in procps-ng's `toprc` format.

#### 8.1 Terminal

Terminal setup and restoration, resizing, the refresh loop and its delay (`d`,
`s`), help (`h`, `?`) and quit (`q`).

#### 8.2 Configuration

Read and write `toprc` in procps-ng 4's format, and save with `W`. procps-ng
4.0.7 reads `~/.toprc` if it can open that file, and otherwise
`$XDG_CONFIG_HOME/procps/toprc`, with `~/.config` in place of `$XDG_CONFIG_HOME`
when that variable is unset or not an absolute path. When neither file can be
opened, it reads `/etc/topdefaultrc`. A `toprc` from a Linux machine should load
without errors.

#### 8.3 Sorting and fields

Field management (`f`) and the sort field (`<`, `>`).

#### 8.4 Filtering

`o`, `O`, `u`, `U` and `i`.

#### 8.5 Display toggles

`c`, `H`, `V`, `x`, `y`, `z`, `1`, `t` and `m`, colour (`Z`), and the core types
(`5`), as task 6.2 describes.

#### 8.6 Alternate windows

`A`, `g`, `a` and `w`.

#### 8.7 Signals and renicing

`k` and `r`.

#### 8.8 Locate and inspect

Locate (`L`, `&`) and inspect (`Y`).

#### 8.9 Secure mode

`-s` and the system-wide secure-mode configuration in `/etc/toprc`.

### Phase 9: the documentation of `pgrep`, `pkill` and `top`

Man pages for `pgrep`, `pkill` and `top`, adapted from procps-ng's, each with a
section on the differences from Linux, and a section of the README for each
tool.

## Testing

- Unit tests run against `FixtureSource`, so selection, sorting and formatting
  are tested without depending on the live process table. Assertions compare
  whole records or whole output strings with `pretty_assertions`, similar cases
  use `rstest`, and error variants are checked with `assert_matches`.
- The reference harness (task 0.3) is the oracle for option parsing, error
  messages, exit codes and output layout.
- macOS integration tests start child processes with controlled attributes and
  inspect them with the real binaries. They read the live process table, but
  each test selects only its own children or launchd, so they run inside
  `nix flake check`. The reference test also reads the live process table, and
  each scenario selects only processes in its own session, so it runs there too.
  A test that needs root will run under `sudo` in a CI step of its own; GitHub's
  macOS runners allow passwordless `sudo`.
- Helper tests cover the protocol, the access policy with injected credentials,
  and the transport on a temporary socket.
- macOS has no pid namespaces, so a test cannot give its tools a private process
  table. A Seatbelt profile can confine signals, as the `pkill` test's
  `(allow signal (target same-sandbox))` does, but it does not hide processes.
  Under `(deny process-info*) (allow process-info* (target self))`, our `ps -e`
  still listed every process with its parent pid and command name. Each test
  therefore selects its own processes by pid, session or process group. Output
  that covers the whole process table needs `FixtureSource` or masking.

## Risks and open questions

- Root's access to process data comes from current kernel behaviour, not a
  documented guarantee. A future macOS could restrict `proc_pidinfo` for
  platform binaries, as it already restricts `task_for_pid`. Those columns would
  then show `-` even with the helper.
- CI needs macOS 27 runners. Until they exist, CI runs on the newest available
  runner and some tests may need to be skipped there.
- Interactive `top` is the largest remaining phase. If it needs cutting, inspect
  mode (`Y`, task 8.8) and alternate windows (`A`, task 8.6) are the least used
  parts.
- Walking memory regions for every process takes several seconds, which is
  longer than `top`'s default refresh interval of 1.5 seconds (task 1.5). `top`
  walks regions only when it shows or sorts by `CODE`, `DATA` or `USS`, and
  those fields may need a slower refresh or a cache.
- A pid can be reused between enumeration and a later read. Records compare
  start times to detect this; the tools then treat the process as exited.

## Appendix: ps format specifiers by data source

"Any user" means the value is readable for every process without the helper.
"Helper" means it needs the helper, root, or the caller's own process. "Helper,
owner" means the helper returns it only under the restricted part of the access
policy. Task 0.1 may move individual specifiers between groups.

| Data source                                                                                                        | Specifiers                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| ------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Any user: `kinfo_proc`, `getsid`                                                                                   | `pid`, `tgid`, `ppid`, `pgid`, `pgrp`, `sid`, `sess`, `tpgid`, `tty`, `tt`, `tname`, `uid`, `euid`, `ruid`, `suid`, `svuid`, `user`, `euser`, `ruser`, `suser`, `uname`, `gid`, `egid`, `rgid`, `sgid`, `svgid`, `group`, `egroup`, `rgroup`, `sgroup`, `supgid`, `supgrp`, `ni`, `nice`, `start`, `stime`, `lstart`, `bsdstart`, `start_time`, `etime`, `etimes`, `comm`, `ucmd`, `ucomm`, `fname`, `caught`, `sigcatch`, `ignored`, `sigignore`, `pending`, `sig`, `f`, `flag`, `flags` |
| Any user, shown only when the access policy allows: `proc_pidpath`                                                 | `exe`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| Any user, approximated: effective IDs in place of filesystem IDs                                                   | `fuid`, `fuser`, `fgid`, `fgroup`                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| Helper: task info, rusage, threads, arguments, descriptor count                                                    | `args`, `cmd`, `command`, `%cpu`, `pcpu`, `c`, `cp`, `cuc`, `cuu`, `time`, `cputime`, `cputimes`, `times`, `bsdtime`, `%mem`, `pmem`, `rss`, `rssize`, `rsz`, `vsz`, `vsize`, `maj_flt`, `min_flt`, `nlwp`, `thcount`, `lwp`, `tid`, `spid`, `pri`, `rtprio`, `policy`, `class`, `cls`, `sched`, `blocked`, `sigmask`, and the full `stat`, `s` and `state`, `fds`                                                                                                                        |
| Helper, owner                                                                                                      | `environ`, `rbytes`, `wbytes`                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| Helper: memory region walk                                                                                         | `drs`, `trs`, `size`, `sz`                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| Helper, owner: memory region walk                                                                                  | `uss`, `pss` (if approximated)                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| Not applicable: shows `-`                                                                                          | `ag_id`, `ag_nice`, `cgname`, `cgroup`, `cgroupns`, `docker`, `ipcns`, `label`, `lsession`, `luid`, `lxc`, `machine`, `mntns`, `netns`, `numa`, `oom`, `oomadj`, `ouid`, `pcap`, `pcaps`, `pidns`, `seat`, `slice`, `timens`, `unit`, `userns`, `utsns`, `uunit`, `htprv`, `htshr`, `psr`, `cpu`, `cpuid`, `lastcpu`, `sgi_p`, `wchan`, `nwchan`, `rchars`, `wchars`, `rops`, `wops`, `wcbytes`                                                                                           |
| Always 0, as Linux shows except while a task exits or dumps core                                                   | `eip`, `esp`                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| 0 when the access policy denies access to the process's private values or the process has no memory, `-` otherwise | `stackp`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| Darwin extensions                                                                                                  | `arch` (any user: `kinfo_proc`); `csw`, `footprint`, `maxfootprint`, `wired` (helper: task info, rusage); `cycles`, `energy`, `instrs` (helper, owner: rusage counters)                                                                                                                                                                                                                                                                                                                   |
| Not readable for another process on macOS: shows `-`                                                               | `lim`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
