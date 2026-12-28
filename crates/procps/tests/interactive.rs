// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Checks how interactive `top` uses and restores its terminal.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::{
        fd::OwnedFd,
        unix::{fs::FileExt, process::CommandExt},
    },
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

use pretty_assertions::assert_eq;
use rstest::rstest;
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{Mode, OFlags, fcntl_getfl},
    process::{Pid, Signal, WaitId, WaitIdOptions, kill_process, waitid},
    pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt},
    termios::{
        LocalModes, OptionalActions, SpecialCodeIndex, Termios, Winsize, tcgetattr, tcsetattr,
        tcsetwinsize,
    },
};

fn contains(output: &[u8], text: &str) -> bool {
    output
        .windows(text.len())
        .any(|bytes| bytes == text.as_bytes())
}

struct Top {
    child: Child,
    controller: File,
    terminal: OwnedFd,
    original: Termios,
    stderr: File,
    home: tempfile::TempDir,
}

impl Top {
    fn start(args: &[&str], source: &str, logging: bool) -> io::Result<Self> {
        Self::with_terminal(args, source, logging, None, None)
    }

    fn with_terminal(
        args: &[&str],
        source: &str,
        logging: bool,
        output: Option<File>,
        erase: Option<u8>,
    ) -> io::Result<Self> {
        Self::launch(args, source, logging, output, erase, tempfile::tempdir()?)
    }

    fn launch(
        args: &[&str],
        source: &str,
        logging: bool,
        output: Option<File>,
        erase: Option<u8>,
        home: tempfile::TempDir,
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
        if let Some(byte) = erase {
            settings.special_codes[SpecialCodeIndex::VERASE] = byte;
        }
        tcsetattr(&terminal, OptionalActions::Now, &settings)?;
        let original = tcgetattr(&terminal)?;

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
            home,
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

    fn wait_for_text(&mut self, text: &str) -> io::Result<()> {
        let mut output = Vec::new();
        wait_for(text, || {
            self.drain(&mut output)?;
            if contains(&output, text) {
                return Ok(Some(()));
            }
            if let Some(status) = self.child.try_wait()? {
                return Err(io::Error::other(format!(
                    "top exited ({status}): {}",
                    self.diagnostics()?
                )));
            }
            Ok(None)
        })
    }

    fn wait_for_full_pipe(&self, writer: &io::PipeWriter) -> io::Result<()> {
        wait_for("interactive mode and a full pipe", || {
            let active = !tcgetattr(&self.terminal)?
                .local_modes
                .contains(LocalModes::ICANON);
            let mut fds = [PollFd::new(writer, PollFlags::OUT)];
            let full = poll(&mut fds, Some(&Timespec::default()))? == 0;
            Ok((active && full).then_some(()))
        })
    }

    fn frame(&mut self) -> io::Result<()> {
        self.wait_for_text("COMMAND")?;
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

#[rstest]
#[case::control(0x1d, "123457")]
#[case::printable(b'#', "123456#7")]
fn delay_prompt_uses_the_original_erase_setting(
    #[case] erase: u8,
    #[case] expected: &str,
) -> io::Result<()> {
    let mut top = Top::with_terminal(&["-d", "60"], "local", false, None, Some(erase))?;
    top.frame()?;
    top.controller.write_all(b"d")?;
    top.wait_for_text("Change delay from")?;
    top.controller.write_all(b"123456")?;
    top.wait_for_text("123456")?;
    top.controller.write_all(&[erase])?;
    top.wait_for_text("12345")?;
    top.controller.write_all(b"7")?;
    top.wait_for_text(expected)?;
    top.signal(Signal::TERM)?;
    top.exit(0)?;
    Ok(())
}

#[rstest]
#[case::version("top", "-V")]
#[case::defaults("top-ng", "-A")]
fn malformed_personal_settings_precede_options(
    #[case] program: &str,
    #[case] option: &str,
) -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let legacy = home.path().join(format!(".{program}rc"));
    fs::write(&legacy, b"invalid\n")?;
    let output = Command::new(env!("CARGO_BIN_EXE_top"))
        .arg0(program)
        .env_clear()
        .env("HOME", home.path())
        .env("LC_ALL", "C")
        .arg(option)
        .output()?;
    assert_eq!(
        (output.status.code(), output.stdout, output.stderr),
        (
            Some(1),
            Vec::new(),
            format!(
                "{program}: incompatible rcfile, you should delete '{}'\n",
                legacy.display()
            )
            .into_bytes()
        )
    );
    Ok(())
}

#[rstest]
#[case::accept(b"\r", 2)]
#[case::cancel(b"q", -1)]
#[case::escape(b"\x1b", -1)]
fn the_colour_editor_updates_the_saved_palette(
    #[case] close: &[u8],
    #[case] task: i16,
) -> io::Result<()> {
    let mut top = Top::start(&["-1", "-d", "60"], "local", false)?;
    top.frame()?;
    top.controller.write_all(b"Z")?;
    top.wait_for_text("to commit and end")?;
    top.controller.write_all(b"2")?;
    top.wait_for_text("to commit and end")?;
    top.controller.write_all(close)?;
    top.wait_for_text("Tasks:")?;
    top.controller.write_all(b"W")?;
    top.wait_for_text("Wrote configuration")?;
    top.controller.write_all(b"q")?;
    top.exit(0)?;
    let config = fs::read_to_string(top.home.path().join(".config/procps/toprc"))?;
    let palette = config
        .lines()
        .find(|line| line.contains("summclr="))
        .expect("first window palette");
    assert_eq!(
        palette,
        format!(
            "\tsummclr=1, msgsclr=1, headclr=3, taskclr={task}, task_xy=1, core_types=0, cores_vs_cpus=0, swap_off=0"
        )
    );
    Ok(())
}

#[test]
fn write_saves_live_settings_and_replaces_the_personal_file() -> io::Result<()> {
    let mut top = Top::start(&["-d", "60", "-o", "FOOT"], "local", false)?;
    top.frame()?;
    top.controller.write_all(b"d")?;
    top.wait_for_text("Change delay from 60.0")?;
    top.controller.write_all(b"7.25\r")?;
    top.wait_for_text("\x1b[?25l")?;
    top.controller.write_all(b"W")?;
    top.wait_for_text("Wrote configuration")?;
    top.controller.write_all(b"q")?;
    top.exit(0)?;

    let first = fs::read(top.home.path().join(".config/procps/toprc"))?;
    let home = tempfile::tempdir()?;
    let legacy = home.path().join(".toprc");
    fs::write(&legacy, &first)?;
    let mut next = Top::launch(&[], "local", false, None, None, home)?;
    next.frame()?;
    next.controller.write_all(b"d")?;
    next.wait_for_text("Change delay from 7.2")?;
    next.controller.write_all(b"9\r")?;
    next.wait_for_text("\x1b[?25l")?;
    next.controller.write_all(b"W")?;
    next.wait_for_text("Wrote configuration")?;
    next.controller.write_all(b"q")?;
    next.exit(0)?;
    let second = fs::read(&legacy)?;
    assert_ne!(first, second);
    let files = fs::read_dir(next.home.path())?
        .map(|entry| entry.map(|file| file.path()))
        .collect::<io::Result<Vec<_>>>()?;
    assert_eq!(files, vec![legacy]);
    Ok(())
}

#[test]
fn a_pipe_runs_only_after_selection_and_ctrl_c_returns_its_output() -> io::Result<()> {
    let mut first = Top::start(&["-1", "-s"], "local", false)?;
    first.frame()?;
    first.controller.write_all(b"W")?;
    first.wait_for_text("Wrote configuration")?;
    first.controller.write_all(b"q")?;
    first.exit(0)?;

    let mut config = fs::read(first.home.path().join(".config/procps/toprc"))?;
    let home = tempfile::tempdir()?;
    let file = home.path().join(".toprc");
    let marker = home.path().join("ready");
    let entries =
        b"\npipe\tOutput\tprintf 'sample %d\\n'; : > \"$HOME/ready\"; exec /bin/sleep 30\n";
    config.extend_from_slice(entries);
    fs::write(&file, config)?;

    let mut top = Top::launch(&["-s"], "local", false, None, None, home)?;
    top.frame()?;
    top.controller.write_all(b"W")?;
    top.wait_for_text("Wrote configuration")?;
    assert!(fs::read(&file)?.ends_with(entries));
    top.controller.write_all(b"Y")?;
    top.wait_for_text("inspect at PID")?;
    top.controller.write_all(b"\r")?;
    top.wait_for_text("Options")?;
    assert!(!marker.exists());
    top.controller.write_all(b"\r")?;
    wait_for("inspection command", || Ok(marker.exists().then_some(())))?;
    top.signal(Signal::INT)?;
    top.wait_for_text(&format!("sample {}", top.child.id()))?;
    top.controller.write_all(b"q")?;
    top.frame()?;
    top.controller.write_all(b"q")?;
    top.exit(0)?;
    Ok(())
}

fn fill_pipe(writer: &io::PipeWriter) -> io::Result<usize> {
    rustix::io::ioctl_fionbio(writer, true)?;
    let mut count = 0;
    loop {
        match rustix::io::write(writer, &[0; 4096]) {
            Ok(n) => count += n,
            Err(rustix::io::Errno::AGAIN) => break,
            Err(error) => return Err(error.into()),
        }
    }
    rustix::io::ioctl_fionbio(writer, false)?;
    Ok(count)
}

#[rstest]
#[case::setup_key(true, None)]
#[case::setup_signal(true, Some(Signal::TERM))]
#[case::frame_key(false, None)]
#[case::frame_signal(false, Some(Signal::TERM))]
fn a_full_pipe_does_not_delay_quit(
    #[case] setup: bool,
    #[case] signal: Option<Signal>,
) -> io::Result<()> {
    let (mut reader, writer) = io::pipe()?;
    fill_pipe(&writer)?;
    if !setup {
        // Leave room for setup and part of a frame, without having to
        // collect enough snapshots to fill a whole pipe.
        reader.read_exact(&mut [0; 2 * libc::PIPE_BUF])?;
    }
    let flags = fcntl_getfl(&writer)?;
    let stdout = File::from(OwnedFd::from(writer.try_clone()?));
    let mut top = Top::with_terminal(&["-d", "0"], "local", false, Some(stdout), None)?;
    top.wait_for_full_pipe(&writer)?;
    assert_eq!(fcntl_getfl(&writer)?, flags);
    if let Some(signal) = signal {
        top.signal(signal)?;
    } else {
        top.controller.write_all(b"q")?;
    }
    top.exit(0)?;
    assert_eq!(top.diagnostics()?, "");
    assert_eq!(fcntl_getfl(&writer)?, flags);
    Ok(())
}

#[test]
fn a_closed_pipe_restores_the_terminal_without_a_diagnostic() -> io::Result<()> {
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let stdout = File::from(OwnedFd::from(writer));
    let mut top = Top::with_terminal(&["-n", "1"], "local", false, Some(stdout), None)?;
    top.exit(0)?;
    assert_eq!(top.diagnostics()?, "");
    Ok(())
}

#[rstest]
#[case::frame(false)]
#[case::save_during_last_frame(true)]
fn a_pipe_that_drains_receives_setup_frame_and_teardown(#[case] save: bool) -> io::Result<()> {
    let (mut reader, writer) = io::pipe()?;
    let count = fill_pipe(&writer)?;
    reader.read_exact(&mut [0; 2 * libc::PIPE_BUF])?;
    let stdout = File::from(OwnedFd::from(writer.try_clone()?));
    let mut top = Top::with_terminal(&["-n", "1"], "local", false, Some(stdout), None)?;
    top.wait_for_full_pipe(&writer)?;
    if save {
        top.controller.write_all(b"W")?;
        let path = top.home.path().join(".config/procps/toprc");
        wait_for("the configuration file", || {
            Ok(path.try_exists()?.then_some(()))
        })?;
    }
    drop(writer);
    reader.read_exact(&mut vec![0; count - 2 * libc::PIPE_BUF])?;
    top.exit(0)?;
    let mut output = Vec::new();
    reader.read_to_end(&mut output)?;
    assert!(output.starts_with(b"\x1b[?1h\x1b="));
    assert!(contains(&output, "COMMAND"));
    assert_eq!(contains(&output, "Wrote configuration"), save);
    assert!(contains(&output, "\x1b[?1l\x1b>"));
    assert_eq!(top.diagnostics()?, "");
    Ok(())
}

#[test]
fn a_failed_setup_write_restores_the_terminal() -> io::Result<()> {
    let mut top = Top::with_terminal(
        &["-n", "1"],
        "local",
        false,
        Some(File::open("/dev/null")?),
        None,
    )?;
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
    assert!(contains(&output, "COMMAND"));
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
