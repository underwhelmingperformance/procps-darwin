// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    fs::{File, Permissions},
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileExt, PermissionsExt},
            net::UnixDatagram,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use darwin_proc::Pid;
use nix::sys::event::{EvFlags, EventFilter, FilterFlag, KEvent, Kqueue};

use crate::{FixtureReport, Report};

/// Why a child could not be started or used for live measurements.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// A pathname exceeds the Darwin `sun_path` limit, excluding the NUL.
    #[error("notification socket path exceeds 103 bytes: {0:?}")]
    PathTooLong(PathBuf),
    /// Setting up the socket or spawning the child failed.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// The process started but did not become ready.
    #[error("{cause}; stdout: {stdout:?}; stderr: {stderr:?}")]
    NotReady {
        /// Reason the child was rejected.
        #[source]
        cause: Failure,
        /// Initial standard output.
        stdout: String,
        /// Initial standard error.
        stderr: String,
    },
}

/// Why a running child could not be used.
#[derive(Debug, thiserror::Error)]
pub enum Failure {
    /// The process exited, even if it sent a report first.
    #[error("child exited before readiness was confirmed")]
    Exited,
    /// The readiness deadline passed.
    #[error("timed out waiting for readiness")]
    TimedOut,
    /// The datagram was not a complete readiness report.
    #[error("invalid readiness report")]
    InvalidReport,
    /// A system call failed.
    #[error(transparent)]
    Io(#[from] io::Error),
}

fn check_path(path: &Path) -> Result<(), StartError> {
    if path.as_os_str().len() > 103 {
        return Err(StartError::PathTooLong(path.to_owned()));
    }
    Ok(())
}

// kqueue can return the exit and socket events together, in either order.
fn check_events(events: &[KEvent]) -> Result<(), Failure> {
    for event in events {
        if event.flags().contains(EvFlags::EV_ERROR) {
            let errno = i32::try_from(event.data()).map_err(io::Error::other)?;
            if errno == nix::libc::ESRCH {
                return Err(Failure::Exited);
            }
            return Err(io::Error::from_raw_os_error(errno).into());
        }
        match event.filter().map_err(io::Error::from)? {
            EventFilter::EVFILT_PROC => return Err(Failure::Exited),
            EventFilter::EVFILT_TIMER => return Err(Failure::TimedOut),
            EventFilter::EVFILT_READ => (),
            _ => return Err(io::Error::other("unexpected kqueue filter").into()),
        }
    }
    Ok(())
}

struct Endpoint {
    socket: UnixDatagram,
    path: PathBuf,
    _directory: tempfile::TempDir,
}

impl Endpoint {
    fn bind() -> Result<Self, StartError> {
        let directory = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()?;
        let path = directory.path().join("n");
        check_path(&path)?;
        let socket = UnixDatagram::bind(&path)?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket,
            path,
            _directory: directory,
        })
    }

    fn wait<T>(
        &self,
        child: &mut Child,
        limit: Duration,
        parse: impl FnOnce(&[u8]) -> Option<T>,
    ) -> Result<T, Failure> {
        let deadline = Instant::now() + limit;
        let queue = Kqueue::new().map_err(io::Error::from)?;
        let flags = EvFlags::EV_ADD | EvFlags::EV_ONESHOT;
        let read = KEvent::new(
            self.socket.as_raw_fd().cast_unsigned() as usize,
            EventFilter::EVFILT_READ,
            flags,
            FilterFlag::empty(),
            0,
            0,
        );
        let exit = KEvent::new(
            child.id() as usize,
            EventFilter::EVFILT_PROC,
            flags,
            FilterFlag::NOTE_EXIT,
            0,
            0,
        );
        let mut events = [read; 3];
        loop {
            if child.try_wait()?.is_some() {
                return Err(Failure::Exited);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(Failure::TimedOut);
            }
            let millis =
                isize::try_from(remaining.as_nanos().div_ceil(1_000_000)).unwrap_or(isize::MAX);
            let timer = KEvent::new(
                1,
                EventFilter::EVFILT_TIMER,
                flags,
                FilterFlag::empty(),
                millis,
                0,
            );
            let result = queue.kevent(&[read, exit, timer], &mut events, None);
            // An exit between try_wait and registration can also be reported
            // as ESRCH. Check the child before considering a queued report.
            if child.try_wait()?.is_some() {
                return Err(Failure::Exited);
            }
            let count = match result {
                Err(nix::errno::Errno::EINTR) => continue,
                Err(nix::errno::Errno::ESRCH) => return Err(Failure::Exited),
                other => other.map_err(io::Error::from)?,
            };
            check_events(&events[..count])?;
            if Instant::now() >= deadline {
                return Err(Failure::TimedOut);
            }
            // Read one byte beyond the maximum so truncation cannot turn an
            // oversized datagram into a valid one.
            let mut bytes = [0; 2049];
            let len = self.socket.recv(&mut bytes)?;
            if len == bytes.len() {
                return Err(Failure::InvalidReport);
            }
            let report = parse(&bytes[..len]).ok_or(Failure::InvalidReport)?;
            if child.try_wait()?.is_some() {
                return Err(Failure::Exited);
            }
            return Ok(report);
        }
    }
}

/// Owns the process even if the readiness check fails or the test unwinds.
struct Guard(Child);

impl Guard {
    fn ended(&mut self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            match self.0.try_wait() {
                Ok(Some(_)) => return true,
                // After ECHILD the PID may belong to an unrelated process.
                Err(error) if error.raw_os_error() == Some(nix::libc::ECHILD) => return true,
                Ok(None) | Err(_) => (),
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        if !self.ended(Duration::from_millis(250)) {
            let _ = self.0.kill();
            if !self.ended(Duration::from_secs(2)) {
                // A kernel call can delay exit even after SIGKILL. Waiting
                // here could block the test during unwinding.
                let pid = rustix::process::Pid::from_child(&self.0);
                let _ = std::thread::Builder::new().spawn(move || {
                    let _ =
                        rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::empty());
                });
            }
        }
    }
}

// A file cannot block on a full pipe or a descendant keeping a writer open.
fn diagnostics(file: &File) -> String {
    let mut bytes = [0; 4096];
    match file.read_at(&mut bytes, 0) {
        Ok(len) => String::from_utf8_lossy(&bytes[..len]).into_owned(),
        Err(error) => format!("cannot read diagnostics: {error}"),
    }
}

/// Starts a libtest fixture with a private `NOTIFY_SOCKET`. The caller chooses
/// whether standard input is piped or inherited and owns the returned child,
/// including its standard output pipe, which closes when the fixture ends.
///
/// ```no_run
/// use std::{
///     process::{Command, Stdio},
///     time::Duration,
/// };
/// let (mut child, report) = procps_test_child::start_fixture(
///     Command::new("fixture").stdin(Stdio::piped()),
///     Duration::from_secs(60),
/// )?;
/// child.wait()?;
/// # Ok::<(), procps_test_child::StartError>(())
/// ```
///
/// # Errors
///
/// Returns [`StartError`] if setup fails or the child does not report before
/// the deadline. A child that fails to report is stopped and reaped.
pub fn start_fixture(
    command: &mut Command,
    limit: Duration,
) -> Result<(Child, FixtureReport), StartError> {
    let endpoint = Endpoint::bind()?;
    let stderr = tempfile::tempfile()?;
    let mut child = command
        .env("NOTIFY_SOCKET", &endpoint.path)
        .stdout(Stdio::piped())
        .stderr(stderr.try_clone()?)
        .spawn()?;
    match endpoint.wait(&mut child, limit, FixtureReport::parse) {
        Ok(report) => Ok((child, report)),
        Err(cause) => {
            let stdout = child.stdout.take();
            drop(Guard(child));
            let mut bytes = [0; 4096];
            let stdout = stdout
                .and_then(|mut pipe| {
                    rustix::io::ioctl_fionbio(&pipe, true).ok()?;
                    let count = pipe.read(&mut bytes).ok()?;
                    Some(String::from_utf8_lossy(&bytes[..count]).into_owned())
                })
                .unwrap_or_default();
            Err(StartError::NotReady {
                cause,
                stdout,
                stderr: diagnostics(&stderr),
            })
        }
    }
}

/// A child that was alive after a complete report. Dropping it closes its
/// standard input, then kills it if necessary and reaps it. Darwin supplies
/// no sender credentials on these datagrams; this is not an identity check.
pub struct ReadyChild {
    guard: Guard,
    report: Report,
}

impl ReadyChild {
    /// Binds a private `NOTIFY_SOCKET`, starts the child with piped standard
    /// input and waits up to 60 seconds for a readiness report.
    ///
    /// ```no_run
    /// let child =
    ///     procps_test_child::ReadyChild::start(&mut std::process::Command::new("procps-test-child"))?;
    /// # Ok::<(), procps_test_child::StartError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`StartError`] if setup fails or the child does not become
    /// ready.
    pub fn start(command: &mut Command) -> Result<Self, StartError> {
        let endpoint = Endpoint::bind()?;
        let stdout = tempfile::tempfile()?;
        let stderr = tempfile::tempfile()?;
        let mut guard = Guard(
            command
                .env("NOTIFY_SOCKET", &endpoint.path)
                .stdin(Stdio::piped())
                .stdout(stdout.try_clone()?)
                .stderr(stderr.try_clone()?)
                .spawn()?,
        );
        match endpoint.wait(&mut guard.0, Duration::from_secs(60), Report::parse) {
            Ok(report) => Ok(Self { guard, report }),
            Err(cause) => {
                drop(guard);
                Err(StartError::NotReady {
                    cause,
                    stdout: diagnostics(&stdout),
                    stderr: diagnostics(&stderr),
                })
            }
        }
    }

    /// The PID obtained from the owned process handle.
    ///
    /// ```no_run
    /// # let child = procps_test_child::ReadyChild::start(&mut std::process::Command::new("procps-test-child"))?;
    /// assert!(child.pid().as_raw() > 0);
    /// # Ok::<(), procps_test_child::StartError>(())
    /// ```
    #[must_use]
    pub fn pid(&self) -> Pid {
        Pid::from(rustix::process::Pid::from_child(&self.guard.0).as_raw_pid())
    }

    /// The attributes reported before the child blocked on standard input.
    ///
    /// ```no_run
    /// # let child = procps_test_child::ReadyChild::start(&mut std::process::Command::new("procps-test-child"))?;
    /// assert_eq!(child.report().threads.len(), 1);
    /// # Ok::<(), procps_test_child::StartError>(())
    /// ```
    #[must_use]
    pub fn report(&self) -> &Report {
        &self.report
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt, path::Path, time::Instant};

    use assert_matches::assert_matches;
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::*;

    type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

    #[test]
    fn socket_paths_count_bytes() {
        let short = "é".repeat(51) + "x";
        let long = "é".repeat(52);
        assert!(check_path(Path::new(&short)).is_ok());
        assert_matches!(check_path(Path::new(&long)), Err(StartError::PathTooLong(path)) if path == Path::new(&long));
    }

    #[test]
    fn private_distinct_endpoints_are_removed() -> Result<()> {
        let first = Endpoint::bind()?;
        let second = Endpoint::bind()?;
        assert_ne!(first.path, second.path);
        let dir = first.path.parent().ok_or("no parent")?.to_owned();
        assert_eq!(fs::metadata(&dir)?.permissions().mode() & 0o777, 0o700);
        drop(first);
        assert!(!dir.try_exists()?);
        assert!(second.path.try_exists()?);
        Ok(())
    }

    #[test]
    fn early_exit_captures_diagnostics() {
        let result = ReadyChild::start(
            Command::new("/bin/sh").args(["-c", "echo out; echo err >&2; exit 3"]),
        );
        assert_matches!(result.map(drop), Err(StartError::NotReady { cause: Failure::Exited, stdout, stderr }) if stdout == "out\n" && stderr == "err\n");
    }

    #[test]
    fn silence_expires_and_reaps() -> Result<()> {
        let mut guard = Guard(Command::new("/bin/cat").stdin(Stdio::piped()).spawn()?);
        let pid = rustix::process::Pid::from_child(&guard.0);
        let endpoint = Endpoint::bind()?;
        let start = Instant::now();
        assert_matches!(
            endpoint.wait(&mut guard.0, Duration::from_millis(25), Report::parse),
            Err(Failure::TimedOut)
        );
        drop(guard);
        assert!(start.elapsed() < Duration::from_secs(3));
        assert_matches!(
            rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::NOHANG),
            Err(rustix::io::Errno::CHILD)
        );
        Ok(())
    }

    #[test]
    fn a_child_ignoring_eof_is_reaped_during_unwinding() -> Result<()> {
        let guard = Guard(
            Command::new("/bin/sleep")
                .arg("30")
                .stdin(Stdio::piped())
                .spawn()?,
        );
        let pid = rustix::process::Pid::from_child(&guard.0);
        let start = Instant::now();
        let result = std::panic::catch_unwind(move || {
            let _guard = guard;
            panic!("test assertion failed");
        });
        assert!(result.is_err());
        assert!(start.elapsed() < Duration::from_secs(3));
        assert_matches!(
            rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::NOHANG),
            Err(rustix::io::Errno::CHILD)
        );
        Ok(())
    }

    #[test]
    fn an_exit_wins_even_if_the_socket_is_readable_first() {
        let read = KEvent::new(
            1,
            EventFilter::EVFILT_READ,
            EvFlags::empty(),
            FilterFlag::empty(),
            1,
            0,
        );
        let exit = KEvent::new(
            2,
            EventFilter::EVFILT_PROC,
            EvFlags::empty(),
            FilterFlag::NOTE_EXIT,
            0,
            0,
        );
        assert_matches!(check_events(&[read, exit]), Err(Failure::Exited));
    }

    #[rstest]
    #[case::silent(false)]
    #[case::queued_report(true)]
    fn exited_before_registration(#[case] report: bool) -> Result<()> {
        let endpoint = Endpoint::bind()?;
        let mut guard = Guard(Command::new("/usr/bin/true").spawn()?);
        if report {
            UnixDatagram::unbound()?.send_to(
                b"READY=1\nNICE=5\nTHREADS=7\nCPU_US=3\nMEMORY_MIB=4",
                &endpoint.path,
            )?;
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while rustix::process::waitid(
            rustix::process::WaitId::Pid(rustix::process::Pid::from_child(&guard.0)),
            rustix::process::WaitIdOptions::EXITED
                | rustix::process::WaitIdOptions::NOWAIT
                | rustix::process::WaitIdOptions::NOHANG,
        )?
        .is_none()
        {
            assert!(Instant::now() < deadline, "child did not exit");
            std::thread::yield_now();
        }
        assert_matches!(
            endpoint.wait(&mut guard.0, Duration::from_secs(1), Report::parse),
            Err(Failure::Exited)
        );
        Ok(())
    }

    #[test]
    fn incomplete_datagrams_do_not_combine() -> Result<()> {
        let endpoint = Endpoint::bind()?;
        let mut guard = Guard(Command::new("/bin/cat").stdin(Stdio::piped()).spawn()?);
        let sender = UnixDatagram::unbound()?;
        sender.send_to(b"READY=1\n", &endpoint.path)?;
        sender.send_to(b"NICE=5\nTHREADS=7\nCPU_US=3\nMEMORY_MIB=4", &endpoint.path)?;
        assert_matches!(
            endpoint.wait(&mut guard.0, Duration::from_secs(1), Report::parse),
            Err(Failure::InvalidReport)
        );
        Ok(())
    }
}
