// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Runs each signal case in a child with a private pseudo-terminal on stdin.

use std::{
    io,
    os::unix::process::ExitStatusExt,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use assert_matches::assert_matches;
use darwin_proc::{Pid, TerminalEvent, TerminalGuard, TerminalSignal};
use pretty_assertions::assert_eq;
use rstest::rstest;
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{Mode, OFlags, fcntl_getfl, open},
    pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt},
    stdio::{dup2_stdin, dup2_stdout},
    termios::{
        InputModes, LocalModes, OptionalActions, OutputModes, SpecialCodeIndex, tcgetattr,
        tcsetattr, ttyname,
    },
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const CASE: &str = "DARWIN_PROC_TERMINAL_CASE";
const SLAVE: &str = "DARWIN_PROC_TERMINAL_SLAVE";

fn notify(event: TerminalEvent) -> TerminalSignal {
    TerminalSignal::Notify(event)
}

fn hangup_disposition() -> Result<(bool, bool)> {
    let info = Pid::current().info()?;
    Ok((
        info.ignored_signals.contains(libc::SIGHUP),
        info.caught_signals.contains(libc::SIGHUP),
    ))
}

fn check_events(guard: &mut TerminalGuard) -> Result<()> {
    let timeout = Timespec::try_from(Duration::from_secs(2))?;
    assert_eq!(guard.drain()?, vec![]);
    for (signal, event) in [
        (libc::SIGWINCH, TerminalEvent::Resize),
        (libc::SIGTSTP, TerminalEvent::Suspend),
        (libc::SIGTTIN, TerminalEvent::Suspend),
        (libc::SIGTTOU, TerminalEvent::Suspend),
        (libc::SIGCONT, TerminalEvent::Continue),
        (libc::SIGHUP, TerminalEvent::Quit),
    ] {
        Pid::current().send_signal(signal)?;
        let mut fds = [PollFd::new(&*guard, PollFlags::IN)];
        assert_eq!(
            rustix::io::retry_on_intr(|| poll(&mut fds, Some(&timeout)))?,
            1
        );
        assert_eq!(guard.drain()?, vec![event]);
        assert_eq!(guard.drain()?, vec![]);
    }
    Ok(())
}

fn continued_after_drain(guard: &mut TerminalGuard) -> Result<()> {
    guard.restore()?;
    assert_eq!(guard.drain()?, vec![]);
    // Force the handler to queue Continue after the last drain. There is
    // no second SIGCONT to rescue a stop based on that stale result.
    Pid::current().send_signal(libc::SIGCONT)?;
    let mut fds = [PollFd::new(&*guard, PollFlags::IN)];
    let timeout = Timespec::try_from(Duration::from_secs(2))?;
    assert_eq!(
        rustix::io::retry_on_intr(|| poll(&mut fds, Some(&timeout)))?,
        1
    );
    guard.stop_unless_continued()?;
    assert_eq!(guard.drain()?, vec![TerminalEvent::Continue]);
    guard.enter()?;
    Ok(())
}

fn fail_enter(guard: &mut TerminalGuard) -> Result<()> {
    // Substitute the child's output pipe just for tcsetattr. Drop sees the
    // private terminal again, so a spurious restore would succeed.
    let terminal = rustix::io::dup(io::stdin())?;
    dup2_stdin(io::stdout())?;
    let result = guard.enter();
    dup2_stdin(terminal)?;
    assert_matches!(result, Err(error) if error.raw_os_error() == Some(libc::ENOTTY));
    Ok(())
}

fn failed_first_enter() -> Result<()> {
    let original = tcgetattr(io::stdin())?;
    let mut disabled = original.clone();
    disabled.special_codes[SpecialCodeIndex::VERASE] = libc::_POSIX_VDISABLE;
    tcsetattr(io::stdin(), OptionalActions::Now, &disabled)?;
    let mut guard = TerminalGuard::install([], b"reset".to_vec())?;
    // Drop must not overwrite this later change with the saved settings.
    tcsetattr(io::stdin(), OptionalActions::Now, &original)?;
    assert_eq!(guard.erase_byte(), None);
    fail_enter(&mut guard)
}

fn install() -> Result<(TerminalGuard, (bool, bool))> {
    let responses = [
        (libc::SIGWINCH, notify(TerminalEvent::Resize)),
        (libc::SIGCONT, notify(TerminalEvent::Continue)),
        (libc::SIGTSTP, notify(TerminalEvent::Suspend)),
        (libc::SIGTTIN, notify(TerminalEvent::Suspend)),
        (libc::SIGTTOU, notify(TerminalEvent::Suspend)),
        (libc::SIGHUP, notify(TerminalEvent::Quit)),
        (
            libc::SIGTERM,
            TerminalSignal::Default {
                message: b"fatal\n".to_vec(),
            },
        ),
        (
            libc::SIGURG,
            TerminalSignal::Default {
                message: b"ignored\n".to_vec(),
            },
        ),
    ];
    for &(signal, _) in &responses {
        darwin_proc::unblock_signal(signal)?;
    }
    assert_matches!(
        TerminalGuard::install([(libc::SIGKILL, notify(TerminalEvent::Quit))], vec![]).map(drop),
        Err(error) if error.raw_os_error() == Some(libc::EINVAL)
    );
    darwin_proc::ignore_signal(libc::SIGHUP)?;
    let previous = hangup_disposition()?;
    assert_eq!(previous, (true, false));
    let guard = TerminalGuard::install(responses, b"reset".to_vec())?;
    assert_eq!(hangup_disposition()?, (false, true));
    assert_matches!(TerminalGuard::install([], vec![]).map(drop), Err(error) if error.raw_os_error() == Some(libc::EBUSY));
    Ok((guard, previous))
}

#[test]
#[ignore = "the parent supplies a private pseudo-terminal"]
fn child() -> Result<()> {
    let case = std::env::var(CASE)?;
    assert_eq!(
        ttyname(io::stdin(), Vec::new())?.to_str()?,
        std::env::var(SLAVE)?
    );
    if case == "failed" {
        return failed_first_enter();
    }
    let saved = tcgetattr(io::stdin())?;
    let (mut guard, previous) = install()?;
    // Termios has no Eq; Debug includes all the flags, control bytes and
    // speeds.
    assert_eq!(
        format!("{:?}", tcgetattr(io::stdin())?),
        format!("{saved:?}")
    );
    guard.enter()?;
    assert_eq!(guard.erase_byte(), Some(0));
    let mut expected = saved.clone();
    expected.local_modes.insert(LocalModes::ISIG);
    expected.local_modes.remove(
        LocalModes::ECHO
            | LocalModes::ECHOCTL
            | LocalModes::ECHOE
            | LocalModes::ICANON
            | LocalModes::NOFLSH,
    );
    expected.input_modes.insert(InputModes::BRKINT);
    expected.input_modes.remove(InputModes::IGNBRK);
    expected
        .output_modes
        .remove(OutputModes::from_bits_retain(libc::TAB3));
    expected.special_codes[SpecialCodeIndex::VMIN] = 1;
    expected.special_codes[SpecialCodeIndex::VTIME] = 0;
    expected.special_codes[SpecialCodeIndex::VDISCARD] = libc::_POSIX_VDISABLE;
    assert_eq!(
        format!("{:?}", tcgetattr(io::stdin())?),
        format!("{expected:?}")
    );

    match case.as_str() {
        "events" => {
            check_events(&mut guard)?;
            guard.restore()?;
            assert_eq!(
                format!("{:?}", tcgetattr(io::stdin())?),
                format!("{saved:?}")
            );
            guard.enter()?;
            assert_eq!(
                format!("{:?}", tcgetattr(io::stdin())?),
                format!("{expected:?}")
            );
            drop(guard);
            assert_eq!(hangup_disposition()?, previous);
            drop(TerminalGuard::install([], vec![])?);
            // Darwin may still be about to invoke the old SIGHUP handler.
            let replacement = [(libc::SIGHUP, notify(TerminalEvent::Resize))];
            assert_matches!(
                TerminalGuard::install(replacement, vec![]).map(drop),
                Err(error) if error.raw_os_error() == Some(libc::EBUSY)
            );
            assert_eq!(hangup_disposition()?, previous);
        }
        "continued" => continued_after_drain(&mut guard)?,
        "reentry" => fail_enter(&mut guard)?,
        "restore" => {
            assert_eq!(rustix::io::write(io::stdin(), b"x")?, 1);
            guard.restore()?;
        }
        "drop" => {
            let stdout = rustix::io::dup(io::stdout())?;
            dup2_stdout(io::stderr())?;
            drop(guard);
            dup2_stdout(stdout)?;
        }
        "fatal" | "ignored" | "queued" | "resume" | "full" => {
            if matches!(case.as_str(), "queued" | "resume") {
                // Nobody reads the controller. Neither emergency restore
                // nor a mode change that defers it can wait for output.
                assert_eq!(rustix::io::write(io::stdin(), b"x")?, 1);
                if case == "resume" {
                    guard.enter()?;
                }
            } else if case == "full" {
                // Redirect only after libtest has printed its own output.
                dup2_stdout(io::stderr())?;
            }
            let signal = if case == "ignored" {
                libc::SIGURG
            } else {
                libc::SIGTERM
            };
            Pid::current().send_signal(signal)?;
            // Another libtest thread may receive the signal. Do not drop
            // the guard while the kernel is still delivering it.
            std::thread::park_timeout(Duration::from_secs(2));
            return Err("the emergency handler did not exit".into());
        }
        "unwind" => panic!("unwinding while the guard owns the terminal"),
        _ => return Err("unknown case".into()),
    }
    Ok(())
}

fn full_pipe() -> Result<(io::PipeReader, io::PipeWriter, OFlags)> {
    // Darwin can grow a pipe even after poll stops reporting POLLOUT.
    let (reader, writer) = io::pipe()?;
    rustix::io::ioctl_fionbio(&writer, true)?;
    loop {
        match rustix::io::write(&writer, &[0; 4096]) {
            Ok(_) => {}
            Err(rustix::io::Errno::AGAIN) => break,
            Err(error) => return Err(error.into()),
        }
    }
    rustix::io::ioctl_fionbio(&writer, false)?;
    let flags = fcntl_getfl(&writer)?;
    Ok((reader, writer, flags))
}

#[rstest]
#[case::failed_enter("failed", Some(0), None, b"")]
#[case::failed_reentry("reentry", Some(0), None, b"")]
#[case::undrained_terminal("queued", None, Some(libc::SIGTERM), b"fatal\n")]
#[case::undrained_reentry("resume", None, Some(libc::SIGTERM), b"fatal\n")]
#[case::full_pipe("full", None, Some(libc::SIGTERM), b"")]
#[case::drop_full_pipe("drop", Some(0), None, b"")]
#[case::restore_queued("restore", Some(0), None, b"")]
#[case::events("events", Some(0), None, b"")]
#[case::continued_after_drain("continued", Some(0), None, b"")]
#[case::unwind("unwind", Some(101), None, b"")]
#[case::default_action("fatal", None, Some(libc::SIGTERM), b"fatal\n")]
#[case::discarded("ignored", Some(1), None, b"ignored\n")]
fn restores_the_original_terminal(
    #[case] name: &str,
    #[case] code: Option<i32>,
    #[case] signal: Option<i32>,
    #[case] diagnostic: &[u8],
) -> Result<()> {
    let controller = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
    grantpt(&controller)?;
    unlockpt(&controller)?;
    let path = ptsname(&controller, Vec::new())?;
    let slave = open(
        path.as_c_str(),
        OFlags::RDWR | OFlags::NOCTTY,
        Mode::empty(),
    )?;
    let mut initial = tcgetattr(&slave)?;
    initial.local_modes.remove(LocalModes::ISIG);
    initial.local_modes.insert(LocalModes::NOFLSH);
    initial
        .output_modes
        .insert(OutputModes::from_bits_retain(libc::TAB3));
    initial.input_modes.insert(InputModes::IGNBRK);
    initial.special_codes[SpecialCodeIndex::VMIN] = 4;
    initial.special_codes[SpecialCodeIndex::VTIME] = 3;
    // On Darwin, NUL is a valid erase byte.
    initial.special_codes[SpecialCodeIndex::VERASE] = 0;
    tcsetattr(&slave, OptionalActions::Now, &initial)?;
    let saved = tcgetattr(&slave)?;
    let full = matches!(name, "full" | "drop")
        .then(full_pipe)
        .transpose()?;
    let stderr = if let Some((_, writer, _)) = &full {
        Stdio::from(writer.try_clone()?)
    } else {
        Stdio::piped()
    };
    let mut child = Command::new(std::env::current_exe()?)
        .args(["child", "--exact", "--ignored", "--quiet"])
        .env(CASE, name)
        .env("RUST_BACKTRACE", "0")
        .env(SLAVE, path.to_str()?)
        .stdin(slave.try_clone()?)
        .stdout(Stdio::piped())
        .stderr(stderr)
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err("terminal child timed out".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output()?;
    assert_eq!(
        (output.status.code(), output.status.signal()),
        (code, signal),
        "{output:?}"
    );
    if let Some((_reader, writer, flags)) = full {
        assert_eq!(fcntl_getfl(&writer)?, flags);
    }
    assert_eq!(format!("{:?}", tcgetattr(&slave)?), format!("{saved:?}"));
    assert_eq!(
        output.stdout.windows(5).any(|bytes| bytes == b"reset"),
        !matches!(name, "failed" | "full" | "drop" | "restore"),
        "{output:?}"
    );
    if !diagnostic.is_empty() {
        assert_eq!(output.stderr, diagnostic);
    }
    Ok(())
}
