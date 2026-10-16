// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use crate::{
    Call, Error, Pid, Status, ffi,
    libproc::pid_info,
    sysctl::zeroed,
    system::{SendRight, task_self},
    time::Timebase,
};

/// A process's memory sizes, CPU time and counters, from `proc_pidinfo` with
/// `PROC_PIDTASKINFO`.
///
/// ```
/// use darwin_proc::Pid;
///
/// let task = Pid::current().task_info()?;
///
/// assert!(task.threads >= 1);
/// # Ok::<(), darwin_proc::Error>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TaskInfo {
    /// The virtual memory size in bytes.
    pub virtual_size: u64,
    /// The resident memory size in bytes.
    pub resident_size: u64,
    /// The user CPU time of the process, including threads that have exited.
    pub user_time: Duration,
    /// The system CPU time of the process, including threads that have
    /// exited.
    pub system_time: Duration,
    /// The default scheduling policy.
    pub policy: SchedulingPolicy,
    /// The number of page faults.
    pub faults: u32,
    /// The number of page faults that read from disk.
    pub pageins: u32,
    /// The number of copy-on-write faults.
    pub copy_on_write_faults: u32,
    /// The number of Mach messages sent.
    pub messages_sent: u32,
    /// The number of Mach messages received.
    pub messages_received: u32,
    /// The number of Mach system calls.
    pub mach_system_calls: u32,
    /// The number of BSD system calls.
    pub unix_system_calls: u32,
    /// The number of context switches.
    pub context_switches: u32,
    /// The number of threads.
    pub threads: u32,
    /// The number of running threads.
    pub running_threads: u32,
    /// The base priority, on Darwin's scale.
    pub priority: i32,
}

/// A Mach scheduling policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SchedulingPolicy {
    /// `POLICY_TIMESHARE`, the default.
    Timeshare,
    /// `POLICY_RR`: fixed priority, round robin.
    RoundRobin,
    /// `POLICY_FIFO`: fixed priority, first in first out.
    Fifo,
    /// A value that this crate does not know.
    Other(i32),
}

impl From<i32> for SchedulingPolicy {
    /// Converts a `POLICY_*` value from `<mach/policy.h>`.
    ///
    /// ```
    /// use darwin_proc::SchedulingPolicy;
    ///
    /// assert_eq!(
    ///     (SchedulingPolicy::from(1), SchedulingPolicy::from(3)),
    ///     (SchedulingPolicy::Timeshare, SchedulingPolicy::Other(3))
    /// );
    /// ```
    fn from(policy: i32) -> Self {
        match policy {
            ffi::POLICY_TIMESHARE => Self::Timeshare,
            ffi::POLICY_RR => Self::RoundRobin,
            ffi::POLICY_FIFO => Self::Fifo,
            other => Self::Other(other),
        }
    }
}

impl TaskInfo {
    /// Decodes `raw`, whose CPU times are in Mach absolute time.
    ///
    /// The kernel keeps the counters as 32-bit `int`s, which turn negative
    /// above 2^31 - 1. Reading them as unsigned keeps them correct up to
    /// 2^32 - 1.
    pub(crate) fn decode(raw: &libc::proc_taskinfo, timebase: Timebase) -> Self {
        Self {
            virtual_size: raw.pti_virtual_size,
            resident_size: raw.pti_resident_size,
            user_time: timebase.duration(raw.pti_total_user),
            system_time: timebase.duration(raw.pti_total_system),
            policy: SchedulingPolicy::from(raw.pti_policy),
            faults: raw.pti_faults.cast_unsigned(),
            pageins: raw.pti_pageins.cast_unsigned(),
            copy_on_write_faults: raw.pti_cow_faults.cast_unsigned(),
            messages_sent: raw.pti_messages_sent.cast_unsigned(),
            messages_received: raw.pti_messages_received.cast_unsigned(),
            mach_system_calls: raw.pti_syscalls_mach.cast_unsigned(),
            unix_system_calls: raw.pti_syscalls_unix.cast_unsigned(),
            context_switches: raw.pti_csw.cast_unsigned(),
            threads: raw.pti_threadnum.cast_unsigned(),
            running_threads: raw.pti_numrunning.cast_unsigned(),
            priority: raw.pti_priority,
        }
    }
}

impl Pid {
    /// Reads the process's [`TaskInfo`].
    ///
    /// ```
    /// use darwin_proc::Pid;
    ///
    /// assert!(Pid::current().task_info()?.resident_size > 0);
    /// # Ok::<(), darwin_proc::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`Error::Exited`] if the process does not exist,
    /// [`Error::Unsupported`] for a zombie, [`Error::Denied`] for another
    /// user's process, or another error if `proc_pidinfo` fails.
    #[tracing::instrument(level = "debug", err(level = "debug"))]
    pub fn task_info(self) -> Result<TaskInfo, Error> {
        let raw: libc::proc_taskinfo = pid_info(self, libc::PROC_PIDTASKINFO, 0)
            .map_err(|source| self.live_error(Call::TaskInfo, source))?;
        let timebase = Timebase::current().map_err(|source| Error::Os {
            call: Call::TaskInfo,
            source,
        })?;

        Ok(TaskInfo::decode(&raw, timebase))
    }
}

/// A process's memory by kind, from `task_info` with `TASK_VM_INFO`.
///
/// ```
/// use darwin_proc::Pid;
///
/// let memory = Pid::current().task_memory()?;
///
/// assert!(memory.internal > 0);
/// # Ok::<(), darwin_proc::Error>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TaskMemory {
    /// The resident anonymous memory in bytes (`internal`), including shared
    /// anonymous memory and leaving out the reusable pages.
    pub internal: u64,
    /// The resident file-backed memory in bytes (`external`).
    pub external: u64,
    /// The resident anonymous pages that `malloc` has marked reusable with
    /// `MADV_FREE_REUSABLE`, in bytes (`reusable`). They stay resident until
    /// the kernel reclaims them.
    pub reusable: u64,
    /// The anonymous memory in the compressor in bytes (`compressed`): pages
    /// that the kernel has compressed in memory or written to swap.
    pub compressed: u64,
}

impl TaskMemory {
    /// Decodes `raw`.
    pub(crate) const fn decode(raw: &ffi::TaskVmInfo) -> Self {
        Self {
            internal: raw.internal,
            external: raw.external,
            reusable: raw.reusable,
            compressed: raw.compressed,
        }
    }
}

impl Pid {
    /// Reads the process's [`TaskMemory`].
    ///
    /// ```
    /// use darwin_proc::Pid;
    ///
    /// let memory = Pid::current().task_memory()?;
    ///
    /// assert!(memory.external > 0);
    /// # Ok::<(), darwin_proc::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`Error::Exited`] if the process does not exist,
    /// [`Error::Unsupported`] for a zombie, [`Error::Denied`] if the caller may
    /// not have the process's name port, as for another user's process, or
    /// [`Error::Mach`] if `task_info` fails.
    #[tracing::instrument(level = "debug", err(level = "debug"))]
    pub fn task_memory(self) -> Result<TaskMemory, Error> {
        let mut port: libc::mach_port_t = 0;

        // SAFETY: `port` is a valid place for the kernel to write the name
        // port to. `task_self` gives the port of the calling task.
        let code = unsafe { ffi::task_name_for_pid(task_self(), self.as_raw(), &raw mut port) };

        // `task_name_for_pid` returns `KERN_FAILURE` for a process that does
        // not exist, for a zombie and for a refusal alike.
        if code != libc::KERN_SUCCESS {
            return Err(match self.info() {
                Err(error) => error,
                Ok(info) if info.status == Status::Zombie => Error::Unsupported {
                    pid: self,
                    call: Call::TaskName,
                },
                Ok(_) => Error::Denied {
                    pid: self,
                    call: Call::TaskName,
                },
            });
        }

        let port = SendRight(port);
        let mut raw = zeroed::<ffi::TaskVmInfo>();
        let mut count = ffi::TASK_VM_INFO_REV0_COUNT;

        // SAFETY: `raw` has room for `count` integers, and the kernel writes
        // at most that many and sets `count` to the number that it wrote.
        let code = unsafe {
            libc::task_info(
                port.0,
                ffi::TASK_VM_INFO,
                (&raw mut raw).cast(),
                &raw mut count,
            )
        };

        if code != libc::KERN_SUCCESS {
            return Err(match self.info() {
                Err(error) => error,
                Ok(_) => Error::Mach {
                    call: Call::TaskMemory,
                    code,
                },
            });
        }

        Ok(TaskMemory::decode(&raw))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use assert_matches::assert_matches;
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{SchedulingPolicy, TaskInfo, TaskMemory};
    use crate::{Call, Error, Pid, ffi::TaskVmInfo, sysctl::zeroed, time::Timebase};

    #[test]
    fn every_field_is_decoded() {
        let mut raw = zeroed::<libc::proc_taskinfo>();
        raw.pti_virtual_size = 1 << 40;
        raw.pti_resident_size = 1 << 20;
        raw.pti_total_user = 24_000_000;
        raw.pti_total_system = 2_400_000;
        raw.pti_policy = 2;
        raw.pti_faults = -1;
        raw.pti_pageins = 3;
        raw.pti_cow_faults = 4;
        raw.pti_messages_sent = 5;
        raw.pti_messages_received = 6;
        raw.pti_syscalls_mach = 7;
        raw.pti_syscalls_unix = 8;
        raw.pti_csw = 9;
        raw.pti_threadnum = 10;
        raw.pti_numrunning = 2;
        raw.pti_priority = 31;

        assert_eq!(
            TaskInfo::decode(&raw, Timebase::new(125, 3)),
            TaskInfo {
                virtual_size: 1 << 40,
                resident_size: 1 << 20,
                user_time: Duration::from_secs(1),
                system_time: Duration::from_millis(100),
                policy: SchedulingPolicy::RoundRobin,
                faults: u32::MAX,
                pageins: 3,
                copy_on_write_faults: 4,
                messages_sent: 5,
                messages_received: 6,
                mach_system_calls: 7,
                unix_system_calls: 8,
                context_switches: 9,
                threads: 10,
                running_threads: 2,
                priority: 31,
            }
        );
    }

    #[rstest]
    #[case::timeshare(1, SchedulingPolicy::Timeshare)]
    #[case::round_robin(2, SchedulingPolicy::RoundRobin)]
    #[case::fifo(4, SchedulingPolicy::Fifo)]
    #[case::unknown(3, SchedulingPolicy::Other(3))]
    fn a_policy_is_named(#[case] raw: i32, #[case] expected: SchedulingPolicy) {
        assert_eq!(SchedulingPolicy::from(raw), expected);
    }

    #[test]
    fn the_memory_kinds_are_decoded() {
        let mut raw = zeroed::<TaskVmInfo>();
        raw.resident_size = 7 << 20;
        raw.internal = 3 << 20;
        raw.external = 4 << 20;
        raw.reusable = 6 << 20;
        raw.compressed = 5 << 20;

        assert_eq!(
            TaskMemory::decode(&raw),
            TaskMemory {
                internal: 3 << 20,
                external: 4 << 20,
                reusable: 6 << 20,
                compressed: 5 << 20,
            }
        );
    }

    #[test]
    fn a_zombie_has_no_memory_to_read() -> Result<(), Box<dyn std::error::Error>> {
        // The test binary with a filter that matches no test exits at once.
        let child = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "no test has this name"])
            .stdout(std::process::Stdio::null())
            .spawn()?;
        let pid = Pid::from(i32::try_from(child.id())?);

        // `WNOWAIT` waits for the child to exit and leaves it a zombie.
        rustix::process::waitid(
            rustix::process::WaitId::Pid(rustix::process::Pid::from_child(&child)),
            rustix::process::WaitIdOptions::EXITED | rustix::process::WaitIdOptions::NOWAIT,
        )?;

        let memory = pid.task_memory();
        let mut child = child;
        child.wait()?;

        assert_matches!(
            memory,
            Err(Error::Unsupported { pid: zombie, call: Call::TaskName }) if zombie == pid
        );

        Ok(())
    }

    #[test]
    fn only_root_can_read_launchd_s_memory() {
        let launchd = Pid::from(1);
        let memory = launchd.task_memory();

        if rustix::process::geteuid().is_root() {
            assert_matches!(memory, Ok(_));
            return;
        }

        assert_matches!(
            memory,
            Err(Error::Denied { pid, call: Call::TaskName }) if pid == launchd
        );
    }

    #[test]
    fn a_process_that_does_not_exist_has_exited() {
        let pid = Pid::from(100_000);

        assert_matches!(pid.task_memory(), Err(Error::Exited { pid: exited }) if exited == pid);
    }
}
