// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Withholds the values that Linux shows only to a process's owner and to
//! root.

use std::{
    ffi::OsString,
    path::PathBuf,
    time::{Duration, Instant, SystemTime},
};

use assert_matches::assert_matches;
use darwin_proc::{Gid, Pid, ProcessFlags, ProcessInfo, Uid};
use pretty_assertions::assert_eq;
use procps_core::{
    Budget, Field, FieldGroup, FixtureSource, LocalSource, Process, ProcessSource, Snapshot,
    SnapshotRequest, SourceError, Usage, helper::Caller,
};
use rstest::rstest;

/// The user that owns the fixture process.
const OWNER: u32 = 501;

/// The group of the fixture process.
const GROUP: u32 = 20;

/// `P_SUGID`, which XNU sets when a process changes its credentials or
/// executes a set-user-ID or set-group-ID program.
const P_SUGID: u32 = 0x100;

/// A process with the real, effective and saved user IDs `users` and group
/// IDs `groups`, and a value in every field group. It has `P_SUGID` set if
/// `changed_credentials` is set.
fn process(
    users: [u32; 3],
    groups: [u32; 3],
    changed_credentials: bool,
) -> Result<Process, Box<dyn std::error::Error>> {
    let snapshot = LocalSource.snapshot(
        &FieldGroup::ALL
            .into_iter()
            .fold(SnapshotRequest::default(), SnapshotRequest::with)
            .for_processes([Pid::current()]),
    )?;
    let [mut process] = <[Process; 1]>::try_from(Vec::from(snapshot.processes))
        .map_err(|processes| format!("expected one process, found {processes:?}"))?;
    let flags = process.info.flags.bits() & !P_SUGID;

    process.info = ProcessInfo {
        flags: ProcessFlags::from(if changed_credentials {
            flags | P_SUGID
        } else {
            flags
        }),
        ..process.info
    };
    let credentials = &mut process.info.credentials;
    [credentials.ruid, credentials.euid, credentials.svuid] = users.map(Uid::from);
    [credentials.rgid, credentials.egid, credentials.svgid] = groups.map(Gid::from);
    process.environment = Some(Field::Available(vec![OsString::from("HOME=/")]));
    process.working_directory = Some(Field::Available(PathBuf::from("/")));

    Ok(process)
}

// Linux lets every user read the size of `/proc/<pid>/fd`, which is the
// number of open descriptors, and only the owner list the descriptors.
#[test]
fn every_user_reads_the_number_of_descriptors() -> Result<(), Box<dyn std::error::Error>> {
    let process = process([OWNER; 3], [GROUP; 3], false)?;
    let count = process.file_descriptors.count();
    let redacted =
        caller(OWNER + 1).redact(snapshot(vec![process.clone()]), &later(vec![process]))?;
    let fields: Vec<_> = redacted
        .processes
        .iter()
        .map(|process| {
            (
                process.file_descriptors.details(),
                process.file_descriptors.count(),
            )
        })
        .collect();

    assert_eq!(
        (
            fields,
            count
                .as_ref()
                .is_some_and(|count| count.available().is_some())
        ),
        (vec![(Some(&Field::Denied), count)], true)
    );

    Ok(())
}

/// Check the aggregates and private details separately, since the public
/// constructors cannot supply independent totals and lists.
fn check_projection(actual: &Snapshot, process: Process, visible: bool) {
    if visible {
        assert_eq!(actual, &snapshot(vec![process]));
        return;
    }
    let read = &actual.processes[0];
    assert_eq!(
        (
            read.regions.totals(),
            read.regions.unique(),
            read.regions.details()
        ),
        (
            process.regions.totals(),
            Some(Field::Denied),
            Some(&Field::Denied)
        )
    );
    assert_eq!(
        (
            read.file_descriptors.count(),
            read.file_descriptors.details()
        ),
        (process.file_descriptors.count(), Some(&Field::Denied))
    );
    let expected = Process {
        environment: Some(Field::Denied),
        usage: process.usage.map(|usage| Usage {
            counters: Field::Denied,
            ..usage
        }),
        regions: read.regions.clone(),
        file_descriptors: read.file_descriptors.clone(),
        working_directory: Some(Field::Denied),
        ..process
    };
    assert_eq!(actual, &snapshot(vec![expected]));
}

/// A snapshot of `processes`.
fn snapshot(processes: Vec<Process>) -> Snapshot {
    Snapshot {
        taken: SystemTime::UNIX_EPOCH,
        uptime: Duration::from_secs(1),
        processes: processes.try_into().expect("ordered fixture records"),
        system: None,
    }
}

/// A source whose processes are `processes`, for the second reading of their
/// identities.
fn later(processes: Vec<Process>) -> FixtureSource {
    FixtureSource::new(SystemTime::UNIX_EPOCH, Duration::from_secs(2), processes)
        .expect("distinct fixture PIDs")
}

/// A caller with the user ID `uid` and the group ID [`GROUP`].
fn caller(uid: u32) -> Caller {
    Caller::new(Uid::from(uid), Gid::from(GROUP))
}

#[rstest]
#[case::root(0, [OWNER; 3], [GROUP; 3], false, true)]
#[case::owner(OWNER, [OWNER; 3], [GROUP; 3], false, true)]
#[case::another_user(OWNER + 1, [OWNER; 3], [GROUP; 3], false, false)]
#[case::changed_credentials(OWNER, [OWNER; 3], [GROUP; 3], true, false)]
#[case::root_and_changed_credentials(0, [OWNER; 3], [GROUP; 3], true, true)]
#[case::setuid_program(OWNER, [OWNER, 0, 0], [GROUP; 3], false, false)]
#[case::different_saved_user(OWNER, [OWNER, OWNER, 0], [GROUP; 3], false, false)]
#[case::different_real_user(OWNER, [0, OWNER, OWNER], [GROUP; 3], false, false)]
#[case::setgid_program(OWNER, [OWNER; 3], [GROUP, 0, 0], false, false)]
#[case::different_saved_group(OWNER, [OWNER; 3], [GROUP, GROUP, 0], false, false)]
#[case::different_real_group(OWNER, [OWNER; 3], [0, GROUP, GROUP], false, false)]
fn only_the_owner_and_root_read_private_values(
    #[case] uid: u32,
    #[case] users: [u32; 3],
    #[case] groups: [u32; 3],
    #[case] changed_credentials: bool,
    #[case] visible: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let process = process(users, groups, changed_credentials)?;
    check_projection(
        &caller(uid).redact(
            snapshot(vec![process.clone()]),
            &later(vec![process.clone()]),
        )?,
        process,
        visible,
    );

    Ok(())
}

/// How a process differs at the second reading of its identity.
#[derive(Debug)]
enum Change {
    /// It has not changed.
    None,
    /// It has executed a setuid-root program.
    SetuidProgram,
    /// It has exited.
    Exited,
    /// It has exited, and a new process has the same process ID.
    Replaced,
}

#[rstest]
#[case::unchanged(Change::None, true)]
#[case::setuid_program(Change::SetuidProgram, false)]
#[case::exited(Change::Exited, false)]
#[case::replaced(Change::Replaced, false)]
fn a_change_during_the_snapshot_withholds_private_values(
    #[case] change: Change,
    #[case] visible: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let process = process([OWNER; 3], [GROUP; 3], false)?;
    let mut changed = process.clone();
    match change {
        Change::None | Change::Exited => {}
        Change::SetuidProgram => {
            execute_setuid_root(&mut changed.info);
        }
        Change::Replaced => {
            changed.info.start_time += Duration::from_secs(1);
        }
    }
    let later = later(match change {
        Change::Exited => Vec::new(),
        Change::None | Change::SetuidProgram | Change::Replaced => vec![changed],
    });
    check_projection(
        &caller(OWNER).redact(snapshot(vec![process.clone()]), &later)?,
        process,
        visible,
    );

    Ok(())
}

/// Changes `info` as an exec of a setuid-root program does.
fn execute_setuid_root(info: &mut ProcessInfo) {
    info.credentials.euid = Uid::from(0);
    info.credentials.svuid = Uid::from(0);
    info.flags = ProcessFlags::from(info.flags.bits() | P_SUGID);
}

#[test]
fn root_reads_private_values_without_a_second_reading() -> Result<(), Box<dyn std::error::Error>> {
    let process = process([OWNER; 3], [GROUP; 3], false)?;

    assert_eq!(
        caller(0).redact(snapshot(vec![process.clone()]), &later(Vec::new()))?,
        snapshot(vec![process])
    );

    Ok(())
}

#[test]
fn groups_that_the_request_left_out_stay_out() -> Result<(), Box<dyn std::error::Error>> {
    let info = Pid::current().info()?;
    let process = Process::from_identity(info, Field::Unsupported, Field::Unsupported);

    assert_eq!(
        caller(u32::MAX).redact(
            snapshot(vec![process.clone()]),
            &later(vec![process.clone()])
        )?,
        snapshot(vec![process])
    );

    Ok(())
}

#[rstest]
#[case::root(0, false, true)]
#[case::owner(OWNER, false, true)]
#[case::changed_credentials(OWNER, true, false)]
#[case::another_user(OWNER + 1, false, false)]
fn only_the_owner_and_root_read_uss_without_region_details(
    #[case] uid: u32,
    #[case] changed: bool,
    #[case] visible: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let full = process([OWNER; 3], [GROUP; 3], false)?;
    let sizes = full.linux_sizes();
    let count = full.file_descriptors.count();
    let mut after = full.clone();
    if changed {
        execute_setuid_root(&mut after.info);
    }
    let request = SnapshotRequest::default()
        .with(FieldGroup::RegionTotals)
        .with(FieldGroup::Unique)
        .with(FieldGroup::FileDescriptorCount);
    let read = later(vec![full]).snapshot(&request)?;
    let redacted = caller(uid).redact(read, &later(vec![after]))?;
    let projected = &redacted.processes[0];
    assert_eq!(
        (
            projected.regions.details(),
            projected.file_descriptors.details(),
            projected.file_descriptors.count()
        ),
        (None, None, count)
    );
    let actual = projected.linux_sizes();
    assert_eq!(
        (actual.text, actual.data_and_stack, actual.unique),
        (
            sizes.text,
            sizes.data_and_stack,
            if visible {
                sizes.unique
            } else {
                Some(Field::Denied)
            }
        )
    );
    Ok(())
}

struct NoReading;

impl ProcessSource for NoReading {
    fn snapshot(&self, _: &SnapshotRequest) -> Result<Snapshot, SourceError> {
        Err(SourceError::TimedOut)
    }
}

#[test]
fn a_second_read_requires_a_private_value_the_caller_might_receive()
-> Result<(), Box<dyn std::error::Error>> {
    let mut record = process([OWNER; 3], [GROUP; 3], false)?;
    let stranger = caller(OWNER + 1);
    check_projection(
        &stranger.redact(snapshot(vec![record.clone()]), &NoReading)?,
        record.clone(),
        false,
    );
    record.environment = Some(Field::Failed);
    record.working_directory = Some(Field::Unsupported);
    record = record
        .with_file_descriptors(Field::Denied)
        .with_regions(Field::Denied);
    record.usage.as_mut().expect("usage requested").counters = Field::Failed;
    assert_eq!(
        caller(OWNER).redact(snapshot(vec![record.clone()]), &NoReading)?,
        snapshot(vec![record])
    );
    Ok(())
}

#[rstest]
#[case::environment(FieldGroup::Environment)]
#[case::directory(FieldGroup::WorkingDirectory)]
#[case::descriptors(FieldGroup::FileDescriptors)]
#[case::regions(FieldGroup::Regions)]
#[case::uss(FieldGroup::Unique)]
#[case::counters(FieldGroup::Usage)]
fn each_private_value_requires_a_second_reading(
    #[case] group: FieldGroup,
) -> Result<(), Box<dyn std::error::Error>> {
    let record = process([OWNER; 3], [GROUP; 3], false)?;
    let first = later(vec![record]).snapshot(&SnapshotRequest::default().with(group))?;
    assert_matches!(
        caller(OWNER).redact(first, &NoReading),
        Err(SourceError::TimedOut)
    );
    Ok(())
}

#[test]
fn the_recheck_shares_the_deadline_and_the_remaining_memory()
-> Result<(), Box<dyn std::error::Error>> {
    let mut first = procps_core::testing::process(10, "worker");
    first.environment = Some(Field::Available(vec![]));
    let mut public = procps_core::testing::process(20, "public");
    public.arguments = Some(Field::Available(vec![]));
    let expected = snapshot(vec![first.clone(), public]);
    let size = |record: &Process| {
        size_of::<Process>()
            + record.info.comm.len()
            + size_of_val(record.info.credentials.groups.as_slice())
    };
    let retained: usize = expected.processes.iter().map(size).sum();
    let enough = size(&first);
    let deadline = Instant::now() + Duration::from_secs(20);
    let budget = Budget::UNLIMITED.until(deadline);
    let source = later(vec![first]);
    let check = |bytes| {
        caller(OWNER).redact_within(
            expected.clone(),
            budget.bytes(retained + bytes),
            |request, remaining| {
                assert_eq!(
                    request,
                    &SnapshotRequest::default().for_processes([Pid::from(10)])
                );
                assert_eq!(remaining, budget.bytes(bytes));
                source.snapshot_within(request, remaining)
            },
        )
    };
    assert_matches!(check(enough - 1), Err(SourceError::TooLarge { limit }) if limit == enough - 1);
    // A callback returning an oversized result must not release private data.
    assert_matches!(
        caller(OWNER).redact_within(expected.clone(), budget.bytes(retained), |request, _| {
            source.snapshot(request)
        }),
        Err(SourceError::TooLarge { limit: 0 })
    );
    assert_eq!(check(enough)?, expected);
    Ok(())
}
