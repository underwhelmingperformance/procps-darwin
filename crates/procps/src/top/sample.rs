// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
// SPDX-FileCopyrightText: 2015-2024 Craig Small <csmall@dropbear.xyz>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.7 src/top/top.c (`tasks_refresh`,
// `cpus_refresh` and `memory_refresh`), and from the parts of library/pids.c
// and library/stat.c that keep the history for their deltas.

use std::{collections::HashMap, time::UNIX_EPOCH};

use darwin_proc::{Pid, ProcessorTicks};
use procps_core::{LinuxCpu, LinuxMemory, LinuxSwap, LinuxTask, Process, Snapshot};

use crate::{
    ps::print::{cpu_ticks, major_faults, minor_faults},
    top::options::{CpuMode, Tasks},
};

/// Linux's clock ticks per second (`Hertz`), as a `float`.
const HERTZ: f32 = 100.0;

/// The seconds between two updates of the memory figures that the frames
/// show. procps-ng reads `/proc/meminfo` only this often.
const MEMORY_INTERVAL: i64 = 3;

/// A task's key in the history: whether it is a thread, and its ID. procps-ng
/// keys the history by Linux's task ID, which is a pid for a process and for
/// each of its threads. Darwin's thread IDs and pids are separate numbers.
type Key = (bool, u64);

/// What a task had used at the previous refresh (`HST_t`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct History {
    /// The CPU time, in clock ticks.
    ticks: u64,
    /// The major and minor page faults.
    faults: (Option<u64>, Option<u64>),
}

/// What a task used between the previous refresh and this one.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Delta {
    /// The CPU time, in clock ticks (`TICS_ALL_DELTA`), or `None` if the
    /// source could not read it. For a task that the previous refresh did not
    /// see, procps-ng counts all its ticks, and so does this.
    pub(crate) ticks: Option<u32>,
    /// The major page faults (`FLT_MAJ_DELTA`), which are 0 for a task that
    /// the previous refresh did not see.
    pub(crate) major_faults: Option<i32>,
    /// The minor page faults (`FLT_MIN_DELTA`).
    pub(crate) minor_faults: Option<i32>,
}

/// The processor time between two refreshes, in Linux's states.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Processors {
    /// Every processor together, as the first line of `/proc/stat` counts
    /// them.
    pub(crate) summary: LinuxCpu,
    /// Each processor, in the order of the processor numbers.
    pub(crate) each: Vec<LinuxCpu>,
}

/// What `top` read at one refresh.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Sample {
    /// The snapshot of the processes and the system.
    pub(crate) snapshot: Snapshot,
    /// The deltas of the tasks, in the order of [`Sample::tasks`].
    pub(crate) deltas: Vec<Delta>,
    /// The factor that turns a task's ticks into `%CPU` (`Frame_etscale`).
    pub(crate) scale: f32,
    /// The processor time since the previous refresh, or `None` without the
    /// system statistics.
    pub(crate) processors: Option<Processors>,
    /// The memory figures that the frame shows, which change only every
    /// three seconds.
    pub(crate) memory: Option<(LinuxMemory, LinuxSwap)>,
    selection: Selection,
}

/// Which tasks a sample has, and in which order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Selection {
    /// Whether each process or each thread is a task.
    pub(crate) tasks: Tasks,
    /// The processes that `-p` selects, in its order, or `None` for every
    /// process.
    pub(crate) pids: Option<Vec<Pid>>,
}

impl Selection {
    /// The processes of `snapshot` that the selection has, in the order in
    /// which procps-ng reads them: the order of `-p`, or ascending order of
    /// pid. Linux does not show its idle tasks, which have pid 0, in
    /// `/proc`, so procps-ng never shows a process with pid 0, such as
    /// Darwin's `kernel_task`.
    fn processes<'a>(&self, snapshot: &'a Snapshot) -> Vec<&'a Process> {
        let processes = &snapshot.processes;
        let find = |pid: &Pid| {
            processes
                .binary_search_by_key(pid, |process| process.info.pid)
                .ok()
                .map(|index| &processes[index])
        };

        let selected: Vec<&Process> = match &self.pids {
            Some(pids) => pids.iter().filter_map(find).collect(),
            None => processes.iter().collect(),
        };

        selected
            .into_iter()
            .filter(|process| process.info.pid.as_raw() != 0)
            .collect()
    }

    /// The tasks of `snapshot`, in the order in which procps-ng reads them:
    /// each process, or each of its threads.
    pub(crate) fn tasks<'a>(&self, snapshot: &'a Snapshot) -> Vec<LinuxTask<'a>> {
        self.processes(snapshot)
            .into_iter()
            .flat_map(|process| {
                if self.tasks == Tasks::Threads {
                    process.linux_tasks()
                } else {
                    vec![process.linux_task()]
                }
            })
            .collect()
    }
}

/// The history key of `task`.
fn key(task: &LinuxTask<'_>) -> Key {
    (task.thread().is_some(), task.id())
}

/// The major and minor page faults of `task`. Darwin counts faults only for
/// the whole process, so a thread has none.
fn task_faults(task: &LinuxTask<'_>) -> (Option<u64>, Option<u64>) {
    (major_faults(task), minor_faults(task))
}

/// The difference between two counts of faults, as procps-ng stores the
/// difference of two `unsigned long`s in an `int`.
#[expect(
    clippy::cast_possible_truncation,
    reason = "procps-ng stores the unsigned difference in an int"
)]
const fn fault_delta(now: u64, before: u64) -> i32 {
    now.wrapping_sub(before) as i32
}

/// Reads the processes, the processors and the memory at each refresh, and
/// keeps what the deltas of the next refresh need.
#[derive(Clone, Debug, Default)]
pub(crate) struct Sampler {
    /// Each task at the previous refresh.
    history: HashMap<Key, History>,
    /// The time since boot at the previous refresh (`uptime_sav`).
    uptime: Option<f64>,
    /// Each processor's ticks at the previous refresh.
    processors: Option<Vec<ProcessorTicks>>,
    /// The memory figures that the frames show.
    memory: Option<(LinuxMemory, LinuxSwap)>,
    /// When the memory figures were updated, in seconds since the Unix epoch
    /// (`sav_secs`).
    memory_read: i64,
}

impl Sampler {
    /// Reads the tasks and the processors of `snapshot`, so that the first
    /// sample has deltas, as procps-ng's first reads do before its first
    /// frame. The figures that the frames show for the memory stay unset
    /// until the first sample, as procps-ng's `memory_refresh` first fills
    /// them for its first frame.
    pub(crate) fn prime(&mut self, snapshot: Snapshot, selection: &Selection, mode: CpuMode) {
        let _ = self.read(snapshot, selection, mode, false);
    }

    /// Computes the deltas of the tasks in `snapshot` that `selection`
    /// selects, and the factor that turns their ticks into `%CPU` for
    /// `mode`.
    pub(crate) fn sample(
        &mut self,
        snapshot: Snapshot,
        selection: &Selection,
        mode: CpuMode,
    ) -> Sample {
        self.read(snapshot, selection, mode, true)
    }

    /// [`Sampler::sample`], which updates the memory figures only if
    /// `memory` is set. Every snapshot with system statistics contains the
    /// memory figures, and the sampler keeps those of the snapshot that
    /// updates them.
    fn read(
        &mut self,
        snapshot: Snapshot,
        selection: &Selection,
        mode: CpuMode,
        memory: bool,
    ) -> Sample {
        let uptime = snapshot.uptime.as_secs_f64();

        #[expect(
            clippy::cast_possible_truncation,
            reason = "procps-ng stores the elapsed seconds in a float"
        )]
        let mut elapsed = (uptime - self.uptime.unwrap_or(0.0)) as f32;

        if elapsed < 0.01 {
            elapsed = 0.005;
        }

        self.uptime = Some(uptime);

        let previous_processors = self.processors.as_ref().map_or(0, Vec::len);
        let processors = snapshot.system.as_ref().map(|system| &system.processors);
        let count = if previous_processors > 0 {
            previous_processors
        } else {
            processors.map_or(1, Vec::len)
        };

        #[expect(
            clippy::cast_precision_loss,
            reason = "procps-ng converts the number of processors to a float"
        )]
        let divisor = match mode {
            CpuMode::Irix => 1.0,
            CpuMode::Solaris => count as f32,
        };
        let scale = 100.0 / (HERTZ * elapsed * divisor);

        let mut history = HashMap::new();
        let deltas = selection
            .tasks(&snapshot)
            .iter()
            .map(|task| {
                let previous = self.history.get(&key(task));
                let ticks = cpu_ticks(task);
                let faults = task_faults(task);

                if let Some(ticks) = ticks {
                    history.insert(key(task), History { ticks, faults });
                }

                let delta = |now: Option<u64>, before: Option<Option<u64>>| match (now, before) {
                    (Some(now), Some(Some(before))) => Some(fault_delta(now, before)),
                    (Some(_), _) => Some(0),
                    (None, _) => None,
                };

                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "procps-ng stores the ticks in an unsigned int"
                )]
                let tick_delta = ticks.map(|ticks| {
                    previous.map_or(ticks, |previous| ticks.wrapping_sub(previous.ticks)) as u32
                });

                Delta {
                    ticks: tick_delta,
                    major_faults: delta(faults.0, previous.map(|previous| previous.faults.0)),
                    minor_faults: delta(faults.1, previous.map(|previous| previous.faults.1)),
                }
            })
            .collect();

        self.history = history;

        let processors = processors.map(|now| {
            let before = self.processors.as_deref().unwrap_or(now);
            let each: Vec<LinuxCpu> = now
                .iter()
                .enumerate()
                .map(|(index, now)| LinuxCpu::between(before.get(index).unwrap_or(now), now))
                .collect();

            self.processors = Some(now.clone());

            Processors {
                summary: each.iter().copied().sum(),
                each,
            }
        });

        let now = snapshot
            .taken
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| {
                i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
            });

        if let Some(system) = &snapshot.system
            && memory
            && now - self.memory_read >= MEMORY_INTERVAL
        {
            self.memory = Some((
                LinuxMemory::from(&system.memory),
                LinuxSwap::from(&system.swap),
            ));
            self.memory_read = now;
        }

        Sample {
            snapshot,
            deltas,
            scale,
            processors,
            memory: self.memory,
            selection: selection.clone(),
        }
    }
}

impl Sample {
    /// The tasks, in the order in which procps-ng reads them, with their
    /// deltas.
    pub(crate) fn tasks(&self) -> Vec<(LinuxTask<'_>, Delta)> {
        self.selection
            .tasks(&self.snapshot)
            .into_iter()
            .zip(self.deltas.iter().copied())
            .collect()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::{Duration, SystemTime};

    use darwin_proc::{
        LoadAverage, Memory, Pid, ProcessorTicks, ResourceUsage, RunState, Swap, TaskInfo,
        TaskMemory, TaskTotals,
    };
    use pretty_assertions::assert_eq;
    use procps_core::{
        Field, LinuxCpu, Process, Snapshot, System, Usage,
        testing::{process, thread},
    };

    use super::{Delta, Processors, Sampler, Selection};
    use crate::top::options::{CpuMode, Tasks};

    /// The time of boot in the fixtures.
    pub(crate) const BOOT: u64 = 1_700_000_000;

    /// The installed memory in the fixtures: 16 GiB.
    pub(crate) const MEMORY: u64 = 16 << 30;

    /// A process with `pid` that has used `ticks` clock ticks and has had
    /// `faults` page faults, of which `pageins` read from disk. It has
    /// 12 MiB resident, of which 8 MiB are anonymous, including 2 MiB of
    /// reusable pages, and 4 MiB file-backed, and 2 MiB compressed.
    pub(crate) fn busy(pid: i32, ticks: u64, faults: u32, pageins: u32) -> Process {
        let mut process = process(pid, "busy");
        let time = Duration::from_millis(ticks * 10);

        process.usage = Some(Usage {
            task: Field::Available(TaskInfo {
                virtual_size: 400 << 30,
                resident_size: 12 << 20,
                user_time: time,
                system_time: Duration::ZERO,
                policy: darwin_proc::SchedulingPolicy::Timeshare,
                faults,
                pageins,
                copy_on_write_faults: 0,
                messages_sent: 0,
                messages_received: 0,
                mach_system_calls: 0,
                unix_system_calls: 0,
                context_switches: 0,
                threads: 1,
                running_threads: 0,
                priority: 31,
            }),
            resources: Field::Available(ResourceUsage {
                user_time: time,
                system_time: Duration::ZERO,
                runnable_time: time,
                idle_wakeups: 0,
                interrupt_wakeups: 0,
                pageins: u64::from(pageins),
                wired_size: 0,
                resident_size: 12 << 20,
                physical_footprint: 8 << 20,
                peak_physical_footprint: 9 << 20,
                children_user_time: Duration::ZERO,
                children_system_time: Duration::ZERO,
                children_pageins: 0,
            }),
            counters: Field::Denied,
        });
        process.task_memory = Some(Field::Available(TaskMemory {
            internal: 6 << 20,
            external: 4 << 20,
            reusable: 2 << 20,
            compressed: 2 << 20,
        }));
        process.threads = Some(Field::Available(vec![thread(7, b"", RunState::Waiting)]));

        process
    }

    /// The system statistics, with `ticks` for each processor.
    pub(crate) fn system(ticks: &[ProcessorTicks]) -> System {
        System {
            boot_time: SystemTime::UNIX_EPOCH + Duration::from_secs(BOOT),
            load_average: LoadAverage {
                one_minute: 0.72,
                five_minutes: 0.96,
                fifteen_minutes: 1.0,
            },
            memory: Memory {
                total: MEMORY,
                free: 2 << 30,
                active: 0,
                inactive: 0,
                speculative: 0,
                throttled: 0,
                wired: 0,
                purgeable: 1 << 30,
                file_backed: 3 << 30,
                anonymous: 0,
                compressor: 0,
                compressed: 0,
            },
            swap: Swap {
                total: 4 << 30,
                used: 1 << 30,
                available: 3 << 30,
                encrypted: true,
            },
            processors: ticks.to_vec(),
            tasks: TaskTotals {
                tasks: 2,
                threads: 2,
            },
            users: 1,
        }
    }

    /// Ticks of one processor.
    pub(crate) const fn ticks(user: u32, system: u32, idle: u32) -> ProcessorTicks {
        ProcessorTicks {
            user,
            system,
            idle,
            nice: 0,
        }
    }

    /// A snapshot at `seconds` after boot.
    pub(crate) fn snapshot(seconds: f64, processes: Vec<Process>, system: System) -> Snapshot {
        let uptime = Duration::from_secs_f64(seconds);

        Snapshot {
            taken: SystemTime::UNIX_EPOCH + Duration::from_secs(BOOT) + uptime,
            uptime,
            processes,
            system: Some(system),
        }
    }

    const ALL: Selection = Selection {
        tasks: Tasks::Processes,
        pids: None,
    };

    #[test]
    fn deltas_count_from_the_previous_refresh() {
        let mut sampler = Sampler::default();
        let first = snapshot(
            100.0,
            vec![busy(10, 50, 100, 10)],
            system(&[ticks(10, 10, 80)]),
        );
        let second = snapshot(
            101.5,
            vec![busy(10, 80, 130, 12), busy(20, 5, 3, 1)],
            system(&[ticks(40, 25, 185)]),
        );

        sampler.prime(first, &ALL, CpuMode::Irix);
        let sample = sampler.sample(second, &ALL, CpuMode::Irix);

        assert_eq!(
            (sample.deltas, sample.scale, sample.processors),
            (
                vec![
                    Delta {
                        ticks: Some(30),
                        major_faults: Some(2),
                        minor_faults: Some(28),
                    },
                    // A task that the previous refresh did not see counts all
                    // its ticks, and none of its faults.
                    Delta {
                        ticks: Some(5),
                        major_faults: Some(0),
                        minor_faults: Some(0),
                    },
                ],
                100.0 / (100.0 * 1.5),
                Some(Processors {
                    summary: LinuxCpu {
                        user: 30,
                        system: 15,
                        idle: 105,
                        ..LinuxCpu::default()
                    },
                    each: vec![LinuxCpu {
                        user: 30,
                        system: 15,
                        idle: 105,
                        ..LinuxCpu::default()
                    }],
                }),
            )
        );
    }

    #[test]
    fn solaris_mode_divides_by_the_processors() {
        let mut sampler = Sampler::default();
        let processors = [ticks(0, 0, 0), ticks(0, 0, 0)];

        sampler.prime(
            snapshot(10.0, Vec::new(), system(&processors)),
            &ALL,
            CpuMode::Solaris,
        );
        let sample = sampler.sample(
            snapshot(12.0, Vec::new(), system(&processors)),
            &ALL,
            CpuMode::Solaris,
        );

        assert_eq!(
            sample.scale.to_bits(),
            (100.0_f32 / (100.0 * 2.0 * 2.0)).to_bits()
        );
    }

    #[test]
    fn solaris_mode_divides_by_the_processors_of_the_previous_refresh() {
        let mut sampler = Sampler::default();

        sampler.prime(
            snapshot(10.0, Vec::new(), system(&[ticks(0, 0, 0); 2])),
            &ALL,
            CpuMode::Solaris,
        );
        let sample = sampler.sample(
            snapshot(12.0, Vec::new(), system(&[ticks(0, 0, 0); 4])),
            &ALL,
            CpuMode::Solaris,
        );

        assert_eq!(
            sample.scale.to_bits(),
            (100.0_f32 / (100.0 * 2.0 * 2.0)).to_bits()
        );
    }

    #[test]
    fn a_short_interval_counts_as_five_milliseconds() {
        let mut sampler = Sampler::default();
        let processors = [ticks(0, 0, 0)];

        sampler.prime(
            snapshot(10.0, Vec::new(), system(&processors)),
            &ALL,
            CpuMode::Irix,
        );
        let sample = sampler.sample(
            snapshot(10.001, Vec::new(), system(&processors)),
            &ALL,
            CpuMode::Irix,
        );

        assert_eq!(
            sample.scale.to_bits(),
            (100.0_f32 / (100.0 * 0.005)).to_bits()
        );
    }

    #[test]
    fn memory_is_read_again_after_three_seconds() {
        let mut sampler = Sampler::default();
        let mut later = system(&[ticks(0, 0, 0)]);
        later.memory.free = 4 << 30;
        let free = |sampler: &mut Sampler, seconds, system| {
            sampler
                .sample(snapshot(seconds, Vec::new(), system), &ALL, CpuMode::Irix)
                .memory
                .map(|(memory, _)| memory.free)
        };

        sampler.prime(
            snapshot(9.0, Vec::new(), later.clone()),
            &ALL,
            CpuMode::Irix,
        );
        let first = free(&mut sampler, 10.0, system(&[ticks(0, 0, 0)]));
        let unchanged = free(&mut sampler, 12.0, later.clone());
        let read_again = free(&mut sampler, 13.0, later);

        assert_eq!(
            (first, unchanged, read_again),
            (Some(2 << 30), Some(2 << 30), Some(4 << 30))
        );
    }

    #[test]
    fn threads_and_selected_processes_are_tasks_in_procps_ng_s_order() {
        let mut threaded = busy(30, 0, 0, 0);
        let mut first = thread(9, b"", RunState::Running);
        first.user_time = Duration::from_millis(70);
        threaded.threads = Some(Field::Available(vec![
            thread(11, b"io", RunState::Waiting),
            first,
        ]));
        let snapshot = snapshot(
            1.0,
            vec![
                busy(0, 0, 0, 0),
                busy(10, 0, 0, 0),
                busy(20, 0, 0, 0),
                threaded,
            ],
            system(&[]),
        );
        let ids = |selection: &Selection| -> Vec<(u64, bool)> {
            selection
                .tasks(&snapshot)
                .iter()
                .map(|task| (task.id(), task.thread().is_some()))
                .collect()
        };

        assert_eq!(
            (
                ids(&Selection {
                    tasks: Tasks::Processes,
                    pids: Some(vec![Pid::from(20), Pid::from(0), Pid::from(10)]),
                }),
                ids(&Selection {
                    tasks: Tasks::Threads,
                    pids: Some(vec![Pid::from(30)]),
                }),
            ),
            (vec![(20, false), (10, false)], vec![(9, true), (11, true)])
        );
    }
}
