// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Runs `top` in batch mode on the live system, for the behaviour that the
//! reference harness cannot check, such as the effect of a signal.

use std::{
    io::{BufRead, BufReader, Read},
    process::{Command, Stdio},
};

use darwin_proc::Pid;
use pretty_assertions::assert_eq;

/// procps-ng's `top` ignores `SIGHUP` in batch mode. The test sends the signal
/// after the first frame and before the second, which `top` writes after its
/// delay of half a second, and then reads the second frame.
#[test]
fn batch_mode_ignores_a_hang_up() -> Result<(), Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_top"))
        .env("HOME", home.path())
        .env_remove("XDG_CONFIG_HOME")
        .args(["-b", "-n", "2", "-d", "0.5", "-p"])
        .arg(std::process::id().to_string())
        .env("PROCPS_DARWIN_SOURCE", "local")
        .stdout(Stdio::piped())
        .spawn()?;
    let mut stdout = BufReader::new(child.stdout.take().ok_or("no standard output")?);
    let mut first = String::new();

    // A frame ends with an empty line after the task area, which follows the
    // column header.
    while !first.contains("COMMAND") || !first.ends_with("\n\n") {
        if stdout.read_line(&mut first)? == 0 {
            break;
        }
    }

    Pid::from(i32::try_from(child.id())?).send_signal(libc::SIGHUP)?;

    let mut rest = String::new();
    stdout.read_to_string(&mut rest)?;
    let status = child.wait()?;

    assert_eq!(
        (
            status.code(),
            first.matches("top - ").count(),
            rest.matches("top - ").count()
        ),
        (Some(0), 1, 1)
    );

    Ok(())
}
