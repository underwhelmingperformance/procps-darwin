// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Checks numeric `ps` columns against attributes set by a controlled child.

use std::{
    process::Command,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use pretty_assertions::assert_eq;
use procps_test_child::ReadyChild;
use rustix::process::{WaitId, WaitIdOptions};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn start(args: &[&str]) -> Result<ReadyChild> {
    Ok(ReadyChild::start(
        Command::new(env!("CARGO_BIN_EXE_procps-test-child")).args(args),
    )?)
}

fn ps(child: &ReadyChild, columns: &str, args: &[&str]) -> Result<String> {
    let output = Command::new(env!("CARGO_BIN_EXE_ps"))
        .env_clear()
        .env("PROCPS_DARWIN_SOURCE", "local")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args([
            "-p",
            &child.pid().to_string(),
            "--no-headers",
            "-o",
            columns,
        ])
        .args(args)
        .output()?;
    assert_eq!((output.status.code(), output.stderr), (Some(0), Vec::new()));
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

#[test]
fn a_child_requires_a_notification_socket() -> Result<()> {
    let output = Command::new(env!("CARGO_BIN_EXE_procps-test-child"))
        .env_remove("NOTIFY_SOCKET")
        .output()?;
    assert_eq!(
        (output.status.code(), output.stdout, output.stderr),
        (
            Some(2),
            Vec::new(),
            b"procps-test-child: missing NOTIFY_SOCKET\n".to_vec()
        )
    );
    Ok(())
}

#[test]
fn nice_and_threads() -> Result<()> {
    let child = start(&["--nice", "20", "--threads", "4"])?;
    let report = child.report();
    assert_eq!((report.nice, report.threads.len()), (20, 4));
    let row = ps(&child, "ni,nlwp", &[])?;
    assert_eq!(row.split_whitespace().collect::<Vec<_>>(), ["20", "4"]);
    let mut ids = ps(&child, "lwp", &["-L"])?
        .split_whitespace()
        .map(str::parse)
        .collect::<std::result::Result<Vec<u64>, _>>()?;
    ids.sort_unstable();
    let mut expected = report.threads.clone();
    expected.sort_unstable();
    assert_eq!(ids, expected);
    Ok(())
}

#[test]
fn stopped_state() -> Result<()> {
    let child = start(&[])?;
    let pid = child.pid();
    let id = rustix::process::Pid::from_raw(pid.as_raw()).ok_or("invalid child PID")?;
    pid.send_signal(libc::SIGSTOP)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        // Do not reap an unexpected exit: the owning handle must retain the
        // PID.
        if let Some(status) = rustix::process::waitid(
            WaitId::Pid(id),
            WaitIdOptions::STOPPED
                | WaitIdOptions::EXITED
                | WaitIdOptions::NOWAIT
                | WaitIdOptions::NOHANG,
        )? {
            assert!(status.stopped());
            break;
        }
        assert!(Instant::now() < deadline, "child did not stop");
        std::thread::yield_now();
    }
    let state = ps(&child, "s", &[])?;
    pid.send_signal(libc::SIGCONT)?;
    assert_eq!(state, "T");
    Ok(())
}

#[test]
fn start_elapsed_and_cpu_times() -> Result<()> {
    let before_start = SystemTime::now();
    let child = start(&["--cpu-ms", "1100"])?;
    let after_start = SystemTime::now();
    let cpu = child.report().cpu;
    assert!((Duration::from_millis(1100)..Duration::from_millis(1200)).contains(&cpu));
    // Include idle time so returning CPU seconds as elapsed seconds, or
    // reporting 100% CPU unconditionally, cannot pass even on an idle host.
    std::thread::sleep(Duration::from_secs(1));
    let before_ps = SystemTime::now();
    let row = ps(
        &child,
        "lstart,etimes,time,times,pcpu",
        &["--date-format=%s"],
    )?;
    let after_ps = SystemTime::now();
    let fields = row.split_whitespace().collect::<Vec<_>>();
    let [start, elapsed, time, times, pcpu] = fields.as_slice() else {
        return Err(format!("unexpected row: {row}").into());
    };
    let start = start.parse::<u64>()?;
    let earliest = before_start.duration_since(UNIX_EPOCH)?.as_secs();
    let latest = (after_start - cpu).duration_since(UNIX_EPOCH)?.as_secs();
    assert!(
        (earliest..=latest).contains(&start),
        "{earliest}..={latest}: {row}"
    );
    assert_eq!((*time, *times), ("00:00:01", "1"));

    // The two wall times lose less than a tick each, in opposite directions.
    // CPU consumption itself also bounds the lifetime of a single thread.
    let tick = Duration::from_millis(10);
    let shortest = (before_ps.duration_since(after_start)? + cpu).saturating_sub(tick);
    let longest = after_ps.duration_since(before_start)? + tick;
    assert!(
        (shortest.as_secs()..=longest.as_secs()).contains(&elapsed.parse::<u64>()?),
        "{shortest:?}..={longest:?}: {row}"
    );
    // User and system time are truncated separately. Allow one more tick to
    // send the report and block, and the last displayed digit for rounding.
    let low = 100.0 * cpu.saturating_sub(2 * tick).div_duration_f64(longest) - 0.1;
    let high = 100.0 * (cpu + tick).div_duration_f64(shortest) + 0.1;
    assert!(
        (low..=high).contains(&pcpu.parse::<f64>()?),
        "{low}..={high}: {row}"
    );
    Ok(())
}

#[test]
fn resident_memory() -> Result<()> {
    let empty = start(&["--memory-mib", "0"])?;
    let full = start(&["--memory-mib", "32"])?;
    assert_eq!(
        (empty.report().memory_mib, full.report().memory_mib),
        (0, 32)
    );
    let rss = |child| -> Result<i64> { Ok(ps(child, "rss", &[])?.parse()?) };
    let difference = rss(&full)? - rss(&empty)?;
    // On arm64 macOS 27 the excess over 32 MiB in 20 pairs was 0–48 KiB.
    // Allow 16 pages either way for changes in dyld and libSystem residency.
    assert!(
        difference.abs_diff(32 * 1024) <= 256,
        "RSS delta: {difference} KiB"
    );
    Ok(())
}
