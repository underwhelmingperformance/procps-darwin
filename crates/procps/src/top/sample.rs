// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
// SPDX-FileCopyrightText: 2015-2024 Craig Small <csmall@dropbear.xyz>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.7 src/top/top.c (`tasks_refresh` and
// `cpus_refresh`), and from the parts of library/pids.c and library/stat.c
// that keep the history for their deltas. `memory_refresh` follows
// procps-ng v4.0.8 src/top/top.c.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use darwin_proc::{Pid, ProcessorTicks};
use procps_core::{
    LinuxCpu, LinuxMemory, LinuxSwap, LinuxTask, Process, ProcessIdentity, Snapshot,
};

use crate::{
    top::options::{CpuMode, Tasks},
    values::{cpu_ticks, major_faults, minor_faults},
};

/// Linux's clock ticks per second (`Hertz`), as a `float`.
const HERTZ: f32 = 100.0;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct ThreadId(u64);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum TaskKey {
    Process(ProcessIdentity),
    Thread {
        owner: ProcessIdentity,
        tid: ThreadId,
    },
}

impl TaskKey {
    fn of(task: &LinuxTask<'_>) -> Self {
        let owner = ProcessIdentity::from(&task.process().info);
        match task.thread() {
            Some(thread) => Self::Thread {
                owner,
                tid: ThreadId(thread.id),
            },
            None => Self::Process(owner),
        }
    }
}

/// The independent counters at one refresh (`HST_t`). A default observation
/// records that the task is known but has no usable baseline.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Observation {
    ticks: Option<u64>,
    major_faults: Option<u64>,
    minor_faults: Option<u64>,
}

impl Observation {
    fn read(task: &LinuxTask<'_>) -> Self {
        Self {
            ticks: cpu_ticks(task),
            major_faults: major_faults(task),
            minor_faults: minor_faults(task),
        }
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "procps-ng stores deltas in unsigned int and int"
    )]
    fn delta(self, before: Option<Self>) -> Delta {
        let Some(before) = before else {
            // A genuinely new task contributes all its ticks but no faults.
            return Delta {
                ticks: self.ticks.map(|ticks| ticks as u32),
                major_faults: self.major_faults.map(|_| 0),
                minor_faults: self.minor_faults.map(|_| 0),
            };
        };
        let faults = |now: Option<u64>, previous| {
            now.zip(previous)
                .map(|(now, previous)| now.wrapping_sub(previous) as i32)
        };
        Delta {
            ticks: self
                .ticks
                .zip(before.ticks)
                .map(|(now, previous)| now.wrapping_sub(previous) as u32),
            major_faults: faults(self.major_faults, before.major_faults),
            minor_faults: faults(self.minor_faults, before.minor_faults),
        }
    }
}

/// What a task used between the previous refresh and this one.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Delta {
    /// The CPU time, in clock ticks (`TICS_ALL_DELTA`), or `None` if the
    /// source could not read it or its baseline.
    pub(crate) ticks: Option<u32>,
    /// The major page faults (`FLT_MAJ_DELTA`), which are 0 for a task that
    /// is new to the history.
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
#[derive(Debug)]
pub(crate) struct Sample<'a> {
    /// The snapshot of the processes and the system.
    pub(crate) snapshot: &'a Snapshot,
    /// Each selected task together with its delta, in selection order.
    pub(crate) tasks: Vec<(LinuxTask<'a>, Delta)>,
    /// The factor that turns a task's ticks into `%CPU` (`Frame_etscale`).
    pub(crate) scale: f32,
    /// The processor time since the previous refresh, or `None` without the
    /// system statistics.
    pub(crate) processors: Option<Processors>,
    /// The memory and swap figures from this snapshot.
    pub(crate) memory: Option<(LinuxMemory, LinuxSwap)>,
}

/// Which tasks a sample has, and in which order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Selection<'a> {
    /// Whether each process or each thread is a task.
    pub(crate) tasks: Tasks,
    /// The processes that `-p` selects, in its order, or `None` for every
    /// process.
    pub(crate) pids: Option<&'a [Pid]>,
}

impl Selection<'_> {
    /// The processes of `snapshot` that the selection has, in the order in
    /// which procps-ng reads them: the order of `-p`, or ascending order of
    /// pid.
    fn processes<'a>(&self, snapshot: &'a Snapshot) -> Vec<&'a Process> {
        let processes = &snapshot.processes;
        match self.pids {
            Some(pids) => pids.iter().filter_map(|&pid| processes.find(pid)).collect(),
            None => processes.iter().collect(),
        }
    }

    /// The tasks of `snapshot`, in the order in which procps-ng reads them:
    /// each process, or each of its threads. Linux omits pid 0 from `/proc`,
    /// so procps-ng never shows it, and we omit Darwin's `kernel_task`.
    pub(super) fn tasks<'a>(&self, snapshot: &'a Snapshot) -> Vec<LinuxTask<'a>> {
        let processes = self
            .processes(snapshot)
            .into_iter()
            .filter(|process| process.info.pid.as_raw() != 0);
        match self.tasks {
            Tasks::Processes => processes.map(Process::linux_task).collect(),
            Tasks::Threads => processes.flat_map(Process::linux_tasks).collect(),
        }
    }
}

/// Reads the processes, the processors and the memory at each refresh, and
/// keeps what the deltas of the next refresh need.
#[derive(Clone, Debug, Default)]
pub(crate) struct Sampler {
    /// Each task at the previous refresh, including threads whose owner
    /// supplied a process row in place of its thread list.
    history: HashMap<TaskKey, Observation>,
    /// Identities missing from the last refresh, kept for one further frame.
    missing: HashSet<TaskKey>,
    /// The time since boot at the previous refresh (`uptime_sav`).
    uptime: Duration,
    /// Each processor's ticks at the previous refresh.
    processors: Option<Vec<ProcessorTicks>>,
}

impl Sampler {
    /// Reads the tasks and the processors of `snapshot`, so that the first
    /// sample has deltas, as procps-ng's first reads do before its first
    /// frame.
    pub(crate) fn prime(&mut self, snapshot: &Snapshot, selection: &Selection<'_>, mode: CpuMode) {
        let _ = self.sample(snapshot, selection, mode);
    }

    /// Computes the deltas of the tasks in `snapshot` that `selection`
    /// selects, and the factor that turns their ticks into `%CPU` for
    /// `mode`.
    pub(crate) fn sample<'a>(
        &mut self,
        snapshot: &'a Snapshot,
        selection: &Selection<'_>,
        mode: CpuMode,
    ) -> Sample<'a> {
        let mut elapsed = snapshot.uptime.saturating_sub(self.uptime).as_secs_f32();

        if elapsed < 0.01 {
            elapsed = 0.005;
        }

        self.uptime = snapshot.uptime;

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

        let selected = selection.tasks(snapshot);
        let mut history = HashMap::with_capacity(selected.len());
        let tasks = selected
            .into_iter()
            .map(|task| {
                let key = TaskKey::of(&task);
                let now = Observation::read(&task);
                let previous = self
                    .history
                    .remove(&key)
                    .or_else(|| self.missing.contains(&key).then(Observation::default));
                history.insert(key, now);
                (task, now.delta(previous))
            })
            .collect();

        self.missing = HashSet::new();
        for &key in self.history.keys() {
            // A process row in thread mode means the thread list was empty
            // or unavailable. Keep the last list's identities but not their
            // counters until the owner disappears or its threads return.
            if selection.tasks == Tasks::Threads
                && let TaskKey::Thread { owner, .. } = key
                && history.contains_key(&TaskKey::Process(owner))
            {
                history.insert(key, Observation::default());
            } else {
                self.missing.insert(key);
            }
        }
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

        let memory = snapshot.system.as_ref().map(|system| {
            (
                LinuxMemory::from(&system.memory),
                LinuxSwap::from(&system.swap),
            )
        });

        Sample {
            snapshot,
            tasks,
            scale,
            processors,
            memory,
        }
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
        Field, LinuxCpu, LinuxMemory, LinuxSwap, Process, Snapshot, System, Usage,
        testing::{process, thread},
    };
    use rstest::rstest;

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
            processes: procps_core::Processes::new(processes).expect("distinct fixture PIDs"),
            system: Some(system),
        }
    }

    const ALL: Selection<'_> = Selection {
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

        sampler.prime(&first, &ALL, CpuMode::Irix);
        let sample = sampler.sample(&second, &ALL, CpuMode::Irix);

        assert_eq!(
            (
                sample
                    .tasks
                    .into_iter()
                    .map(|(_, delta)| delta)
                    .collect::<Vec<_>>(),
                sample.scale,
                sample.processors
            ),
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

    fn deltas(
        sampler: &mut Sampler,
        processes: Vec<Process>,
        selection: &Selection<'_>,
    ) -> Vec<Delta> {
        sampler
            .sample(
                &snapshot(100.0, processes, system(&[])),
                selection,
                CpuMode::Irix,
            )
            .tasks
            .into_iter()
            .map(|(_, delta)| delta)
            .collect()
    }

    fn observed(ticks: u32, major_faults: i32, minor_faults: i32) -> Delta {
        Delta {
            ticks: Some(ticks),
            major_faults: Some(major_faults),
            minor_faults: Some(minor_faults),
        }
    }

    #[rstest]
    #[case::smaller(5, 3, 1)]
    #[case::larger(75, 150, 15)]
    fn pid_reuse_within_one_linux_tick_starts_new_history(
        #[case] ticks: u32,
        #[case] faults: u32,
        #[case] pageins: u32,
    ) {
        let mut sampler = Sampler::default();
        deltas(&mut sampler, vec![busy(10, 50, 100, 10)], &ALL);
        let mut replacement = busy(10, u64::from(ticks), faults, pageins);
        replacement.info.start_time += Duration::from_micros(1);
        assert_eq!(
            deltas(&mut sampler, vec![replacement], &ALL),
            vec![observed(ticks, 0, 0)]
        );
    }

    fn denied_usage() -> Process {
        let mut process = busy(10, 0, 0, 0);
        let usage = process.usage.as_mut().expect("busy has usage");
        usage.task = Field::Denied;
        usage.resources = Field::Denied;
        process
    }

    #[rstest]
    #[case::unavailable(vec![denied_usage()], vec![Delta::default()])]
    #[case::absent(Vec::new(), Vec::new())]
    fn a_gap_requires_two_new_readings(#[case] gap: Vec<Process>, #[case] expected: Vec<Delta>) {
        let mut sampler = Sampler::default();
        deltas(&mut sampler, vec![busy(10, 50, 100, 10)], &ALL);
        assert_eq!(deltas(&mut sampler, gap, &ALL), expected);
        assert_eq!(
            deltas(&mut sampler, vec![busy(10, 50_000, 140, 12)], &ALL),
            vec![Delta::default()]
        );
        assert_eq!(
            deltas(&mut sampler, vec![busy(10, 50_030, 145, 13)], &ALL),
            vec![observed(30, 1, 4)]
        );
    }

    #[test]
    fn resource_usage_keeps_cpu_and_major_faults_continuous_but_not_minor_faults() {
        let mut sampler = Sampler::default();
        deltas(&mut sampler, vec![busy(10, 50, 100, 10)], &ALL);
        let mut fallback = busy(10, 60, 120, 11);
        fallback.usage.as_mut().expect("busy has usage").task = Field::Denied;
        let expected = Delta {
            ticks: Some(10),
            major_faults: Some(1),
            minor_faults: None,
        };
        assert_eq!(deltas(&mut sampler, vec![fallback], &ALL), vec![expected]);
        assert_eq!(
            deltas(&mut sampler, vec![busy(10, 70, 140, 12)], &ALL),
            vec![expected]
        );
        assert_eq!(
            deltas(&mut sampler, vec![busy(10, 80, 145, 13)], &ALL),
            vec![observed(10, 1, 4)]
        );
    }

    #[test]
    fn thread_history_uses_the_owner_and_is_separate_from_a_fallback_process_row() {
        let threads = Selection {
            tasks: Tasks::Threads,
            pids: None,
        };
        let threaded = |pid, ticks: u64| {
            let mut process = busy(pid, 0, 0, 0);
            let mut worker = thread(10, b"worker", RunState::Waiting);
            worker.user_time = Duration::from_millis(ticks * 10);
            process.threads = Some(Field::Available(vec![worker]));
            process
        };
        let mut sampler = Sampler::default();
        deltas(&mut sampler, vec![threaded(10, 3)], &threads);
        let mut fallback = busy(10, 90, 0, 0);
        fallback.threads = Some(Field::Denied);
        let thread_delta = |ticks| Delta {
            ticks: Some(ticks),
            ..Delta::default()
        };
        assert_eq!(
            deltas(&mut sampler, vec![fallback, threaded(20, 9)], &threads),
            vec![observed(90, 0, 0), thread_delta(9)]
        );
        assert_eq!(
            deltas(&mut sampler, vec![threaded(10, 15)], &threads),
            vec![Delta::default()]
        );
        let mut replacement = threaded(10, 22);
        replacement.info.start_time += Duration::from_micros(1);
        assert_eq!(
            deltas(&mut sampler, vec![replacement], &threads),
            vec![thread_delta(22)]
        );
    }

    #[test]
    fn only_the_last_readable_threads_survive_repeated_denials() {
        let threads = Selection {
            tasks: Tasks::Threads,
            pids: None,
        };
        let workers = |ids: &[u64]| {
            let mut process = busy(10, 0, 0, 0);
            process.threads = Some(Field::Available(
                ids.iter()
                    .map(|&id| {
                        let mut worker = thread(id, b"worker", RunState::Waiting);
                        worker.user_time = Duration::from_secs(1);
                        worker
                    })
                    .collect(),
            ));
            process
        };
        let mut sampler = Sampler::default();
        deltas(&mut sampler, vec![workers(&[1, 2])], &threads);
        deltas(&mut sampler, vec![workers(&[2])], &threads);
        for _ in 0..3 {
            let mut owner = busy(10, 0, 0, 0);
            owner.threads = Some(Field::Denied);
            deltas(&mut sampler, vec![owner], &threads);
        }
        let new = Delta {
            ticks: Some(100),
            ..Delta::default()
        };
        assert_eq!(
            deltas(&mut sampler, vec![workers(&[1, 2, 3])], &threads),
            vec![new, Delta::default(), new]
        );
        deltas(&mut sampler, Vec::new(), &threads);
        deltas(&mut sampler, Vec::new(), &threads);
        assert_eq!(
            deltas(&mut sampler, vec![workers(&[2])], &threads),
            vec![new]
        );
    }

    #[test]
    fn a_second_absent_frame_expires_the_identity() {
        let mut sampler = Sampler::default();
        deltas(&mut sampler, vec![busy(10, 50, 100, 10)], &ALL);
        deltas(&mut sampler, Vec::new(), &ALL);
        deltas(&mut sampler, Vec::new(), &ALL);
        assert_eq!(
            deltas(&mut sampler, vec![busy(10, 5, 3, 1)], &ALL),
            vec![observed(5, 0, 0)]
        );
    }

    #[test]
    fn task_and_processor_counters_wrap_independently() {
        let mut sampler = Sampler::default();
        let first = snapshot(
            10.0,
            vec![busy(10, u64::from(u32::MAX), u32::MAX, 0)],
            system(&[ticks(u32::MAX, 0, 0)]),
        );
        let second = snapshot(
            11.0,
            vec![busy(10, u64::from(u32::MAX) + 5, 2, 0)],
            system(&[ticks(3, 0, 0)]),
        );
        sampler.prime(&first, &ALL, CpuMode::Irix);
        let sample = sampler.sample(&second, &ALL, CpuMode::Irix);
        assert_eq!(
            (
                sample.tasks[0].1,
                sample.processors.map(|processors| processors.summary.user)
            ),
            (observed(5, 0, 3), Some(4))
        );
    }

    #[test]
    fn solaris_mode_divides_by_the_processors() {
        let mut sampler = Sampler::default();
        let processors = [ticks(0, 0, 0), ticks(0, 0, 0)];

        sampler.prime(
            &snapshot(10.0, Vec::new(), system(&processors)),
            &ALL,
            CpuMode::Solaris,
        );
        let next = snapshot(12.0, Vec::new(), system(&processors));
        let sample = sampler.sample(&next, &ALL, CpuMode::Solaris);

        assert_eq!(
            sample.scale.to_bits(),
            (100.0_f32 / (100.0 * 2.0 * 2.0)).to_bits()
        );
    }

    #[test]
    fn solaris_mode_divides_by_the_processors_of_the_previous_refresh() {
        let mut sampler = Sampler::default();

        sampler.prime(
            &snapshot(10.0, Vec::new(), system(&[ticks(0, 0, 0); 2])),
            &ALL,
            CpuMode::Solaris,
        );
        let next = snapshot(12.0, Vec::new(), system(&[ticks(0, 0, 0); 4]));
        let sample = sampler.sample(&next, &ALL, CpuMode::Solaris);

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
            &snapshot(10.0, Vec::new(), system(&processors)),
            &ALL,
            CpuMode::Irix,
        );
        let next = snapshot(10.001, Vec::new(), system(&processors));
        let sample = sampler.sample(&next, &ALL, CpuMode::Irix);

        assert_eq!(
            sample.scale.to_bits(),
            (100.0_f32 / (100.0 * 0.005)).to_bits()
        );
    }

    #[test]
    fn memory_and_swap_follow_each_snapshot() {
        let mut sampler = Sampler::default();
        let first = snapshot(10.0, Vec::new(), system(&[]));
        let mut later = system(&[]);
        later.memory.free = 4 << 30;
        later.swap.used = 3 << 30;
        later.swap.available = 1 << 30;
        let second = snapshot(10.2, Vec::new(), later);
        let mut missing = snapshot(10.4, Vec::new(), system(&[]));
        missing.system = None;

        assert_eq!(
            [first, second, missing]
                .map(|snapshot| { sampler.sample(&snapshot, &ALL, CpuMode::Irix).memory }),
            [
                Some((
                    LinuxMemory {
                        total: MEMORY,
                        free: 2 << 30,
                        used: 10 << 30,
                        buff_cache: 4 << 30,
                        available: 6 << 30,
                    },
                    LinuxSwap {
                        total: 4 << 30,
                        free: 3 << 30,
                        used: 1 << 30,
                    },
                )),
                Some((
                    LinuxMemory {
                        total: MEMORY,
                        free: 4 << 30,
                        used: 8 << 30,
                        buff_cache: 4 << 30,
                        available: 8 << 30,
                    },
                    LinuxSwap {
                        total: 4 << 30,
                        free: 1 << 30,
                        used: 3 << 30,
                    },
                )),
                None,
            ]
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
                    pids: Some(&[Pid::from(20), Pid::from(0), Pid::from(10)]),
                }),
                ids(&Selection {
                    tasks: Tasks::Threads,
                    pids: Some(&[Pid::from(30)]),
                }),
            ),
            (vec![(20, false), (10, false)], vec![(9, true), (11, true)])
        );
    }
}
