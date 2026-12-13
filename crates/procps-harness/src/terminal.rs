// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Scripted input for `top` on the session leader's private terminal.

use std::{
    fs::File,
    io::{self, Read, Write},
    num::NonZeroU16,
    os::fd::{AsFd, OwnedFd},
    process::{Child, ChildStderr, Command, ExitStatus, Output, Stdio},
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

use nix::{pty::openpty, sys::termios::tcgetattr};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    io::{FdFlags, fcntl_setfd},
    process::{Signal, ioctl_tiocsctty},
    termios::{Winsize, tcsetwinsize},
};
use serde::{Deserialize, Serialize};

use crate::{
    mask::{Mask, TopSummary},
    scenario::FixtureSpec,
    screen,
    spawn::SpawnAlone,
};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Terminal {
    rows: NonZeroU16,
    columns: NonZeroU16,
    steps: Vec<Step>,
}

/// Wait for the specified screen after each keystroke.
/// A resize is [rows, columns] in the monitoring window.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Step {
    Space(Checkpoint),
    Enter(Checkpoint),
    Quit(Checkpoint),
    Help(Checkpoint),
    Delay(Checkpoint),
    Seconds(u16),
    Resize([NonZeroU16; 2]),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
enum Checkpoint {
    #[display("monitor")]
    Monitor,
    #[display("help")]
    Help,
    #[display("prompt")]
    Prompt,
    #[display("seconds {_0}")]
    Seconds(u16),
    #[display("exit")]
    Exit,
}

/// With one fixture, top leaves the cursor just below its row. On a full
/// screen the cursor follows the task text or rests in the last column.
fn monitor_cursor(screen: &vt100::Screen, task: u16) -> bool {
    let (rows, columns) = screen.size();
    let (row, column) = screen.cursor_position();
    if task + 1 < rows.get() {
        return (row, column) == (task + 1, 0);
    }
    row == task
        && (column..columns.get() - 1).all(|x| {
            !screen
                .cell(task, x)
                .expect("within the screen")
                .has_contents()
        })
}

/// A refresh may leave every cell unchanged. Replay it from home so the
/// update itself must position the cursor, even for a cursor-only refresh.
fn monitor_update_complete(screen: &vt100::Screen, bytes: &[u8]) -> bool {
    let (rows, columns) = screen.size();
    let mut parser = vt100::Parser::new(rows, columns, 0);
    parser.process(bytes);
    let cursor = screen.cursor_position();
    if parser.screen().cursor_position() != cursor {
        return false;
    }
    // vt100 does not expose its parser state. A space moves the cursor in
    // text but is consumed inside an unfinished control sequence. Probe only
    // the replay, leaving the real parser ready for the rest of the sequence.
    parser.process(b" ");
    parser.screen().cursor_position() != cursor
}

impl Checkpoint {
    fn reached(self, screen: &vt100::Screen, pid: &str) -> bool {
        let text = screen.contents();
        let prompt = text
            .lines()
            .find(|line| line.starts_with("Change delay from "));
        match self {
            Self::Monitor => {
                let (rows, columns) = screen.size();
                let mut lines = (0..rows.get()).zip(screen.rows(0, columns.get()));
                prompt.is_none()
                    && screen.hide_cursor()
                    && lines.any(|(_, line)| line.split_whitespace().next() == Some("PID"))
                    && lines.next().is_some_and(|(task, line)| {
                        line.split_whitespace().next() == Some(pid) && monitor_cursor(screen, task)
                    })
            }
            Self::Help => {
                !screen.hide_cursor()
                    && text.contains("Help")
                    && text.contains("Type 'q' or <Esc> to continue")
            }
            Self::Prompt => {
                !screen.hide_cursor() && prompt.is_some_and(|line| line.trim_end().ends_with(" to"))
            }
            Self::Seconds(seconds) => {
                !screen.hide_cursor()
                    && prompt.is_some_and(|line| line.trim_end().ends_with(&format!(" {seconds}")))
            }
            Self::Exit => false,
        }
    }
}

impl Terminal {
    pub(crate) fn validate(
        &self,
        command: &[String],
        fixtures: &[FixtureSpec],
        mask: &Mask,
    ) -> Result<(), &'static str> {
        let [tool, options @ .., select, pid] = command else {
            return Err("expected top ... -p {fixture}");
        };
        if tool != "top"
            || select != "-p"
            || !fixtures.iter().any(|f| *pid == format!("{{{}}}", f.name))
        {
            return Err("expected top ... -p {fixture}");
        }
        let mut summary_toggles = 0;
        let mut options = options.iter().map(String::as_str);
        while let Some(option) = options.next() {
            match option {
                "-1" => summary_toggles += 1,
                "-c" => (),
                "-n" | "-d" if options.next().is_some_and(|v| v.parse::<u16>().is_ok()) => (),
                _ => return Err("expected -1, -c, -n COUNT or -d SECONDS"),
            }
        }
        if summary_toggles != 1 {
            return Err("use -1 exactly once to show all processors in one summary row");
        }
        if mask.top_summary == TopSummary::Collapsed {
            return Err("use top-summary = 'labels' to preserve screen rows");
        }
        if !(1..=16).contains(&self.steps.len()) {
            return Err("expected 1 to 16 steps");
        }
        let check_size = |rows: NonZeroU16, columns: NonZeroU16| {
            if rows.get() > 100 || columns.get() > 256 {
                return Err("terminal exceeds 100 rows or 256 columns");
            }
            Ok(())
        };
        check_size(self.rows, self.columns)?;
        let mut size = (self.rows, self.columns);
        let mut current = Checkpoint::Monitor;
        for &step in &self.steps {
            use Checkpoint::{Exit, Help, Monitor, Prompt, Seconds};
            current = match (current, step) {
                (Monitor, Step::Resize([rows, columns])) => {
                    check_size(rows, columns)?;
                    // Linux sends no SIGWINCH if the size stays the same.
                    if size == (rows, columns) {
                        return Err("a resize must change the number of rows or columns");
                    }
                    size = (rows, columns);
                    Monitor
                }
                (Monitor, Step::Space(next @ (Monitor | Exit)))
                | (Monitor | Prompt | Seconds(_), Step::Enter(next @ (Monitor | Exit))) => next,
                (Monitor, Step::Delay(Prompt)) => Prompt,
                (Prompt, Step::Seconds(value)) => Seconds(value),
                (Monitor, Step::Help(Help)) => Help,
                (Help, Step::Quit(Monitor)) => Monitor,
                (Monitor, Step::Quit(Exit)) => Exit,
                _ => return Err("unexpected input or checkpoint for this screen"),
            };
        }
        if current != Checkpoint::Exit {
            return Err("the final step must wait for exit");
        }
        Ok(())
    }
}

fn nonblocking(fd: &impl AsFd) -> io::Result<()> {
    fcntl_setfl(fd, fcntl_getfl(fd)? | OFlags::NONBLOCK)?;
    Ok(())
}

/// Retain the slave for the final termios check and the controller until
/// after the fixtures have reported their states (closing it sends SIGHUP).
pub(crate) struct Pty {
    controller: File,
    slave: OwnedFd,
    parser: vt100::Parser,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum RunError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("{0}")]
    Check(String),
}

impl Pty {
    pub(crate) fn open(script: &Terminal) -> io::Result<Self> {
        let pair = openpty(None, None)?;
        for fd in [&pair.master, &pair.slave] {
            fcntl_setfd(fd, FdFlags::CLOEXEC)?;
        }
        nonblocking(&pair.master)?;
        // The session leader still has to send its report after the hangup.
        signal_hook::flag::register(Signal::HUP.as_raw(), Arc::new(AtomicBool::new(false)))?;
        ioctl_tiocsctty(&pair.slave)?;
        let mut pty = Self {
            controller: pair.master.into(),
            slave: pair.slave,
            parser: vt100::Parser::new(script.rows, script.columns, 0),
        };
        pty.resize(script.rows, script.columns)?;
        Ok(pty)
    }

    fn resize(&mut self, rows: NonZeroU16, columns: NonZeroU16) -> io::Result<()> {
        tcsetwinsize(
            &self.slave,
            Winsize {
                ws_row: rows.get(),
                ws_col: columns.get(),
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
        )?;
        self.parser.set_size(rows, columns);
        Ok(())
    }

    fn send(&mut self, step: Step) -> io::Result<Checkpoint> {
        let (bytes, next) = match step {
            Step::Space(next) => (b" ", next),
            Step::Enter(next) => (b"\r", next),
            Step::Quit(next) => (b"q", next),
            Step::Help(next) => (b"h", next),
            Step::Delay(next) => (b"d", next),
            Step::Seconds(value) => {
                write!(self.controller, "{value}")?;
                return Ok(Checkpoint::Seconds(value));
            }
            Step::Resize([rows, columns]) => {
                self.resize(rows, columns)?;
                return Ok(Checkpoint::Monitor);
            }
        };
        self.controller.write_all(bytes)?;
        Ok(next)
    }

    pub(crate) fn run(
        &mut self,
        command: &mut Command,
        script: &Terminal,
        mask: &Mask,
        pid: &str,
    ) -> Result<(u32, Output), RunError> {
        let original = tcgetattr(&self.slave).map_err(io::Error::from)?;
        let mut child = command
            .env("TERM", "xterm-256color")
            .stdin(self.slave.try_clone()?)
            .stdout(self.slave.try_clone()?)
            .stderr(Stdio::piped())
            .spawn_alone()?;
        let errors = child.stderr.take().expect("piped stderr");
        nonblocking(&errors)?;
        let mut session = Session {
            pty: self,
            child,
            errors,
            stderr: Vec::new(),
            remaining: 1024 * 1024,
        };
        let mut stdout = String::new();
        let mut steps = script.steps.iter();
        let mut next = Checkpoint::Monitor;
        let status = loop {
            let status = session.wait(next, pid)?;
            screen::record(
                session.pty.parser.screen(),
                &next.to_string(),
                mask,
                &mut stdout,
            );
            if let Some(status) = status {
                break status;
            }
            next = session
                .pty
                .send(*steps.next().expect("validated exit step"))?;
        };
        if tcgetattr(&session.pty.slave).map_err(io::Error::from)? != original {
            return Err(RunError::Check(
                "top did not restore the terminal attributes".into(),
            ));
        }
        Ok((
            session.child.id(),
            Output {
                status,
                stdout: stdout.into_bytes(),
                stderr: session.stderr,
            },
        ))
    }
}

struct Session<'a> {
    pty: &'a mut Pty,
    child: Child,
    errors: ChildStderr,
    stderr: Vec<u8>,
    remaining: usize,
}

impl Session<'_> {
    /// Drain the rest of the update after the expected state appears.
    /// The outer runner bounds the whole group.
    fn wait(&mut self, next: Checkpoint, pid: &str) -> Result<Option<ExitStatus>, RunError> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let settle = Timespec::try_from(Duration::from_millis(25)).map_err(io::Error::other)?;
        let mut polled = 2;
        let mut changed = false;
        let mut update = (next == Checkpoint::Monitor).then(Vec::new);
        loop {
            let status = self.child.try_wait()?;
            changed |= drain(&mut self.pty.controller, &mut self.remaining, |bytes| {
                self.pty.parser.process(bytes);
                if let Some(update) = &mut update {
                    update.extend_from_slice(bytes);
                }
            })?;
            drain(&mut self.errors, &mut self.remaining, |bytes| {
                self.stderr.extend_from_slice(bytes);
            })?;
            if status.is_some()
                && (next == Checkpoint::Exit || status.is_some_and(|s| !s.success()))
            {
                return Ok(status);
            }
            if status.is_some() || Instant::now() >= deadline {
                return Err(RunError::Check(format!(
                    "waiting for {next}: {status:?}; screen: {:?}; stderr: {:?}",
                    self.pty.parser.screen().contents(),
                    String::from_utf8_lossy(&self.stderr)
                )));
            }
            let mut fds = [
                PollFd::new(&self.pty.controller, PollFlags::IN),
                PollFd::new(&self.errors, PollFlags::IN),
            ];
            let ready = poll(&mut fds[..polled], Some(&settle)).map_err(io::Error::from)?;
            // A closed stderr pipe stays readable forever. Drain it once
            // more above, but do not let it prevent the screen settling.
            if fds[1].revents().contains(PollFlags::HUP) {
                polled = 1;
            }
            if ready != 0 || !changed {
                continue;
            }
            changed = false;
            let screen = self.pty.parser.screen();
            if next.reached(screen, pid)
                && update
                    .as_deref()
                    .is_none_or(|bytes| monitor_update_complete(screen, bytes))
            {
                return Ok(None);
            }
        }
    }
}

fn drain(
    reader: &mut impl Read,
    remaining: &mut usize,
    mut consume: impl FnMut(&[u8]),
) -> Result<bool, RunError> {
    let mut bytes = [0; 8192];
    let mut received = false;
    loop {
        match reader.read(&mut bytes) {
            Ok(0) => break,
            Ok(count) => {
                *remaining = remaining
                    .checked_sub(count)
                    .ok_or_else(|| RunError::Check("terminal output exceeds 1 MiB".into()))?;
                consume(&bytes[..count]);
                received = true;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(received)
}
