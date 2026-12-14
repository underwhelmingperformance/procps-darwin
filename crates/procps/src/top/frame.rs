// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.7 src/top/top.c (`main`, `frame_make`,
// `build_headers`, `adj_geometry` and `zap_fieldstab`). Scroll coordinates
// follow procps-ng v4.0.8 src/top/top.c (`wins_stage_2`).

use std::{
    ffi::OsStr,
    os::unix::ffi::OsStrExt,
    time::{Duration, UNIX_EPOCH},
};

use darwin_proc::{CalendarTime, Gid, Uid};
use procps_core::{
    Charset, FieldGroup, ProcessSource, Snapshot, SnapshotRequest, SourceError, helper::Caller,
};

use crate::{
    linux::{self, Clock},
    names::Names,
    system::System,
    top::{
        fields::Field,
        options::{CpuMode, Mode, Options, Tasks, Window, WindowFlags},
        row::{Row, Settings},
        sample::{Sample, Selection},
        summary::{Counts, Facts, Screen},
        text::TimeUnit,
        toggle::CoreView,
        window::{Columns, Scroll, TaskArea},
    },
    values::Frame,
};

/// The pause after the first read, before the first frame (`LIB_USLEEP`).
pub(super) const PRIMING: Duration = Duration::from_millis(200);

/// What both modes need to know about `top` itself and the system.
pub(crate) struct Invocation<'a> {
    /// The name that `top` was run as, without its directory (`Myname`).
    pub(crate) program: &'a OsStr,
    /// The effective user and group of `top`, which decide whether it may see
    /// the values that Linux shows only to a process's owner and to root.
    pub(crate) euid: u32,
    /// The effective group of `top`.
    pub(crate) egid: u32,
    /// The locale's character encoding.
    pub(crate) charset: Charset,
    /// Breaks a time down in the local time zone.
    pub(crate) calendar: fn(i64) -> Option<CalendarTime>,
    /// The users, the environment and the terminal.
    pub(crate) system: &'a dyn System,
}

/// Inputs of a field, whether shown or used only for sorting.
fn groups(field: Field, flags: WindowFlags) -> &'static [FieldGroup] {
    use FieldGroup::{
        Arguments, Environment, FileDescriptorCount, RegionTotals, TaskMemory, Unique, Usage,
    };

    match field {
        Field::Command if flags.contains(WindowFlags::SHOW_CMDLIN) => &[Arguments],
        Field::Environment => &[Environment],
        Field::OpenFiles => &[FileDescriptorCount],
        Field::Code | Field::Data => &[RegionTotals],
        Field::Unique => &[Usage, Unique],
        Field::Swap | Field::ResidentAnonymous | Field::ResidentFile => &[TaskMemory],
        Field::Used => &[Usage, TaskMemory],
        Field::Priority
        | Field::Threads
        | Field::Cpu
        | Field::Time
        | Field::TimeHundredths
        | Field::Memory
        | Field::Virtual
        | Field::Resident
        | Field::SmapsResident
        | Field::MajorFaults
        | Field::MinorFaults
        | Field::MajorFaultsDelta
        | Field::MinorFaultsDelta
        | Field::ReadBytes
        | Field::WriteBytes
        | Field::ResidentLocked
        | Field::Footprint
        | Field::MaxFootprint
        | Field::ContextSwitches
        | Field::Cycles
        | Field::Instructions
        | Field::Energy
        | Field::Utilization
        | Field::UtilizationWithChildren
        | Field::Class => &[Usage],
        Field::State => FieldGroup::STATE,
        Field::Pid
        | Field::Ppid
        | Field::Euid
        | Field::Euser
        | Field::Ruid
        | Field::Ruser
        | Field::Suid
        | Field::Suser
        | Field::Egid
        | Field::Egroup
        | Field::Pgrp
        | Field::Tty
        | Field::Tpgid
        | Field::Sid
        | Field::Nice
        | Field::LastCpu
        | Field::Shared
        | Field::DirtyPages
        | Field::Command
        | Field::Wchan
        | Field::Flags
        | Field::Cgroups
        | Field::SupplementaryGids
        | Field::SupplementaryGroups
        | Field::Tgid
        | Field::OomAdjustment
        | Field::OomScore
        | Field::NamespaceIpc
        | Field::NamespaceMount
        | Field::NamespaceNet
        | Field::NamespacePid
        | Field::NamespaceUser
        | Field::NamespaceUts
        | Field::Lxc
        | Field::ResidentShared
        | Field::CgroupName
        | Field::NumaNode
        | Field::LoginId
        | Field::Executable
        | Field::Proportional
        | Field::ProportionalAnonymous
        | Field::ProportionalFile
        | Field::ProportionalShared
        | Field::ReadOperations
        | Field::WriteOperations
        | Field::AutogroupId
        | Field::AutogroupNice
        | Field::Started
        | Field::Elapsed
        | Field::NamespaceCgroup
        | Field::NamespaceTime
        | Field::Docker
        | Field::Architecture => &[],
    }
}

/// The field groups that the frames need, as procps-ng's `build_headers`
/// chooses its items: the shown fields, the sort field, and the state, which
/// the task counts need.
pub(super) fn request(options: &Options, columns: &Columns) -> SnapshotRequest {
    let flags = options.window.flags;
    let fields = columns
        .fields
        .iter()
        .map(|&(field, _)| field)
        .chain([options.window.sort, Field::State]);
    let request = fields
        .flat_map(|field| groups(field, flags))
        .copied()
        .fold(SnapshotRequest::default(), SnapshotRequest::with)
        .with_system();

    match options.filter.pids() {
        Some(pids) => request.for_processes(pids.iter().copied()),
        None => request,
    }
}

/// The request of the first read, which gives the next read its deltas:
/// the tasks' times and faults, and the system statistics. With `-H`, a
/// thread's time needs the threads.
pub(super) fn priming_request(options: &Options) -> SnapshotRequest {
    let mut request = SnapshotRequest::default()
        .with(FieldGroup::Usage)
        .with_system();

    if options.tasks == Tasks::Threads {
        request = request.with(FieldGroup::Threads);
    }

    match options.filter.pids() {
        Some(pids) => request.for_processes(pids.iter().copied()),
        None => request,
    }
}

/// `window` after procps-ng's start-up in batch mode (`wins_stage_2`), on a
/// system with `processors` processors.
pub(super) fn finished(window: &Window, processors: usize) -> Window {
    let mut window = window.clone();

    if window.combine_cpus >= processors {
        window.combine_cpus = 0;
    }

    if window
        .flags
        .intersects(WindowFlags::VIEW_CPUSUM | WindowFlags::VIEW_CPUNOD)
    {
        window.double_up = 0;
    }

    window.flags.remove(WindowFlags::VIEW_SCROLL);
    window
}

/// The highest `%CPU` (`Cpu_pmax`): 99.9, or in Irix mode with several
/// processors and without `-H`, 100 for each processor, limited by the
/// number of digits that the column has room for.
pub(super) fn cpu_maximum(options: &Options, processors: usize) -> f32 {
    if options.cpu_mode == CpuMode::Solaris || processors <= 1 || options.tasks == Tasks::Threads {
        return 99.9;
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "procps-ng computes the maximum as a float"
    )]
    let maximum = 100.0 * processors as f32;
    let limit = match processors {
        1001.. => 9_999_999.0,
        101.. => 999_999.0,
        11.. => 99_999.0,
        _ => 999.9,
    };

    maximum.min(limit)
}

/// What every frame of a run shares.
pub(super) struct Frames<'a> {
    options: &'a Options,
    invocation: &'a Invocation<'a>,
    /// The screen that the frames fill.
    pub(super) screen: Screen,
    /// The window, as procps-ng finishes it after start-up.
    pub(super) window: Window,
    /// The columns of the window.
    pub(super) columns: Columns,
    /// The highest `%CPU`.
    cpu_maximum: f32,
    /// Copy this back after rendering, once the first task is known.
    pub(super) scroll: Scroll,
}

pub(super) struct Plan {
    request: SnapshotRequest,
    needs_peers: bool,
}

pub(super) struct Reading {
    pub(super) snapshot: Snapshot,
    pub(super) peers: Option<Snapshot>,
}

impl Plan {
    pub(super) fn prime(options: &Options) -> Self {
        Self {
            request: priming_request(options),
            needs_peers: false,
        }
    }

    pub(super) fn collect(&self, source: &impl ProcessSource) -> Result<Reading, SourceError> {
        let snapshot = source.snapshot(&self.request)?;
        let peers = if self.needs_peers
            && snapshot
                .processes
                .iter()
                .any(|process| linux::session(&snapshot, process).is_none())
        {
            match source.snapshot(&SnapshotRequest::default()) {
                Ok(peers) => Some(peers),
                Err(error) => {
                    tracing::debug!(%error, "cannot read additional process group members");
                    None
                }
            }
        } else {
            None
        };

        Ok(Reading { snapshot, peers })
    }
}

pub(super) fn selection(options: &Options) -> Selection<'_> {
    Selection {
        tasks: options.tasks,
        pids: options.filter.pids(),
    }
}

impl<'a> Frames<'a> {
    pub(super) fn new(
        options: &'a Options,
        invocation: &'a Invocation<'a>,
        screen: Screen,
        processors: usize,
    ) -> Self {
        Self::with_scroll(options, invocation, screen, processors, Scroll::default())
    }

    /// Planning and drawing need the same horizontal position because
    /// the visible columns determine which field groups to request.
    pub(super) fn with_scroll(
        options: &'a Options,
        invocation: &'a Invocation<'a>,
        screen: Screen,
        processors: usize,
        mut scroll: Scroll,
    ) -> Self {
        let mut window = finished(&options.window, processors);
        if options.mode == Mode::Interactive {
            window.flags |= options.window.flags & WindowFlags::VIEW_SCROLL;
        }
        let columns = Columns::with_fixed_widest(
            &window,
            screen.columns,
            processors,
            options.fixed_widest,
            &mut scroll,
        );
        Self {
            options,
            invocation,
            screen,
            window,
            columns,
            cpu_maximum: cpu_maximum(options, processors),
            scroll,
        }
    }

    pub(super) fn plan(&self) -> Plan {
        let needs_peers = self.options.filter.pids().is_some()
            && (self.window.sort == Field::Sid
                || self
                    .columns
                    .fields
                    .iter()
                    .any(|&(field, _)| field == Field::Sid));
        Plan {
            request: request(self.options, &self.columns),
            needs_peers,
        }
    }

    pub(super) fn render<T>(
        &mut self,
        sample: Sample<'_>,
        peers: Option<&Snapshot>,
        draw: impl FnOnce(&Facts<'_>, &TaskArea<'_>, Vec<Row<'_>>, &mut Scroll, &mut Frame<'_>) -> T,
    ) -> T {
        let invocation = self.invocation;
        let mut context = Frame {
            identities: sample.snapshot,
            peers,
            caller: Caller::new(Uid::from(invocation.euid), Gid::from(invocation.egid)),
            clock: Clock::new(sample.snapshot),
            charset: invocation.charset,
            names: Names::new(invocation.system),
        };
        let tasks = sample.tasks;
        let mut counts = Counts::default();

        for (task, _) in &tasks {
            counts.add(task.state());
        }

        let system = sample.snapshot.system.as_ref();
        let taken = sample
            .snapshot
            .taken
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| {
                i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
            });
        let time = (invocation.calendar)(taken);
        let facts = Facts {
            program: invocation.program.as_bytes(),
            time: time.as_ref(),
            uptime: sample.snapshot.uptime.as_secs_f64(),
            users: system.map_or(0, |system| system.users),
            load: system.map_or(
                darwin_proc::LoadAverage {
                    one_minute: 0.0,
                    five_minutes: 0.0,
                    fifteen_minutes: 0.0,
                },
                |system| system.load_average,
            ),
            tasks: self.options.tasks,
            counts,
            processors: sample.processors.as_ref(),
            core_view: CoreView::from_options(self.options),
            memory: sample.memory,
            scale: self.options.summary_scale,
        };
        let settings = Settings {
            flags: self.window.flags,
            scale: self.options.task_scale,
            zero_suppress: self.options.zero_suppress,
            time_unit: TimeUnit::from_scale(self.options.tics_scaled),
            cpu_scale: sample.scale,
            cpu_maximum: self.cpu_maximum,
            memory_total: sample.memory.map(|(memory, _)| memory.total / 1024),
        };
        let area = TaskArea {
            window: &self.window,
            columns: &self.columns,
            user: self.options.filter.user(),
            settings: &settings,
        };
        let rows = tasks
            .into_iter()
            .map(|(task, delta)| Row {
                task,
                delta,
                level: 0,
            })
            .collect();

        draw(&facts, &area, rows, &mut self.scroll, &mut context)
    }
}

#[cfg(test)]
mod tests {
    use darwin_proc::{CalendarTime, Pid, Uid};
    use pretty_assertions::assert_eq;
    use procps_core::{Charset, FieldGroup, Process};
    use rstest::rstest;

    use super::{Frames, Invocation, Screen, selection};
    use crate::{
        system::{System, testing::system},
        top::{
            fields::Field,
            options::{Options, Window, WindowFlags},
            sample::{
                Sampler,
                tests::{busy, snapshot, system as host},
            },
            screen::{Line, Style},
            window::{Movement, Scroll},
        },
    };

    fn window(fields: &[Field]) -> Window {
        Window {
            fields: fields.iter().map(|&field| (field, true)).collect(),
            ..Window::default()
        }
    }

    fn invocation(system: &dyn System) -> Invocation<'_> {
        Invocation {
            program: "top".as_ref(),
            euid: 501,
            egid: 20,
            charset: Charset::Utf8,
            calendar: CalendarTime::utc,
            system,
        }
    }

    fn tasks(options: &Options, columns: usize, process: Process) -> String {
        let system = system();
        let invocation = invocation(&system);
        let screen = Screen { columns, rows: 24 };
        let mut frames = Frames::new(options, &invocation, screen, 1);
        let snapshot = snapshot(3_723.0, vec![process], host(&[]));
        let sample = Sampler::default().sample(&snapshot, &selection(options), options.cpu_mode);
        let bytes = frames.render(sample, None, |_, area, rows, scroll, context| {
            area.write(rows, screen.rows, scroll, context)
        });
        String::from_utf8(bytes).expect("ASCII task area")
    }

    #[test]
    fn horizontal_scrolling_replans_the_request_and_moves_within_a_lone_variable_field() {
        let system = system();
        let invocation = invocation(&system);
        let mut options = Options {
            window: window(&[Field::Pid, Field::Command]),
            ..Options::default()
        };
        options.window.flags.insert(WindowFlags::VIEW_SCROLL);
        let screen = Screen {
            columns: 10,
            rows: 4,
        };
        let mut process = busy(10, 0, 0, 0);
        process.info.comm = "abcdefghijk".into();
        let snapshot = snapshot(1.0, vec![process], host(&[]));
        let mut scroll = Scroll::default();
        for (movement, arguments, header, task) in [
            (None, false, "  PID ", "   10 "),
            (Some(Movement::Right), true, "COMMAND   ", "[abcdefg+ "),
            (Some(Movement::Right), true, "COMMAND   ", "hijk]     "),
            (Some(Movement::Right), true, "COMMAND   ", "          "),
            (Some(Movement::Left), true, "COMMAND   ", "hijk]     "),
        ] {
            if let Some(movement) = movement {
                scroll.apply(movement, options.window.flags);
            }
            let mut frames = Frames::with_scroll(&options, &invocation, screen, 1, scroll);
            assert!(frames.window.flags.contains(WindowFlags::VIEW_SCROLL));
            assert_eq!(
                frames.plan().request.wants(FieldGroup::Arguments),
                arguments
            );
            let sample =
                Sampler::default().sample(&snapshot, &selection(&options), options.cpu_mode);
            let lines = frames.render(sample, None, |_, area, rows, scroll, context| {
                area.styled(rows, screen.rows, scroll, context)
            });
            scroll = frames.scroll;
            assert_eq!(
                lines,
                vec![
                    Line::new(Style::Header, header),
                    Line::new(Style::Task, task)
                ]
            );
        }
        assert_eq!(
            scroll.coordinates(80),
            Line::new(
                Style::Normal,
                "  scroll coordinates: y = 1/1 (tasks), x = 2/2 (fields) + 8"
            )
        );
        scroll.apply(Movement::Home, options.window.flags);
        let frames = Frames::with_scroll(&options, &invocation, screen, 1, scroll);
        assert_eq!(frames.columns.fields, vec![(Field::Pid, 5)]);
    }

    #[rstest]
    #[case::automatic_first_frame(-1, "\n  UID USER       PID COMMAND\n  501 laney       10 [busy]")]
    #[case::wider(2, "\n    UID USER         PID\n    501 laney         10")]
    #[case::too_wide(512, "\n\n")]
    fn fixed_widest_applies_before_fitting_columns(
        #[case] fixed_widest: i32,
        #[case] expected: &str,
    ) {
        let options = Options {
            fixed_widest,
            window: window(&[Field::Euid, Field::Euser, Field::Pid, Field::Command]),
            ..Options::default()
        };
        assert_eq!(tasks(&options, 32, busy(10, 0, 0, 0)), expected);
    }

    #[test]
    fn zero_suppress_keeps_ids_missing_values_and_positive_values_that_round_to_zero() {
        let options = Options {
            zero_suppress: true,
            tics_scaled: 6,
            window: window(&[
                Field::Ppid,
                Field::Euid,
                Field::Nice,
                Field::Cpu,
                Field::DirtyPages,
                Field::MajorFaults,
                Field::TimeHundredths,
                Field::ReadBytes,
                Field::Elapsed,
            ]),
            ..Options::default()
        };
        let mut process = busy(10, 0, 0, 0);
        process.info.ppid = Pid::from(0);
        process.info.credentials.euid = Uid::from(0);
        assert_eq!(
            tasks(&options, 80, process),
            "\n PPID   UID  NI  %CPU nDRT nMaj     TIME+    ioR ELAPSED\n    0     0                                    -      0w"
        );
    }

    #[rstest]
    #[case::days_and_hours(3, "    2w+6d")]
    #[case::days(4, "      20d")]
    fn only_explicit_days_bypass_the_fourteen_day_limit(
        #[case] tics_scaled: u8,
        #[case] expected: &str,
    ) {
        let options = Options {
            tics_scaled,
            window: window(&[Field::TimeHundredths]),
            ..Options::default()
        };
        assert_eq!(
            tasks(&options, 80, busy(10, 20 * 24 * 360_000, 0, 0)),
            format!("\n    TIME+\n{expected}")
        );
    }

    #[rstest]
    #[case::minutes(1, "  1:02      1:02    0:00    1,02")]
    #[case::hours(2, "  0,01      0,01    0,00    1,02")]
    #[case::days_and_hours(3, " 0d+0h     0d+0h   0d+0h   0d+1h")]
    #[case::days(4, "    0d        0d      0d      0d")]
    #[case::weeks_and_days(5, " 0w+0d     0w+0d   0w+0d   0w+0d")]
    #[case::weeks(6, "    0w        0w      0w      0w")]
    fn tics_scaled_sets_a_minimum_for_all_four_times(
        #[case] tics_scaled: u8,
        #[case] expected: &str,
    ) {
        let options = Options {
            tics_scaled,
            window: window(&[
                Field::Time,
                Field::TimeHundredths,
                Field::Started,
                Field::Elapsed,
            ]),
            ..Options::default()
        };
        assert_eq!(
            tasks(&options, 80, busy(10, 6_234, 0, 0)),
            format!("\n  TIME     TIME+ STARTED ELAPSED\n{expected}")
        );
    }
}
