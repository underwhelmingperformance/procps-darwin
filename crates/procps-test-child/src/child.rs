// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{ffi::OsString, io, os::unix::net::UnixDatagram, sync::mpsc, thread, time::Duration};

use clap::Parser;
use darwin_proc::current_thread_id;
use nix::sys::{
    resource::{UsageWho, getrusage},
    time::TimeValLike,
};

use crate::Report;

#[derive(Parser)]
struct Options {
    /// Total including the main thread. Keep the list of IDs within one
    /// datagram.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=64))]
    threads: u8,
    #[arg(long, allow_negative_numbers = true, value_parser = clap::value_parser!(i32).range(-20..=20))]
    nice: Option<i32>,
    #[arg(long, default_value_t = 0)]
    cpu_ms: u32,
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u16).range(0..=1024))]
    memory_mib: u16,
    /// Optional last argument for command-line matching.
    marker: Option<OsString>,
}

fn cpu_time() -> io::Result<Duration> {
    let usage = getrusage(UsageWho::RUSAGE_SELF)?;
    let micros = (usage.user_time() + usage.system_time()).num_microseconds();
    Ok(Duration::from_micros(
        micros.try_into().map_err(io::Error::other)?,
    ))
}

fn threads(count: u8) -> io::Result<Vec<u64>> {
    let mut ids = vec![current_thread_id()?];
    let (sender, receiver) = mpsc::channel();
    for _ in 1..count {
        let sender = sender.clone();
        thread::Builder::new().spawn(move || {
            let _ = sender.send(current_thread_id());
            drop(sender);
            loop {
                thread::park();
            }
        })?;
    }
    drop(sender);
    for id in receiver {
        ids.push(id?);
    }
    if ids.len() != usize::from(count) {
        return Err(io::Error::other("a thread did not report its ID"));
    }
    Ok(ids)
}

/// Sets the requested attributes, sends one `sd_notify` datagram and waits
/// for standard input to close. Called by the `procps-test-child` binary.
///
/// ```no_run
/// procps_test_child::run()?;
/// # Ok::<(), std::io::Error>(())
/// ```
///
/// # Errors
///
/// Returns an error if setup, notification or reading standard input fails.
pub fn run() -> io::Result<()> {
    let options = Options::parse();
    let path = std::env::var_os("NOTIFY_SOCKET")
        .ok_or_else(|| io::Error::other("missing NOTIFY_SOCKET"))?;
    if let Some(nice) = options.nice {
        rustix::process::setpriority_process(None, nice)?;
    }
    let nice = rustix::process::getpriority_process(None)?;
    let threads = threads(options.threads)?;
    let mut memory = vec![0_u8; usize::from(options.memory_mib) << 20];
    for page in memory.chunks_mut(rustix::param::page_size()) {
        page[0] = 1;
    }
    let target = Duration::from_millis(options.cpu_ms.into());
    let mut cpu = cpu_time()?;
    while cpu < target {
        cpu = cpu_time()?;
    }
    let report = Report {
        nice,
        threads,
        cpu,
        memory_mib: options.memory_mib,
    };
    UnixDatagram::unbound()?.send_to(report.encode().as_bytes(), path)?;
    io::copy(&mut io::stdin().lock(), &mut io::sink())?;
    std::hint::black_box(memory);
    Ok(())
}
