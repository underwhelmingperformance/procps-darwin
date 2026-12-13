// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Exercise the terminal runner with a scripted sequence of screen updates.

use std::{
    env,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};

use assert_matches::assert_matches;
use pretty_assertions::assert_eq;
use procps_harness::{Error, FixtureEnd, Outcome, Runner, Scenario, ScenarioFile};
use rstest::rstest;

const SESSION: &str = r#"
description = "a private terminal"
command = ["top", "-p", "{one}"]

[[fixture]]
name = "one"
comm = "harness-alpha"

[terminal]
rows = 4
columns = 12
steps = [{ resize = [3, 11] }, { enter = "exit" }]
"#;

#[test]
fn the_session_leader_supplies_a_controlling_terminal() -> Result<(), Box<dyn std::error::Error>> {
    let scenario: Scenario = SESSION.parse()?;
    assert_eq!(toml::to_string(&scenario)?.parse::<Scenario>()?, scenario);
    let tools = tempfile::tempdir()?;
    let path = tools.path().join("top");
    std::fs::write(
        &path,
        r#"#!/bin/sh
[ -t 0 ] && [ -t 1 ] && [ ! -t 2 ] || exit 1
echo "$TERM $LC_ALL $TZ $2" >&2
exec 2>&-
trap 'printf "\033[3;1Hresized"' WINCH
printf '\033[?25l\033[7mPID\033[m\r\n%s test' "$2" >/dev/tty
read -r line || read -r line || exit 2
printf '\033[H\033[2J\033[?25hDone'
exit 3
"#,
    )?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    let runner = Runner::new(tools.path(), env!("CARGO_BIN_EXE_procps-harness"));
    assert_eq!(
        runner.run(&scenario)?,
        Outcome {
            status: 3,
            stdout: "monitor 12x4 cursor 1,10 hidden\n\
                 |PID         | 0..3:inverse\n\
                 |{one} test  |\n\
                 |            |\n\
                 |            |\n\
                 monitor 11x3 cursor 2,7 hidden\n\
                 |PID        | 0..3:inverse\n\
                 |{one} test |\n\
                 |resized    |\n\
                 exit 11x3 cursor 0,4 visible\n\
                 |Done       |\n\
                 |           |\n\
                 |           |\n"
                .to_owned(),
            stderr: "xterm-256color C UTC {one}\n".to_owned(),
            fixtures: [("one".to_owned(), FixtureEnd::Running)].into(),
        }
    );
    Ok(())
}

#[test]
fn a_command_must_restore_the_original_terminal_attributes()
-> Result<(), Box<dyn std::error::Error>> {
    let tools = tempfile::tempdir()?;
    let stty = env::split_paths(&env::var_os("PATH").expect("test PATH"))
        .map(|directory| directory.join("stty"))
        .find(|path| path.is_file())
        .expect("stty is in PATH");
    symlink(stty, tools.path().join("stty"))?;
    let path = tools.path().join("top");
    std::fs::write(
        &path,
        r#"#!/bin/sh
stty -echo || exit 1
printf 'PID\r\n%s test' "$2"
read -r line
"#,
    )?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    let runner = Runner::new(tools.path(), env!("CARGO_BIN_EXE_procps-harness"));
    let scenario = SESSION.replace("{ resize = [3, 11] }, ", "").parse()?;
    assert_matches!(runner.run(&scenario), Err(Error::Session { message }) if message.ends_with("top did not restore the terminal attributes"));
    Ok(())
}

#[rstest]
#[case("top", "pkill")]
#[case("{one}", "{session}")]
#[case("{one}", "0")]
#[case("-p", "-b")]
#[case("rows = 4", "rows = 0")]
#[case("columns = 12", "columns = 65535")]
#[case("enter", "signal")]
#[case("exit", "monitor")]
fn scripts_are_bounded_and_confined_to_top_and_its_fixture(#[case] from: &str, #[case] to: &str) {
    assert!(SESSION.replace(from, to).parse::<Scenario>().is_err());
}

#[test]
fn interactive_scenarios_survive_the_request_round_trip() -> Result<(), Box<dyn std::error::Error>>
{
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("scenarios");
    for file in ScenarioFile::discover(&root)? {
        if file.tool == "top" && file.name.starts_with("interactive-") {
            assert_eq!(
                toml::to_string(&file.scenario)?.parse::<Scenario>()?,
                file.scenario
            );
        }
    }
    Ok(())
}
