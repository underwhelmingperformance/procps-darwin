// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Sends requests and responses through the helper protocol's framing.

use std::{
    ffi::OsString,
    io::{Cursor, ErrorKind},
    os::unix::ffi::OsStringExt,
    path::PathBuf,
    time::{Duration, SystemTime},
};

use darwin_proc::{
    AccountingFlags, Credentials, Gid, LoadAverage, Memory, Pid, ProcessFlags, ProcessInfo,
    ProcessorTicks, Protection, Region, ResourceCounters, ResourceUsage, RunState,
    SchedulingPolicy, ShareMode, SignalSet, Status, Swap, TaskInfo, TaskMemory, TaskTotals,
    Terminal, ThreadInfo, Uid,
};
use pretty_assertions::assert_eq;
use procps_core::{
    Field, FieldGroup, FixtureSource, LocalSource, Process, ProcessSource, Snapshot,
    SnapshotRequest, System, Usage,
    helper::{
        Caller, Message, ProtocolError, ReadMessage, Refusal, Request, Response, VERSION,
        WriteMessage,
    },
};
use rstest::rstest;

/// `message` after a trip through the framing.
fn round_trip<M: Message>(message: &M) -> Result<M, ProtocolError> {
    let mut wire = Vec::new();
    wire.write_message(message)?;

    Cursor::new(wire).read_message()
}

/// A header with `version` and `length`, followed by `body`, which can differ
/// in length from `length`.
fn frame(version: u16, length: u32, body: &[u8]) -> Vec<u8> {
    [&version.to_be_bytes()[..], &length.to_be_bytes(), body].concat()
}

/// A request for every field group of this process, and for the system
/// statistics.
fn everything() -> SnapshotRequest {
    FieldGroup::ALL
        .into_iter()
        .fold(SnapshotRequest::default(), SnapshotRequest::with)
        .for_processes([Pid::current()])
        .with_system()
}

#[rstest]
#[case::default(SnapshotRequest::default())]
#[case::everything(everything())]
fn a_request_survives_the_framing(
    #[case] request: SnapshotRequest,
) -> Result<(), Box<dyn std::error::Error>> {
    let request = Request::Snapshot(request);

    assert_eq!(round_trip(&request)?, request);

    Ok(())
}

#[test]
fn a_snapshot_of_this_process_survives_the_framing() -> Result<(), Box<dyn std::error::Error>> {
    let response = Response::Snapshot(Box::new(LocalSource.snapshot(&everything())?));

    assert_eq!(round_trip(&response)?, response);

    Ok(())
}

#[test]
fn paths_arguments_and_names_need_not_be_utf8() -> Result<(), Box<dyn std::error::Error>> {
    let bytes = || OsString::from_vec(vec![b'a', 0xff, b'b']);
    let mut info = Pid::current().info()?;
    info.comm = bytes();
    let process = Process {
        arguments: Some(Field::Available(vec![bytes()])),
        environment: Some(Field::Denied),
        usage: Some(Usage {
            task: Field::Unsupported,
            resources: Field::Failed,
            counters: Field::Denied,
        }),
        working_directory: Some(Field::Available(PathBuf::from(bytes()))),
        threads: Some(Field::Available(
            fixed_threads()
                .into_iter()
                .map(|thread| ThreadInfo {
                    name: bytes(),
                    ..thread
                })
                .collect(),
        )),
        ..Process::from_identity(
            info,
            Field::Available(PathBuf::from(bytes())),
            Field::Available(Pid::from(1)),
        )
    };
    let response = Response::Snapshot(Box::new(Snapshot {
        taken: SystemTime::UNIX_EPOCH,
        uptime: Duration::from_secs(1),
        processes: vec![process].try_into()?,
        system: None,
    }));

    assert_eq!(round_trip(&response)?, response);

    Ok(())
}

#[rstest]
#[case::refusal(Response::Refused(Refusal::Version))]
#[case::every_variant(fixed_response())]
fn a_response_survives_the_framing(
    #[case] response: Response,
) -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(round_trip(&response)?, response);

    Ok(())
}

#[rstest]
#[case::aggregates(false)]
#[case::details(true)]
fn redaction_survives_the_framing(
    #[case] detailed: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let source = FixtureSource::new(
        SystemTime::UNIX_EPOCH,
        Duration::ZERO,
        vec![fixed_process()],
    )?;
    let mut request = SnapshotRequest::default()
        .with(FieldGroup::RegionTotals)
        .with(FieldGroup::Unique)
        .with(FieldGroup::FileDescriptorCount);
    if detailed {
        request = request
            .with(FieldGroup::Regions)
            .with(FieldGroup::FileDescriptors);
    }
    let stranger = Caller::new(Uid::from(500), Gid::from(20));
    let redacted = stranger.redact(source.snapshot(&request)?, &source)?;
    let process = &redacted.processes[0];
    assert_eq!(
        (process.regions.unique(), process.file_descriptors.count()),
        (Some(Field::Denied), Some(Field::Available(3)))
    );
    let response = Response::Snapshot(Box::new(redacted));
    assert_eq!(round_trip(&response)?, response);
    Ok(())
}

/// A [`ProtocolError`] that tests can compare.
#[derive(Debug, PartialEq)]
enum Rejection {
    Io(ErrorKind),
    Version(u16),
    TooLarge { length: u64, limit: u32 },
    Encoding,
    TrailingBytes(usize),
}

impl From<&ProtocolError> for Rejection {
    fn from(error: &ProtocolError) -> Self {
        match error {
            ProtocolError::Io(error) => Self::Io(error.kind()),
            ProtocolError::Version { peer } => Self::Version(*peer),
            ProtocolError::TooLarge { length, limit } => Self::TooLarge {
                length: *length,
                limit: *limit,
            },
            ProtocolError::Encoding(_) => Self::Encoding,
            ProtocolError::TrailingBytes(count) => Self::TrailingBytes(*count),
        }
    }
}

/// The rejection, if any, from reading a message of type `M` from `wire`, and
/// the number of bytes that the reader consumed.
fn rejection<M: Message>(wire: Vec<u8>) -> (Option<Rejection>, u64) {
    let mut cursor = Cursor::new(wire);
    let rejection = cursor
        .read_message::<M>()
        .err()
        .as_ref()
        .map(Rejection::from);

    (rejection, cursor.position())
}

// Flip the low bit of each aggregate in the pinned response without changing
// the width of its varint or any of the detail records.
#[rstest]
#[case::executable(367, 0x80)]
#[case::private_writable(370, 0)]
#[case::unique(373, 0x80)]
#[case::descriptor_count(645, 3)]
fn decoding_rejects_inconsistent_aggregates(
    #[case] offset: usize,
    #[case] first_byte: u8,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut wire = Vec::new();
    wire.write_message(&fixed_response())?;
    assert_eq!(wire[offset], first_byte);
    wire[offset] ^= 1;
    assert_eq!(rejection::<Response>(wire).0, Some(Rejection::Encoding));
    Ok(())
}

// The public constructors always derive the summaries of available lists.
// Replace one summary in the pinned frame with None or Some(Field::Failed).
#[rstest]
#[case::missing_totals(365..371, &[0])]
#[case::unavailable_totals(365..371, &[1, 3])]
#[case::missing_unique(371..376, &[0])]
#[case::unavailable_unique(371..376, &[1, 3])]
#[case::missing_count(643..646, &[0])]
#[case::unavailable_count(643..646, &[1, 3])]
fn decoding_requires_available_aggregates_for_available_details(
    #[case] bytes: std::ops::Range<usize>,
    #[case] replacement: &[u8],
) -> Result<(), Box<dyn std::error::Error>> {
    let mut wire = Vec::new();
    wire.write_message(&fixed_response())?;
    wire.splice(bytes, replacement.iter().copied());
    let length = u32::try_from(wire.len() - 6)?;
    wire[2..6].copy_from_slice(&length.to_be_bytes());
    assert_eq!(rejection::<Response>(wire).0, Some(Rejection::Encoding));
    Ok(())
}

/// A body that declares a set of `u64::MAX` process IDs and contains none.
const ENDLESS_SELECTION: [u8; 13] = [
    0, 0, 1, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01,
];

#[rstest]
#[case::previous_version(frame(8, 4, &[0; 4]), Rejection::Version(8), 2)]
#[case::other_version(frame(VERSION + 1, 1, &[0]), Rejection::Version(VERSION + 1), 2)]
#[case::above_the_limit(
    frame(VERSION, Request::LIMIT + 1, &[]),
    Rejection::TooLarge { length: u64::from(Request::LIMIT) + 1, limit: Request::LIMIT },
    6,
)]
#[case::largest_length(
    frame(VERSION, u32::MAX, &[]),
    Rejection::TooLarge { length: u64::from(u32::MAX), limit: Request::LIMIT },
    6,
)]
#[case::empty(Vec::new(), Rejection::Io(ErrorKind::UnexpectedEof), 0)]
#[case::truncated_version(vec![0], Rejection::Io(ErrorKind::UnexpectedEof), 1)]
#[case::truncated_length([&VERSION.to_be_bytes()[..], &[0, 0]].concat(), Rejection::Io(ErrorKind::UnexpectedEof), 4)]
#[case::truncated_body(frame(VERSION, 3, &[0]), Rejection::Io(ErrorKind::UnexpectedEof), 7)]
#[case::at_the_limit(frame(VERSION, Request::LIMIT, &[]), Rejection::Io(ErrorKind::UnexpectedEof), 6)]
#[case::unknown_variant(frame(VERSION, 1, &[0x7f]), Rejection::Encoding, 7)]
#[case::endless_selection(frame(VERSION, 13, &ENDLESS_SELECTION), Rejection::Encoding, 19)]
#[case::trailing_bytes(frame(VERSION, 5, &[0, 0, 0, 0, 0]), Rejection::TrailingBytes(1), 11)]
fn a_bad_request_is_rejected(
    #[case] wire: Vec<u8>,
    #[case] expected: Rejection,
    #[case] consumed: u64,
) {
    assert_eq!(rejection::<Request>(wire), (Some(expected), consumed));
}

#[test]
fn a_response_has_its_own_limit() {
    let rejections = (
        rejection::<Response>(frame(VERSION, Request::LIMIT + 1, &[])),
        rejection::<Response>(frame(VERSION, Response::LIMIT + 1, &[])),
    );

    assert_eq!(
        rejections,
        (
            (Some(Rejection::Io(ErrorKind::UnexpectedEof)), 6),
            (
                Some(Rejection::TooLarge {
                    length: u64::from(Response::LIMIT) + 1,
                    limit: Response::LIMIT
                }),
                6
            ),
        )
    );
}

#[test]
fn a_message_above_the_limit_is_not_sent() {
    let request =
        Request::Snapshot(SnapshotRequest::default().for_processes((0..400_000).map(Pid::from)));
    let mut wire = Vec::new();

    let rejection = wire
        .write_message(&request)
        .err()
        .as_ref()
        .map(Rejection::from);

    assert_eq!(
        (rejection, wire),
        (
            Some(Rejection::TooLarge {
                length: 1_191_751,
                limit: Request::LIMIT
            }),
            Vec::new()
        )
    );
}

// The fixtures from here on pin the encoding of the current version of the
// protocol.
// Together they use every enum variant, and within each struct, fields of the
// same type have different values. Reordering variants or fields therefore
// changes the frames of the fixed messages.

/// A request for every field group of two processes, and for the system
/// statistics.
fn request_for_everything() -> Request {
    Request::Snapshot(
        FieldGroup::ALL
            .into_iter()
            .fold(SnapshotRequest::default(), SnapshotRequest::with)
            .for_processes([Pid::from(1), Pid::from(99_999)])
            .with_system(),
    )
}

/// The `kinfo_proc` record of a process with `pid` and `status`.
fn fixed_info(pid: i32, status: Status) -> ProcessInfo {
    ProcessInfo {
        pid: Pid::from(pid),
        ppid: Pid::from(1),
        pgid: Pid::from(pid + 1),
        terminal: Some(Terminal {
            device: 0x1000_0002,
            foreground_group: Pid::from(pid + 2),
        }),
        credentials: Credentials {
            ruid: Uid::from(501),
            euid: Uid::from(0),
            svuid: Uid::from(502),
            rgid: Gid::from(20),
            egid: Gid::from(21),
            svgid: Gid::from(22),
            groups: vec![Gid::from(23), Gid::from(12)],
        },
        nice: -5,
        priority: 31,
        status,
        flags: ProcessFlags::from(0x4004),
        accounting: AccountingFlags::from(0x3),
        session_leader: true,
        start_time: SystemTime::UNIX_EPOCH + Duration::new(1_790_000_000, 500_000),
        comm: "launchd".into(),
        ignored_signals: SignalSet::from(0x1),
        caught_signals: SignalSet::from(0x4000),
    }
}

/// The task information of [`fixed_process`].
const fn fixed_task() -> TaskInfo {
    TaskInfo {
        virtual_size: 1 << 40,
        resident_size: 1 << 24,
        user_time: Duration::from_millis(1500),
        system_time: Duration::from_millis(250),
        policy: SchedulingPolicy::Timeshare,
        faults: 1,
        pageins: 2,
        copy_on_write_faults: 3,
        messages_sent: 4,
        messages_received: 5,
        mach_system_calls: 6,
        unix_system_calls: 7,
        context_switches: 8,
        threads: 9,
        running_threads: 10,
        priority: 31,
    }
}

/// The resource usage of [`fixed_process`].
const fn fixed_resources() -> ResourceUsage {
    ResourceUsage {
        user_time: Duration::from_millis(1500),
        system_time: Duration::from_millis(250),
        runnable_time: Duration::from_millis(10),
        idle_wakeups: 1,
        interrupt_wakeups: 2,
        pageins: 3,
        wired_size: 4,
        resident_size: 5,
        physical_footprint: 6,
        peak_physical_footprint: 7,
        children_user_time: Duration::from_secs(3),
        children_system_time: Duration::from_millis(40),
        children_pageins: 11,
    }
}

/// The disk I/O, instruction, cycle and energy counters of [`fixed_process`].
const fn fixed_counters() -> ResourceCounters {
    ResourceCounters {
        disk_bytes_read: 8,
        disk_bytes_written: 9,
        logical_writes: 10,
        instructions: 11,
        cycles: 12,
        energy_nanojoules: 13,
    }
}

const fn fixed_task_memory() -> TaskMemory {
    TaskMemory {
        internal: 17,
        external: 18,
        reusable: 20,
        compressed: 19,
    }
}

/// A thread in each run state, together using every scheduling policy.
fn fixed_threads() -> Vec<ThreadInfo> {
    let states = [
        RunState::Running,
        RunState::Stopped,
        RunState::Waiting,
        RunState::Uninterruptible,
        RunState::Halted,
        RunState::Other(9),
    ];
    let policies = [
        SchedulingPolicy::Timeshare,
        SchedulingPolicy::RoundRobin,
        SchedulingPolicy::Fifo,
        SchedulingPolicy::Other(7),
    ];

    states
        .into_iter()
        .zip(policies.into_iter().cycle())
        .zip(1_u64..)
        .map(|((run_state, policy), id)| ThreadInfo {
            id,
            user_time: Duration::from_millis(100),
            system_time: Duration::from_millis(20),
            cpu_usage: 500,
            policy,
            run_state,
            swapped: false,
            idle: true,
            current_priority: 31,
            base_priority: 32,
            max_priority: 63,
            name: format!("thread {id}").into(),
        })
        .collect()
}

/// A memory region in each share mode.
fn fixed_regions() -> Vec<Region> {
    let modes = [
        ShareMode::CopyOnWrite,
        ShareMode::Private,
        ShareMode::Empty,
        ShareMode::Shared,
        ShareMode::TrueShared,
        ShareMode::PrivateAliased,
        ShareMode::SharedAliased,
        ShareMode::LargePage,
        ShareMode::Other(99),
    ];

    modes
        .into_iter()
        .zip(1_u64..)
        .map(|(share_mode, index)| Region {
            address: index << 32,
            size: 0x4000,
            protection: Protection::from(0x5),
            max_protection: Protection::from(0x7),
            share_mode,
            user_tag: 1,
            resident: 0x3000,
            private_resident: 0x2000,
            shared_resident: 0x1000,
            shared_now_private: 0x800,
            swapped_out: 0x400,
            dirtied: 0x200,
            reference_count: 2,
            object_id: std::num::NonZeroU32::new(77),
            is_submap: false,
            is_shared: true,
        })
        .collect()
}

/// A process with every group. The frame pins the totals of nine executable
/// regions (0x24000 executable bytes, no writable bytes, 0x12000 private
/// resident bytes) and the count of three open descriptors.
fn fixed_process() -> Process {
    Process {
        arguments: Some(Field::Available(vec![OsString::from("launchd")])),
        environment: Some(Field::Denied),
        usage: Some(Usage {
            task: Field::Available(fixed_task()),
            resources: Field::Available(fixed_resources()),
            counters: Field::Available(fixed_counters()),
        }),
        task_memory: Some(Field::Available(fixed_task_memory())),
        threads: Some(Field::Available(fixed_threads())),
        working_directory: Some(Field::Available(PathBuf::from("/"))),
        ..Process::from_identity(
            fixed_info(400, Status::Running),
            Field::Available(PathBuf::from("/sbin/launchd")),
            Field::Unsupported,
        )
    }
    .with_regions(Field::Available(fixed_regions()))
    .with_file_descriptors(Field::Available(vec![0, 1, 7]))
}

/// A response with [`fixed_process`], one process with only its identity for
/// each status except `Running`, and the system statistics.
fn fixed_response() -> Response {
    let uptime = Duration::from_secs(100);
    let system = System {
        boot_time: SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000),
        load_average: LoadAverage {
            one_minute: 1.5,
            five_minutes: 1.25,
            fifteen_minutes: 1.0,
        },
        memory: Memory {
            total: 1 << 34,
            free: 1,
            active: 2,
            inactive: 3,
            speculative: 4,
            throttled: 5,
            wired: 6,
            purgeable: 7,
            file_backed: 8,
            anonymous: 9,
            compressor: 10,
            compressed: 11,
        },
        swap: Swap {
            total: 1 << 30,
            used: 1 << 20,
            available: (1 << 30) - (1 << 20),
            encrypted: true,
        },
        processors: vec![ProcessorTicks {
            user: 1,
            system: 2,
            idle: 3,
            nice: 0,
        }],
        tasks: TaskTotals {
            tasks: 600,
            threads: 3000,
        },
        users: 2,
    };
    let others = [
        Status::Idle,
        Status::Sleeping,
        Status::Stopped,
        Status::Zombie,
        Status::Other(-1),
    ]
    .into_iter()
    .zip((500..).step_by(10))
    .map(|(status, pid)| {
        Process::from_identity(fixed_info(pid, status), Field::Denied, Field::Failed)
    });

    Response::Snapshot(Box::new(Snapshot {
        taken: system.boot_time + uptime,
        uptime,
        processes: std::iter::once(fixed_process())
            .chain(others)
            .collect::<Vec<_>>()
            .try_into()
            .expect("ordered wire fixture records"),
        system: Some(system),
    }))
}

/// The hexadecimal digits of `message`'s frame.
fn hex<M: Message>(message: &M) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";

    let mut wire = Vec::new();
    wire.write_message(message)
        .expect("a fixed message fits in a frame");

    wire.iter()
        .flat_map(|byte| {
            [
                DIGITS[usize::from(byte >> 4)],
                DIGITS[usize::from(byte & 0xf)],
            ]
        })
        .map(char::from)
        .collect()
}

/// The frame of [`fixed_response`] in the current version of the protocol.
const RESPONSE: &str = concat!(
    "00090000041d00e4f7c4d50600640006a00602a206018480808002a406f50300",
    "f60314151602170cfb1f01848001030180f7c4d506a0c21e00076c61756e6368",
    "640180800100000d2f7362696e2f6c61756e6368640201000100076c61756e63",
    "686401010100808080808020808080080180cab5ee010080e59a770001020304",
    "05060708090a3e000180cab5ee010080e59a770080ade2040102030405060703",
    "000080b489130b0008090a0b0c0d010011121413010006010080c2d72f0080da",
    "c409f403000000013e407e00087468726561642031020080c2d72f0080dac409",
    "f403010100013e407e00087468726561642032030080c2d72f0080dac409f403",
    "020200013e407e00087468726561642033040080c2d72f0080dac409f403030e",
    "0300013e407e00087468726561642034050080c2d72f0080dac409f403000400",
    "013e407e00087468726561642035060080c2d72f0080dac409f4030105120001",
    "3e407e00087468726561642036010080800900010080c0040100098080808010",
    "8080010507000180608040802080108008800402014d00018080808020808001",
    "0507010180608040802080108008800402014d00018080808030808001050702",
    "0180608040802080108008800402014d00018080808040808001050703018060",
    "8040802080108008800402014d00018080808050808001050704018060804080",
    "2080108008800402014d00018080808060808001050705018060804080208010",
    "8008800402014d00018080808070808001050706018060804080208010800880",
    "0402014d00018080808080018080010507070180608040802080108008800402",
    "014d000180808080900180800105070863018060804080208010800880040201",
    "4d000101000301000300020e010000012fe80702ea07018480808002ec07f503",
    "00f60314151602170cfb1f00848001030180f7c4d506a0c21e00076c61756e63",
    "68640180800101030000000000000000000000fc0702fe070184808080028008",
    "f50300f60314151602170cfb1f02848001030180f7c4d506a0c21e00076c6175",
    "6e63686401808001010300000000000000000000009008029208018480808002",
    "9408f50300f60314151602170cfb1f03848001030180f7c4d506a0c21e00076c",
    "61756e6368640180800101030000000000000000000000a40802a60801848080",
    "8002a808f50300f60314151602170cfb1f04848001030180f7c4d506a0c21e00",
    "076c61756e6368640180800101030000000000000000000000b80802ba080184",
    "80808002bc08f50300f60314151602170cfb1f05ff848001030180f7c4d506a0",
    "c21e00076c61756e63686401808001010300000000000000000000000180f7c4",
    "d50600000000000000f83f000000000000f43f000000000000f03f8080808040",
    "0102030405060708090a0b80808080048080408080c0ff03010101020300d804",
    "b81702",
);

#[rstest]
#[case::request_for_identities(hex(&Request::Snapshot(SnapshotRequest::default())), "00090000000400000000")]
#[case::request_for_everything(hex(&request_for_everything()), "000900000014000b000102030405060708090a010202be9a0c01")]
#[case::response(hex(&fixed_response()), RESPONSE)]
#[case::version_refusal(hex(&Response::Refused(Refusal::Version)), "0009000000020100")]
#[case::request_too_large_refusal(hex(&Response::Refused(Refusal::RequestTooLarge)), "0009000000020101")]
#[case::malformed_refusal(hex(&Response::Refused(Refusal::Malformed)), "0009000000020102")]
#[case::failed_refusal(hex(&Response::Refused(Refusal::Failed)), "0009000000020103")]
#[case::timed_out_refusal(hex(&Response::Refused(Refusal::TimedOut)), "0009000000020104")]
#[case::response_too_large_refusal(hex(&Response::Refused(Refusal::ResponseTooLarge)), "0009000000020105")]
#[case::busy_refusal(hex(&Response::Refused(Refusal::Busy)), "0009000000020106")]
fn the_encoding_matches_the_protocol_version(#[case] frame: String, #[case] expected: &str) {
    assert_eq!(
        (VERSION, frame.as_str()),
        (9, expected),
        "the encoding has changed: increase VERSION and replace the expected frames"
    );
}
