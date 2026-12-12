// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Takes snapshots from the fixture and local sources.

use std::{
    ffi::OsString,
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime},
};

use assert_matches::assert_matches;
use darwin_proc::{Pid, ProcessInfo};
use pretty_assertions::assert_eq;
use procps_core::{
    Budget, Field, FieldGroup, FixtureSource, HelperOrLocal, LocalSource, Process, ProcessSource,
    Snapshot, SnapshotRequest, Source, SourceError, Usage, helper::HelperSource,
};
use rstest::rstest;

/// The name of `field`'s variant.
const fn outcome<T>(field: &Field<T>) -> &'static str {
    match field {
        Field::Available(_) => "available",
        Field::Denied => "denied",
        Field::Unsupported => "unsupported",
        Field::Failed => "failed",
    }
}

/// The outcome of each optional group of `process`, in [`FieldGroup::ALL`]
/// order: `None` for a group that the source did not read. The usage group
/// has the outcomes of its three fields, separated by slashes.
fn outcomes(process: &Process) -> [Option<String>; FieldGroup::ALL.len()] {
    fn one<T>(field: Option<&Field<T>>) -> Option<String> {
        field.map(|field| outcome(field).to_owned())
    }

    [
        one(process.arguments.as_ref()),
        one(process.environment.as_ref()),
        process.usage.as_ref().map(|usage| {
            format!(
                "{}/{}/{}",
                outcome(&usage.task),
                outcome(&usage.resources),
                outcome(&usage.counters)
            )
        }),
        one(process.threads.as_ref()),
        one(process.regions.details()),
        one(process.file_descriptors.details()),
        one(process.working_directory.as_ref()),
        one(process.task_memory.as_ref()),
        one(process.regions.totals().as_ref()),
        one(process.regions.unique().as_ref()),
        one(process.file_descriptors.count().as_ref()),
    ]
}

/// `outcomes` for a process in which every group has the outcome `kind`.
fn every_group(kind: &str) -> [Option<String>; FieldGroup::ALL.len()] {
    let mut groups = [(); FieldGroup::ALL.len()].map(|()| Some(kind.to_owned()));
    groups[2] = Some(format!("{kind}/{kind}/{kind}"));
    groups
}

/// A request for every group of `pids`.
fn everything_for(pids: impl IntoIterator<Item = Pid>) -> SnapshotRequest {
    FieldGroup::ALL
        .into_iter()
        .fold(SnapshotRequest::default(), SnapshotRequest::with)
        .for_processes(pids)
}

/// A fixture process with `pid` and a `Field` in every group.
fn fixture_process(pid: i32) -> Result<Process, darwin_proc::Error> {
    let info = ProcessInfo {
        pid: Pid::from(pid),
        ..Pid::current().info()?
    };

    Ok(Process {
        arguments: Some(Field::Available(vec![OsString::from("sleep")])),
        environment: Some(Field::Available(Vec::new())),
        usage: Some(Usage {
            task: Field::Denied,
            resources: Field::Denied,
            counters: Field::Denied,
        }),
        task_memory: Some(Field::Denied),
        threads: Some(Field::Available(Vec::new())),
        working_directory: Some(Field::Available(PathBuf::from("/"))),
        ..Process::from_identity(info, Field::Unsupported, Field::Available(Pid::from(pid)))
    }
    .with_regions(Field::Unsupported)
    .with_file_descriptors(Field::Available(vec![0, 1, 2])))
}

#[rstest]
#[case::negative(-7, 7)]
#[case::same_pid(7, 7)]
fn a_fixture_rejects_ambiguous_process_ids(#[case] first: i32, #[case] second: i32) {
    use procps_core::testing::process;

    let mut later = process(second, "later");
    later.info.start_time += Duration::from_micros(1);
    assert_matches!(
        FixtureSource::new(
            SystemTime::UNIX_EPOCH,
            Duration::ZERO,
            vec![process(first, "first"), later]
        ),
        Err(SourceError::InvalidProcessIds)
    );
}

#[test]
fn a_fixture_indexes_zero_but_not_the_parent_sentinel() -> Result<(), SourceError> {
    use procps_core::testing::process;

    let mut kernel = process(0, "kernel_task");
    kernel.info.ppid = Pid::from(-1);
    let last = process(i32::MAX, "last");
    let fixture = FixtureSource::new(
        SystemTime::UNIX_EPOCH,
        Duration::ZERO,
        vec![last.clone(), kernel.clone()],
    )?;
    let snapshot = fixture.snapshot(&SnapshotRequest::default())?;
    assert_eq!(
        [-1, 0, 1, i32::MAX].map(|pid| snapshot.processes.find(Pid::from(pid))),
        [None, Some(&kernel), None, Some(&last)]
    );
    Ok(())
}

#[test]
fn a_fixture_returns_the_selected_processes_in_order() -> Result<(), Box<dyn std::error::Error>> {
    let taken = SystemTime::UNIX_EPOCH + Duration::from_hours(500_000);
    let [ten, twenty, thirty] = [
        fixture_process(10)?,
        fixture_process(20)?,
        fixture_process(30)?,
    ];
    let uptime = Duration::from_hours(1);
    let source = FixtureSource::new(taken, uptime, vec![thirty.clone(), ten.clone(), twenty])?;
    let request = everything_for([Pid::from(30), Pid::from(10)]);

    assert_eq!(
        source.snapshot(&request)?,
        Snapshot {
            taken,
            uptime,
            processes: vec![ten, thirty].try_into()?,
            system: None,
        }
    );

    Ok(())
}

#[test]
fn a_fixture_leaves_out_the_groups_that_the_request_did_not_ask_for()
-> Result<(), Box<dyn std::error::Error>> {
    let source = FixtureSource::new(
        SystemTime::UNIX_EPOCH,
        Duration::ZERO,
        vec![fixture_process(10)?],
    )?;
    let request = SnapshotRequest::default()
        .with(FieldGroup::Arguments)
        .with(FieldGroup::Regions);
    let snapshot = source.snapshot(&request)?;
    let processes: Vec<_> = snapshot.processes.iter().map(outcomes).collect();

    assert_eq!(
        processes,
        vec![[
            Some("available".to_owned()),
            None,
            None,
            None,
            Some("unsupported".to_owned()),
            None,
            None,
            None,
            Some("unsupported".to_owned()),
            Some("unsupported".to_owned()),
            None,
        ]]
    );

    Ok(())
}

#[rstest]
#[case::available(Field::Available(vec![]), Field::Available(vec![0, 1, 2, 7]))]
#[case::denied(Field::Denied, Field::Denied)]
#[case::unsupported(Field::Unsupported, Field::Unsupported)]
#[case::failed(Field::Failed, Field::Failed)]
fn a_fixture_projects_aggregates_without_the_lists(
    #[case] regions: Field<Vec<darwin_proc::Region>>,
    #[case] descriptors: Field<Vec<i32>>,
) -> Result<(), Box<dyn std::error::Error>> {
    let expected_count = descriptors.as_ref().map(Vec::len);
    let full = procps_core::testing::process(10, "sleep")
        .with_regions(regions)
        .with_file_descriptors(descriptors);
    let totals = full.regions.totals();
    let unique = full.regions.unique();
    let count = Some(expected_count);
    assert_eq!(full.file_descriptors.count(), count);
    let source = FixtureSource::new(SystemTime::UNIX_EPOCH, Duration::ZERO, vec![full.clone()])?;
    let aggregates = SnapshotRequest::default()
        .with(FieldGroup::RegionTotals)
        .with(FieldGroup::Unique)
        .with(FieldGroup::FileDescriptorCount);
    for (request, expected) in [
        (
            SnapshotRequest::default().with(FieldGroup::RegionTotals),
            (totals, None, None),
        ),
        (
            SnapshotRequest::default().with(FieldGroup::Unique),
            (None, unique, None),
        ),
        (
            SnapshotRequest::default().with(FieldGroup::FileDescriptorCount),
            (None, None, count),
        ),
        (aggregates.clone(), (totals, unique, count)),
    ] {
        let snapshot = source.snapshot(&request)?;
        let process = &snapshot.processes[0];
        assert_eq!(
            (
                process.regions.totals(),
                process.regions.unique(),
                process.file_descriptors.count()
            ),
            expected
        );
        assert_eq!(
            (
                process.regions.details(),
                process.file_descriptors.details()
            ),
            (None, None)
        );
    }
    for request in [SnapshotRequest::default(), aggregates] {
        let request = request
            .with(FieldGroup::Regions)
            .with(FieldGroup::FileDescriptors);
        assert_eq!(
            &*source.snapshot(&request)?.processes,
            std::slice::from_ref(&full)
        );
    }
    Ok(())
}

#[test]
fn a_fixture_with_only_aggregates_keeps_them_when_details_are_unsupported()
-> Result<(), Box<dyn std::error::Error>> {
    let process = procps_core::testing::process(10, "sleep")
        .with_region_totals(
            Field::Available(procps_core::RegionTotals::default()),
            Field::Denied,
        )
        .with_file_descriptor_count(Field::Available(4));
    let source = FixtureSource::new(
        SystemTime::UNIX_EPOCH,
        Duration::ZERO,
        vec![process.clone()],
    )?;
    let request = SnapshotRequest::default()
        .with(FieldGroup::Regions)
        .with(FieldGroup::FileDescriptors);
    let snapshot = source.snapshot(&request)?;
    let read = &snapshot.processes[0];
    assert_eq!(
        (read.linux_sizes(), read.file_descriptors.count()),
        (process.linux_sizes(), Some(Field::Available(4)))
    );
    assert_eq!(
        (read.regions.details(), read.file_descriptors.details()),
        (Some(&Field::Unsupported), Some(&Field::Unsupported))
    );
    Ok(())
}

#[test]
fn this_process_has_a_value_in_every_group() -> Result<(), Box<dyn std::error::Error>> {
    let snapshot = LocalSource.snapshot(&everything_for([Pid::current()]))?;
    let processes: Vec<_> = snapshot
        .processes
        .iter()
        .map(|process| (process.info.pid, outcomes(process)))
        .collect();

    assert_eq!(
        (processes, snapshot.system),
        (vec![(Pid::current(), every_group("available"))], None)
    );

    Ok(())
}

#[test]
fn another_users_process_has_only_its_identity() -> Result<(), Box<dyn std::error::Error>> {
    let snapshot = LocalSource.snapshot(&everything_for([Pid::from(1)]))?;
    let processes: Vec<_> = snapshot
        .processes
        .iter()
        .map(|process| {
            (
                process.executable.clone(),
                process.session,
                outcomes(process),
            )
        })
        .collect();

    assert_eq!(
        processes,
        vec![(
            Field::Available(PathBuf::from("/sbin/launchd")),
            Field::Available(Pid::from(1)),
            every_group("denied")
        )]
    );

    Ok(())
}

#[test]
fn an_exited_process_is_left_out() -> Result<(), Box<dyn std::error::Error>> {
    let mut child = Command::new("/usr/bin/true").spawn()?;
    let pid = Pid::from(i32::try_from(child.id())?);
    child.wait()?;

    let snapshot = LocalSource.snapshot(&everything_for([pid]))?;

    assert_eq!(snapshot.processes, procps_core::Processes::default());

    Ok(())
}

#[test]
fn a_default_snapshot_lists_every_process_with_only_its_identity()
-> Result<(), Box<dyn std::error::Error>> {
    let snapshot = LocalSource.snapshot(&SnapshotRequest::default())?;
    let this_process = snapshot.processes.find(Pid::current()).map(outcomes);
    let ascending = snapshot
        .processes
        .windows(2)
        .all(|pair| pair[0].info.pid < pair[1].info.pid);

    assert_eq!(
        (this_process, ascending, snapshot.system.is_some()),
        (Some([const { None }; FieldGroup::ALL.len()]), true, false)
    );

    Ok(())
}

#[test]
fn a_snapshot_reads_the_system_statistics_on_request() -> Result<(), Box<dyn std::error::Error>> {
    let request = SnapshotRequest::default()
        .for_processes([Pid::current()])
        .with_system();
    let system = LocalSource.snapshot(&request)?.system;

    assert_eq!(
        system.map(|system| system.boot_time),
        Some(darwin_proc::Host::boot_time()?)
    );

    Ok(())
}

#[test]
fn a_zombie_keeps_its_resource_usage() -> Result<(), Box<dyn std::error::Error>> {
    let mut child = Command::new("/usr/bin/true").spawn()?;
    let pid = Pid::from(i32::try_from(child.id())?);

    // Wait without reaping, so that the child stays a zombie.
    while pid.info()?.status != darwin_proc::Status::Zombie {
        std::thread::yield_now();
    }

    let request = SnapshotRequest::default()
        .with(FieldGroup::Usage)
        .for_processes([pid]);
    let snapshot = LocalSource.snapshot(&request);
    child.wait()?;
    let usage: Vec<_> = snapshot?
        .processes
        .iter()
        .map(|process| outcomes(process)[2].clone())
        .collect();

    assert_eq!(
        usage,
        vec![Some("unsupported/available/available".to_owned())]
    );

    Ok(())
}

/// The variable that makes [`helper_waits_until_its_input_closes`] wait.
const HELPER: &str = "PROCPS_CORE_SOURCES_HELPER";

/// Runs as the child of [`environments_are_read_or_denied`]. This test binary
/// is not an Apple platform binary, so macOS returns its environment.
#[test]
#[ignore = "runs only as a child of another test"]
fn helper_waits_until_its_input_closes() -> std::io::Result<()> {
    if std::env::var_os(HELPER).is_some() {
        std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink())?;
    }

    Ok(())
}

/// A child that waits until its standard input closes.
enum Child {
    /// `/bin/cat`, an Apple platform binary, with `argv[0]` set to `arg0`.
    PlatformBinary { arg0: &'static str },
    /// This test binary, running [`helper_waits_until_its_input_closes`].
    TestBinary,
}

/// The environment of `child`, as `LocalSource` reads it: the strings of an
/// available environment, or `None` for a denied one. Any other outcome is an
/// error.
fn environment_of(child: &Child) -> Result<Option<Vec<OsString>>, Box<dyn std::error::Error>> {
    let mut command = match child {
        Child::PlatformBinary { arg0 } => {
            let mut command = Command::new("/bin/cat");
            command
                .arg0(arg0)
                .env_clear()
                .env("FIRST", "1")
                .env("SECOND", "2");
            command
        }
        Child::TestBinary => {
            let mut command = Command::new(std::env::current_exe()?);
            command
                .args([
                    "--ignored",
                    "--exact",
                    "helper_waits_until_its_input_closes",
                ])
                .env_clear()
                .env(HELPER, "1");
            command
        }
    };
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let pid = Pid::from(i32::try_from(child.id())?);
    let request = SnapshotRequest::default()
        .with(FieldGroup::Environment)
        .for_processes([pid]);
    let snapshot = LocalSource.snapshot(&request);
    drop(child.stdin.take());
    child.wait()?;

    let environments: Vec<_> = snapshot?
        .processes
        .into_iter()
        .map(|process| process.environment)
        .collect();

    match &environments[..] {
        [Some(Field::Available(environment))] => Ok(Some(environment.clone())),
        [Some(Field::Denied)] => Ok(None),
        other => Err(format!("unexpected environments: {other:?}").into()),
    }
}

#[rstest]
// macOS 27 withholds the environment of Apple's platform binaries from other
// processes, and macOS 26 returns it.
#[case::platform_binary(
    Child::PlatformBinary { arg0: "cat" },
    &[None, Some(&["FIRST=1", "SECOND=2"][..])],
)]
// With an empty `argv[0]`, macOS 27 also returns the first variable, which
// `LocalSource` reports as denied.
#[case::platform_binary_with_an_empty_first_argument(
    Child::PlatformBinary { arg0: "" },
    &[None, Some(&["FIRST=1", "SECOND=2"][..])],
)]
#[case::test_binary(Child::TestBinary, &[Some(&["PROCPS_CORE_SOURCES_HELPER=1"][..])])]
fn environments_are_read_or_denied(
    #[case] child: Child,
    #[case] expected: &[Option<&[&str]>],
) -> Result<(), Box<dyn std::error::Error>> {
    let environment = environment_of(&child)?;
    let expected: Vec<Option<Vec<OsString>>> = expected
        .iter()
        .map(|strings| strings.map(|strings| strings.iter().map(OsString::from).collect()))
        .collect();

    assert!(
        expected.contains(&environment),
        "{environment:?} is not one of {expected:?}"
    );

    Ok(())
}

#[test]
fn a_fixture_reports_a_requested_group_that_it_lacks_as_unsupported()
-> Result<(), Box<dyn std::error::Error>> {
    let info = Pid::current().info()?;
    let process = Process::from_identity(info, Field::Unsupported, Field::Unsupported);
    let source = FixtureSource::new(SystemTime::UNIX_EPOCH, Duration::ZERO, vec![process])?;
    let request = SnapshotRequest::default()
        .with(FieldGroup::Arguments)
        .with(FieldGroup::Usage);
    let processes: Vec<_> = source
        .snapshot(&request)?
        .processes
        .iter()
        .map(outcomes)
        .collect();

    assert_eq!(
        processes,
        vec![[
            Some("unsupported".to_owned()),
            None,
            Some("unsupported/unsupported/unsupported".to_owned()),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        ]]
    );

    Ok(())
}

/// What a budget allows a snapshot.
#[derive(Clone, Copy, Debug)]
enum Allowance {
    Unlimited,
    /// A deadline that has already passed.
    NoTime,
    OneByte,
}

/// How a snapshot within a budget ended.
#[derive(Debug, PartialEq)]
enum Ending {
    Taken(Vec<Pid>),
    TimedOut,
    TooLarge(usize),
}

#[rstest]
#[case::unlimited(Allowance::Unlimited, Ending::Taken(vec![Pid::current()]))]
#[case::no_time(Allowance::NoTime, Ending::TimedOut)]
#[case::one_byte(Allowance::OneByte, Ending::TooLarge(1))]
fn a_snapshot_stays_within_its_budget(
    #[case] allowance: Allowance,
    #[case] expected: Ending,
) -> Result<(), Box<dyn std::error::Error>> {
    let budget = match allowance {
        Allowance::Unlimited => Budget::UNLIMITED,
        Allowance::NoTime => Budget::UNLIMITED.until(Instant::now()),
        Allowance::OneByte => Budget::UNLIMITED.bytes(1),
    };

    let ending = match LocalSource.snapshot_within(&everything_for([Pid::current()]), budget) {
        Ok(snapshot) => Ending::Taken(
            snapshot
                .processes
                .iter()
                .map(|process| process.info.pid)
                .collect(),
        ),
        Err(SourceError::TimedOut) => Ending::TimedOut,
        Err(SourceError::TooLarge { limit }) => Ending::TooLarge(limit),
        Err(error) => return Err(error.into()),
    };

    assert_eq!(ending, expected);

    Ok(())
}

#[rstest]
#[case::local(Source::Local(LocalSource))]
#[case::helper_or_local(Source::HelperOrLocal(HelperOrLocal::new(HelperSource::new(
    "/nonexistent/helper.sock"
))))]
fn a_source_that_reads_locally_applies_the_budget(#[case] source: Source) {
    let result = source
        .snapshot_within(
            &everything_for([Pid::current()]),
            Budget::UNLIMITED.bytes(1),
        )
        .map(|snapshot| snapshot.processes.len());

    assert_matches!(result, Err(SourceError::TooLarge { limit: 1 }));
}

#[test]
fn a_local_aggregate_request_does_not_retain_or_charge_lists()
-> Result<(), Box<dyn std::error::Error>> {
    let request = SnapshotRequest::default()
        .for_processes([Pid::current()])
        .with(FieldGroup::RegionTotals)
        .with(FieldGroup::Unique)
        .with(FieldGroup::FileDescriptorCount);
    let budget = Budget::UNLIMITED.bytes(4096);
    let snapshot = LocalSource.snapshot_within(&request, budget)?;
    let process = &snapshot.processes[0];
    assert_matches!(process.linux_sizes().unique, Some(Field::Available(_)));
    assert_matches!(process.regions.totals(), Some(Field::Available(_)));
    assert_matches!(process.file_descriptors.count(), Some(Field::Available(_)));
    assert_eq!(
        (
            process.regions.details(),
            process.file_descriptors.details()
        ),
        (None, None)
    );
    assert_matches!(
        LocalSource.snapshot_within(&request.with(FieldGroup::Regions), budget),
        Err(SourceError::TooLarge { limit: 4096 })
    );
    Ok(())
}

#[rstest]
#[case::neither(false, false)]
#[case::arguments(true, false)]
#[case::environment(false, true)]
#[case::both(true, true)]
fn local_arguments_and_environment_are_independently_requested(
    #[case] arguments: bool,
    #[case] environment: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut request = SnapshotRequest::default().for_processes([Pid::current()]);
    if arguments {
        request = request.with(FieldGroup::Arguments);
    }
    if environment {
        request = request.with(FieldGroup::Environment);
    }
    let read = Pid::current().arguments()?;
    let snapshot = LocalSource.snapshot(&request)?;
    let process = &snapshot.processes[0];
    assert_eq!(
        (&process.arguments, &process.environment),
        (
            &arguments.then_some(Field::Available(read.arguments)),
            &environment.then_some(Field::Available(read.environment))
        )
    );
    Ok(())
}

#[rstest]
#[case::empty(SnapshotRequest::default().for_processes([]))]
#[case::system_only(SnapshotRequest::default().for_processes([]).with_system())]
fn an_expired_budget_stops_even_an_empty_snapshot(#[case] request: SnapshotRequest) {
    assert_matches!(
        LocalSource.snapshot_within(&request, Budget::UNLIMITED.until(Instant::now())),
        Err(SourceError::TimedOut)
    );
}

#[test]
fn system_statistics_and_each_processors_ticks_count_towards_the_budget()
-> Result<(), Box<dyn std::error::Error>> {
    let request = SnapshotRequest::default().for_processes([]).with_system();
    assert_matches!(
        LocalSource.snapshot_within(&request, Budget::UNLIMITED.bytes(1)),
        Err(SourceError::TooLarge { limit: 1 })
    );
    let system = LocalSource
        .snapshot(&request)?
        .system
        .expect("system requested");
    let bytes = size_of_val(&system) + size_of_val(system.processors.as_slice());
    let source =
        FixtureSource::new(SystemTime::UNIX_EPOCH, Duration::ZERO, vec![])?.with_system(system);
    assert_matches!(
        source.snapshot_within(&request, Budget::UNLIMITED.bytes(bytes - 1)),
        Err(SourceError::TooLarge { limit }) if limit == bytes - 1
    );
    assert_eq!(
        source.snapshot_within(&request, Budget::UNLIMITED.bytes(bytes))?,
        source.snapshot(&request)?
    );
    Ok(())
}

#[test]
fn each_supplementary_group_counts_towards_the_budget() -> Result<(), SourceError> {
    let mut process = procps_core::testing::process(10, "worker");
    let bytes = size_of::<Process>()
        + process.info.comm.len()
        + size_of_val(process.info.credentials.groups.as_slice());
    let request = SnapshotRequest::default();
    let budget = Budget::UNLIMITED.bytes(bytes);
    let source =
        |process| FixtureSource::new(SystemTime::UNIX_EPOCH, Duration::ZERO, vec![process]);
    assert_eq!(
        source(process.clone())?.snapshot_within(&request, budget)?,
        source(process.clone())?.snapshot(&request)?
    );
    process
        .info
        .credentials
        .groups
        .push(darwin_proc::Gid::from(42));
    assert_matches!(source(process)?.snapshot_within(&request, budget), Err(SourceError::TooLarge {limit}) if limit == bytes);
    Ok(())
}

#[test]
fn only_retained_descriptors_count_towards_the_budget() -> Result<(), SourceError> {
    let process = procps_core::testing::process(10, "worker")
        .with_file_descriptors(Field::Available(vec![0, 1, 2]));
    let bytes = size_of::<Process>()
        + process.info.comm.len()
        + size_of_val(process.info.credentials.groups.as_slice());
    let source = FixtureSource::new(SystemTime::UNIX_EPOCH, Duration::ZERO, vec![process])?;
    let count = SnapshotRequest::default().with(FieldGroup::FileDescriptorCount);
    let details = SnapshotRequest::default().with(FieldGroup::FileDescriptors);
    assert_eq!(
        source.snapshot_within(&count, Budget::UNLIMITED.bytes(bytes))?,
        source.snapshot(&count)?
    );
    let total = bytes + 3 * size_of::<std::os::fd::RawFd>();
    assert_matches!(
        source.snapshot_within(&details, Budget::UNLIMITED.bytes(total - 1)),
        Err(SourceError::TooLarge { limit }) if limit == total - 1
    );
    assert_eq!(
        source.snapshot_within(&details, Budget::UNLIMITED.bytes(total))?,
        source.snapshot(&details)?
    );
    Ok(())
}
