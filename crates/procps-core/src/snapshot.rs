// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    ffi::OsString,
    os::fd::RawFd,
    path::PathBuf,
    time::{Duration, SystemTime},
};

use darwin_proc::{
    LoadAverage, Memory, Pid, ProcessInfo, ProcessorTicks, Region, ResourceCounters, ResourceUsage,
    ShareMode, Swap, TaskInfo, TaskMemory, TaskTotals, ThreadInfo,
};
use serde::{Deserialize, Serialize};

use crate::{Field, FieldGroup, SnapshotRequest, SourceError, path_field};

/// The processes, and optionally the system statistics, that a source read in
/// one pass.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    /// When the source started reading.
    pub taken: SystemTime,
    /// The time since boot, including time asleep, when the source started
    /// reading. Unlike `taken`, it never decreases, so `top` can measure
    /// the interval between two snapshots with it.
    pub uptime: Duration,
    /// The processes that the request selects, in ascending order of process
    /// ID. A process that exits before the source reads it is left out.
    pub processes: Processes,
    /// The system statistics, if the request asked for them.
    pub system: Option<System>,
}

/// A read-only index of processes by PID. Decoding and `TryFrom` require
/// strictly increasing, non-negative PIDs; [`Self::new`] sorts first.
///
/// ```compile_fail,E0594
/// use darwin_proc::Pid;
/// use procps_core::Snapshot;
/// fn change_pid(snapshot: &mut Snapshot) {
///     snapshot.processes[0].info.pid = Pid::from(1);
/// }
/// ```
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Vec<Process>")]
pub struct Processes(Vec<Process>);

impl TryFrom<Vec<Process>> for Processes {
    type Error = SourceError;

    fn try_from(records: Vec<Process>) -> Result<Self, Self::Error> {
        let mut previous = None;
        for record in &records {
            let pid = record.info.pid;
            if pid.as_raw() < 0 || previous.is_some_and(|last| pid <= last) {
                return Err(SourceError::InvalidProcessIds);
            }
            previous = Some(pid);
        }
        Ok(Self(records))
    }
}

impl Processes {
    /// Indexes records supplied in any order.
    ///
    /// ```
    /// use procps_core::Processes;
    /// assert!(Processes::new(Vec::new())?.is_empty());
    /// # Ok::<(), procps_core::SourceError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`SourceError::InvalidProcessIds`] for negative or repeated
    /// PIDs.
    pub fn new(mut records: Vec<Process>) -> Result<Self, SourceError> {
        records.sort_unstable_by_key(|record| record.info.pid);
        Self::try_from(records)
    }

    /// The position of `pid` in the index, if present.
    ///
    /// ```
    /// use darwin_proc::Pid;
    /// use procps_core::Processes;
    /// assert_eq!(Processes::default().position(Pid::from(1)), None);
    /// ```
    #[must_use]
    pub fn position(&self, pid: Pid) -> Option<usize> {
        self.0
            .binary_search_by_key(&pid, |record| record.info.pid)
            .ok()
    }

    /// The record for `pid`, if present.
    ///
    /// ```
    /// use darwin_proc::Pid;
    /// use procps_core::Processes;
    /// assert_eq!(Processes::default().find(Pid::from(1)), None);
    /// ```
    #[must_use]
    pub fn find(&self, pid: Pid) -> Option<&Process> {
        self.position(pid).map(|index| &self.0[index])
    }
}

impl std::ops::Deref for Processes {
    type Target = [Process];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<'a> IntoIterator for &'a Processes {
    type Item = &'a Process;
    type IntoIter = std::slice::Iter<'a, Process>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl IntoIterator for Processes {
    type Item = Process;
    type IntoIter = std::vec::IntoIter<Process>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl From<Processes> for Vec<Process> {
    fn from(processes: Processes) -> Self {
        processes.0
    }
}

/// A process generation, using Darwin's unrounded start time, not Linux ticks.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ProcessIdentity {
    pid: Pid,
    start_time: SystemTime,
}

impl From<&ProcessInfo> for ProcessIdentity {
    fn from(info: &ProcessInfo) -> Self {
        Self {
            pid: info.pid,
            start_time: info.start_time,
        }
    }
}

/// What a source read about one process.
///
/// The identity is always present. Every other value is `None` when the
/// request did not ask for its [`FieldGroup`](crate::FieldGroup).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Process {
    /// The `kinfo_proc` record, which any user can read for every process.
    pub info: ProcessInfo,
    /// The path of the executable.
    #[serde(with = "path_field")]
    pub executable: Field<PathBuf>,
    /// The session ID.
    pub session: Field<Pid>,
    /// The arguments, starting with `argv[0]`.
    pub arguments: Option<Field<Vec<OsString>>>,
    /// The environment, as `NAME=value` strings.
    pub environment: Option<Field<Vec<OsString>>>,
    /// CPU time, memory and I/O.
    pub usage: Option<Usage>,
    /// The memory by kind. The helper sends it to every user, as Linux shows
    /// every user the sizes in `/proc/<pid>/status`.
    pub task_memory: Option<Field<TaskMemory>>,
    /// The threads.
    pub threads: Option<Field<Vec<ThreadInfo>>>,
    /// The requested sizes and details from one region walk.
    pub regions: RegionRead,
    /// The requested count and details from one descriptor list.
    pub file_descriptors: DescriptorRead,
    /// The working directory.
    #[serde(with = "path_field::optional")]
    pub working_directory: Option<Field<PathBuf>>,
}

impl Process {
    /// A process with only its identity, which is what a source reads for the
    /// default request.
    ///
    /// ```
    /// use darwin_proc::Pid;
    /// use procps_core::{Field, Process};
    ///
    /// let info = Pid::current().info()?;
    /// let process = Process::from_identity(info, Field::Unsupported, Field::Unsupported);
    ///
    /// assert_eq!(process.arguments, None);
    /// # Ok::<(), darwin_proc::Error>(())
    /// ```
    #[must_use]
    pub const fn from_identity(
        info: ProcessInfo,
        executable: Field<PathBuf>,
        session: Field<Pid>,
    ) -> Self {
        Self {
            info,
            executable,
            session,
            arguments: None,
            environment: None,
            usage: None,
            task_memory: None,
            threads: None,
            regions: RegionRead(RegionFields {
                totals: None,
                unique: None,
                details: None,
            }),
            file_descriptors: DescriptorRead(DescriptorFields {
                count: None,
                details: None,
            }),
            working_directory: None,
        }
    }
}

impl Process {
    /// This process with exactly the groups that `request` asks for. A
    /// requested group that the process lacks is unsupported. Only clone
    /// the requested data, particularly when the fixture has full lists.
    pub(crate) fn limited_to(&self, request: &SnapshotRequest) -> Self {
        let wants = |group| request.wants(group);
        let unsupported = Usage {
            task: Field::Unsupported,
            resources: Field::Unsupported,
            counters: Field::Unsupported,
        };

        Self {
            info: self.info.clone(),
            executable: self.executable.clone(),
            session: self.session,
            arguments: requested(self.arguments.as_ref(), wants(FieldGroup::Arguments)),
            environment: requested(self.environment.as_ref(), wants(FieldGroup::Environment)),
            usage: wants(FieldGroup::Usage).then_some(self.usage.unwrap_or(unsupported)),
            task_memory: requested(self.task_memory.as_ref(), wants(FieldGroup::TaskMemory)),
            threads: requested(self.threads.as_ref(), wants(FieldGroup::Threads)),
            regions: RegionRead(RegionFields {
                totals: requested(
                    self.regions.totals().as_ref(),
                    wants(FieldGroup::RegionTotals),
                ),
                unique: requested(self.regions.unique().as_ref(), wants(FieldGroup::Unique)),
                details: requested(self.regions.details(), wants(FieldGroup::Regions)),
            }),
            file_descriptors: DescriptorRead(DescriptorFields {
                count: requested(
                    self.file_descriptors.count().as_ref(),
                    wants(FieldGroup::FileDescriptorCount),
                ),
                details: requested(
                    self.file_descriptors.details(),
                    wants(FieldGroup::FileDescriptors),
                ),
            }),
            working_directory: requested(
                self.working_directory.as_ref(),
                wants(FieldGroup::WorkingDirectory),
            ),
        }
    }
}

fn requested<T: Clone>(field: Option<&Field<T>>, wanted: bool) -> Option<Field<T>> {
    wanted.then(|| field.cloned().unwrap_or(Field::Unsupported))
}

impl Process {
    /// This process with `regions` and their totals.
    ///
    /// ```
    /// use darwin_proc::Pid;
    /// use procps_core::{Field, Process, RegionTotals};
    ///
    /// let info = Pid::current().info()?;
    /// let process = Process::from_identity(info, Field::Unsupported, Field::Unsupported)
    ///     .with_regions(Field::Available(Vec::new()));
    ///
    /// assert_eq!(
    ///     process.regions.totals(),
    ///     Some(Field::Available(RegionTotals {
    ///         executable: 0,
    ///         private_writable: 0
    ///     }))
    /// );
    /// # Ok::<(), darwin_proc::Error>(())
    /// ```
    #[must_use]
    pub fn with_regions(self, regions: Field<Vec<Region>>) -> Self {
        let summary = regions
            .as_ref()
            .map(|regions| RegionCollection::summarise(regions));
        Self {
            regions: RegionRead(RegionFields {
                totals: Some(summary.as_ref().map(|walk| walk.totals)),
                unique: Some(summary.map(|walk| walk.unique)),
                details: Some(regions),
            }),
            ..self
        }
    }

    /// This process with the public sizes and private resident bytes, without
    /// details.
    ///
    /// ```
    /// use darwin_proc::Pid;
    /// use procps_core::{Field, Process};
    ///
    /// let process = Process::from_identity(Pid::current().info()?, Field::Denied, Field::Denied)
    ///     .with_region_totals(Field::Unsupported, Field::Denied);
    /// assert_eq!(process.regions.details(), None);
    /// # Ok::<(), darwin_proc::Error>(())
    /// ```
    #[must_use]
    pub fn with_region_totals(self, totals: Field<RegionTotals>, unique: Field<u64>) -> Self {
        Self {
            regions: RegionRead(RegionFields {
                totals: Some(totals),
                unique: Some(unique),
                details: None,
            }),
            ..self
        }
    }

    /// This process with `descriptors` and their number.
    ///
    /// ```
    /// use darwin_proc::Pid;
    /// use procps_core::{Field, Process};
    ///
    /// let info = Pid::current().info()?;
    /// let process = Process::from_identity(info, Field::Unsupported, Field::Unsupported)
    ///     .with_file_descriptors(Field::Available(vec![0, 1, 2]));
    ///
    /// assert_eq!(process.file_descriptors.count(), Some(Field::Available(3)));
    /// # Ok::<(), darwin_proc::Error>(())
    /// ```
    #[must_use]
    pub fn with_file_descriptors(self, descriptors: Field<Vec<RawFd>>) -> Self {
        Self {
            file_descriptors: DescriptorRead(DescriptorFields {
                count: Some(descriptors.as_ref().map(Vec::len)),
                details: Some(descriptors),
            }),
            ..self
        }
    }

    /// This process with the number of open file descriptors, without their
    /// list.
    ///
    /// ```
    /// use darwin_proc::Pid;
    /// use procps_core::{Field, Process};
    ///
    /// let process = Process::from_identity(Pid::current().info()?, Field::Denied, Field::Denied)
    ///     .with_file_descriptor_count(Field::Available(4));
    /// assert_eq!(process.file_descriptors.details(), None);
    /// # Ok::<(), darwin_proc::Error>(())
    /// ```
    #[must_use]
    pub fn with_file_descriptor_count(self, count: Field<usize>) -> Self {
        Self {
            file_descriptors: DescriptorRead(DescriptorFields {
                count: Some(count),
                details: None,
            }),
            ..self
        }
    }

    /// An estimate of the memory that this process's retained values use.
    pub(crate) fn estimated_size(&self) -> usize {
        /// The memory that `strings` use.
        fn strings(strings: Option<&Field<Vec<OsString>>>) -> usize {
            strings.and_then(Field::available).map_or(0, |strings| {
                strings
                    .iter()
                    .map(|string| size_of::<OsString>() + string.len())
                    .sum()
            })
        }

        /// The memory that the items of `list` use.
        fn list<T>(list: Option<&Field<Vec<T>>>) -> usize {
            list.and_then(Field::available)
                .map_or(0, |list| list.len() * size_of::<T>())
        }

        let path = |path: Option<&Field<PathBuf>>| {
            path.and_then(Field::available)
                .map_or(0, |path| path.as_os_str().len())
        };

        let thread_names = self
            .threads
            .as_ref()
            .and_then(Field::available)
            .map_or(0, |threads| {
                threads.iter().map(|thread| thread.name.len()).sum()
            });

        size_of::<Self>()
            + self.info.comm.len()
            + size_of_val(self.info.credentials.groups.as_slice())
            + path(Some(&self.executable))
            + strings(self.arguments.as_ref())
            + strings(self.environment.as_ref())
            + list(self.threads.as_ref())
            + thread_names
            + list(self.regions.details())
            + list(self.file_descriptors.details())
            + path(self.working_directory.as_ref())
    }
}

/// The totals of a process's memory regions. procps-ng's `trs`, `drs` and
/// `size` columns and `top`'s `CODE` and `DATA` fields use them. The regions
/// that map a submap, such as the shared cache of system libraries, are left
/// out.
///
/// ```
/// use darwin_proc::Pid;
/// use procps_core::RegionTotals;
///
/// let totals = RegionTotals::from(Pid::current().regions()?.as_slice());
///
/// assert!(totals.executable > 0);
/// # Ok::<(), darwin_proc::Error>(())
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RegionTotals {
    /// The size of the executable regions, which contain code.
    pub executable: u64,
    /// The size of the private writable regions, which contain data and
    /// stacks. procps-ng's `size` is Linux's `VmData` plus `VmStk`, which count
    /// only private writable mappings, so the regions that Darwin reports as
    /// shared are left out.
    pub private_writable: u64,
}

impl From<&[Region]> for RegionTotals {
    fn from(regions: &[Region]) -> Self {
        RegionCollection::summarise(regions).totals
    }
}

/// The sums from one walk. An aggregate-only walk never allocates the list.
#[derive(Debug, Default)]
pub(crate) struct RegionCollection {
    totals: RegionTotals,
    unique: u64,
    details: Option<Vec<Region>>,
}

impl RegionCollection {
    pub(crate) fn new(detailed: bool) -> Self {
        Self {
            details: detailed.then(Vec::new),
            ..Self::default()
        }
    }

    pub(crate) fn push(&mut self, region: Region) {
        self.include(&region);
        if let Some(details) = &mut self.details {
            details.push(region);
        }
    }

    fn include(&mut self, region: &Region) {
        if region.is_submap {
            return;
        }
        if region.protection.is_executable() {
            self.totals.executable = self.totals.executable.saturating_add(region.size);
        }
        let shared = matches!(
            region.share_mode,
            ShareMode::Shared | ShareMode::TrueShared | ShareMode::SharedAliased
        );
        if region.protection.is_writable() && !shared {
            self.totals.private_writable = self.totals.private_writable.saturating_add(region.size);
        }
        self.unique = self.unique.saturating_add(region.private_resident);
    }

    fn summarise(regions: &[Region]) -> Self {
        let mut summary = Self::default();
        for region in regions {
            summary.include(region);
        }
        summary
    }
}

/// The requested public sizes, private resident bytes and region list from a
/// single walk. [`Process::with_regions`] computes both aggregates from the
/// list.
///
/// ```compile_fail
/// use procps_core::{Field, RegionRead};
/// fn replace_uss(read: &mut RegionRead) {
///     read.0.unique = Some(Field::Available(1));
/// }
/// ```
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "RegionFields")]
pub struct RegionRead(RegionFields);

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct RegionFields {
    totals: Option<Field<RegionTotals>>,
    unique: Option<Field<u64>>,
    details: Option<Field<Vec<Region>>>,
}

impl TryFrom<RegionFields> for RegionRead {
    type Error = &'static str;

    fn try_from(fields: RegionFields) -> Result<Self, Self::Error> {
        if let Some(Field::Available(regions)) = &fields.details {
            let summary = RegionCollection::summarise(regions);
            if fields.totals != Some(Field::Available(summary.totals))
                || fields.unique != Some(Field::Available(summary.unique))
            {
                return Err("the region totals do not match the regions");
            }
        }
        Ok(Self(fields))
    }
}

impl RegionRead {
    pub(crate) fn from_walk(read: Field<RegionCollection>, request: &SnapshotRequest) -> Self {
        let totals = request
            .wants(FieldGroup::RegionTotals)
            .then(|| read.as_ref().map(|walk| walk.totals));
        let unique = request
            .wants(FieldGroup::Unique)
            .then(|| read.as_ref().map(|walk| walk.unique));
        let detailed = request.wants(FieldGroup::Regions);
        let details = match read {
            Field::Available(walk) => walk.details.map(Field::Available),
            Field::Denied => detailed.then_some(Field::Denied),
            Field::Unsupported => detailed.then_some(Field::Unsupported),
            Field::Failed => detailed.then_some(Field::Failed),
        };
        Self(RegionFields {
            totals,
            unique,
            details,
        })
    }

    pub(crate) fn withhold(&mut self) {
        *self = Self(RegionFields {
            totals: self.0.totals,
            unique: self.0.unique.map(|_| Field::Denied),
            details: self.0.details.as_ref().map(|_| Field::Denied),
        });
    }

    /// The executable and private writable sizes, visible to every user.
    ///
    /// ```
    /// use darwin_proc::Pid;
    /// use procps_core::{Field, Process, RegionTotals};
    /// let process = Process::from_identity(Pid::current().info()?, Field::Denied, Field::Denied)
    ///     .with_regions(Field::Available(vec![]));
    /// assert_eq!(
    ///     process.regions.totals(),
    ///     Some(Field::Available(RegionTotals::default()))
    /// );
    /// # Ok::<(), darwin_proc::Error>(())
    /// ```
    #[must_use]
    pub const fn totals(&self) -> Option<Field<RegionTotals>> {
        self.0.totals
    }

    /// The private resident bytes (USS), visible only to the owner and root.
    ///
    /// ```
    /// use darwin_proc::Pid;
    /// use procps_core::{Field, Process};
    /// let process = Process::from_identity(Pid::current().info()?, Field::Denied, Field::Denied)
    ///     .with_regions(Field::Available(vec![]));
    /// assert_eq!(process.regions.unique(), Some(Field::Available(0)));
    /// # Ok::<(), darwin_proc::Error>(())
    /// ```
    #[must_use]
    pub const fn unique(&self) -> Option<Field<u64>> {
        self.0.unique
    }

    /// The regions in address order, visible only to the owner and root.
    ///
    /// ```
    /// use darwin_proc::Pid;
    /// use procps_core::{Field, Process};
    /// let process = Process::from_identity(Pid::current().info()?, Field::Denied, Field::Denied)
    ///     .with_regions(Field::Denied);
    /// assert_eq!(process.regions.details(), Some(&Field::Denied));
    /// # Ok::<(), darwin_proc::Error>(())
    /// ```
    #[must_use]
    pub const fn details(&self) -> Option<&Field<Vec<Region>>> {
        self.0.details.as_ref()
    }
}

/// The count and optional list of open file descriptors from one read.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "DescriptorFields")]
pub struct DescriptorRead(DescriptorFields);

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct DescriptorFields {
    count: Option<Field<usize>>,
    details: Option<Field<Vec<RawFd>>>,
}

impl TryFrom<DescriptorFields> for DescriptorRead {
    type Error = &'static str;

    fn try_from(fields: DescriptorFields) -> Result<Self, Self::Error> {
        if let Some(Field::Available(descriptors)) = &fields.details
            && fields.count != Some(Field::Available(descriptors.len()))
        {
            return Err("the descriptor count does not match the descriptors");
        }
        Ok(Self(fields))
    }
}

impl DescriptorRead {
    pub(crate) fn withhold(&mut self) {
        *self = Self(DescriptorFields {
            count: self.0.count,
            details: self.0.details.as_ref().map(|_| Field::Denied),
        });
    }

    /// The number of open descriptors, visible to every user.
    ///
    /// ```
    /// use darwin_proc::Pid;
    /// use procps_core::{Field, Process};
    /// let process = Process::from_identity(Pid::current().info()?, Field::Denied, Field::Denied)
    ///     .with_file_descriptors(Field::Available(vec![0, 1, 7]));
    /// assert_eq!(process.file_descriptors.count(), Some(Field::Available(3)));
    /// # Ok::<(), darwin_proc::Error>(())
    /// ```
    #[must_use]
    pub const fn count(&self) -> Option<Field<usize>> {
        self.0.count
    }

    /// The descriptors in ascending order, visible only to the owner and root.
    ///
    /// ```
    /// use darwin_proc::Pid;
    /// use procps_core::{Field, Process};
    /// let process = Process::from_identity(Pid::current().info()?, Field::Denied, Field::Denied)
    ///     .with_file_descriptors(Field::Denied);
    /// assert_eq!(process.file_descriptors.details(), Some(&Field::Denied));
    /// # Ok::<(), darwin_proc::Error>(())
    /// ```
    #[must_use]
    pub const fn details(&self) -> Option<&Field<Vec<RawFd>>> {
        self.0.details.as_ref()
    }
}

/// A process's CPU time, memory and I/O, from `PROC_PIDTASKINFO` and
/// `proc_pid_rusage`, which need the same permission. For a zombie, only
/// `proc_pid_rusage` succeeds, and procps-ng shows a zombie's CPU time, so each
/// call has its own field. The result of `proc_pid_rusage` fills two fields, so
/// that the helper can withhold the counters and still send the rest.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// What `PROC_PIDTASKINFO` reports.
    pub task: Field<TaskInfo>,
    /// The CPU time, wakeups, page-ins and memory sizes that
    /// `proc_pid_rusage` reports.
    pub resources: Field<ResourceUsage>,
    /// The disk I/O, instruction, cycle and energy counters that
    /// `proc_pid_rusage` reports. The helper sends them only to the process's
    /// owner and to root.
    pub counters: Field<ResourceCounters>,
}

/// The system statistics for `top`'s summary area.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct System {
    /// When the system booted.
    pub boot_time: SystemTime,
    /// The load averages.
    pub load_average: LoadAverage,
    /// The physical memory.
    pub memory: Memory,
    /// The swap space.
    pub swap: Swap,
    /// Each processor's ticks.
    pub processors: Vec<ProcessorTicks>,
    /// The numbers of tasks and threads.
    pub tasks: TaskTotals,
    /// The number of login sessions.
    pub users: usize,
}
