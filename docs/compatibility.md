<!--
SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>

SPDX-License-Identifier: GPL-3.0-or-later
-->

# Compatibility with procps-ng 4.0.8

The first release targets `ps`, `pgrep`, `pkill` and batch `top` (`-b`) on arm64
macOS 27. The development build also supports four interactive windows. The
first release remains independently testable without interactive mode. See the
[roadmap](../PLAN.md) for outstanding work, [mappings](mappings.md) for Darwin
values and [the helper](helper.md) for access to other users' data.

Match procps-ng 4.0.8's syntax, output bytes, diagnostics, order and exit status
except for the documented differences. Use `-` for unavailable values unless a
mapping specifies a fallback. Reject unsupported selectors and actions. Both
installation layouts follow these rules. There is no strictness switch.

## Choosing command names

The default package installs `ps-ng`, `top-ng`, `pgrep-ng` and `pkill-ng`
alongside Apple's commands. Users of the earlier flake who depend on plain names
must choose the separate plain package or update their scripts. Cargo binary
names and flake app keys stay plain. The nix-darwin module offers disabled,
suffixed and plain installations, independently of the optional helper.

To limit replacement to one script, put the plain package's `bin` directory
first in `PATH` in that script only. For one shell, change `PATH` in that shell.
Never replace system files. `/bin/ps`, `/usr/bin/top`, `/usr/bin/pgrep` and
`/usr/bin/pkill` still call Apple's tools.

## Changes since 4.0.7

References are to the [procps-ng 4.0.8 source tree][upstream] and its manuals.
Named scenarios refer to [Linux goldens][golden].

[upstream]: https://gitlab.com/procps-ng/procps/-/tree/v4.0.8
[golden]: ../crates/procps-harness/golden

**Check every PID file before upgrading.** In 4.0.7, `pgrep -F` and `pkill -F`
read only the first PID. Both now read one PID per line (`man/pgrep.1:110–118`,
`src/pgrep.c:375–426,1344–1360`). The same file can select more processes. Use
`-F -` for standard input. Keep each PID on a short line of its own:

- Each read ends at a newline, at EOF or after 255 bytes, whichever comes first.
  A long line can supply more than one record.
- The reader accepts leading whitespace and an optional sign. The decimal number
  must fit in a signed 64-bit integer. Whitespace or a NUL after it ends the
  number and the reader ignores the rest of that record.
- A blank record ends the list. If the reader finds no initial number, it treats
  the record as blank only if the first byte is whitespace or a NUL. An empty
  list, an invalid record such as `60x`, numeric overflow or a read error gives
  status 1 before either tool acts.

For example, records `60`, `61`, `60` match both PIDs once each. A blank second
record leaves only `60`. If the second record is `x`, both tools reject the
whole file, even if the first PID matches.

`pkill -e` now prints the target's name even without a pattern. The
`echo-without-pattern` scenario recorded blank names on 4.0.7. In 4.0.8,
`src/pgrep.c:919–935,969–971,1454–1457` prepares the name for `--echo` and
prints it on success, as `man/pgrep.1:98–101` specifies. Linux and Darwin now
agree on the whole outcome. Scripts should expect a name before `killed`.

`ps --sort=htshr` now uses the shared huge-page counter, not the private counter
for `htprv` (`man/ps.1:1384–1392`, `src/ps/output.c:1741–1742`). Neither counter
exists on Darwin. Both columns still show `-` and neither key breaks a tie.

Batch `top` now updates memory and swap figures on every refresh
(`src/top/top.c:2797–2811`). Version 4.0.7 reused the same figures for three
seconds. Block graphs remain the default. In the numeric layout
(`man/top.1:584–605`, `src/top/top.c:6911–6925`), the memory line shows `total`,
`used`, `avail` and `buff/cache`. The swap line gives total, used and free swap,
then **free physical memory**, not available memory. See the [Darwin memory
figures][mem].

[mem]: mappings.md#memory-and-swap-in-tops-summary

## Deliberate differences

The original comparisons used procps-ng 4.0.7 and the port at `011b207` unless
noted. The examples with fixed IDs are regression cases for fixtures, not fresh
Linux measurements or commands to run against a live process table.

### `ps`: combining selections

`man/ps.1:73–76` describes additive selection. `src/ps/select.c:156–177` takes
the union, but `src/ps/display.c:510–545` promotes a single PID list to quick
mode even with `-A` or `-a`. Only the listed processes reach the test. Sorting
can therefore change which processes appear.

**Adding `-A` to a PID query can select the entire machine.** Use `-p 60,61`
alone for just those PIDs. A sole `-p`, `p` or `--pid` list keeps its order and
repetitions, but must not restrict an explicit additive selector. Apply BSD `r`
after selection and negation last. In the `ps/display.rs` fixtures, `-A -p 60`
and `-A -p 999` must both succeed with `1,50,60,61,100,200,300`, not just `60`
or no rows. `-a -p 200` must give `60,61,100,200`. Check the same membership
with `--sort=pid`, `-e` in place of `-A`, and repeated PID lists. Leave ordinary
trailing PIDs alone.

### `ps`: explicit quick mode

`man/ps.1:295–303` promises list order and no other selection. The check in
`src/ps/display.c:547–575` misses selectors outside the selection list. For
example, the original port's `running_quick` case accepted `r -q 60,61` and gave
`61`. Reject `-q`, `q` or `--quick-pid` with any other explicit selector,
including `r`, `-A` or `-a`, with the selection conflict diagnostic and
status 1. Use `r -p 60,61` to filter instead. Repeated quick options, sorting,
forests and negation remain errors.

`library/readproc.c:1549–1562` reuses a thread directory for adjacent repeats.
`src/ps/display.c:333–351` also merges groups by PID. For `A,X,A` with X
missing, upstream can crash; the original port listed A's threads once. Expand
every occurrence in order, including its whole group, skipping only missing
PIDs. Expect A twice for both `A,A` and `A,X,A`, and groups A, A, B, A in
`threads-bsd-m-quick-pid-repeated`. Check `threads-quick-pid-repeated` too.
`-m -q 400,60` must show group 400 before 60, not in ascending PID order.
Scripts must allow for repeated rows.

### `ps`: threads and sorting

`man/ps.1:691–734` describes sorting and thread displays, not an order for
sorted groups. `src/ps/display.c:474–505` fetches threads only for `H` when
sorting. `src/ps/sortformat.c:806–811` notes the ambiguity. Keep the requested
rows: sorted `-L` and `-T` must still show selected threads, and `H` keeps its
task semantics. The `threads-sorted` case now has four rows. Keep
`threads-bsd-h-sorted` as a control.

With `m` or `-m`, print the owning process once, then only matching threads.
`src/ps/display.c:338–349` uses the first match as the summary and skips later
selection checks. It can loop on a non-leader. The original port terminated but
included unrelated threads. For PID 400 and `-C io`, expect the `worker` summary
with aggregate CPU, then TID 402 with its own CPU, not TID 403.

Sort groups by applicable process keys and matching threads within each group by
applicable task keys. A thread-only key cannot move a group. Keep key
significance, direction and stable ties, starting threads in TID order. This is
a local ordering rule. Test two groups with interleaving values and ties.
`threads-bsd-m-sorted` now includes the thread rows after the summary.

### `ps`: signal names

`man/ps.1:705–708` describes names and a wider column. `src/ps/output.c:2165`
replaces the flags that `src/ps/display.c:232–256` uses to decide which row
shows a mask. Upstream and the original port reported an internal error and
exited 1 in `signal-names-with-thread-rows`. Keep row applicability when
changing width and alignment. `m --signames -o pid,caught` must succeed, with
`-` in the summary's mask cell and names on thread rows. Check every mask with
both `m` spellings.

### `pgrep` and `pkill`: namespaces and age

`man/pgrep.1:244–251` describes namespace matching. `src/pgrep.c:1296–1302` uses
a value that converts to zero as a run-state list instead. On Darwin, `--ns R`
could therefore select running tasks and repeated `--ns` could undo a refusal.
Reject every `--ns`, including zero, malformed and repeated values. Validate
`--nslist` and reject it too. Darwin has no such namespaces.

`man/pgrep.1:159–160` specifies seconds for `-O` or `--older`.
`src/pgrep.c:1260–1263,904–905` uses `atoi`, so junk or overflow can remove the
restriction while still satisfying the requirement for a criterion. Require a
complete non-negative decimal in range. Reject empty input, `-1`, `x`, `0x` and
overflow. Keep `-O 0` as a valid criterion and include processes exactly at the
whole-second threshold. Both tools must exit 2 for rejected inputs, not silently
widen the selection.

### `pkill`: targets and signals

`man/pgrep.1:221–228` disables thread mode for `pkill`, but the long option in
`src/pgrep.c:1109,1287–1289,872–875,1448–1456` allows one action per thread. The
original port repeated the action on the owner. Reject `pkill --lightweight`
with status 2 even for a single thread. Leave `-w` unavailable to `pkill` and
keep both spellings for `pgrep`. **Darwin thread IDs are not PIDs.** Do not feed
`pgrep -w` output to a signalling command.

`man/pgrep.1:58–66` describes a numeric or symbolic signal. The pre-scan in
`src/pgrep.c:1003–1019,1138–1162` removes the first signal-looking argument even
after `--` or in a value position. `--signal` can override it or accept a
numeric prefix. Specify one unambiguous action. Validate the whole token and
Darwin range, preserving zero as a probe. Recognise `-<signal>` only in option
position, respecting option values, clusters, abbreviations, `--` and
`POSIXLY_CORRECT`. Keep unambiguous options after the pattern where permitted.
Reject conflicting actions, malformed numbers and cases where the pre-scan would
take an operand or option value as a signal, with status 2. Check `-- -9 x`,
`--signal 9x` and `signal-option-before-signal-value`; an old failure must not
become an action.

### `pkill`: inverse matches and echo

`man/pgrep.1:212–219` negates matching. `src/pgrep.c:877–948` inverts a boolean.
In the port an unreadable environment could count as a non-match and so
authorise an inverted action. Negate the whole conjunction: any definite failure
makes it false, all matches make it true, otherwise it is unknown. Unknown stays
unknown under negation and never authorises delivery. Test a withheld
environment alone (no action) and with a definite PID mismatch (the inverse
matches). Keep the self and PID zero exclusions, documented fallback values and
ordinary `pgrep` inversion.

Check echo output after inversion too. PID 20 must give `cat killed (pid 20)`
after an inverse match against PID 10 (`sleep`), not a stale `sleep` prefix.
Keep explicit listing and quoting options. Do not echo failures. `-c` still
counts selections, not successes, and exit status still depends on success.

### Batch `top`: changes between frames

`man/top.1:659–661,1288–1295` describes changes since the last refresh.
`library/pids.c:768–782` and the original port key history by numeric ID. For
PID 10 reused between frames, the port's fixture went from 50 ticks, 100 faults
and 10 page-ins to 5, 3 and 1. It gave deltas of 4294967251 ticks, −9 major and
−88 minor faults. Treat the new generation as unseen: expect 5, 0 and 0. Check
an increase in counters too. In the review a gap in a known task's readings
charged 50,000 lifetime ticks to one interval. Expect `-` instead until two
consecutive readings of that counter are available. Scripts must tolerate
missing intervals. See the [Darwin sampling rules](mappings.md#fields-of-top).

### Interactive `top`: help and terminal output

Compare the visible cells, styles, colours and cursor state. Terminal control
sequences can differ. Help lists only working commands, so it is shorter than
the Linux page. The comparison keeps the title, settings and return prompt, and
checks the shorter list and cursor position separately. The complete colour
editor preview now matches Linux, including the window-switching instructions.

Both `h` and `?` open the main help page. Pressing either again does not open
the Linux page of specialised keys. Press `H` from help for window commands.

Secure mode removes the delay and process commands from help. The monitor
refuses `d`, `s`, `k`, `r` and Ctrl-R with `Unavailable in secure mode`. Linux
uses Ctrl-R to change autogroup priority. Darwin has no autogroups, so outside
secure mode the monitor reports an unknown command.

Locate matches literal text in the formatted columns. Each window retains its
own search. Column filters apply during the search, but a user or idle filter
can hide a matching row.

### `top` inspections

**Review inspection entries before using `Y`.** As in procps-ng, secure mode
does not restrict inspection. Selecting a pipe entry with Enter runs its command
through `/bin/sh -c` with the privileges of the invoking user. If you run the
monitor as root, the command runs as root too. The helper does not open
inspection files or run commands. Loading, saving and opening the menu do not
execute entries.

With no configuration file, `Y` explains how to save and restart. A saved
configuration with no valid entries offers the three Linux demos. To add
entries, append one per line after the window settings and filters. Separate the
type, label and path or command with tabs. For example, these shell commands
print two entries with the required tabs. The first displays the PID and the
second opens an empty file:

```sh
printf '%s\t%s\t%s\n' pipe Sample 'printf "sample %d\n"'
printf '%s\t%s\t%s\n' file Empty /dev/null
```

The PID must occur in the sample. In thread mode use the owner's PID, not a
Darwin thread ID. The menu does not reserve that PID. A process can exit and its
PID can be reused before the command runs. The monitor replaces `%d` with the
PID and `%%` with a literal percent sign. Other conversions fail.

The viewer shows standard output. The shell has no input from the terminal.
Ctrl-C interrupts the pipeline. Use commands that finish and produce a finite
amount of data: the viewer reads the whole result into memory. A Linux path such
as `/proc/%d/status` usually fails on Darwin. The monitor reports the file error
without substituting a Darwin data source.

### `top` process actions

`k` sends a signal and `r` changes a process's nice value. The first displayed
process supplies the default PID. Accept only positive decimal PIDs from the
current sample with a known start time. Darwin thread IDs do not identify
processes, so switch to process mode with `H` before using either command.
Secure mode disables both commands, even for root.

Signal numbers follow Darwin. The default signal is TERM. Signal zero, a blank
nice value, Escape or a resize cancels the action. The monitor compares the
sampled PID and full start time with a fresh local read just before acting.
Darwin cannot combine the check and the action atomically. The process can still
exit and its PID can be reused between the two calls.

### `top` configuration

Both batch and interactive mode read the settings for the invocation basename.
For `top`, try `~/.toprc` before `$XDG_CONFIG_HOME/procps/toprc`. For `top-ng`,
try `~/.top-ngrc` before `$XDG_CONFIG_HOME/procps/top-ngrc`. A missing or
relative `HOME` selects the real user's home directory from the account
database. A missing or relative `XDG_CONFIG_HOME` selects `~/.config`. If
neither file opens, try `/etc/topdefaultrc`. The first file that opens must
parse, even with `-A` or `-V`. The separate secure-mode policy in `/etc/toprc`
takes precedence over a personal delay.

Import Linux versions `a` and `f` through `o`. Both modes honour the saved
display mode, current group and visibility of each task window. Both apply saved
column filters to visible cells. A hidden field or a column outside the current
view does not restrict the rows. The monitor preserves malformed filter blocks
without applying them. `-A` resets display settings but preserves inspection
entries. Automatic widening (`Fixed_widest=-1`) uses the initial widths.

`W` replaces the personal file with a private file in the same directory. It
does not prompt or create a backup. Files are limited to 1 MiB. A failed save
leaves the original file in place. The Darwin v1 header and `Id:D` distinguish
the 88 fields from the 81 Linux fields. The format stores reserved Linux entries
separately and records fractional seconds to nine places. **Linux top cannot
read a Darwin save.** Keep separate copies if the same dotfiles go to both
systems.

## Reference differences

The [comparison][comparison] counts these ten cases as deliberate differences.
The [reference test][reference] checks eight pairs of complete outcomes. For the
two field listings it checks the complete Linux output followed by the Darwin
additions.

[comparison]: verification.md#comparing-uutilsprocps
[reference]: ../crates/procps/tests/reference.rs

| Tool    | Scenario                            | Darwin result                                                                 |
| ------- | ----------------------------------- | ----------------------------------------------------------------------------- |
| `pkill` | `signal-option-before-signal-value` | Rejects `-9` as the signal value. Linux reports `harness-alpha`. Both exit 2. |
| `ps`    | `threads-quick-pid-repeated`        | Prints all threads for each occurrence of a PID.                              |
| `ps`    | `threads-bsd-m-quick-pid-repeated`  | Repeats the process summary and thread rows together.                         |
| `ps`    | `threads-sorted`                    | Preserves the thread rows when sorting.                                       |
| `ps`    | `threads-bsd-m-sorted`              | Includes the matching threads after the process summary.                      |
| `ps`    | `signal-names-with-thread-rows`     | Prints the signal names on thread rows. Linux exits 1 with an internal error. |
| `ps`    | `list-specifiers`                   | Appends eight Darwin columns to `ps L`.                                       |
| `top`   | `list-fields`                       | Appends seven Darwin fields to `top -O`.                                      |
| `top`   | `interactive-help`                  | Lists supported commands. The return prompt moves up one row.                 |
| `top`   | `interactive-secure-help`           | Omits restricted commands too. The return prompt moves up two rows.           |

The scenarios do not cover every Linux command or data source. In particular:

- The interactive command list in [the manual][manual] excludes autogroup
  changes and the specialised help page. The field editor includes the seven
  extra fields. Automatic widening uses only the initial widths.
- Linux `top` cannot read a Darwin save. Use separate personal files.
- Process actions require a sampled process identity. Thread mode disables them.
  The final identity check cannot prevent PID reuse during dispatch.
- The [field mappings][field-mappings] describe unavailable Linux values, Darwin
  approximations and gaps in counter history. A match on a terminal screen does
  not compare the live values under its masks.

[manual]: ../man/top.1
[field-mappings]: mappings.md#fields-of-top

## Keeping the reference independent

Compare `pkill/echo-without-pattern` directly with its Linux golden.

Keep the complete Linux outcome. For each approved scenario difference check
both the upstream and local standard output, standard error, status and fixture
states by tool and scenario. Reject unexpected changes and unused exceptions.
Never rewrite a golden to match Darwin, broaden a mask or use `pending` for a
permanent difference. Use fixed records for broad selections and Darwin IDs, and
an injected signaller for rejections, asserting no calls. Do not reproduce
upstream hangs or crashes in routine tests.

Further changes to deterministic successful behaviour need review with the
upstream version, manual and source evidence, previous result, proposed rule,
script impact and regression case. Keep unrelated quirks: `pgrep -Q` alone does
not add a command line, repeated `-i` shows usage, count takes precedence over
quiet, and start-time ties still use 100 Hz ticks. Ordinary `ps` formatting and
unaffected diagnostics stay unchanged.
