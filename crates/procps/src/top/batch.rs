// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.7 src/top/top.c (`main`, `frame_make`,
// `build_headers`, `adj_geometry` and `zap_fieldstab`).

use std::{
    collections::BTreeSet,
    ffi::OsStr,
    io::Write,
    os::unix::ffi::OsStrExt,
    time::{Duration, UNIX_EPOCH},
};

use darwin_proc::{CalendarTime, Gid, Pid, Uid};
use procps_core::{
    Charset, FieldGroup, ProcessSource, SnapshotRequest, SourceError, helper::Caller,
};

use crate::{
    c_number::{Base, whole_strtol},
    ps::{
        names::Names,
        print::{self, Context},
        system::System,
    },
    top::{
        fields::Field,
        options::{CpuMode, Options, Tasks, Width, Window, WindowFlags},
        row::{Row, Settings},
        sample::{Sample, Sampler, Selection},
        summary::{Counts, Facts, Screen, Summary},
        window::{Columns, Scroll, TaskArea},
    },
};

/// The columns of the `dumb` terminal, which procps-ng's batch mode asks
/// curses for.
const DUMB_COLUMNS: usize = 80;

/// The narrowest and widest screens (`W_MIN_COL` and `SCREENMAX`).
const COLUMNS: (usize, usize) = (3, 512);

/// The fewest rows that `LINES` can give (`W_MIN_ROW`).
const MINIMUM_ROWS: i64 = 3;

/// The pause after the first read, before the first frame (`LIB_USLEEP`).
const PRIMING: Duration = Duration::from_millis(200);

/// Waits between frames, so tests can replace the wait.
pub(crate) trait Pause {
    /// Waits for `duration`.
    fn pause(&mut self, duration: Duration);
}

/// Waits by sleeping, as procps-ng's `usleep` and `pselect` do.
pub(crate) struct Sleep;

impl Pause for Sleep {
    fn pause(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// What batch mode needs to know about `top` itself and the system.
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
    /// The size of a memory page.
    pub(crate) page_size: u64,
    /// Breaks a time down in the local time zone.
    pub(crate) calendar: fn(i64) -> Option<CalendarTime>,
    /// The users, the environment and the terminal.
    pub(crate) system: &'a dyn System,
}

/// The screen that batch mode fills, as procps-ng's `adj_geometry` computes
/// it, then the width of `-w`. When `TIOCGWINSZ` on standard output reports
/// positive numbers of rows and columns, the screen has that many columns.
/// Otherwise it takes the width that curses gives the `dumb` terminal: a
/// positive `COLUMNS`, then a positive number of columns from `TIOCGWINSZ`,
/// then 80 columns. In batch mode the rows are unlimited unless `-w` without
/// a number finds `LINES`.
pub(crate) fn screen(width: Width, system: &dyn System) -> Screen {
    let positive = |name: &str| {
        system
            .variable(name)
            .filter(|value| !value.is_empty())
            .and_then(|value| whole_strtol(value.as_bytes(), Base::Prefixed))
            .filter(|&value| value > 0 && value <= i64::from(i32::MAX))
    };
    let window = system.stdout_window_size().filter(|size| size.columns > 0);
    let whole_window = window
        .filter(|size| size.rows > 0)
        .map(|size| usize::from(size.columns));
    let terminal = whole_window
        .or_else(|| positive("COLUMNS").and_then(|columns| usize::try_from(columns).ok()))
        .or_else(|| window.map(|size| usize::from(size.columns)))
        .unwrap_or(DUMB_COLUMNS)
        .clamp(COLUMNS.0, COLUMNS.1);
    let (columns, rows) = match width {
        Width::Terminal => (None, None),
        Width::Columns(columns) => (Some(columns), None),
        Width::Environment => (
            Some(
                positive("COLUMNS")
                    .and_then(|columns| usize::try_from(columns).ok())
                    .map_or(COLUMNS.1, |columns| columns.max(COLUMNS.0)),
            ),
            positive("LINES").map(|rows| rows.max(MINIMUM_ROWS)),
        ),
    };

    Screen {
        columns: columns.map_or(terminal, |columns| columns.min(COLUMNS.1)),
        rows: rows.unwrap_or_else(|| i64::from(i32::MAX)),
    }
}

/// The field groups that the frames need, as procps-ng's `build_headers`
/// chooses its items: the shown fields, the sort field, and the state, which
/// the task counts need.
fn request(options: &Options, columns: &Columns) -> SnapshotRequest {
    use FieldGroup::{
        Arguments, Environment, FileDescriptors, Regions, TaskMemory, Threads, Usage,
    };

    let flags = options.window.flags;
    let groups = |field: Field| -> &'static [FieldGroup] {
        match field {
            Field::Command if flags.contains(WindowFlags::SHOW_CMDLIN) => &[Arguments],
            Field::Environment => &[Environment],
            Field::OpenFiles => &[FileDescriptors],
            Field::Code | Field::Data | Field::Unique => &[Usage, Regions],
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
            _ => &[],
        }
    };
    let mut wanted: BTreeSet<FieldGroup> = BTreeSet::from([Threads]);

    for field in columns
        .fields
        .iter()
        .map(|&(field, _)| field)
        .chain([options.window.sort])
    {
        wanted.extend(groups(field));
    }

    if !flags.contains(WindowFlags::SHOW_IDLEPS) {
        wanted.extend(groups(Field::Cpu));
    }

    let request = wanted
        .into_iter()
        .fold(SnapshotRequest::default(), SnapshotRequest::with)
        .with_system();

    if options.pids.is_empty() {
        return request;
    }

    request.for_processes(options.pids.iter().map(|&pid| Pid::from(pid)))
}

/// The request of the first read, which gives the next read its deltas:
/// the tasks' times and faults, and the system statistics. With `-H`, a
/// thread's time needs the threads.
fn priming_request(options: &Options) -> SnapshotRequest {
    let mut request = SnapshotRequest::default()
        .with(FieldGroup::Usage)
        .with_system();

    if options.tasks == Tasks::Threads {
        request = request.with(FieldGroup::Threads);
    }

    if options.pids.is_empty() {
        return request;
    }

    request.for_processes(options.pids.iter().map(|&pid| Pid::from(pid)))
}

/// `window` after procps-ng's start-up in batch mode (`wins_stage_2`), on a
/// system with `processors` processors.
fn finished(window: &Window, processors: usize) -> Window {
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
fn cpu_maximum(options: &Options, processors: usize) -> f32 {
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
struct Frames<'a> {
    options: &'a Options,
    invocation: &'a Invocation<'a>,
    /// The screen that the frames fill.
    screen: Screen,
    /// The window, as procps-ng finishes it after start-up.
    window: Window,
    /// The columns of the window.
    columns: Columns,
    /// The highest `%CPU`.
    cpu_maximum: f32,
    /// Where the task area starts.
    scroll: Scroll,
}

impl Frames<'_> {
    /// The frame of `sample`, as procps-ng's `frame_make` writes it in batch
    /// mode: the summary area, the task area, and an empty line.
    fn frame(&mut self, sample: &Sample) -> Vec<u8> {
        let invocation = self.invocation;
        let settings = print::Settings {
            caller: Caller::new(Uid::from(invocation.euid), Gid::from(invocation.egid)),
            charset: invocation.charset,
            modifiers: crate::ps::options::Modifiers::empty(),
            date_format: None,
            page_size: invocation.page_size,
            calendar: invocation.calendar,
            forest: None,
        };
        let names = Names::new(invocation.system);
        let mut context = Context::new(&sample.snapshot, &sample.snapshot, settings, names);
        let tasks = sample.tasks();
        let mut counts = Counts::default();

        for (task, _) in &tasks {
            counts.add(task.state_letter());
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
            memory: sample.memory,
            scale: self.options.summary_scale,
        };
        let (summary, summary_rows) = Summary::write(&facts, self.screen, &self.window);
        let settings = Settings {
            flags: self.window.flags,
            scale: self.options.task_scale,
            cpu_scale: sample.scale,
            cpu_maximum: self.cpu_maximum,
            memory_total: sample.memory.map(|(memory, _)| memory.total / 1024),
        };
        let area = TaskArea {
            window: &self.window,
            columns: &self.columns,
            user: self.options.user.as_ref(),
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
        let lines = self.screen.rows - summary_rows - 1;
        let task_area = area.write(rows, lines, &mut self.scroll, &mut context);

        [summary, task_area, b"\n\n".to_vec()].concat()
    }
}

/// Writes frames of `options` from `source` to `stdout`, as procps-ng's
/// batch mode does: after a first read, a frame for each refresh, until the
/// number of `-n` is reached.
///
/// # Errors
///
/// Returns an error if `source` cannot take a snapshot.
pub(crate) fn run(
    options: &Options,
    invocation: &Invocation<'_>,
    source: &impl ProcessSource,
    pause: &mut impl Pause,
    stdout: &mut impl Write,
) -> Result<(), SourceError> {
    let selection = Selection {
        tasks: options.tasks,
        pids: (!options.pids.is_empty())
            .then(|| options.pids.iter().map(|&pid| Pid::from(pid)).collect()),
    };
    let screen = screen(options.width, invocation.system);

    let first = source.snapshot(&priming_request(options))?;
    let processors = first
        .system
        .as_ref()
        .map_or(1, |system| system.processors.len());
    let window = finished(&options.window, processors);
    let columns = Columns::new(&window, screen.columns, processors);
    let request = request(options, &columns);
    let mut frames = Frames {
        options,
        invocation,
        screen,
        window,
        columns,
        cpu_maximum: cpu_maximum(options, processors),
        scroll: Scroll::default(),
    };
    let mut sampler = Sampler::default();
    let mut count = 0;

    sampler.prime(first, &selection, options.cpu_mode);
    pause.pause(PRIMING);

    loop {
        count += 1;

        let _refresh = tracing::debug_span!("refresh", frame = count).entered();
        let sample = sampler.sample(source.snapshot(&request)?, &selection, options.cpu_mode);

        // A failed write is reported when `top` closes its output, as
        // procps-ng's `close_stdout` reports it.
        let _ = stdout.write_all(&frames.frame(&sample));
        let _ = stdout.flush();

        if options
            .iterations
            .is_some_and(|iterations| count >= iterations)
        {
            return Ok(());
        }

        pause.pause(delay(options.delay));
    }
}

/// The wait between frames for `seconds`, as procps-ng converts its `float`
/// into a `struct timespec`.
fn delay(seconds: f32) -> Duration {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "procps-ng converts the non-negative float to whole seconds and nanoseconds"
    )]
    let (whole, nanoseconds) = {
        let whole = seconds as u64;
        #[expect(
            clippy::cast_precision_loss,
            reason = "procps-ng subtracts the int from the float"
        )]
        let fraction = seconds - whole as f32;

        (whole, (fraction * 1_000_000_000.0) as u32)
    };

    Duration::new(whole, nanoseconds)
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, collections::HashMap, time::Duration};

    use darwin_proc::CalendarTime;
    use pretty_assertions::assert_eq;
    use procps_core::{
        Charset, FieldGroup, FixtureSource, Process, ProcessSource, Snapshot, SnapshotRequest,
        SourceError,
    };
    use rstest::rstest;

    use super::{Invocation, Pause, cpu_maximum, delay, finished, request, run, screen};
    use crate::{
        ps::{
            print::tests::system,
            system::{WindowSize, testing::FakeSystem},
        },
        top::{
            fields::Field,
            options::{CpuMode, Mode, Options, Scale, Tasks, Width, Window, WindowFlags},
            sample::tests::{busy, snapshot, system as host, ticks},
            summary::Screen,
            window::Columns,
        },
    };

    /// A source that returns its snapshots in turn, and the last one again
    /// once the others are used, and records each request.
    struct Sequence(RefCell<Vec<Snapshot>>, RefCell<Vec<SnapshotRequest>>);

    impl Sequence {
        fn new(snapshots: Vec<Snapshot>) -> Self {
            Self(RefCell::new(snapshots), RefCell::new(Vec::new()))
        }
    }

    impl ProcessSource for Sequence {
        fn snapshot(&self, request: &SnapshotRequest) -> Result<Snapshot, SourceError> {
            self.1.borrow_mut().push(request.clone());

            let mut snapshots = self.0.borrow_mut();
            let next = if snapshots.len() > 1 {
                snapshots.remove(0)
            } else {
                snapshots[0].clone()
            };
            let mut source = FixtureSource::new(next.taken, next.uptime, next.processes);

            if let Some(system) = next.system {
                source = source.with_system(system);
            }

            source.snapshot(request)
        }
    }

    /// Records each pause.
    #[derive(Default)]
    struct Recorded(Vec<Duration>);

    impl Pause for Recorded {
        fn pause(&mut self, duration: Duration) {
            self.0.push(duration);
        }
    }

    #[test]
    fn batch_mode_writes_a_frame_for_each_iteration() -> Result<(), SourceError> {
        let source = Sequence::new(vec![
            snapshot(100.0, vec![busy(10, 50, 0, 0)], host(&[ticks(10, 10, 80)])),
            snapshot(100.2, vec![busy(10, 70, 0, 0)], host(&[ticks(12, 12, 96)])),
            snapshot(
                101.7,
                vec![busy(10, 100, 0, 0)],
                host(&[ticks(27, 27, 216)]),
            ),
        ]);
        let system = system();
        let invocation = Invocation {
            program: "top".as_ref(),
            euid: 501,
            egid: 20,
            charset: Charset::Utf8,
            page_size: 16_384,
            calendar: CalendarTime::utc,
            system: &system,
        };
        let options = Options {
            mode: Mode::Batch,
            iterations: Some(2),
            ..Options::default()
        };
        let mut pauses = Recorded::default();
        let mut output = Vec::new();

        run(&options, &invocation, &source, &mut pauses, &mut output)?;

        let frame = |time: &str, cpu: &str, time_used: &str| {
            format!(
                "top - {time} up 1 min,  1 user,  load average: 0.72, 0.96, 1.00\n\
                 Tasks: 1 total, 0 running, 1 sleep, 0 d-sleep, 0 stopped, 0 zombie\n\
                 %Cpu0  :  10.0/10.0   20[            ] \n\
                 GiB Mem : 62.5/16.0     [            ]   GiB Swap: 25.0/4.0      [            ] \n\
                 \n  PID USER      PR  NI    VIRT    RES  %CPU  %MEM     TIME+ S COMMAND\n   \
                 10 laney     20   0  400.0g  12.0m {cpu}   0.1   {time_used} S [busy]\n\n"
            )
        };

        assert_eq!(
            (String::from_utf8_lossy(&output).into_owned(), pauses.0),
            (
                // With one processor, procps-ng limits `%CPU` to 99.9.
                frame("22:15:00", " 99.9", "0:00.70") + &frame("22:15:01", " 20.0", "0:01.00"),
                vec![Duration::from_millis(200), Duration::from_secs_f32(1.5)]
            )
        );

        Ok(())
    }

    /// The frames of `options` for the processes of `processes`, which each
    /// use 30 ticks between the two reads, on two processors.
    fn frames(
        options: &Options,
        processes: impl Fn(u64) -> Vec<Process>,
    ) -> Result<String, SourceError> {
        let source = Sequence::new(vec![
            snapshot(
                100.0,
                processes(50),
                host(&[ticks(10, 10, 80), ticks(0, 0, 100)]),
            ),
            snapshot(
                101.0,
                processes(80),
                host(&[ticks(40, 20, 140), ticks(10, 0, 190)]),
            ),
        ]);
        let system = system();
        let invocation = Invocation {
            program: "top".as_ref(),
            euid: 501,
            egid: 20,
            charset: Charset::Utf8,
            page_size: 16_384,
            calendar: CalendarTime::utc,
            system: &system,
        };
        let mut output = Vec::new();

        run(
            options,
            &invocation,
            &source,
            &mut Recorded::default(),
            &mut output,
        )?;

        Ok(String::from_utf8_lossy(&output).into_owned())
    }

    /// The options of `top -b -n 1`.
    fn once() -> Options {
        Options {
            mode: Mode::Batch,
            iterations: Some(1),
            ..Options::default()
        }
    }

    /// Records what was written before each flush.
    #[derive(Default)]
    struct Flushes {
        written: Vec<u8>,
        flushed: Vec<usize>,
    }

    impl std::io::Write for Flushes {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.written.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.flushed.push(self.written.len());
            Ok(())
        }
    }

    #[test]
    fn each_frame_is_flushed() -> Result<(), SourceError> {
        let source = Sequence::new(vec![snapshot(
            100.0,
            vec![busy(10, 50, 0, 0)],
            host(&[ticks(10, 10, 80)]),
        )]);
        let system = system();
        let invocation = Invocation {
            program: "top".as_ref(),
            euid: 501,
            egid: 20,
            charset: Charset::Utf8,
            page_size: 16_384,
            calendar: CalendarTime::utc,
            system: &system,
        };
        let options = Options {
            iterations: Some(2),
            ..once()
        };
        let mut output = Flushes::default();

        run(
            &options,
            &invocation,
            &source,
            &mut Recorded::default(),
            &mut output,
        )?;

        let frame = output.written.len() / 2;

        assert_eq!(output.flushed, vec![frame, 2 * frame]);

        Ok(())
    }

    #[test]
    fn one_line_for_every_processor_puts_each_summary_line_on_its_own() -> Result<(), SourceError> {
        let mut options = once();
        options.window.flags.toggle(WindowFlags::VIEW_CPUSUM);

        assert_eq!(
            frames(&options, |ticks| vec![busy(10, ticks, 0, 0)])?,
            "top - 22:15:01 up 1 min,  1 user,  load average: 0.72, 0.96, 1.00\n\
             Tasks: 1 total, 0 running, 1 sleep, 0 d-sleep, 0 stopped, 0 zombie\n\
             %Cpu(s):  20.0/5.0    25[                                                     ] \n\
             GiB Mem : 62.5/16.0     [                                                     ] \n\
             GiB Swap: 25.0/4.0      [                                                     ] \n\
             \n  PID USER      PR  NI    VIRT    RES  %CPU  %MEM     TIME+ S COMMAND\n   \
             10 laney     20   0  400.0g  12.0m  30.0   0.1   0:00.80 S [busy]\n\n"
        );

        Ok(())
    }

    #[test]
    fn the_scales_of_e_and_cap_e_change_the_memory_units() -> Result<(), SourceError> {
        let options = Options {
            summary_scale: Scale::Mebibytes,
            task_scale: Scale::Kibibytes,
            ..once()
        };
        let resident = |pid: i32, ticks: u64, size: u64| {
            let mut process = busy(pid, ticks, 0, 0);

            if let Some(procps_core::Field::Available(task)) =
                process.usage.as_mut().map(|usage| &mut usage.task)
            {
                task.resident_size = size;
            }

            process
        };

        // `%MEM` divides by the installed memory in KiB, so a quarter of it
        // is 25.0, where a divisor of 1000 would give 24.4.
        assert_eq!(
            frames(&options, |ticks| vec![
                resident(10, ticks, 100 << 20),
                resident(20, ticks, 4 << 30),
            ])?,
            "top - 22:15:01 up 1 min,  1 user,  load average: 0.72, 0.96, 1.00\n\
             Tasks: 2 total, 0 running, 2 sleep, 0 d-sleep, 0 stopped, 0 zombie\n\
             %Cpu0  :  30.0/10.0   40[            ]   %Cpu1  :  10.0/0.0    10[            ] \n\
             MiB Mem : 62.5/16384.0  [            ]   MiB Swap: 25.0/4096.0   [            ] \n\
             \n  PID USER      PR  NI    VIRT    RES  %CPU  %MEM     TIME+ S COMMAND\n   \
             10 laney     20   0  400.0g 102400  30.0   0.6   0:00.80 S [busy]\n   \
             20 laney     20   0  400.0g   4.0g  30.0  25.0   0:00.80 S [busy]\n\n"
        );

        Ok(())
    }

    #[rstest]
    #[case::swap(Field::Swap, vec![FieldGroup::Threads, FieldGroup::TaskMemory])]
    #[case::anonymous(Field::ResidentAnonymous, vec![FieldGroup::Threads, FieldGroup::TaskMemory])]
    #[case::file_backed(Field::ResidentFile, vec![FieldGroup::Threads, FieldGroup::TaskMemory])]
    #[case::used(
        Field::Used,
        vec![FieldGroup::Usage, FieldGroup::Threads, FieldGroup::TaskMemory]
    )]
    fn the_memory_kinds_are_read_only_for_their_fields(
        #[case] field: Field,
        #[case] expected: Vec<FieldGroup>,
    ) {
        let mut options = Options::default();
        options.window.flags.remove(WindowFlags::SHOW_CMDLIN);
        options.window.fields = vec![(Field::Pid, true), (field, true)];
        options.window.sort = Field::Pid;
        let request = request(&options, &Columns::new(&options.window, 80, 1));

        assert_eq!(
            FieldGroup::ALL
                .into_iter()
                .filter(|&group| request.wants(group))
                .collect::<Vec<_>>(),
            expected
        );
    }

    #[rstest]
    #[case::processes(Tasks::Processes, vec![FieldGroup::Usage])]
    #[case::threads(Tasks::Threads, vec![FieldGroup::Usage, FieldGroup::Threads])]
    fn the_first_read_has_only_what_the_deltas_need(
        #[case] tasks: Tasks,
        #[case] first: Vec<FieldGroup>,
    ) -> Result<(), SourceError> {
        let source = Sequence::new(vec![snapshot(
            100.0,
            vec![busy(10, 50, 0, 0)],
            host(&[ticks(10, 10, 80)]),
        )]);
        let system = system();
        let invocation = Invocation {
            program: "top".as_ref(),
            euid: 501,
            egid: 20,
            charset: Charset::Utf8,
            page_size: 16_384,
            calendar: CalendarTime::utc,
            system: &system,
        };
        let mut options = Options {
            mode: Mode::Batch,
            iterations: Some(1),
            tasks,
            pids: vec![10],
            ..Options::default()
        };
        options.window.sort = Field::Code;
        options.window.flags.remove(WindowFlags::SHOW_FOREST);

        run(
            &options,
            &invocation,
            &source,
            &mut Recorded::default(),
            &mut Vec::new(),
        )?;

        let groups = |request: &SnapshotRequest| -> (Vec<FieldGroup>, bool, Option<usize>) {
            (
                FieldGroup::ALL
                    .into_iter()
                    .filter(|&group| request.wants(group))
                    .collect(),
                request.wants_system(),
                request.selected().map(Iterator::count),
            )
        };

        assert_eq!(
            source.1.borrow().iter().map(groups).collect::<Vec<_>>(),
            vec![
                (first, true, Some(1)),
                (
                    vec![
                        FieldGroup::Arguments,
                        FieldGroup::Usage,
                        FieldGroup::Threads,
                        FieldGroup::Regions
                    ],
                    true,
                    Some(1)
                ),
            ]
        );

        Ok(())
    }

    #[rstest]
    #[case::terminal(Width::Terminal, Some((120, 30)), &[], (120, i64::from(i32::MAX)))]
    #[case::pipe(Width::Terminal, None, &[], (80, i64::from(i32::MAX)))]
    #[case::wide_terminal(Width::Terminal, Some((600, 30)), &[], (512, i64::from(i32::MAX)))]
    #[case::terminal_before_columns(
        Width::Terminal,
        Some((120, 30)),
        &[("COLUMNS", "100")],
        (120, i64::from(i32::MAX))
    )]
    #[case::pipe_with_columns(
        Width::Terminal,
        None,
        &[("COLUMNS", "100"), ("LINES", "5")],
        (100, i64::from(i32::MAX))
    )]
    #[case::pipe_with_wide_columns(Width::Terminal, None, &[("COLUMNS", "600")], (512, i64::from(i32::MAX)))]
    #[case::pipe_with_narrow_columns(Width::Terminal, None, &[("COLUMNS", "2")], (3, i64::from(i32::MAX)))]
    #[case::pipe_with_no_columns(Width::Terminal, None, &[("COLUMNS", "0")], (80, i64::from(i32::MAX)))]
    #[case::pipe_with_invalid_columns(Width::Terminal, None, &[("COLUMNS", "8O")], (80, i64::from(i32::MAX)))]
    #[case::terminal_without_rows(Width::Terminal, Some((100, 0)), &[], (100, i64::from(i32::MAX)))]
    #[case::terminal_without_rows_and_columns(
        Width::Terminal,
        Some((100, 0)),
        &[("COLUMNS", "60")],
        (60, i64::from(i32::MAX))
    )]
    #[case::terminal_without_columns(Width::Terminal, Some((0, 30)), &[], (80, i64::from(i32::MAX)))]
    #[case::terminal_without_columns_and_columns(
        Width::Terminal,
        Some((0, 30)),
        &[("COLUMNS", "60")],
        (60, i64::from(i32::MAX))
    )]
    #[case::columns(Width::Columns(40), Some((120, 30)), &[], (40, i64::from(i32::MAX)))]
    #[case::environment(
        Width::Environment,
        None,
        &[("COLUMNS", "0x64"), ("LINES", "2")],
        (100, 3)
    )]
    #[case::environment_unset(Width::Environment, None, &[], (512, i64::from(i32::MAX)))]
    #[case::environment_zero(Width::Environment, None, &[("COLUMNS", "0")], (512, i64::from(i32::MAX)))]
    #[case::environment_narrow(Width::Environment, None, &[("COLUMNS", "2")], (3, i64::from(i32::MAX)))]
    #[case::environment_invalid(
        Width::Environment,
        None,
        &[("COLUMNS", "wide"), ("LINES", "")],
        (512, i64::from(i32::MAX))
    )]
    fn the_screen_follows_procps_ng_s_batch_rules(
        #[case] width: Width,
        #[case] terminal: Option<(u16, u16)>,
        #[case] variables: &[(&'static str, &'static str)],
        #[case] expected: (usize, i64),
    ) {
        let system = FakeSystem {
            variables: variables.iter().copied().collect::<HashMap<_, _>>(),
            window: terminal.map(|(columns, rows)| WindowSize { columns, rows }),
            ..FakeSystem::default()
        };

        assert_eq!(
            screen(width, &system),
            Screen {
                columns: expected.0,
                rows: expected.1,
            }
        );
    }

    #[test]
    fn the_request_has_only_the_groups_that_the_fields_need() {
        let mut options = Options {
            pids: vec![10, 20],
            ..Options::default()
        };
        let default = request(&options, &Columns::new(&options.window, 80, 1));
        options.window.flags.remove(WindowFlags::SHOW_CMDLIN);
        options.window.fields = vec![(Field::Pid, true), (Field::Code, true), (Field::Used, true)];
        options.window.sort = Field::OpenFiles;
        let changed = request(&options, &Columns::new(&options.window, 80, 1));
        let groups = |request: &SnapshotRequest| -> Vec<FieldGroup> {
            FieldGroup::ALL
                .into_iter()
                .filter(|&group| request.wants(group))
                .collect()
        };

        assert_eq!(
            (
                groups(&default),
                groups(&changed),
                default.wants_system(),
                default.selected().map(Iterator::count)
            ),
            (
                vec![
                    FieldGroup::Arguments,
                    FieldGroup::Usage,
                    FieldGroup::Threads
                ],
                vec![
                    FieldGroup::Usage,
                    FieldGroup::Threads,
                    FieldGroup::Regions,
                    FieldGroup::FileDescriptors,
                    FieldGroup::TaskMemory,
                ],
                true,
                Some(2)
            )
        );
    }

    #[rstest]
    #[case::fewer_processors_than_combined(2, 2, WindowFlags::DEFAULT, (0, 1))]
    #[case::more_processors_than_combined(2, 3, WindowFlags::DEFAULT, (2, 1))]
    #[case::every_processor_together(
        0,
        3,
        WindowFlags::DEFAULT | WindowFlags::VIEW_CPUSUM,
        (0, 0)
    )]
    #[case::nodes(0, 3, WindowFlags::DEFAULT | WindowFlags::VIEW_CPUNOD, (0, 0))]
    fn a_window_is_finished_for_the_processors(
        #[case] combine_cpus: usize,
        #[case] processors: usize,
        #[case] flags: WindowFlags,
        #[case] expected: (usize, usize),
    ) {
        let window = Window {
            combine_cpus,
            flags: flags | WindowFlags::VIEW_SCROLL,
            ..Window::default()
        };
        let finished = finished(&window, processors);

        assert_eq!(
            finished,
            Window {
                combine_cpus: expected.0,
                double_up: expected.1,
                flags,
                ..window
            }
        );
    }

    #[rstest]
    #[case::one_processor(CpuMode::Irix, Tasks::Processes, 1, 99.9)]
    #[case::irix(CpuMode::Irix, Tasks::Processes, 8, 800.0)]
    #[case::ten(CpuMode::Irix, Tasks::Processes, 10, 999.9)]
    #[case::many(CpuMode::Irix, Tasks::Processes, 64, 6_400.0)]
    #[case::threads(CpuMode::Irix, Tasks::Threads, 8, 99.9)]
    #[case::solaris(CpuMode::Solaris, Tasks::Processes, 8, 99.9)]
    fn cpu_use_is_limited_by_the_mode(
        #[case] cpu_mode: CpuMode,
        #[case] tasks: Tasks,
        #[case] processors: usize,
        #[case] expected: f32,
    ) {
        let options = Options {
            tasks,
            cpu_mode,
            ..Options::default()
        };

        assert_eq!(
            cpu_maximum(&options, processors).to_bits(),
            expected.to_bits()
        );
    }

    #[test]
    fn the_delay_is_split_into_seconds_and_nanoseconds() {
        assert_eq!(
            (delay(1.5), delay(0.0), delay(2.25)),
            (
                Duration::new(1, 500_000_000),
                Duration::ZERO,
                Duration::new(2, 250_000_000)
            )
        );
    }
}
