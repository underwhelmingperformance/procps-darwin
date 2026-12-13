// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Checks how interactive `top` leaves its terminal on suspension and exit.

use std::{
    fs::File,
    io::{self, Read, Write},
    os::{fd::OwnedFd, unix::fs::FileExt},
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

use pretty_assertions::assert_eq;
use rstest::rstest;
use rustix::{
    fs::{Mode, OFlags},
    process::{Pid, Signal, WaitId, WaitIdOptions, kill_process, waitid},
    pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt},
    termios::{
        LocalModes, OptionalActions, SpecialCodeIndex, Termios, Winsize, tcgetattr, tcsetattr,
        tcsetwinsize,
    },
};

fn has_task_header(output: &[u8]) -> bool {
    const HEADER: &[u8] = b"COMMAND";
    output.windows(HEADER.len()).any(|text| text == HEADER)
}

struct Top {
    child: Child,
    controller: File,
    terminal: OwnedFd,
    original: Termios,
    stderr: File,
    _home: tempfile::TempDir,
}

impl Top {
    fn start(args: &[&str], source: &str, logging: bool) -> io::Result<Self> {
        Self::with_output(args, source, logging, None)
    }

    fn with_output(
        args: &[&str],
        source: &str,
        logging: bool,
        output: Option<File>,
    ) -> io::Result<Self> {
        let controller = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
        rustix::io::fcntl_setfd(&controller, rustix::io::FdFlags::CLOEXEC)?;
        rustix::io::ioctl_fionbio(&controller, true)?;
        grantpt(&controller)?;
        unlockpt(&controller)?;
        let terminal = rustix::fs::open(
            ptsname(&controller, Vec::new())?,
            OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        tcsetwinsize(
            &terminal,
            Winsize {
                ws_row: 24,
                ws_col: 100,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
        )?;

        // Distinguish the caller's settings from the terminal defaults.
        let mut settings = tcgetattr(&terminal)?;
        settings.special_codes[SpecialCodeIndex::VMIN] = 4;
        settings.special_codes[SpecialCodeIndex::VTIME] = 7;
        tcsetattr(&terminal, OptionalActions::Now, &settings)?;
        let original = tcgetattr(&terminal)?;

        let home = tempfile::tempdir()?;
        let stderr = tempfile::tempfile()?;
        let mut command = Command::new(env!("CARGO_BIN_EXE_top"));
        command
            .env_clear()
            .env("HOME", home.path())
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .env("TERM", "xterm-256color")
            .env("PROCPS_DARWIN_SOURCE", source)
            .args(["-p", "0"])
            .args(args)
            .stdin(terminal.try_clone()?)
            .stdout(output.map_or_else(
                || terminal.try_clone().map(std::process::Stdio::from),
                |file| Ok(file.into()),
            )?)
            .stderr(stderr.try_clone()?);
        if logging {
            command.env("PROCPS_DARWIN_LOG", "trace");
        }

        Ok(Self {
            child: command.spawn()?,
            controller: controller.into(),
            terminal,
            original,
            stderr,
            _home: home,
        })
    }

    fn diagnostics(&self) -> io::Result<String> {
        let mut bytes = [0; 4096];
        let count = self.stderr.read_at(&mut bytes, 0)?;
        Ok(String::from_utf8_lossy(&bytes[..count]).into_owned())
    }

    fn restored(&self) -> io::Result<()> {
        // rustix prints every field, including all the special characters, but
        // neither Termios nor SpecialCodes implements PartialEq.
        let actual = tcgetattr(&self.terminal)?;
        assert_eq!(format!("{actual:?}"), format!("{:?}", self.original));
        Ok(())
    }

    fn signal(&mut self, signal: Signal) -> io::Result<()> {
        assert_eq!(self.child.try_wait()?, None);
        kill_process(Pid::from_child(&self.child), signal)?;
        Ok(())
    }

    fn frame(&mut self) -> io::Result<()> {
        let mut output = Vec::new();
        wait_for("the task header", || {
            self.drain(&mut output)?;
            if has_task_header(&output) {
                return Ok(Some(()));
            }
            if let Some(status) = self.child.try_wait()? {
                return Err(io::Error::other(format!(
                    "top exited ({status}): {}",
                    self.diagnostics()?
                )));
            }
            Ok(None)
        })?;
        let active = tcgetattr(&self.terminal)?;
        assert_eq!(
            (
                active.local_modes & (LocalModes::ISIG | LocalModes::ICANON | LocalModes::ECHO),
                active.special_codes[SpecialCodeIndex::VMIN],
                active.special_codes[SpecialCodeIndex::VTIME],
            ),
            (LocalModes::ISIG, 1, 0)
        );
        Ok(())
    }

    fn drain(&mut self, output: &mut Vec<u8>) -> io::Result<()> {
        const LIMIT: usize = 64 * 1024;
        let remaining = LIMIT - output.len();
        match (&mut self.controller)
            .take(remaining as u64)
            .read_to_end(output)
        {
            Err(error) if error.kind() != io::ErrorKind::WouldBlock => return Err(error),
            _ => {}
        }
        if output.len() == LIMIT {
            return Err(io::Error::other("too much terminal output"));
        }
        Ok(())
    }

    fn exit(&mut self, code: i32) -> io::Result<Vec<u8>> {
        let mut output = Vec::new();
        let status = wait_for("top to exit", || {
            self.drain(&mut output)?;
            self.child.try_wait()
        })?;
        self.drain(&mut output)?;
        self.restored()?;
        assert_eq!(status.code(), Some(code), "{}", self.diagnostics()?);
        Ok(output)
    }
}

impl Drop for Top {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = wait_for("cleanup", || self.child.try_wait());
        }
    }
}

fn wait_for<T>(what: &str, mut check: impl FnMut() -> io::Result<Option<T>>) -> io::Result<T> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Some(result) = check()? {
            return Ok(result);
        }
        thread::sleep(Duration::from_millis(10));
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        format!("waiting for {what}"),
    ))
}

#[rstest]
#[case::quiet(false)]
#[case::logging(true)]
fn quit_restores_the_terminal(#[case] logging: bool) -> io::Result<()> {
    let mut top = Top::start(&[], "local", logging)?;
    top.frame()?;
    top.controller.write_all(b"q")?;
    top.exit(0)?;
    if !logging {
        assert_eq!(top.diagnostics()?, "");
    }
    Ok(())
}

#[test]
fn a_failed_setup_write_restores_the_terminal() -> io::Result<()> {
    let mut top = Top::with_output(&["-n", "1"], "local", false, Some(File::open("/dev/null")?))?;
    top.exit(1)?;
    assert_eq!(
        top.diagnostics()?,
        concat!(env!("CARGO_BIN_EXE_top"), ": write error\n")
    );
    Ok(())
}

#[rstest]
#[case::first(&["-n", "1"])]
#[case::zero_delay(&["-n", "2", "-d", "0"])]
fn the_iteration_limit_restores_the_terminal(#[case] args: &[&str]) -> io::Result<()> {
    let mut top = Top::start(args, "local", false)?;
    let output = top.exit(0)?;
    assert!(has_task_header(&output));
    Ok(())
}

#[rstest]
#[case::interrupt(Signal::INT)]
#[case::hang_up(Signal::HUP)]
#[case::terminate(Signal::TERM)]
fn a_signal_restores_the_terminal(#[case] signal: Signal) -> io::Result<()> {
    let mut top = Top::start(&[], "local", false)?;
    top.frame()?;
    top.signal(signal)?;
    top.exit(0)?;
    Ok(())
}

#[test]
fn top_restores_before_stopping_and_redraws_on_continuation() -> io::Result<()> {
    let mut top = Top::start(&[], "local", false)?;
    top.frame()?;
    top.signal(Signal::TSTP)?;
    let stopped = wait_for("top to stop", || {
        Ok(waitid(
            WaitId::Pid(Pid::from_child(&top.child)),
            WaitIdOptions::STOPPED
                | WaitIdOptions::EXITED
                | WaitIdOptions::NOHANG
                | WaitIdOptions::NOWAIT,
        )?)
    })?;
    assert_eq!(stopped.stopping_signal(), Some(libc::SIGSTOP));
    top.restored()?;
    top.drain(&mut Vec::new())?;
    top.signal(Signal::CONT)?;
    top.frame()?;
    top.controller.write_all(b"q")?;
    top.exit(0)?;
    Ok(())
}

#[test]
fn a_missing_forced_helper_restores_the_terminal() -> io::Result<()> {
    // Only exercise the missing socket when no helper is installed.
    let socket = std::fs::symlink_metadata(procps_core::helper::SOCKET);
    if !socket.is_err_and(|error| error.kind() == io::ErrorKind::NotFound) {
        return Ok(());
    }
    let mut top = Top::start(&["-n", "1"], "helper", false)?;
    top.exit(1)?;
    let diagnostic = top.diagnostics()?;
    assert!(
        diagnostic.contains("cannot connect to the helper"),
        "{diagnostic}"
    );
    Ok(())
}
