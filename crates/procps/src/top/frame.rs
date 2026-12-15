// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.7 src/top/top.c (`main`, `frame_make`,
// `build_headers`, `adj_geometry` and `zap_fieldstab`). Scroll coordinates
// and alternate windows follow procps-ng v4.0.8 src/top/top.c (`wins_stage_2`,
// `calibrate_fields`, `build_headers`, `frame_make` and `frame_hlp`).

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
        sample::{Delta, Sample, Selection},
        screen::Line,
        summary::{Counts, Facts, Screen, Summary},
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
    screen: Screen,
    /// The current window controls the summary even when hidden.
    window: Window,
    /// Visible groups in screen order, with their fitted columns.
    layouts: Vec<(usize, Columns)>,
    /// The highest `%CPU`.
    cpu_maximum: f32,
    /// Copy this back after rendering, once the first task is known.
    pub(super) scroll: [Scroll; 4],
}

pub(super) struct Plan {
    request: SnapshotRequest,
    needs_peers: bool,
}

/// Keep the sampled deltas with the owned snapshot. A locate command can
/// then inspect rows below the screen without sampling a second time.
pub(super) struct LastSample {
    reading: Reading,
    deltas: Vec<Delta>,
    scale: f32,
    memory: Option<(procps_core::LinuxMemory, procps_core::LinuxSwap)>,
}

impl LastSample {
    pub(super) fn new(
        reading: Reading,
        deltas: Vec<Delta>,
        scale: f32,
        memory: Option<(procps_core::LinuxMemory, procps_core::LinuxSwap)>,
    ) -> Self {
        Self {
            reading,
            deltas,
            scale,
            memory,
        }
    }

    pub(super) fn inspection_command(
        &self,
        options: &Options,
        pid: i32,
        charset: Charset,
    ) -> Option<Vec<u8>> {
        use std::os::unix::ffi::OsStringExt;

        selection(options)
            .tasks(&self.reading.snapshot)
            .into_iter()
            .find(|task| task.process().info.pid.as_raw() == pid)
            .map(|task| task.command(charset).into_vec())
    }

    fn sample(&self, options: &Options) -> Sample<'_> {
        let snapshot = &self.reading.snapshot;
        Sample {
            snapshot,
            tasks: selection(options)
                .tasks(snapshot)
                .into_iter()
                .zip(self.deltas.iter().copied())
                .collect(),
            scale: self.scale,
            processors: None,
            memory: self.memory,
        }
    }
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
        Self::with_scroll(
            options,
            invocation,
            screen,
            processors,
            [Scroll::default(); 4],
        )
    }

    /// Planning and drawing need the same horizontal position because
    /// the visible columns determine which field groups to request.
    pub(super) fn with_scroll(
        options: &'a Options,
        invocation: &'a Invocation<'a>,
        screen: Screen,
        processors: usize,
        mut scroll: [Scroll; 4],
    ) -> Self {
        let mut window = finished(&options.window, processors);
        if options.mode == Mode::Interactive {
            window.flags |= options.window.flags & WindowFlags::VIEW_SCROLL;
        }
        let alternate = options.alternate();
        let mut layouts = Vec::new();
        for (index, position) in scroll.iter_mut().enumerate() {
            if !alternate && index != options.current() {
                continue;
            }
            let group = options.window_group(index);
            if alternate && !group.flags.contains(WindowFlags::SHOW_TASKON) {
                continue;
            }
            let columns = Columns::with_fixed_widest(
                group,
                screen.columns,
                processors,
                options.fixed_widest,
                alternate.then_some(index),
                position,
            );
            layouts.push((index, columns));
        }
        Self {
            options,
            invocation,
            screen,
            window,
            layouts,
            cpu_maximum: cpu_maximum(options, processors),
            scroll,
        }
    }

    /// Adjacent sort keys operate on the current window's fitted fields.
    pub(super) fn columns(&self) -> impl Iterator<Item = Field> {
        self.layouts
            .iter()
            .filter(|(index, _)| *index == self.options.current())
            .flat_map(|(_, columns)| columns.fields.iter().map(|&(field, _)| field))
    }

    /// `build_headers` collects shown and sort fields for every visible
    /// window. The task counts need state even when all windows are hidden.
    pub(super) fn plan(&self) -> Plan {
        let mut request = FieldGroup::STATE
            .iter()
            .copied()
            .fold(SnapshotRequest::default(), SnapshotRequest::with)
            .with_system();
        let mut sid = false;
        for (index, columns) in &self.layouts {
            let window = self.options.window_group(*index);
            let fields = columns
                .fields
                .iter()
                .map(|&(field, _)| field)
                .chain([window.sort]);
            for field in fields {
                sid |= field == Field::Sid;
                for &group in groups(field, window.flags) {
                    request = request.with(group);
                }
            }
        }
        let pids = self.options.filter.pids();
        if let Some(pids) = pids {
            request = request.for_processes(pids.iter().copied());
        }
        Plan {
            request,
            needs_peers: sid && pids.is_some(),
        }
    }

    /// The monitor's lines, including a blank message row, and its index.
    pub(super) fn find(&mut self, last: &LastSample, query: &[u8], found: &mut bool) -> bool {
        self.find_in(
            &last.sample(self.options),
            last.reading.peers.as_ref(),
            query,
            found,
        )
    }

    pub(super) fn find_in(
        &mut self,
        sample: &Sample<'_>,
        peers: Option<&Snapshot>,
        query: &[u8],
        found: &mut bool,
    ) -> bool {
        if query.is_empty() {
            return false;
        }
        let mut located = false;
        self.tasks(
            sample,
            peers,
            0,
            Some(self.options.current()),
            |area, rows, scroll, context| {
                located = area.find(rows, scroll, context, query, found);
                0
            },
        );
        located
    }

    pub(super) fn styled(
        &mut self,
        sample: &Sample<'_>,
        peers: Option<&Snapshot>,
    ) -> (Vec<Line>, usize) {
        for scroll in &mut self.scroll {
            scroll.first_pid = None;
        }
        let (mut lines, used) = self.summary(sample, Summary::styled);
        let message = lines.len();
        lines.push(Line::default());
        self.tasks(sample, peers, used, None, |area, rows, scroll, context| {
            area.styled(rows, scroll, context, &mut lines)
        });
        (lines, message)
    }

    pub(super) fn write(&mut self, sample: &Sample<'_>, peers: Option<&Snapshot>) -> Vec<u8> {
        let (mut bytes, used) = self.summary(sample, Summary::write);
        self.tasks(sample, peers, used, None, |area, rows, scroll, context| {
            area.write(rows, scroll, context, &mut bytes)
        });
        bytes.extend_from_slice(b"\n\n");
        bytes
    }

    fn summary<T>(
        &self,
        sample: &Sample<'_>,
        draw: impl FnOnce(&Facts<'_>, Screen, &Window) -> T,
    ) -> T {
        let invocation = self.invocation;
        let mut counts = Counts::default();

        for (task, _) in &sample.tasks {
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
        let label = self.options.alternate().then(|| self.options.group_label());
        let facts = Facts {
            program: invocation.program.as_bytes(),
            group: label
                .as_deref()
                .map(|label| (label, self.window.flags.contains(WindowFlags::SHOW_TASKON))),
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
        draw(&facts, self.screen, &self.window)
    }

    /// Share the snapshot and value caches, not the sort order or forest depth.
    fn tasks(
        &mut self,
        sample: &Sample<'_>,
        peers: Option<&Snapshot>,
        summary_rows: i64,
        only_group: Option<usize>,
        mut draw: impl FnMut(&TaskArea<'_>, Vec<Row<'_>>, &mut Scroll, &mut Frame<'_>) -> i64,
    ) {
        let invocation = self.invocation;
        let mut context = Frame {
            identities: sample.snapshot,
            peers,
            caller: Caller::new(Uid::from(invocation.euid), Gid::from(invocation.egid)),
            clock: Clock::new(sample.snapshot),
            charset: invocation.charset,
            names: Names::new(invocation.system),
        };
        let mut remaining = self.screen.rows - summary_rows - 1;
        for (position, (index, columns)) in self.layouts.iter().enumerate() {
            if only_group.is_some_and(|group| group != *index) {
                continue;
            }
            if remaining <= 0 && self.options.alternate() {
                break;
            }
            let window = self.options.window_group(*index);
            let settings = Settings {
                flags: window.flags,
                scale: self.options.task_scale,
                zero_suppress: self.options.zero_suppress,
                time_unit: TimeUnit::from_scale(self.options.tics_scaled),
                cpu_scale: sample.scale,
                cpu_maximum: self.cpu_maximum,
                memory_total: sample.memory.map(|(memory, _)| memory.total / 1024),
            };
            let area = TaskArea {
                window,
                columns,
                user: self.options.group_user(*index),
                remaining,
                windows: i64::try_from(self.layouts.len() - position)
                    .expect("at most four windows"),
                settings: &settings,
            };
            let rows = sample
                .tasks
                .iter()
                .map(|&(task, delta)| Row {
                    task,
                    delta,
                    level: 0,
                })
                .collect();
            remaining -= draw(&area, rows, &mut self.scroll[*index], &mut context);
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use darwin_proc::{CalendarTime, Pid, Uid};
    use pretty_assertions::assert_eq;
    use procps_core::{Charset, FieldGroup, Process, SnapshotRequest};
    use rstest::rstest;

    use super::{Frames, Invocation, Screen, selection};
    use crate::{
        system::{System, testing::system},
        top::{
            config::Config,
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

    pub(in crate::top) fn request(options: &Options) -> SnapshotRequest {
        let system = system();
        let invocation = invocation(&system);
        let screen = Screen {
            columns: 80,
            rows: 24,
        };
        Frames::new(options, &invocation, screen, 1).plan().request
    }

    fn tasks(options: &Options, columns: usize, process: Process) -> String {
        let system = system();
        let invocation = invocation(&system);
        let screen = Screen { columns, rows: 24 };
        let mut frames = Frames::new(options, &invocation, screen, 1);
        let snapshot = snapshot(3_723.0, vec![process], host(&[]));
        let sample = Sampler::default().sample(&snapshot, &selection(options), options.cpu_mode);
        let mut bytes = Vec::new();
        frames.tasks(&sample, None, 0, None, |area, rows, scroll, context| {
            area.write(rows, scroll, context, &mut bytes)
        });
        String::from_utf8(bytes).expect("ASCII task area")
    }

    fn alternate() -> Options {
        let mut config = Config {
            alternate: true,
            current: 1,
            ..Config::default()
        };
        for saved in &mut config.windows {
            saved.window = Window {
                fields: vec![(Field::Pid, true), (Field::Command, true)],
                flags: WindowFlags::SHOW_TASKON
                    | WindowFlags::SHOW_IDLEPS
                    | WindowFlags::SHOW_JRNUMS,
                sort: Field::Pid,
                ..Window::default()
            };
        }
        Options::from(config)
    }

    #[rstest]
    #[case::equal_shares(14, 0, false, [3, 3, 4, 4])]
    #[case::filtered(14, 0, true, [1, 4, 4, 5])]
    #[case::explicit_limit(14, 10, false, [11, 1, 1, 1])]
    #[case::overcommitted(14, 30, false, [14, 0, 0, 0])]
    #[case::headers_only(2, 0, false, [1, 1, 0, 0])]
    fn alternate_windows_share_only_the_lines_still_unused(
        #[case] remaining: i64,
        #[case] limit: usize,
        #[case] filtered: bool,
        #[case] expected: [usize; 4],
    ) {
        let mut options = alternate();
        let first = &mut options.saved.as_mut().expect("configuration").windows[0].window;
        first.max_tasks = limit;
        if filtered {
            first
                .filters
                .add(true, b"PID=99")
                .expect("valid PID filter");
        }
        let system = system();
        let invocation = invocation(&system);
        let screen = Screen {
            columns: 7,
            rows: remaining + 1,
        };
        let mut frames = Frames::new(&options, &invocation, screen, 1);
        let processes = (1..=20).map(|pid| busy(pid, 0, 0, 0)).collect();
        let snapshot = snapshot(1.0, processes, host(&[]));
        let sample = Sampler::default().sample(&snapshot, &selection(&options), options.cpu_mode);
        let (lines, message) = frames.styled(&sample, None);
        let mut heights = [0; 4];
        let mut index = 0;
        for line in &lines[message + 1..] {
            if let digit @ b'1'..=b'4' = line.as_bytes()[0] {
                index = usize::from(digit - b'1');
            }
            heights[index] += 1;
        }
        assert_eq!(heights, expected);
    }

    #[test]
    fn alternate_prefix_affects_fitting_and_highlighting_and_pages_are_per_group() {
        let mut options = alternate();
        options.window.flags.insert(WindowFlags::SHOW_HICOLS);
        let windows = &mut options.saved.as_mut().expect("configuration").windows;
        windows[2].window.flags.remove(WindowFlags::SHOW_TASKON);
        windows[3].window.flags.remove(WindowFlags::SHOW_TASKON);
        let system = system();
        let invocation = invocation(&system);
        let screen = Screen {
            columns: 14,
            rows: 9,
        };
        let mut frames = Frames::new(&options, &invocation, screen, 1);
        let processes = (1..=6).map(|pid| busy(pid, 0, 0, 0)).collect();
        let snapshot = snapshot(1.0, processes, host(&[]));
        let sample = Sampler::default().sample(&snapshot, &selection(&options), options.cpu_mode);
        frames.styled(&sample, None);
        let mut scroll = frames.scroll;
        scroll[1].apply(Movement::PageDown, options.window.flags);
        scroll[0].apply(Movement::Right, options.window.flags);
        let mut frames = Frames::with_scroll(&options, &invocation, screen, 1, scroll);
        let mut expected = vec![
            Line::default(),
            Line::new(Style::Header, "1COMMAND      "),
            Line::new(Style::Task, " busy         "),
            Line::new(Style::Task, " busy         "),
            Line::new(Style::Task, " busy         "),
            Line::new(Style::Header, "2  PID "),
        ];
        for pid in 3..=5 {
            let mut line = Line::new(Style::Task, " ");
            line.push(Style::Highlight, format!("    {pid} "));
            expected.push(line);
        }
        for (index, line) in expected[1..].iter_mut().enumerate() {
            line.set_group(index / 4);
        }
        assert_eq!(frames.styled(&sample, None), (expected, 0));
        assert_eq!(frames.columns().collect::<Vec<_>>(), vec![Field::Pid]);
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
        let mut scroll = [Scroll::default(); 4];
        for (movement, arguments, header, task) in [
            (None, false, "  PID ", "   10 "),
            (Some(Movement::Right), true, "COMMAND   ", "[abcdefg+ "),
            (Some(Movement::Right), true, "COMMAND   ", "hijk]     "),
            (Some(Movement::Right), true, "COMMAND   ", "          "),
            (Some(Movement::Left), true, "COMMAND   ", "hijk]     "),
        ] {
            if let Some(movement) = movement {
                scroll[0].apply(movement, options.window.flags);
            }
            let mut frames = Frames::with_scroll(&options, &invocation, screen, 1, scroll);
            assert!(frames.window.flags.contains(WindowFlags::VIEW_SCROLL));
            assert_eq!(
                frames.plan().request.wants(FieldGroup::Arguments),
                arguments
            );
            let sample =
                Sampler::default().sample(&snapshot, &selection(&options), options.cpu_mode);
            let mut lines = Vec::new();
            frames.tasks(&sample, None, 0, None, |area, rows, scroll, context| {
                area.styled(rows, scroll, context, &mut lines)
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
            scroll[0].coordinates(80),
            Line::new(
                Style::Normal,
                "  scroll coordinates: y = 1/1 (tasks), x = 2/2 (fields) + 8"
            )
        );
        scroll[0].apply(Movement::Home, options.window.flags);
        let frames = Frames::with_scroll(&options, &invocation, screen, 1, scroll);
        assert_eq!(frames.columns().collect::<Vec<_>>(), vec![Field::Pid]);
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
