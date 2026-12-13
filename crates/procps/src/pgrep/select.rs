// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2009-2026 Craig Small <csmall@dropbear.xyz>
// SPDX-FileCopyrightText: 2013-2023 Jim Warner <james.warner@comcast.net>
// SPDX-FileCopyrightText: 2011-2012 Sami Kerola <kerolasa@iki.fi>
// SPDX-FileCopyrightText: 2012 Roberto Polli <rpolli@babel.it>
// SPDX-FileCopyrightText: 2002-2007 Albert Cahalan
// SPDX-FileCopyrightText: 2000 Kjetil Torgrim Homme <kjetilho@ifi.uio.no>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.7 src/pgrep.c.

use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
};

use darwin_proc::Pid;
use procps_core::{COMMAND_NAME_LENGTH, Charset, FieldGroup, LinuxTask, Snapshot, SnapshotRequest};

use crate::{
    linux::{Clock, session, terminal_name},
    pgrep::{
        Mode, Options,
        options::{Id, Listing, Operation, Pick, ProcessGroup, Report, Session, Settings, Tasks},
    },
};

/// What the selection and the report need to know about the running tool.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Invocation<'a> {
    /// The name that the tool was run as, without its directory.
    pub(crate) program: &'a OsStr,
    /// The tool's own process, which is never selected.
    pub(crate) myself: Pid,
    /// The locale's character encoding, which decides how names and command
    /// lines are escaped before they are matched and printed.
    pub(crate) charset: Charset,
}

/// Request arguments only for matching or actual command-line output. Unlike
/// `pgrep -c`, `pkill -ec` still emits text for every successful delivery.
pub(super) fn request(options: &Settings) -> SnapshotRequest {
    let mut request = SnapshotRequest::default();
    let emits_text = match options.operation {
        Operation::List { .. } => options.output.report == Report::List,
        Operation::Action(action) => action.echo,
    };
    if (options.matching.full && options.pattern.is_some())
        || (emits_text && options.output.listing == Listing::CommandLines)
    {
        request = request.with(FieldGroup::Arguments);
    }
    if options.filters.environment.is_some() {
        request = request.with(FieldGroup::Environment);
    }
    if options.filters.states.is_some() {
        request = FieldGroup::STATE
            .iter()
            .copied()
            .fold(request, SnapshotRequest::with);
    } else if options.operation.tasks() == Tasks::Threads {
        request = request.with(FieldGroup::Threads);
    }
    request
}

/// The tasks of `snapshot`: its processes, or with `-w` their threads.
fn tasks(snapshot: &Snapshot, tasks: Tasks) -> Vec<LinuxTask<'_>> {
    snapshot
        .processes
        .iter()
        .flat_map(|process| {
            if tasks == Tasks::Threads {
                process.linux_tasks()
            } else {
                vec![process.linux_task()]
            }
        })
        .collect()
}

/// Order by the 100 Hz start tick, breaking ties by the task's ID.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Saved {
    start: u64,
    id: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Decision {
    Match,
    NoMatch,
    Unknown,
}

impl Decision {
    const fn known(matches: bool) -> Self {
        if matches { Self::Match } else { Self::NoMatch }
    }

    const fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::NoMatch, _) | (_, Self::NoMatch) => Self::NoMatch,
            (Self::Match, Self::Match) => Self::Match,
            (Self::Unknown, _) | (_, Self::Unknown) => Self::Unknown,
        }
    }

    const fn inverse(self) -> Self {
        match self {
            Self::Match => Self::NoMatch,
            Self::NoMatch => Self::Match,
            Self::Unknown => Self::Unknown,
        }
    }

    fn selected(self, mode: Mode, pick: Pick) -> bool {
        if pick == Pick::Inverse {
            // `pgrep` historically treats missing observations as false. An
            // action needs positive evidence even after inversion.
            return match self.inverse() {
                Self::Match => true,
                Self::NoMatch => false,
                Self::Unknown => mode == Mode::Pgrep,
            };
        }
        self == Self::Match
    }
}

pub(super) fn select<'a>(
    command: &Options,
    snapshot: &'a Snapshot,
    invocation: &Invocation<'_>,
) -> Vec<LinuxTask<'a>> {
    let options = command.settings();
    let clock = Clock::new(snapshot);
    let ancestors = if options.filters.ignore_ancestors {
        ancestors(snapshot, invocation.myself)
    } else {
        BTreeSet::new()
    };
    let mut saved: Option<Saved> = None;
    let mut selected = Vec::new();

    for task in tasks(snapshot, options.operation.tasks()) {
        let pid = task.process().info.pid;

        // Linux does not expose a process with pid 0 in `/proc`, so procps-ng
        // never lists one. On Darwin, `kernel_task` has pid 0, and `kill 0`
        // signals the caller's process group, so a script that passed a 0 from
        // pgrep to `kill` would signal its own group.
        //
        // procps-ng compares each task's ID with the pids of the tool and its
        // ancestors. On Linux, only a main thread's ID equals a pid, so only
        // the ancestors' main threads are left out. procps-ng's `pgrep` has one
        // thread, so leaving out every thread of the tool's own process matches
        // Linux.
        if pid.as_raw() <= 0
            || pid == invocation.myself
            || (task.is_leader() && ancestors.contains(&pid))
        {
            continue;
        }

        let candidate = Saved {
            start: clock.tick(task.process().info.start_time),
            id: task.id(),
        };
        if saved.is_some_and(|saved| match options.pick {
            Pick::Newest => saved > candidate,
            Pick::Oldest => saved < candidate,
            Pick::All | Pick::Inverse => false,
        }) {
            continue;
        }

        let mut decision = passes_filters(options, snapshot, clock, &task, invocation.charset);
        if decision != Decision::NoMatch
            && let Some(regex) = command.regex()
        {
            // An unreadable command line has a defined [comm] fallback, so
            // the regular expression always has known text to match.
            let text = if options.matching.full {
                task.command_line(invocation.charset)
            } else {
                task.command(invocation.charset)
            };
            decision = decision.and(Decision::known(regex.is_match(&text)));
        }
        if !decision.selected(options.operation.mode(), options.pick) {
            continue;
        }
        if matches!(options.pick, Pick::Newest | Pick::Oldest) {
            saved = Some(candidate);
            selected.clear();
        }
        selected.push(task);
    }
    selected
}

fn listed<T: PartialEq>(list: Option<&[Id<T>]>, value: T) -> bool {
    list.is_none_or(|list| list.contains(&Id::Value(value)))
}

/// A known false predicate decides the conjunction even if another input
/// is unavailable. Only the consumer resolves a remaining unknown.
fn passes_filters(
    options: &Settings,
    snapshot: &Snapshot,
    clock: Clock,
    task: &LinuxTask<'_>,
    charset: Charset,
) -> Decision {
    let process = task.process();
    let info = &process.info;
    let credentials = &info.credentials;
    let filters = &options.filters;
    let known = listed(filters.parents.as_deref(), info.ppid)
        && listed(filters.pids.as_deref(), info.pid)
        && listed(filters.process_groups.as_deref(), ProcessGroup(info.pgid))
        && listed(filters.effective_users.as_deref(), credentials.euid)
        && listed(filters.real_users.as_deref(), credentials.ruid)
        && listed(filters.real_groups.as_deref(), credentials.rgid)
        && filters
            .older
            .is_none_or(|older| clock.elapsed_seconds(info.start_time) >= i64::from(older))
        && options
            .operation
            .handler()
            .is_none_or(|signal| info.caught_signals.contains(signal));
    if !known {
        return Decision::NoMatch;
    }
    let mut decision = Decision::Match;
    if let Some(terminals) = &filters.terminals {
        let name = match (options.operation.mode(), info.terminal) {
            (Mode::Pkill, Some(terminal)) => terminal.name(),
            _ => Some(terminal_name(process)),
        };
        decision = name.map_or(Decision::Unknown, |name| {
            Decision::known(terminals.contains(&name))
        });
    }
    if let Some(sessions) = &filters.sessions {
        decision = decision.and(session(snapshot, process).map_or(Decision::Unknown, |id| {
            Decision::known(sessions.contains(&Id::Value(Session(id))))
        }));
    }
    if let Some(states) = &filters.states {
        decision = decision.and(
            task.state_letter()
                .and_then(|letter| u8::try_from(letter).ok())
                .map_or(Decision::Unknown, |letter| {
                    Decision::known(states.as_bytes().contains(&letter))
                }),
        );
    }
    if decision != Decision::NoMatch
        && let Some(entries) = &filters.environment
    {
        decision = decision.and(
            process
                .linux_environment(charset)
                .map_or(Decision::Unknown, |environment| {
                    Decision::known(environment_matches(&environment, entries))
                }),
        );
    }
    decision
}

/// Whether `environment` has a variable that one of `entries` describes, as
/// procps-ng's `match_env_list` decides. An entry `NAME=value` matches that
/// exact variable, and an entry `NAME` matches the variable with any value.
/// procps-ng stops reading the environment at its first empty string.
fn environment_matches(environment: &[OsString], entries: &[OsString]) -> bool {
    entries.iter().any(|entry| {
        let entry = entry.as_bytes();

        environment
            .iter()
            .map(|variable| variable.as_bytes())
            .take_while(|variable| !variable.is_empty())
            .any(|variable| {
                if entry.contains(&b'=') {
                    return variable == entry;
                }

                variable.starts_with(entry) && variable.get(entry.len()) == Some(&b'=')
            })
    })
}

/// The ancestors of `myself`, as procps-ng's `get_our_ancestors` finds them:
/// its parent, the parent's parent, and so on. procps-ng's search ends when it
/// finds no process with the pid that it looks for. On Linux, that happens
/// after `init`, whose parent's pid is 0, because Linux does not expose a
/// process with pid 0 in `/proc`. On Darwin, `kernel_task` has pid 0 and is its
/// own parent, so the search would never end. This function therefore also
/// stops at a pid that it has already visited.
fn ancestors(snapshot: &Snapshot, myself: Pid) -> BTreeSet<Pid> {
    let mut ancestors = BTreeSet::new();
    let mut search = myself;

    while let Some(process) = snapshot.processes.find(search) {
        search = process.info.ppid;

        if !ancestors.insert(search) {
            break;
        }
    }

    ancestors
}

/// Whether `pattern` qualifies for procps-ng's warning that a pattern cannot
/// match a command name: it is longer than a Linux command name and has no `|`
/// or `[`. procps-ng's check is a heuristic: a pattern such as
/// `sshd.?.?.?.?.?.?` qualifies although it matches `sshd`. procps-ng warns
/// only when no process matches and `-f` is not given.
pub(crate) fn is_long_match(pattern: &OsStr) -> bool {
    let bytes = pattern.as_bytes();

    bytes.len() > COMMAND_NAME_LENGTH && !bytes.iter().any(|&byte| byte == b'|' || byte == b'[')
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::{OsStr, OsString},
        time::{Duration, SystemTime},
    };

    use assert_matches::assert_matches;
    use darwin_proc::{
        AccountingFlags, Credentials, Gid, Pid, ProcessFlags, ProcessInfo, RegexErrorKind,
        RunState, SignalSet, Status, Terminal, Uid,
    };
    use pretty_assertions::assert_eq;
    use procps_core::{
        Charset, Field, FieldGroup, Process, Snapshot, SnapshotRequest, testing::thread,
    };
    use rstest::rstest;

    use super::{Decision, Invocation, Pick, environment_matches, is_long_match, request, select};
    use crate::pgrep::{Command, LinuxOption, Mode, Options, PgrepError};

    /// A process for the snapshot.
    struct Fixture {
        pid: i32,
        ppid: i32,
        pgid: i32,
        session: Option<i32>,
        comm: &'static str,
        arguments: &'static [&'static str],
        start: Duration,
        uid: u32,
        status: Status,
    }

    /// The process ID of the tool itself in the snapshot.
    const MYSELF: i32 = 100;

    const fn fixture(pid: i32, parent: i32, comm: &'static str, start: u64, uid: u32) -> Fixture {
        Fixture {
            pid,
            ppid: parent,
            pgid: pid,
            session: Some(if parent == 60 { 60 } else { 1 }),
            comm,
            arguments: &[],
            start: Duration::from_secs(start),
            uid,
            status: Status::Running,
        }
    }

    /// The processes. `kernel_task` is its own parent, as on Darwin. 202 and
    /// 203 are zombies, and the source could not read their sessions. 202 is
    /// in 200's process group, and 203 is alone in its own.
    const FIXTURES: [Fixture; 11] = [
        Fixture {
            session: None,
            ..fixture(0, 0, "kernel_task", 0, 0)
        },
        Fixture {
            arguments: &["/sbin/launchd"],
            ..fixture(1, 0, "launchd", 10, 0)
        },
        Fixture {
            arguments: &["-zsh"],
            ..fixture(60, 1, "zsh", 30, 501)
        },
        Fixture {
            arguments: &["pgrep", "x"],
            ..fixture(MYSELF, 60, "pgrep", 40, 501)
        },
        Fixture {
            arguments: &["sleep", "100"],
            ..fixture(200, 60, "sleep", 50, 501)
        },
        Fixture {
            arguments: &["sleep", "200"],
            status: Status::Stopped,
            ..fixture(201, 60, "sleep", 50, 501)
        },
        Fixture {
            pgid: 200,
            session: None,
            status: Status::Zombie,
            ..fixture(202, 60, "defunct-child", 70, 501)
        },
        Fixture {
            session: None,
            status: Status::Zombie,
            ..fixture(203, 60, "lost-zombie", 75, 503)
        },
        Fixture {
            arguments: &["/usr/bin/Sleepy", "--deep"],
            ..fixture(300, 1, "Sleepy", 20, 502)
        },
        Fixture {
            arguments: &["very-long-name-daemon"],
            ..fixture(400, 1, "very-long-name-", 60, 0)
        },
        fixture(500, 1, "caf\u{e9}", 5, 503),
    ];

    /// The device number of `/dev/null`, for which `devname_r` returns `null`,
    /// so a fixture's terminal has a known name.
    fn null_device() -> Result<libc::dev_t, rustix::io::Errno> {
        Ok(rustix::fs::stat("/dev/null")?.st_rdev)
    }

    fn process(fixture: &Fixture, null: libc::dev_t) -> Process {
        let uid = Uid::from(fixture.uid);
        let gid = Gid::from(fixture.uid);
        let info = ProcessInfo {
            pid: Pid::from(fixture.pid),
            ppid: Pid::from(fixture.ppid),
            pgid: Pid::from(fixture.pgid),
            terminal: (fixture.pid == 201).then_some(Terminal {
                device: null,
                foreground_group: Pid::from(201),
            }),
            credentials: Credentials {
                ruid: uid,
                euid: uid,
                svuid: uid,
                rgid: gid,
                egid: gid,
                svgid: gid,
                groups: vec![gid],
            },
            nice: 0,
            priority: 31,
            status: fixture.status,
            flags: ProcessFlags::default(),
            accounting: AccountingFlags::default(),
            session_leader: false,
            start_time: SystemTime::UNIX_EPOCH + fixture.start,
            comm: fixture.comm.into(),
            ignored_signals: SignalSet::default(),
            caught_signals: SignalSet::from(if fixture.pid == 200 {
                1 << (libc::SIGHUP - 1)
            } else {
                0
            }),
        };
        let session = fixture.session.map_or(Field::Unsupported, |session| {
            Field::Available(Pid::from(session))
        });
        let mut process = Process::from_identity(info, Field::Unsupported, session);
        process.arguments = Some(Field::Available(
            fixture.arguments.iter().map(OsString::from).collect(),
        ));
        process.environment = Some(if fixture.pid == 200 {
            Field::Available(vec![
                OsString::from("HOME=/Users/a"),
                OsString::from("LANG=C"),
            ])
        } else {
            Field::Denied
        });

        process
    }

    fn fixtures() -> Result<Vec<Process>, Box<dyn std::error::Error>> {
        let null = null_device()?;
        Ok(FIXTURES
            .iter()
            .map(|fixture| process(fixture, null))
            .collect())
    }

    fn snapshot(processes: Vec<Process>) -> Result<Snapshot, procps_core::SourceError> {
        Ok(Snapshot {
            taken: SystemTime::UNIX_EPOCH + Duration::from_secs(100),
            uptime: Duration::from_secs(100),
            processes: procps_core::Processes::new(processes)?,
            system: None,
        })
    }

    fn invocation(charset: Charset) -> Invocation<'static> {
        Invocation {
            program: OsStr::new("pgrep"),
            myself: Pid::from(MYSELF),
            charset,
        }
    }

    fn options(arguments: &[&str]) -> Result<Options, Box<dyn std::error::Error>> {
        match Options::parse(Mode::Pgrep, arguments.iter().map(OsString::from))? {
            Command::Run(options) => Ok(*options),
            other => Err(format!("expected options, got {other:?}").into()),
        }
    }

    fn selected_in(
        arguments: &[&str],
        charset: Charset,
    ) -> Result<Vec<i32>, Box<dyn std::error::Error>> {
        selected_from(&snapshot(fixtures()?)?, arguments, charset)
    }

    fn selected_from(
        snapshot: &Snapshot,
        arguments: &[&str],
        charset: Charset,
    ) -> Result<Vec<i32>, Box<dyn std::error::Error>> {
        let options = options(arguments)?;
        let selected = select(&options, snapshot, &invocation(charset));

        Ok(selected
            .iter()
            .map(|selected| selected.process().info.pid.as_raw())
            .collect())
    }

    fn selected(arguments: &[&str]) -> Result<Vec<i32>, Box<dyn std::error::Error>> {
        selected_in(arguments, Charset::Utf8)
    }

    #[test]
    fn a_false_predicate_outweighs_missing_evidence() {
        use Decision::{Match, NoMatch, Unknown};
        let decisions = [Match, NoMatch, Unknown];
        assert_eq!(
            decisions.map(|left| decisions.map(|right| left.and(right))),
            [
                [Match, NoMatch, Unknown],
                [NoMatch; 3],
                [Unknown, NoMatch, Unknown],
            ]
        );
        assert_eq!(decisions.map(Decision::inverse), [NoMatch, Match, Unknown]);
        for mode in [Mode::Pgrep, Mode::Pkill] {
            assert_eq!(
                decisions.map(|d| d.selected(mode, Pick::All)),
                [true, false, false]
            );
            assert_eq!(
                decisions.map(|d| d.selected(mode, Pick::Inverse)),
                [false, true, mode == Mode::Pgrep]
            );
        }
    }

    #[rstest]
    #[case::name(&["pgrep", "sleep"], &[200, 201])]
    #[case::not_myself(&["pgrep", "pgrep"], &[])]
    #[case::regex(&["pgrep", "^(zsh|launchd)$"], &[1, 60])]
    #[case::exact(&["pgrep", "-x", "slee"], &[])]
    #[case::ignore_case(&["pgrep", "-i", "^sleep"], &[200, 201, 300])]
    #[case::full(&["pgrep", "-f", "sleep 2"], &[201])]
    #[case::full_exact(&["pgrep", "-f", "-x", "sleep"], &[])]
    #[case::full_without_arguments(&["pgrep", "-f", "^\\[caf"], &[500])]
    #[case::kernel_task_by_name(&["pgrep", "-x", "kernel_task"], &[])]
    #[case::kernel_task_by_pid(&["pgrep", "-p", "0"], &[])]
    #[case::kernel_task_as_parent(&["pgrep", "-P", "0"], &[1])]
    #[case::inverse(&["pgrep", "-v", "e"], &[1, 60, 500])]
    #[case::newest(&["pgrep", "-n", "sleep"], &[201])]
    #[case::oldest(&["pgrep", "-o", "sleep"], &[200])]
    #[case::newest_of_all(&["pgrep", "-n"], &[203])]
    #[case::age_zero(&["pgrep", "-O0"], &[1,60,200,201,202,203,300,400,500])]
    #[case::large_pid(&["pgrep", "-p", "4294967496"], &[])]
    #[case::large_uid(&["pgrep", "-u", "4294967797"], &[])]
    #[case::negative_uid(&["pgrep", "-u", "-1"], &[])]
    #[case::pid_not_group(&["pgrep", "-g", "202"], &[])]
    #[case::group_not_session(&["pgrep", "-s", "200"], &[])]
    #[case::pid_not_user(&["pgrep", "-u", "200"], &[])]
    #[case::parent(&["pgrep", "-P", "60"], &[200, 201, 202, 203])]
    #[case::pid(&["pgrep", "-p", "1,300,999"], &[1, 300])]
    #[case::process_group(&["pgrep", "-g", "200"], &[200, 202])]
    #[case::effective_user(&["pgrep", "-u", "502", "S"], &[300])]
    #[case::real_user(&["pgrep", "-U", "0"], &[1, 400])]
    #[case::real_group(&["pgrep", "-G", "501", "sleep"], &[200, 201])]
    #[case::session(&["pgrep", "-s", "60"], &[200, 201, 202])]
    #[case::older(&["pgrep", "-O", "50"], &[1, 60, 200, 201, 300, 500])]
    #[case::terminal(&["pgrep", "-t", "null"], &[201])]
    #[case::no_terminal(&["pgrep", "-t", "?", "sleep"], &[200])]
    #[case::stopped(&["pgrep", "-r", "T"], &[201])]
    #[case::zombie(&["pgrep", "-r", "Z"], &[202, 203])]
    #[case::unknown_state(&["pgrep", "-r", "-"], &[])]
    #[case::environment_name(&["pgrep", "--env", "LANG"], &[200])]
    #[case::environment_value(&["pgrep", "--env", "HOME=/Users/b,LANG=C"], &[200])]
    #[case::environment_prefix(&["pgrep", "--env", "LAN"], &[])]
    #[case::environment_prefix_of_value(&["pgrep", "--env", "HOME=/Users"], &[])]
    #[case::handler(&["pgrep", "-H", "--signal", "HUP", "sleep"], &[200])]
    fn processes_are_selected_as_procps_ng_selects_them(
        #[case] arguments: &[&str],
        #[case] expected: &[i32],
    ) -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(selected(arguments)?, expected);

        Ok(())
    }

    // The snapshot is taken 100 seconds after boot. 210 and 211 start in the
    // same tick, and 212 starts 49.9999 seconds before the snapshot, in a tick
    // that starts 50 seconds before it. 213 starts after 212 and comes after it
    // in the snapshot. 215 and 214 start together. The index orders them by
    // PID, but their thread IDs still exercise a tie with the higher ID first.
    #[rstest]
    #[case::newest(&["pgrep", "-n", "ticker"], &[211])]
    #[case::oldest(&["pgrep", "-o", "ticker"], &[210])]
    #[case::older(&["pgrep", "-O", "50", "aged"], &[212])]
    #[case::oldest_before_a_younger_process(&["pgrep", "-o", "aged"], &[212])]
    #[case::newest_of_twins(&["pgrep", "-n", "twin"], &[215])]
    #[case::oldest_of_twins(&["pgrep", "-o", "twin"], &[214])]
    #[case::newest_with_the_higher_tid_first(&["pgrep", "-w", "-n", "twin"], &[214])]
    #[case::oldest_with_the_higher_tid_first(&["pgrep", "-w", "-o", "twin"], &[215])]
    fn start_times_are_compared_in_clock_ticks(
        #[case] arguments: &[&str],
        #[case] expected: &[i32],
    ) -> Result<(), Box<dyn std::error::Error>> {
        let null = null_device()?;
        let mut processes = fixtures()?;
        processes.extend(
            [
                Fixture {
                    start: Duration::from_millis(80_009),
                    ..fixture(210, 1, "ticker", 0, 501)
                },
                Fixture {
                    start: Duration::from_millis(80_001),
                    ..fixture(211, 1, "ticker", 0, 501)
                },
                Fixture {
                    start: Duration::from_micros(50_000_100),
                    ..fixture(212, 1, "aged", 0, 501)
                },
                fixture(213, 1, "aged", 90, 501),
            ]
            .iter()
            .map(|fixture| process(fixture, null)),
        );
        for (pid, tid) in [(215, 2140), (214, 2150)] {
            let mut twin = process(&fixture(pid, 1, "twin", 85, 501), null);
            twin.threads = Some(Field::Available(vec![thread(tid, b"", RunState::Waiting)]));
            processes.push(twin);
        }

        assert_eq!(
            selected_from(&snapshot(processes)?, arguments, Charset::Utf8)?,
            expected
        );

        Ok(())
    }

    /// The IDs of the tasks that `arguments` select, when the source has
    /// read the threads of the tool, its ancestor 60 and the processes 200,
    /// 201 and 300. 200 and 201 started at the same time. The source could
    /// not read the arguments of 300, whose second thread has its own name.
    fn selected_tasks(arguments: &[&str]) -> Result<Vec<u64>, Box<dyn std::error::Error>> {
        let mut processes = fixtures()?;

        for process in &mut processes {
            let threads = match process.info.pid.as_raw() {
                60 => vec![
                    thread(600, b"", RunState::Waiting),
                    thread(601, b"", RunState::Waiting),
                ],
                MYSELF => vec![
                    thread(1001, b"", RunState::Running),
                    thread(1000, b"", RunState::Running),
                ],
                200 => vec![
                    thread(2001, b"io", RunState::Running),
                    thread(2000, b"main", RunState::Waiting),
                    thread(2002, b"", RunState::Uninterruptible),
                ],
                201 => vec![thread(2010, b"", RunState::Running)],
                300 => {
                    process.arguments = Some(Field::Denied);
                    vec![
                        thread(3000, b"", RunState::Waiting),
                        thread(3001, b"worker", RunState::Waiting),
                    ]
                }
                _ => continue,
            };
            process.threads = Some(Field::Available(threads));
        }

        let snapshot = snapshot(processes)?;
        let options = options(arguments)?;
        let selected = select(&options, &snapshot, &invocation(Charset::Utf8));

        Ok(selected.iter().map(procps_core::LinuxTask::id).collect())
    }

    #[rstest]
    #[case::names(&["pgrep", "-w", "sleep"], &[2000, 2002, 2010])]
    #[case::thread_name(&["pgrep", "-w", "^io$"], &[2001])]
    #[case::running(&["pgrep", "-w", "-r", "R"], &[2001])]
    #[case::uninterruptible(&["pgrep", "-w", "-r", "D"], &[2002])]
    #[case::stopped(&["pgrep", "-w", "-r", "T"], &[2010])]
    #[case::not_myself(&["pgrep", "-w", "-U", "501"], &[600, 601, 2000, 2001, 2002, 2010, 202])]
    #[case::not_ancestors_main_threads(&["pgrep", "-w", "-A", "-U", "501"], &[601, 2000, 2001, 2002, 2010, 202])]
    #[case::pid(&["pgrep", "-w", "-p", "200"], &[2000, 2001, 2002])]
    #[case::newest(&["pgrep", "-w", "-n", "sleep"], &[2010])]
    #[case::oldest(&["pgrep", "-w", "-o", "sleep"], &[2000])]
    #[case::unreadable_command_line_of_a_named_thread(&["pgrep", "-w", "-f", "^\\[worker\\]$"], &[3001])]
    #[case::unreadable_command_line_of_the_main_thread(&["pgrep", "-w", "-f", "^\\[Sleepy\\]$"], &[3000])]
    fn threads_are_selected_as_tasks(
        #[case] arguments: &[&str],
        #[case] expected: &[u64],
    ) -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(selected_tasks(arguments)?, expected);

        Ok(())
    }

    #[rstest]
    #[case::in_snapshot_order(&[], &[200, 201, 300])]
    #[case::pattern(&["-x", "sleep"], &[200, 201])]
    #[case::newest(&["-n"], &[201])]
    #[case::real_user(&["-U501"], &[200, 201])]
    #[case::threads_of_listed_processes(&["-w"], &[2000, 2001, 2002, 2010, 3000, 3001])]
    fn a_pid_file_filters_processes_like_a_pid_list(
        #[case] filters: &[&str],
        #[case] expected: &[u64],
    ) -> Result<(), Box<dyn std::error::Error>> {
        let file = tempfile::NamedTempFile::new()?;
        std::fs::write(file.path(), "300\n201\n200\n201\n100\n0\n601\n\n202\n")?;
        let path = file.path().to_string_lossy();
        let arguments = [&["pgrep", "-F", &path][..], filters].concat();
        assert_eq!(selected_tasks(&arguments)?, expected);
        Ok(())
    }

    #[test]
    fn ignore_ancestors_leaves_out_the_tool_s_ancestors() -> Result<(), Box<dyn std::error::Error>>
    {
        assert_eq!(
            (
                selected(&["pgrep", "-U", "0,501"])?,
                selected(&["pgrep", "-A", "-U", "0,501"])?
            ),
            (vec![1, 60, 200, 201, 202, 400], vec![200, 201, 202, 400])
        );

        Ok(())
    }

    // The test process keeps the C locale, so `regexec` matches bytes, and the
    // patterns test only the escaping.
    #[rstest]
    #[case::utf8_kept(Charset::Utf8, "^caf[?][?]$", &[])]
    #[case::other_replaced(Charset::from_codeset("US-ASCII"), "^caf[?][?]$", &[500])]
    fn names_are_escaped_for_the_charset(
        #[case] charset: Charset,
        #[case] pattern: &str,
        #[case] expected: &[i32],
    ) -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(selected_in(&["pgrep", pattern], charset)?, expected);

        Ok(())
    }

    #[test]
    fn an_invalid_pattern_is_a_regex_error() {
        assert_matches!(
            Options::parse(Mode::Pgrep, ["pgrep", "("].map(OsString::from)),
            Err(PgrepError::Regex(error)) if error.kind == RegexErrorKind::Parenthesis
        );
    }

    #[rstest]
    #[case::invalid_pattern(&["pgrep", "--cgroup", "a", "("], Some(RegexErrorKind::Parenthesis))]
    #[case::valid_pattern(&["pgrep", "--cgroup", "a", "x"], None)]
    fn a_linux_option_is_refused_after_the_pattern_is_compiled(
        #[case] arguments: &[&str],
        #[case] regex_error: Option<RegexErrorKind>,
    ) {
        let result = Options::parse(Mode::Pgrep, arguments.iter().map(OsString::from));

        match regex_error {
            Some(kind) => assert_matches!(
                result,
                Err(PgrepError::Regex(error)) if error.kind == kind
            ),
            None => assert_matches!(result, Err(PgrepError::Unsupported(LinuxOption::Cgroup))),
        }
    }

    #[rstest]
    #[case::identities(&["pgrep", "x"], SnapshotRequest::default())]
    #[case::full(&["pgrep", "-f", "x"], SnapshotRequest::default().with(FieldGroup::Arguments))]
    #[case::environment(&["pgrep", "--env", "A"], SnapshotRequest::default().with(FieldGroup::Environment))]
    #[case::states(&["pgrep", "-r", "S"], SnapshotRequest::default().with(FieldGroup::Threads).with(FieldGroup::Usage))]
    #[case::only_count(&["pgrep", "-ca", "x"], SnapshotRequest::default())]
    #[case::no_pattern(&["pgrep", "-f", "-p10"], SnapshotRequest::default())]
    #[case::quote_only(&["pgrep", "-Q", "x"], SnapshotRequest::default())]
    #[case::quote_full(&["pgrep", "-Qa", "x"], SnapshotRequest::default().with(FieldGroup::Arguments))]
    #[case::count_matching(&["pgrep", "-cf", "x"], SnapshotRequest::default().with(FieldGroup::Arguments))]
    #[case::command_lines(&["pgrep", "-a", "x"], SnapshotRequest::default().with(FieldGroup::Arguments))]
    #[case::threads(&["pgrep", "-w", "x"], SnapshotRequest::default().with(FieldGroup::Threads))]
    fn the_request_asks_only_for_what_the_options_need(
        #[case] arguments: &[&str],
        #[case] expected: SnapshotRequest,
    ) -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(request(options(arguments)?.settings()), expected);

        Ok(())
    }

    #[rstest]
    #[case::name(&["A=1", "B=2"], "B", true)]
    #[case::after_empty_string(&["A=1", "", "B=2"], "B", false)]
    #[case::before_empty_string(&["A=1", "", "B=2"], "A", true)]
    fn the_environment_is_read_up_to_its_first_empty_string(
        #[case] environment: &[&str],
        #[case] entry: &str,
        #[case] expected: bool,
    ) {
        let environment: Vec<OsString> = environment.iter().map(OsString::from).collect();

        assert_eq!(
            environment_matches(&environment, &[OsString::from(entry)]),
            expected
        );
    }

    #[rstest]
    #[case::long("very-long-name-daemon", true)]
    #[case::fifteen("very-long-name-", false)]
    #[case::alternation("very-long-name-daemon|x", false)]
    #[case::bracket("very-long-name-[d]aemon", false)]
    fn a_long_pattern_is_detected_as_procps_ng_detects_it(
        #[case] pattern: &str,
        #[case] expected: bool,
    ) {
        assert_eq!(is_long_match(pattern.as_ref()), expected);
    }
}
