<!--
SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>

SPDX-License-Identifier: GPL-3.0-or-later
-->

# procps-darwin

Run familiar procps-ng commands on **arm64 macOS 27**. The tools read Darwin
process data directly. They use procps-ng 4.0.8 as the reference for Linux
command lines and output, with [documented differences][compatibility].

| Default command | Plain command | Support                                                |
| --------------- | ------------- | ------------------------------------------------------ |
| `ps-ng`         | `ps`          | Process selection, formats, threads, sorting and trees |
| `pgrep-ng`      | `pgrep`       | Select and list processes or threads                   |
| `pkill-ng`      | `pkill`       | Signal selected processes as the invoking user         |
| `top-ng`        | `top`         | Batch mode (`-b`) and four interactive windows         |

[compatibility]: docs/compatibility.md

## Try it

From this checkout with Nix flakes enabled:

```sh
nix run .#ps -- -p "$$" -o pid,ppid,stat,comm
nix run .#pgrep -- -l -P "$$"
nix run .#top -- -b -n 1 -p "$$"
```

To try the interactive monitor, run `nix run .#top -- -1` in a terminal. Press
Enter or Space to refresh, `d` or `s` to edit the delay, and `h` or `?` for
help. Press `f` to edit fields. Use Up and Down to choose a field, Space to show
or hide it and `s` to sort by it. Press `q` to return to the monitor. Use the
arrow keys to scroll, `R` to reverse the sort order and `q` to quit. Outside
secure mode, `k` and `r` [signal or renice a process][actions]. The first
release still targets batch mode.

Use `H` to switch between processes and threads, `V` for a tree and `c` to
toggle command lines. Press `1` for the combined or per-CPU view, `5` for core
types, `t` for task and processor statistics and `m` for memory layouts.

Press `L` to locate text in the current window and `&` to find the next
occurrence. An empty search clears the highlights.

Press `o` and enter `COMMAND=top` to show rows whose visible command contains
`top`. Press Ctrl-O to list filters or `=` to clear them. Resetting also clears
any PID or user selection.

Press `A` to see several windows at once. Press `g` followed by a number from 1
to 4 to choose the current group. Press `h` then `H` for window help.

Press `Y` to [inspect a process][inspect]. **Check the configuration before
selecting an inspection.** A pipe entry runs a shell command with your
privileges, even in secure mode. Loading or saving settings does not run it.

Press `W` to save settings, including the filters and sort field. Both `top-ng`
and `top` can read Linux configuration files, but **saving replaces the personal
file with a Darwin file** without prompting or keeping a backup. Linux `top`
cannot read that file. See [configuration paths and formats][settings].

[inspect]: docs/compatibility.md#top-inspections
[settings]: docs/compatibility.md#top-configuration
[actions]: docs/compatibility.md#top-process-actions

### Try saving a layout without changing your settings

From the checkout, run this example in a terminal with at least 120 columns and
32 rows. It uses a temporary home for both runs. The monitor samples itself
(`-p 0`), reads locally and disables process actions (`-s`).

```sh
(
  package=$(nix build --no-link --print-out-paths .#default) || exit 1
  demo=$(mktemp -d /tmp/top-demo.XXXXXXXX) || exit 1
  trap 'rm -rf "$demo"' EXIT
  export HOME="$demo" XDG_CONFIG_HOME="$demo" PROCPS_DARWIN_SOURCE=local
  "$package/bin/top-ng" -s -1 -p 0
  "$package/bin/top-ng" -s -p 0
)
```

1. Press `h`. Check that secure mode is on, then press `q` to return.
2. Press `A` to show four task areas. Press `W` and wait for the save message to
   clear. Press `q` to quit.
3. The second run should open with the saved layout. Press `h` followed by `H`
   for window help. Press `q` to return and `q` again to quit.

The subshell removes the temporary directory on exit. System defaults in
`/etc/topdefaultrc` can change the initial layout.

### Sorted process listing

![ps-ng listing three controlled processes in descending thread-count order][recording]

[recording]: docs/recordings/ps.gif

## Installation

The default package coexists with Apple's tools:

```sh
nix profile install .
ps-ng aux
ps-ng -L -p "$$" -o pid,lwp,stat,time,comm
```

**Upgrading from the original flake?** To keep using the plain commands, choose
`.#plain`. Both packages run the same code. The plain commands can change the
behaviour of scripts that expect Apple's options. Try them in a single shell
first:

```sh
nix shell .#plain
command -v ps
ps -ef
/bin/ps -ef
exit
```

To give one script the plain commands, put the package first in that script's
`PATH`. For example, from this checkout:

```sh
plain=$(nix build --no-link --print-out-paths .#plain)
PATH="$plain/bin:$PATH" ./my-script
```

This does not replace system files. Absolute paths such as `/bin/ps`,
`/usr/bin/top`, `/usr/bin/pgrep` and `/usr/bin/pkill` still select Apple's
tools. Cargo builds the plain binaries. The flake's app keys are also plain.

With nix-darwin, import `procps-darwin.darwinModules.default` and set
`programs.procps-darwin.layout` to `"suffixed"`, `"plain"` or `"disabled"` (the
default). The default overlay provides `procps-darwin` and
`procps-darwin-plain`.

## Binary cache

CI publishes the flake's builds to a [cupboard] binary cache. To substitute from
it, add these lines to `nix.conf`:

```text
extra-substituters = https://cupboard.supply/t/procps-darwin
extra-trusted-public-keys = cupboard-procps--darwin-1:Q6yHR4Y3vFvyxpYfzNkEvNfgDcjZQLCt0c1cXy7Diuo=
```

The flake is also on [FlakeHub].

[cupboard]: https://github.com/underwhelmingperformance/cupboard
[FlakeHub]: https://flakehub.com/flake/underwhelmingperformance/procps-darwin

## Process data and permissions

The optional [helper][helper] runs as root. Installing the commands does not
enable it. Without the helper, macOS can withhold other users' CPU times,
memory, threads and arguments. With the helper, **every local user can read
other users' command lines**. Private fields such as environments and working
directories have [separate access checks][policy]. The helper never sends
signals.

Unavailable values generally appear as `-`. See the [Darwin mappings][maps] for
exceptions, the meaning of CPU and memory figures, and extra fields such as
`footprint`. Darwin thread IDs are not process IDs. Do not pass the output of
`pgrep-ng -w` to `kill`.

For a local-only comparison, set `PROCPS_DARWIN_SOURCE=local`. To diagnose a
helper installation, set `PROCPS_DARWIN_SOURCE=helper` and
`PROCPS_DARWIN_LOG=debug`. Debug messages go to standard error.

[helper]: docs/helper.md
[policy]: docs/helper-security.md
[maps]: docs/mappings.md

## Compatibility and development

**Check PID files before upgrading.** `pgrep-ng -F` and `pkill-ng -F` now read
one PID per line. Earlier versions read only the first PID. A file with several
PIDs can make `pkill-ng` signal more processes. See [changes since
4.0.7][upgrade].

Selection can differ from the Linux executable. In particular, `ps-ng -A -p 60`
selects **all processes**. Use `-p 60` alone for that PID. See the [release
notes][changes] before changing a script's `PATH`.

For a compatibility report, include the exact arguments, both versions, OS,
locale, terminal width, exit status, expected result and actual output.
Reproduce with controlled processes and remove private data before sharing.

The [comparison with uutils/procps][comparison] covers 428 cases on the same
fixtures. Darwin matched the Linux reference in 418 cases. The [difference
register][register] accounts for the other ten.

Use `nix develop -c just test` to run the workspace tests. See the
[roadmap][plan] and [verification guide][verification] for the reference
harness, release checks and measurement procedure.

[comparison]: docs/verification.md#comparing-uutilsprocps
[register]: docs/compatibility.md#reference-differences
[upgrade]: docs/compatibility.md#changes-since-407
[changes]: docs/compatibility.md#deliberate-differences
[plan]: PLAN.md
[verification]: docs/verification.md
