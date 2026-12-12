// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2011-2026 Jim Warner <james.warner@comcast.net>
// SPDX-FileCopyrightText: 2004-2024 Craig Small <csmall@dropbear.xyz>
// SPDX-FileCopyrightText: 2011 Lukas Nykryn <lnykryn@redhat.com>
// SPDX-FileCopyrightText: 1998-2009 Albert Cahalan
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Values used by both `ps` and `top` for sorting and displaying tasks.

// Translated from procps-ng v4.0.7 src/ps/output.c, library/pids.c and
// library/devname.c.

use std::{os::unix::ffi::OsStrExt, time::Duration};

use darwin_proc::{ResourceCounters, ResourceUsage, Status, TaskInfo};
use procps_core::{Charset, Field, LinuxTask, Process, Snapshot, helper::Caller};

use crate::{
    linux::{self, Clock},
    names::Names,
};

/// The inputs shared by all the rows in a listing or a frame.
pub(crate) struct Frame<'a> {
    /// The snapshot to search for another member of a zombie's process group.
    pub(crate) identities: &'a Snapshot,
    pub(crate) peers: Option<&'a Snapshot>,
    /// The caller whose credentials determine access to private values.
    pub(crate) caller: Caller,
    /// The clock of the snapshot that supplies the rows.
    pub(crate) clock: Clock,
    /// The locale's character encoding.
    pub(crate) charset: Charset,
    /// User and group names, cached across sorting and display.
    pub(crate) names: Names<'a>,
}

impl Frame<'_> {
    pub(crate) fn session(&self, process: &Process) -> Option<darwin_proc::Pid> {
        linux::session(self.identities, process).or_else(|| linux::session(self.peers?, process))
    }
}

/// The task information of `process`, if the source read it.
pub(crate) fn task_info(process: &Process) -> Option<&TaskInfo> {
    process.usage.as_ref()?.task.available()
}

/// The user and system CPU time of `task`: a thread's own times, or for a
/// whole process the times in its task information. A zombie has no task
/// information, so its times come from its resource usage.
fn cpu_times(task: &LinuxTask<'_>) -> Option<(Duration, Duration)> {
    if let Some(thread) = task.thread() {
        return Some((thread.user_time, thread.system_time));
    }

    let usage = task.process().usage.as_ref()?;

    match (usage.task.available(), usage.resources.available()) {
        (Some(task), _) => Some((task.user_time, task.system_time)),
        (None, Some(resources)) => Some((resources.user_time, resources.system_time)),
        (None, None) => None,
    }
}

/// The CPU time of `task` in clock ticks, as Linux reports `utime` plus
/// `stime` (`TICS_ALL`).
pub(crate) fn cpu_ticks(task: &LinuxTask<'_>) -> Option<u64> {
    cpu_times(task).map(|(user, system)| Clock::ticks(user) + Clock::ticks(system))
}

/// The user CPU time of `task` in clock ticks (`TICS_USER`).
pub(crate) fn user_ticks(task: &LinuxTask<'_>) -> Option<u64> {
    cpu_times(task).map(|(user, _)| Clock::ticks(user))
}

/// The CPU time of `task` and of the reaped children of its process, in
/// clock ticks (`TICS_ALL_C`). The threads of a Linux process share the
/// children's times.
pub(crate) fn cpu_ticks_with_children(task: &LinuxTask<'_>) -> Option<u64> {
    Some(cpu_ticks(task)? + children_ticks(task.process())?)
}

/// The ticks between the start of `process` and the snapshot, as procps-ng
/// computes them for `TIME_ELAPSED` and `UTILIZATION`, as a real number.
#[expect(
    clippy::cast_precision_loss,
    reason = "procps-ng computes the difference as a double"
)]
fn running_ticks(context: &Frame<'_>, process: &Process) -> f64 {
    context.clock.now() as f64 - context.clock.tick(process.info.start_time) as f64
}

/// The seconds between the start of `process` and the snapshot
/// (`TIME_ELAPSED`), or 0 if the process started later.
#[expect(
    clippy::cast_precision_loss,
    reason = "procps-ng divides the ticks as a double"
)]
pub(crate) fn elapsed(context: &Frame<'_>, process: &Process) -> f64 {
    let ticks = running_ticks(context, process);

    if ticks > 0.0 {
        ticks / Clock::HERTZ as f64
    } else {
        0.0
    }
}

/// The CPU time of `task` as a percentage of its process's lifetime
/// (`UTILIZATION`), or 0 if the process started at the snapshot. Darwin
/// reports no start time for a thread, so a thread's percentage is also of
/// its process's lifetime. procps-ng multiplies the ticks by 100 as a
/// `float`.
pub(crate) fn utilization(context: &Frame<'_>, task: &LinuxTask<'_>) -> Option<f64> {
    Some(percentage_of_lifetime(
        context,
        task.process(),
        cpu_ticks(task)?,
    ))
}

/// The CPU time of `task`, plus the CPU time of its process's reaped
/// children, as a percentage of the process's lifetime (`UTILIZATION_C`), or
/// 0 if the process started at the snapshot.
pub(crate) fn utilization_with_children(context: &Frame<'_>, task: &LinuxTask<'_>) -> Option<f64> {
    Some(percentage_of_lifetime(
        context,
        task.process(),
        cpu_ticks_with_children(task)?,
    ))
}

/// `ticks` as a percentage of the time since `process` started, or 0 if it
/// started at the snapshot.
#[expect(
    clippy::cast_precision_loss,
    reason = "procps-ng converts the ticks to a float"
)]
fn percentage_of_lifetime(context: &Frame<'_>, process: &Process, ticks: u64) -> f64 {
    let running = running_ticks(context, process);

    if running > 0.0 {
        f64::from(ticks as f32 * 100.0) / running
    } else {
        0.0
    }
}

/// The CPU time of the children of `process` that have exited and been
/// reaped, in clock ticks, which corresponds to Linux's `cutime` plus
/// `cstime`. Darwin also counts the children that were reaped automatically,
/// because `process` ignores `SIGCHLD`.
fn children_ticks(process: &Process) -> Option<u64> {
    let resources = process.usage.as_ref()?.resources.available()?;

    Some(Clock::ticks(resources.children_user_time) + Clock::ticks(resources.children_system_time))
}

/// The virtual and resident sizes of `process` in bytes. A zombie has no
/// memory, so Linux reports 0 for both, and Darwin has no task information
/// for it.
pub(crate) fn sizes(process: &Process) -> Option<(u64, u64)> {
    if let Some(task) = task_info(process) {
        return Some((task.virtual_size, task.resident_size));
    }

    (process.info.status == Status::Zombie).then_some((0, 0))
}

/// Darwin's count of the page-ins of the process `task`, which approximates
/// Linux's count of the page faults that read from disk (`FLT_MAJ`). Darwin
/// also counts a page-in for the first fault on a page that an earlier
/// clustered read brought into memory. Darwin reports no page faults for a
/// thread, so a thread has no count.
pub(crate) fn major_faults(task: &LinuxTask<'_>) -> Option<u64> {
    if task.thread().is_some() {
        return None;
    }

    let usage = task.process().usage.as_ref()?;

    usage
        .task
        .available()
        .map(|task| u64::from(task.pageins))
        .or_else(|| usage.resources.available().map(|usage| usage.pageins))
}

/// Darwin's count of the page faults of the process `task` minus its
/// page-ins, which approximates Linux's count of the faults that did not read
/// from disk (`FLT_MIN`). A thread has no count, as for [`major_faults`].
pub(crate) fn minor_faults(task: &LinuxTask<'_>) -> Option<u64> {
    if task.thread().is_some() {
        return None;
    }

    task_info(task.process()).map(|task| u64::from(task.faults.saturating_sub(task.pageins)))
}

/// The name of the terminal of `process`, as procps-ng's `dev_to_tty`
/// gives it, with `tty` removed from its start for `TTY_NUMBER`. Bytes that
/// are not printable ASCII become `?`.
pub(crate) fn terminal(process: &Process, number: bool) -> Vec<u8> {
    terminal_text(linux::terminal_name(process).as_bytes(), number)
}

/// The terminal's name `name` as [`terminal`] gives it.
fn terminal_text(mut name: &[u8], number: bool) -> Vec<u8> {
    if number && name.len() > 3 && name.starts_with(b"tty") {
        name = &name[3..];
    }

    name.iter()
        .take(64)
        .map(|&byte| {
            if (b'!'..=b'~').contains(&byte) {
                byte
            } else {
                b'?'
            }
        })
        .collect()
}

/// Whether the virtual size of `process` is 0, as it is for a zombie.
/// procps-ng prints 0 in each region column of such a process.
pub(crate) fn has_no_memory(process: &Process) -> bool {
    sizes(process).is_some_and(|(virtual_size, _)| virtual_size == 0)
}

/// The resource usage of `process`, if the source read it.
pub(crate) fn resources(process: &Process) -> Option<&ResourceUsage> {
    process.usage.as_ref()?.resources.available()
}

/// The energy that `process` has used, in millijoules.
pub(crate) fn energy_millijoules(process: &Process) -> Option<u64> {
    counters(process).map(|counters| counters.energy_nanojoules / 1_000_000)
}

/// The instruction set of `process`: `x86_64` for a process that runs under
/// Rosetta, and `arm64` otherwise. Apple silicon runs no other instruction
/// set.
pub(crate) const fn architecture(process: &Process) -> &'static [u8] {
    if process.info.flags.is_translated() {
        b"x86_64"
    } else {
        b"arm64"
    }
}

/// The disk I/O, instruction, cycle and energy counters of `process`, if the
/// source read them.
pub(crate) fn counters(process: &Process) -> Option<&ResourceCounters> {
    process.usage.as_ref()?.counters.available()
}

/// The resident memory that only `process` uses, in KiB (`SMAP_PRV_TOTAL`).
/// A zombie has no memory.
pub(crate) fn unique_size(process: &Process) -> Option<u64> {
    if has_no_memory(process) {
        return Some(0);
    }

    process
        .linux_sizes()
        .unique
        .and_then(|size| size.available().copied())
        .map(|size| size >> 10)
}

/// The number of open file descriptors of `process` (`OPEN_FILES`). A zombie
/// has closed its descriptors, and Darwin does not list them.
pub(crate) fn open_files(process: &Process) -> Option<usize> {
    match process.file_descriptors.count() {
        Some(Field::Available(count)) => Some(count),
        Some(Field::Unsupported) if process.info.status == Status::Zombie => Some(0),
        _ => None,
    }
}

/// The path of the executable of `process` (`EXE`), or `-` if the caller may
/// not read the process's private values, as Linux guards `/proc/<pid>/exe`.
pub(crate) fn executable(context: &Frame<'_>, process: &Process) -> Vec<u8> {
    if !context.caller.may_read_private(&process.info) {
        return b"-".to_vec();
    }

    process
        .linux_executable(context.charset)
        .into_encoded_bytes()
}

/// The group IDs of `process` separated by commas, as procps-ng's `SUPGIDS`
/// item writes Linux's `Groups` list, or `-` if the list is empty.
pub(crate) fn supplementary_gids(process: &Process) -> Vec<u8> {
    join_groups(process, |gid| gid.to_string().into_bytes())
}

/// The names of the groups of `process` separated by commas, as procps-ng's
/// `SUPGROUPS` item writes them, or `-` if the list is empty. A group without
/// a name has its ID.
pub(crate) fn supplementary_groups(context: &mut Frame<'_>, process: &Process) -> Vec<u8> {
    join_groups(process, |gid| context.names.group(gid).to_vec())
}

/// The groups of `process` in ascending order of ID, each written by `write`
/// and separated by commas, or `-` if the list is empty. Linux sorts the list
/// when a process sets it, and Darwin keeps the order in which it was set.
fn join_groups(process: &Process, mut write: impl FnMut(u32) -> Vec<u8>) -> Vec<u8> {
    let mut groups: Vec<u32> = process
        .info
        .credentials
        .groups
        .iter()
        .map(|gid| gid.as_raw())
        .collect();

    if groups.is_empty() {
        return b"-".to_vec();
    }

    groups.sort_unstable();
    groups
        .into_iter()
        .map(&mut write)
        .collect::<Vec<_>>()
        .join(&b","[..])
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::Duration;

    use darwin_proc::{Gid, SchedulingPolicy, TaskInfo, Uid};
    use pretty_assertions::assert_eq;
    use procps_core::{Charset, Snapshot, helper::Caller};
    use rstest::rstest;

    use super::{Frame, terminal_text};
    use crate::{linux::Clock, names::Names, system::System};

    /// The task information of a timesharing process with two threads, one
    /// of them running, that has used 2 seconds of CPU time.
    pub(crate) const fn task() -> TaskInfo {
        TaskInfo {
            virtual_size: 4 << 30,
            resident_size: 16 << 20,
            user_time: Duration::from_millis(1_500),
            system_time: Duration::from_millis(500),
            policy: SchedulingPolicy::Timeshare,
            faults: 30,
            pageins: 10,
            copy_on_write_faults: 0,
            messages_sent: 0,
            messages_received: 0,
            mach_system_calls: 0,
            unix_system_calls: 0,
            context_switches: 0,
            threads: 2,
            running_threads: 1,
            priority: 31,
        }
    }

    /// A frame for root in a UTF-8 locale.
    pub(crate) fn frame<'a>(snapshot: &'a Snapshot, system: &'a dyn System) -> Frame<'a> {
        Frame {
            identities: snapshot,
            peers: None,
            caller: Caller::new(Uid::from(0), Gid::from(0)),
            clock: Clock::new(snapshot),
            charset: Charset::Utf8,
            names: Names::new(system),
        }
    }

    #[rstest]
    #[case::terminal(b"ttys001", true, b"s001")]
    #[case::name(b"ttys001", false, b"ttys001")]
    #[case::only_tty(b"tty", true, b"tty")]
    #[case::console(b"console", true, b"console")]
    #[case::unprintable(b"a b\x7f", false, b"a?b?")]
    fn a_terminal_name_is_abbreviated_as_procps_ng_abbreviates_it(
        #[case] name: &[u8],
        #[case] number: bool,
        #[case] expected: &[u8],
    ) {
        assert_eq!(terminal_text(name, number), expected);
    }
}
