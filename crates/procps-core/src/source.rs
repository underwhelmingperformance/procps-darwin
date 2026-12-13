// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    collections::HashMap,
    ffi::OsString,
    time::{Duration, SystemTime},
};

use darwin_proc::{Host, Pid, ProcessInfo, Region, Status};

use crate::{
    Budget, Field, FieldGroup, Process, ProcessIdentity, Processes, RegionRead, Snapshot,
    SnapshotRequest, System, Usage, budget::Spending, helper::HelperError,
    snapshot::RegionCollection,
};

/// Takes snapshots of processes and the system.
///
/// The tools read process data only through this trait, so tests can
/// substitute a [`FixtureSource`].
pub trait ProcessSource {
    /// Reads what `request` asks for.
    ///
    /// ```
    /// use std::time::{Duration, SystemTime};
    ///
    /// use procps_core::{FixtureSource, ProcessSource, Snapshot, SnapshotRequest};
    ///
    /// let source = FixtureSource::new(SystemTime::UNIX_EPOCH, Duration::from_secs(5), Vec::new())?;
    ///
    /// assert_eq!(
    ///     source.snapshot(&SnapshotRequest::default())?,
    ///     Snapshot {
    ///         taken: SystemTime::UNIX_EPOCH,
    ///         uptime: Duration::from_secs(5),
    ///         processes: procps_core::Processes::default(),
    ///         system: None,
    ///     }
    /// );
    /// # Ok::<(), procps_core::SourceError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a [`SourceError`] if the source cannot list the processes, read
    /// the time since boot or read the system statistics. A failure to read
    /// one value for one process is not an error: the value is a [`Field`]
    /// that records why the source has no value.
    fn snapshot(&self, request: &SnapshotRequest) -> Result<Snapshot, SourceError>;

    /// Reads what `request` asks for, within `budget`. The default
    /// implementation checks the deadline around [`ProcessSource::snapshot`]
    /// and the size of its result. [`LocalSource`] also checks during reads.
    ///
    /// ```
    /// use darwin_proc::Pid;
    /// use procps_core::{Budget, LocalSource, ProcessSource, SnapshotRequest};
    ///
    /// let request = SnapshotRequest::default().for_processes([Pid::current()]);
    /// let snapshot = LocalSource.snapshot_within(&request, Budget::UNLIMITED)?;
    ///
    /// assert_eq!(snapshot.processes.len(), 1);
    /// # Ok::<(), procps_core::SourceError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the errors that [`ProcessSource::snapshot`] returns, and
    /// [`SourceError::TimedOut`] or [`SourceError::TooLarge`] when the
    /// snapshot reaches a limit of `budget`.
    fn snapshot_within(
        &self,
        request: &SnapshotRequest,
        budget: Budget,
    ) -> Result<Snapshot, SourceError> {
        let spending = Spending::new(budget);
        let snapshot = spending.read(|| self.snapshot(request))??;
        budget.remaining_after(&snapshot)?;
        Ok(snapshot)
    }
}

/// An error that prevents a source from taking a snapshot.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    /// The source could not list the processes.
    #[error("cannot list processes")]
    ProcessTable(#[source] darwin_proc::Error),
    /// The records do not form a strictly increasing index of non-negative
    /// PIDs.
    #[error("invalid process IDs in snapshot")]
    InvalidProcessIds,
    /// The source could not read the time since boot.
    #[error("cannot read the time since boot")]
    Clock(#[source] darwin_proc::Error),
    /// The source could not read the system statistics.
    #[error("cannot read system statistics")]
    System(#[source] darwin_proc::Error),
    /// The source could not take the snapshot through the helper.
    #[error("cannot take a snapshot through the helper")]
    Helper(#[from] HelperError),
    /// The snapshot reached the time limit of its [`Budget`].
    #[error("the snapshot reached its time limit")]
    TimedOut,
    /// The snapshot reached the memory limit of its [`Budget`].
    #[error("the snapshot would use more than {limit} bytes")]
    TooLarge {
        /// The memory limit, in bytes.
        limit: usize,
    },
}

/// Reads processes with `darwin-proc` directly, in the calling process,
/// without the helper.
///
/// Run as root, it reads everything that root can read. Otherwise it reads the
/// caller's own processes and the identity of every other process.
///
/// ```
/// use darwin_proc::Pid;
/// use procps_core::{LocalSource, ProcessSource, SnapshotRequest};
///
/// let request = SnapshotRequest::default().for_processes([Pid::current()]);
/// let snapshot = LocalSource.snapshot(&request)?;
///
/// assert_eq!(snapshot.processes.len(), 1);
/// # Ok::<(), procps_core::SourceError>(())
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LocalSource;

/// The process exited while the source read it.
struct Exited;

/// Why the source stopped reading a process.
#[derive(Debug)]
enum Stopped {
    /// The process exited, so the snapshot leaves it out.
    Exited,
    /// The snapshot reached a limit of its budget.
    Budget(SourceError),
}

impl From<Exited> for Stopped {
    fn from(Exited: Exited) -> Self {
        Self::Exited
    }
}

/// Converts the result of one read for `pid` into a field.
fn field<T>(pid: Pid, result: Result<T, darwin_proc::Error>) -> Result<Field<T>, Exited> {
    match result {
        Ok(value) => Ok(Field::Available(value)),
        Err(darwin_proc::Error::Exited { .. }) => Err(Exited),
        Err(darwin_proc::Error::Denied { .. }) => Ok(Field::Denied),
        Err(darwin_proc::Error::Unsupported { .. }) => Ok(Field::Unsupported),
        Err(error) => {
            tracing::debug!(%pid, %error, "read failed");
            Ok(Field::Failed)
        }
    }
}

impl From<SourceError> for Stopped {
    fn from(error: SourceError) -> Self {
        Self::Budget(error)
    }
}

/// A live record must not include fields collected after the process died.
/// A process already observed as a zombie can still supply resource usage.
fn consistent(before: &ProcessInfo, after: &ProcessInfo) -> bool {
    ProcessIdentity::from(before) == ProcessIdentity::from(after)
        && (before.status == Status::Zombie) == (after.status == Status::Zombie)
}

impl LocalSource {
    fn info(
        result: Result<ProcessInfo, darwin_proc::Error>,
    ) -> Result<Option<ProcessInfo>, SourceError> {
        match result {
            Ok(info) => Ok(Some(info)),
            Err(darwin_proc::Error::Exited { .. }) => Ok(None),
            Err(error) => Err(SourceError::ProcessTable(error)),
        }
    }

    fn recheck(
        before: &ProcessInfo,
        spending: &Spending,
        read: impl FnOnce(Pid) -> Result<ProcessInfo, darwin_proc::Error>,
    ) -> Result<bool, SourceError> {
        let later = Self::info(spending.read(|| read(before.pid))?)?;
        Ok(later.is_some_and(|after| consistent(before, &after)))
    }

    fn read_field<T>(
        pid: Pid,
        spending: &Spending,
        read: impl FnOnce(Pid) -> Result<T, darwin_proc::Error>,
    ) -> Result<Field<T>, Stopped> {
        Ok(field(pid, spending.read(|| read(pid))?)?)
    }

    /// Reads the groups that `request` asks for, for the process that `info`
    /// describes.
    fn process(
        info: ProcessInfo,
        request: &SnapshotRequest,
        spending: &Spending,
    ) -> Result<Process, Stopped> {
        let pid = info.pid;
        let mut process = Process::from_identity(
            info,
            Self::read_field(pid, spending, Pid::executable_path)?,
            Self::read_field(pid, spending, Pid::session)?,
        );

        let wants_arguments = request.wants(FieldGroup::Arguments);
        let wants_environment = request.wants(FieldGroup::Environment);

        if wants_arguments || wants_environment {
            let (arguments, environment) = Self::read_field(pid, spending, Pid::arguments)?
                .map(|read| (read.arguments, read.environment))
                .unzip();
            if wants_environment {
                process.environment = Some(Self::environment(pid, &arguments, environment));
            }
            if wants_arguments {
                process.arguments = Some(arguments);
            }
        }

        if request.wants(FieldGroup::Usage) {
            let (resources, counters) =
                Self::read_field(pid, spending, Pid::resource_usage)?.unzip();

            process.usage = Some(Usage {
                task: Self::read_field(pid, spending, Pid::task_info)?,
                resources,
                counters,
            });
        }

        if request.wants(FieldGroup::TaskMemory) {
            process.task_memory = Some(Self::read_field(pid, spending, Pid::task_memory)?);
        }

        if request.wants(FieldGroup::Threads) {
            process.threads = Some(Self::read_field(pid, spending, Pid::threads)?);
        }

        if request.wants(FieldGroup::RegionTotals) || request.wants(FieldGroup::Unique) {
            let read = Self::regions(pid, spending, request.wants(FieldGroup::Regions))?;
            process.regions = RegionRead::from_walk(read, request);
        }

        if request.wants(FieldGroup::FileDescriptors) {
            let descriptors = Self::read_field(pid, spending, Pid::file_descriptors)?;
            process = process.with_file_descriptors(descriptors);
        } else if request.wants(FieldGroup::FileDescriptorCount) {
            let count = Self::read_field(pid, spending, Pid::file_descriptor_count)?;
            process = process.with_file_descriptor_count(count);
        }

        if request.wants(FieldGroup::WorkingDirectory) {
            process.working_directory =
                Some(Self::read_field(pid, spending, Pid::working_directory)?);
        }

        Ok(process)
    }

    /// The walk's bytes are provisional until the entire process is retained.
    fn regions(
        pid: Pid,
        spending: &Spending,
        detailed: bool,
    ) -> Result<Field<RegionCollection>, Stopped> {
        let walk = match spending.read(|| pid.region_walk())? {
            Ok(walk) => walk,
            Err(error) => return Ok(field(pid, Err(error))?),
        };
        Self::collect_regions(pid, spending, detailed, walk)
    }

    fn collect_regions(
        pid: Pid,
        spending: &Spending,
        detailed: bool,
        mut walk: impl Iterator<Item = Result<Region, darwin_proc::Error>>,
    ) -> Result<Field<RegionCollection>, Stopped> {
        let mut regions = RegionCollection::new(detailed);
        let mut retained_bytes = 0;
        while let Some(region) = spending.read(|| walk.next())? {
            match region {
                Ok(region) => {
                    if detailed {
                        retained_bytes += size_of::<Region>();
                        spending.check_additional(retained_bytes)?;
                    }
                    regions.push(region);
                }
                Err(error) => return Ok(field(pid, Err(error))?),
            }
        }

        Ok(Field::Available(regions))
    }

    /// The environment that the source read alongside `arguments` for `pid`.
    ///
    /// macOS 27 withholds the environment of an Apple platform binary from
    /// other processes and returns no strings in its place, or only the first
    /// string if the binary's `argv[0]` is empty. Such an environment of
    /// another process is therefore denied. So is the environment of another
    /// process that really has no strings, or that has one string while the
    /// process's `argv[0]` is empty.
    fn environment(
        pid: Pid,
        arguments: &Field<Vec<OsString>>,
        environment: Field<Vec<OsString>>,
    ) -> Field<Vec<OsString>> {
        let empty_first_argument = arguments
            .available()
            .and_then(|argv| argv.first())
            .is_some_and(|first| first.is_empty());
        let withheld = environment
            .available()
            .is_some_and(|strings| match strings.len() {
                0 => true,
                1 => empty_first_argument,
                _ => false,
            });

        if withheld && pid != Pid::current() {
            return Field::Denied;
        }

        environment
    }

    /// Reads the system statistics.
    fn system(spending: &Spending) -> Result<System, SourceError> {
        Ok(System {
            boot_time: spending
                .read(Host::boot_time)?
                .map_err(SourceError::System)?,
            load_average: spending
                .read(Host::load_average)?
                .map_err(SourceError::System)?,
            memory: spending.read(Host::memory)?.map_err(SourceError::System)?,
            swap: spending.read(Host::swap)?.map_err(SourceError::System)?,
            processors: spending
                .read(Host::processors)?
                .map_err(SourceError::System)?,
            tasks: spending
                .read(Host::task_totals)?
                .map_err(SourceError::System)?,
            users: spending.read(Host::logged_in_users)?,
        })
    }
}

impl ProcessSource for LocalSource {
    fn snapshot(&self, request: &SnapshotRequest) -> Result<Snapshot, SourceError> {
        self.snapshot_within(request, Budget::UNLIMITED)
    }

    #[tracing::instrument(level = "debug", skip(self), err(level = "debug"))]
    fn snapshot_within(
        &self,
        request: &SnapshotRequest,
        budget: Budget,
    ) -> Result<Snapshot, SourceError> {
        let mut spending = Spending::new(budget);
        let taken = SystemTime::now();
        let uptime = spending.read(Host::uptime)?.map_err(SourceError::Clock)?;
        let mut processes = Vec::new();
        let selected = request.selected();
        let targeted = selected.is_some();
        let mut collect = |info, spending: &mut Spending| -> Result<(), SourceError> {
            match Self::process(info, request, spending) {
                Ok(process) => {
                    if !targeted || Self::recheck(&process.info, spending, Pid::info)? {
                        spending.spend(process.estimated_size())?;
                        processes.push(process);
                    }
                }
                Err(Stopped::Exited) => {}
                Err(Stopped::Budget(error)) => return Err(error),
            }
            Ok(())
        };

        if let Some(selected) = selected {
            for pid in selected {
                if let Some(info) = Self::info(spending.read(|| pid.info())?)? {
                    collect(info, &mut spending)?;
                }
            }
        } else {
            for info in spending
                .read(ProcessInfo::all)?
                .map_err(SourceError::ProcessTable)?
            {
                collect(info, &mut spending)?;
            }
            // A single kern.proc.all is much cheaper here than kern.proc.pid
            // for every process. Never widen a restricted request to do this.
            let later: HashMap<_, _> = spending
                .read(ProcessInfo::all)?
                .map_err(SourceError::ProcessTable)?
                .into_iter()
                .map(|info| (info.pid, info))
                .collect();
            processes.retain(|process| {
                let keep = later
                    .get(&process.info.pid)
                    .is_some_and(|after| consistent(&process.info, after));
                if !keep {
                    spending.release(process.estimated_size());
                }
                keep
            });
        }
        let processes = Processes::new(processes)?;

        let system = if request.wants_system() {
            let system = Self::system(&spending)?;
            spending.spend_system(&system)?;
            Some(system)
        } else {
            None
        };
        spending.check()?;

        Ok(Snapshot {
            taken,
            uptime,
            processes,
            system,
        })
    }
}

/// Returns fixed processes and system statistics, for tests.
///
/// A snapshot contains the stored processes that the request selects, in
/// ascending order of process ID, with exactly the groups that the request
/// asks for. A requested group that a stored process lacks is unsupported. The
/// source cannot leave the group as `None`, because `None` means that the
/// request did not ask for the group, and `LocalSource` fills every group that
/// a request asks for.
///
/// ```
/// use std::time::{Duration, SystemTime};
///
/// use darwin_proc::Pid;
/// use procps_core::{Field, FixtureSource, Process, ProcessSource, SnapshotRequest};
///
/// let info = Pid::current().info()?;
/// let process = Process::from_identity(info, Field::Unsupported, Field::Unsupported);
/// let source = FixtureSource::new(
///     SystemTime::UNIX_EPOCH,
///     Duration::ZERO,
///     vec![process.clone()],
/// )?;
///
/// assert_eq!(
///     &*source.snapshot(&SnapshotRequest::default())?.processes,
///     &[process]
/// );
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct FixtureSource {
    taken: SystemTime,
    uptime: Duration,
    processes: Processes,
    system: Option<System>,
}

impl FixtureSource {
    /// A source whose snapshots contain `processes`, and report the time
    /// `taken` and the time since boot `uptime`.
    ///
    /// ```
    /// use std::time::{Duration, SystemTime};
    ///
    /// use procps_core::{FixtureSource, ProcessSource, SnapshotRequest};
    ///
    /// let source = FixtureSource::new(SystemTime::UNIX_EPOCH, Duration::ZERO, Vec::new())?;
    ///
    /// assert_eq!(
    ///     source.snapshot(&SnapshotRequest::default())?.taken,
    ///     SystemTime::UNIX_EPOCH
    /// );
    /// # Ok::<(), procps_core::SourceError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`SourceError::InvalidProcessIds`] for negative or repeated
    /// PIDs.
    pub fn new(
        taken: SystemTime,
        uptime: Duration,
        processes: Vec<Process>,
    ) -> Result<Self, SourceError> {
        Ok(Self {
            taken,
            uptime,
            processes: Processes::new(processes)?,
            system: None,
        })
    }

    /// Adds `system` to the snapshots of requests that ask for the system
    /// statistics.
    ///
    /// ```
    /// use std::time::{Duration, SystemTime};
    ///
    /// use procps_core::{FixtureSource, LocalSource, ProcessSource, SnapshotRequest};
    ///
    /// let request = SnapshotRequest::default().for_processes([]).with_system();
    /// let system = LocalSource.snapshot(&request)?.system;
    /// let source = FixtureSource::new(SystemTime::UNIX_EPOCH, Duration::ZERO, Vec::new())?;
    /// let source = system
    ///     .clone()
    ///     .map_or(source.clone(), |system| source.with_system(system));
    ///
    /// assert_eq!(source.snapshot(&request)?.system, system);
    /// # Ok::<(), procps_core::SourceError>(())
    /// ```
    #[must_use]
    pub fn with_system(mut self, system: System) -> Self {
        self.system = Some(system);
        self
    }
}

impl ProcessSource for FixtureSource {
    fn snapshot(&self, request: &SnapshotRequest) -> Result<Snapshot, SourceError> {
        self.snapshot_within(request, Budget::UNLIMITED)
    }

    fn snapshot_within(
        &self,
        request: &SnapshotRequest,
        budget: Budget,
    ) -> Result<Snapshot, SourceError> {
        let mut spending = Spending::new(budget);
        let mut processes = Vec::new();
        for process in &self.processes {
            spending.check()?;
            if request.selects(process.info.pid) {
                let process = process.limited_to(request);
                spending.spend(process.estimated_size())?;
                processes.push(process);
            }
        }
        let system = self.system.as_ref().filter(|_| request.wants_system());
        if let Some(system) = system {
            spending.spend_system(system)?;
        }
        let snapshot = Snapshot {
            taken: self.taken,
            uptime: self.uptime,
            processes: processes.try_into()?,
            system: system.cloned(),
        };
        spending.check()?;
        Ok(snapshot)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use assert_matches::assert_matches;
    use darwin_proc::{Call, Error, Pid, Protection, Region, ShareMode, Status};
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{LocalSource, SourceError, Spending, Stopped};
    use crate::{Budget, Field, FieldGroup, RegionRead, SnapshotRequest, testing::process};

    #[rstest]
    #[case::unchanged(Status::Running, Status::Running, 0, true)]
    #[case::stopped(Status::Running, Status::Stopped, 0, true)]
    #[case::reused_within_a_tick(Status::Running, Status::Running, 1, false)]
    #[case::became_a_zombie(Status::Running, Status::Zombie, 0, false)]
    #[case::already_a_zombie(Status::Zombie, Status::Zombie, 0, true)]
    fn only_a_consistent_record_survives_revalidation(
        #[case] before: Status,
        #[case] after: Status,
        #[case] micros: u64,
        #[case] keep: bool,
    ) -> Result<(), SourceError> {
        let mut record = process(10, "worker");
        record.info.status = before;
        let mut later = record.info.clone();
        later.status = after;
        later.start_time += Duration::from_micros(micros);
        let spending = Spending::new(Budget::UNLIMITED);
        assert_eq!(
            LocalSource::recheck(&record.info, &spending, |_| Ok(later))?,
            keep
        );
        Ok(())
    }

    #[test]
    fn a_failed_recheck_is_not_an_exit() -> Result<(), SourceError> {
        let info = process(10, "worker").info;
        let spending = Spending::new(Budget::UNLIMITED);
        assert!(!LocalSource::recheck(&info, &spending, |pid| Err(
            Error::Exited { pid }
        ))?);
        assert!(!LocalSource::recheck(&info, &spending, |_| Ok(process(
            11, "worker"
        )
        .info))?);
        assert_matches!(
            LocalSource::recheck(&info, &spending, |_| Err(Error::Os {
                call: Call::ProcessTable,
                source: std::io::ErrorKind::Other.into(),
            })),
            Err(SourceError::ProcessTable(Error::Os { .. }))
        );
        Ok(())
    }

    #[test]
    fn expiry_during_a_selected_read_stops_before_the_next_pid() {
        let now = Instant::now();
        let until = now + Duration::from_secs(1);
        let spending = Spending::new(Budget::UNLIMITED.until(until));
        spending.now.set(Some(now));
        let info = process(10, "worker").info;
        let result = LocalSource::recheck(&info, &spending, |pid| {
            spending.now.set(Some(until));
            Err(Error::Exited { pid })
        });
        assert_matches!(result, Err(SourceError::TimedOut));
        assert_matches!(
            spending.read(|| panic!("read another PID")),
            Err(SourceError::TimedOut)
        );
    }

    #[test]
    fn expiry_during_the_last_region_read_still_times_out() {
        let now = Instant::now();
        let until = now + Duration::from_secs(1);
        let spending = Spending::new(Budget::UNLIMITED.until(until));
        spending.now.set(Some(now));
        let walk = std::iter::from_fn(|| {
            spending.now.set(Some(until));
            None
        });
        assert_matches!(
            LocalSource::collect_regions(Pid::from(10), &spending, true, walk),
            Err(Stopped::Budget(SourceError::TimedOut))
        );
    }

    #[test]
    fn only_retained_regions_reduce_the_remaining_allowance() -> Result<(), SourceError> {
        let region = Region {
            address: 0,
            size: 4096,
            protection: Protection::default(),
            max_protection: Protection::default(),
            share_mode: ShareMode::Private,
            user_tag: 0,
            resident: 4096,
            private_resident: 4096,
            shared_resident: 0,
            shared_now_private: 0,
            swapped_out: 0,
            dirtied: 0,
            reference_count: 1,
            object_id: None,
            is_submap: false,
            is_shared: false,
        };
        let mut record = process(10, "worker");
        let pid = record.info.pid;
        let limit = record.estimated_size() + size_of::<Region>();
        let mut spending = Spending::new(Budget::UNLIMITED.bytes(limit));
        let walk = [
            Ok(region),
            Err(Error::Denied {
                pid,
                call: Call::Regions,
            }),
        ];
        assert_matches!(
            LocalSource::collect_regions(pid, &spending, true, walk.into_iter()),
            Ok(Field::Denied)
        );
        let walk = [Ok(region), Err(Error::Exited { pid })];
        assert_matches!(
            LocalSource::collect_regions(pid, &spending, true, walk.into_iter()),
            Err(Stopped::Exited)
        );
        let regions =
            LocalSource::collect_regions(pid, &spending, true, std::iter::once(Ok(region)))
                .expect("one region fits after both incomplete walks");
        let request = SnapshotRequest::default().with(FieldGroup::Regions);
        record.regions = RegionRead::from_walk(regions, &request);
        spending.spend(record.estimated_size())?;
        let summary = LocalSource::collect_regions(
            pid,
            &spending,
            false,
            [
                Ok(region),
                Ok(Region {
                    address: 4096,
                    ..region
                }),
            ]
            .into_iter(),
        )
        .expect("an aggregate walk needs no additional list storage");
        let request = SnapshotRequest::default().with(FieldGroup::Unique);
        assert_eq!(
            RegionRead::from_walk(summary, &request).unique(),
            Some(Field::Available(8192))
        );
        assert_matches!(
            LocalSource::collect_regions(pid, &spending, true, std::iter::once(Ok(region))),
            Err(Stopped::Budget(SourceError::TooLarge { .. }))
        );
        Ok(())
    }
}
