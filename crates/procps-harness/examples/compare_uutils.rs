// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Read-only comparison inside the private Linux container in
//! `scripts/compare-uutils`.

use std::{io::Write, path::Path, process::ExitCode, time::Duration};

use procps_harness::{Error, Outcome, Runner, ScenarioFile};
use rustix::{io::Errno, process::WaitOptions};

#[derive(Debug, thiserror::Error)]
enum ComparisonError {
    #[error("run scripts/compare-uutils in a private Docker PID namespace")]
    NotIsolated,
    #[error("expected the procps-ng 4.0.8 echo-without-pattern golden")]
    WrongReference,
    #[error(transparent)]
    Harness(#[from] Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Scenario(#[from] toml::ser::Error),
}

fn main() -> ExitCode {
    procps_harness::host(|| match compare() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(std::io::stderr().lock(), "compare-uutils: {error}");
            ExitCode::FAILURE
        }
    })
}

fn compare() -> Result<(), ComparisonError> {
    if std::process::id() != 1
        || !Path::new("/.dockerenv").exists()
        || rustix::process::geteuid().as_raw() != 65534
    {
        return Err(ComparisonError::NotIsolated);
    }
    let golden = Path::new("/golden");
    if !Outcome::read(&golden.join("pkill/echo-without-pattern.toml"))?
        .stdout
        .starts_with("session-leader killed (pid {session})\n")
    {
        return Err(ComparisonError::WrongReference);
    }
    let runner =
        Runner::new("/tools", std::env::current_exe()?).with_timeout(Duration::from_secs(10));
    let mut report = std::io::stdout().lock();
    writeln!(report, "tool\tfeature\tscenario\tresult\tdetail")?;
    for file in ScenarioFile::discover(Path::new("/scenarios"))? {
        let expected = Outcome::read(&file.golden_path(golden))?;
        // Use the validated scenario's wire representation. Its fields are
        // private.
        let scenario = toml::Value::try_from(&file.scenario)?;
        let command: Vec<_> = scenario["command"]
            .as_array()
            .expect("scenario command is an array")
            .iter()
            .map(|arg| arg.as_str().expect("command arguments are strings"))
            .collect();
        let feature = feature(&file, &expected, scenario.get("terminal").is_some());
        let (result, detail) = if permitted(&file.tool, &command) {
            let result = comparison_row(&expected, runner.run(&file.scenario))?;
            reap_adopted_children()?;
            result
        } else {
            ("non-comparable", "outside reviewed command set".to_owned())
        };
        writeln!(
            report,
            "{}\t{feature}\t{}\t{result}\t{detail}",
            file.tool, file.name
        )?;
    }
    Ok(())
}

// Even inside a private PID namespace, do not try an unscoped or unreviewed
// pkill, including one expected to fail before selecting any processes.
fn permitted(tool: &str, command: &[&str]) -> bool {
    if command.first() != Some(&tool) {
        return false;
    }
    match command {
        ["pkill", "-s", "0", args @ ..] => matches!(
            args,
            ["harness-alpha" | "harness-gamma"]
                | [
                    "-e" | "-c" | "-info" | "-l" | "-RTMIN+31" | "-0" | "-STOP",
                    "harness-alpha"
                ]
                | ["-e", "-c", "harness-alpha"]
                | ["--signal", "KILL", "harness-beta"]
                | ["--signal", "-9" | "BOGUS", "harness-alpha"]
                | ["-e", "-Q", "harness-it"]
                | ["-m", "a{{1"]
        ),
        ["ps" | "top" | "pgrep", ..]
        | [
            "pkill",
            "-0",
            "-e",
            "--list-full" | "--list-name" | "-Q",
            "-p",
            "{a1},{b1}",
        ]
        | [
            "pkill",
            "-0",
            "-s",
            "0",
            "-e",
            "-c",
            "--list-full",
            "harness-alpha",
        ]
        | ["pkill", "-0", "-e", "-s", "0"]
        | ["pkill", "-0", "-e", "-s", "0", "-F", "pids"] => true,
        _ => false,
    }
}

fn feature(file: &ScenarioFile, expected: &Outcome, pty: bool) -> &'static str {
    let name = file.name.as_str();
    match file.tool.as_str() {
        "top" if pty => "pty",
        "top" if name.starts_with("toprc-") => "configuration",
        "top" if name.starts_with("batch") => "batch",
        "top" if name.starts_with("interactive-") => "terminal-validation",
        "pgrep" if name.starts_with("regex-") => "regex",
        "pgrep" | "pkill" if name.contains("pidfile") => "pidfile",
        "ps" if name.starts_with("threads-") || name.starts_with("signal-names") => {
            "threads-signals"
        }
        "ps" if name.starts_with("sort-") || name.starts_with("forest-") => "ordering",
        "ps" if name.starts_with("select-") => "selection",
        _ if name.starts_with("help") || matches!(name, "list-specifiers" | "list-fields") => {
            "help"
        }
        _ if expected.status != 0 && !expected.stderr.is_empty() => "diagnostics",
        "pkill" => "actions",
        "pgrep" => "matching-output",
        "ps" => "formatting",
        _ => "options",
    }
}

fn comparison_row(
    expected: &Outcome,
    result: Result<Outcome, Error>,
) -> Result<(&'static str, String), Error> {
    match result {
        Ok(actual) => {
            let detail = if expected == &actual {
                String::new()
            } else {
                format!("{actual:?}")
            };
            Ok((classify(expected, &actual), detail))
        }
        Err(
            error @ (Error::Timeout { .. }
            | Error::PtyRun { .. }
            | Error::LeaderSignalled(_)
            | Error::LeaderStopped(_)
            | Error::DecoyDisturbed { .. }
            | Error::NotUtf8 { .. }),
        ) => Ok(("failure", format!("{error:?}"))),
        Err(error) => Err(error),
    }
}

// As PID 1 we adopt the command and fixtures if the session leader dies
// before reaping them. Wait only between runs, after the runner has reaped
// the leader and decoys. A child still exiting can wait until the next run.
fn reap_adopted_children() -> std::io::Result<()> {
    loop {
        match rustix::process::wait(WaitOptions::NOHANG) {
            Ok(Some(_)) | Err(Errno::INTR) => {}
            Ok(None) | Err(Errno::CHILD) => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    }
}

// Count explicit refusals of successful invocations, not distinct missing
// options. A different diagnostic for a reference error is still a failure.
fn classify(expected: &Outcome, actual: &Outcome) -> &'static str {
    if expected == actual {
        "exact"
    } else if expected.status == 0
        && actual.status != 0
        && (actual.stderr.starts_with("error: unexpected argument '")
            || actual
                .stderr
                .contains("error: backreferences are not supported"))
    {
        "unsupported"
    } else {
        "failure"
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use assert_matches::assert_matches;
    use pretty_assertions::assert_eq;
    use procps_harness::{Error, FixtureEnd, Outcome};
    use rstest::rstest;
    use rustix::process::{Pid, WaitId, WaitIdOptions};

    use super::{Errno, WaitOptions, classify, comparison_row, permitted, reap_adopted_children};

    #[test]
    fn a_missed_checkpoint_fails_only_its_own_row() -> Result<(), Error> {
        let expected = Outcome::default();
        let results = [
            Err(Error::PtyRun {
                message: "waiting for monitor".into(),
            }),
            Ok(expected.clone()),
        ];
        let rows = results
            .into_iter()
            .map(|result| comparison_row(&expected, result))
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(
            rows,
            [
                (
                    "failure",
                    r#"PtyRun { message: "waiting for monitor" }"#.to_owned()
                ),
                ("exact", String::new()),
            ]
        );
        Ok(())
    }

    #[test]
    fn a_session_failure_stops_the_comparison() {
        let error = Error::Session {
            message: "cannot start a session".into(),
        };
        assert_matches!(
            comparison_row(&Outcome::default(), Err(error)),
            Err(Error::Session { message }) if message == "cannot start a session"
        );
    }

    #[test]
    fn reaps_all_exited_children_between_runs() -> std::io::Result<()> {
        for _ in 0..2 {
            let child = Command::new("true").spawn()?;
            rustix::process::waitid(
                WaitId::Pid(Pid::from_child(&child)),
                WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
            )?;
        }

        reap_adopted_children()?;
        assert_matches!(
            rustix::process::wait(WaitOptions::NOHANG),
            Err(Errno::CHILD)
        );
        Ok(())
    }

    #[rstest]
    #[case::unscoped(&["pkill", "-9"], false)]
    #[case::name_only(&["pkill", "harness-alpha"], false)]
    #[case::wrong_tool(&["ps", "-s", "0"], false)]
    #[case::inverted(&["pkill", "-s", "0", "-v", "harness-alpha"], false)]
    #[case::literal_pid(&["pkill", "-0", "-e", "-Q", "-p", "1"], false)]
    #[case::pidfile(&["pkill", "-0", "-e", "-s", "0", "-F", "pids"], true)]
    #[case::unscoped_pidfile(&["pkill", "-0", "-e", "-F", "pids"], false)]
    #[case::session(&["pkill", "-s", "0", "harness-alpha"], true)]
    #[case::fixtures(&["pkill", "-0", "-e", "-Q", "-p", "{a1},{b1}"], true)]
    fn only_reviewed_actions_run(#[case] command: &[&str], #[case] expected: bool) {
        assert_eq!(permitted("pkill", command), expected);
    }

    #[test]
    fn unchanged_streams_do_not_hide_a_missed_signal() {
        let mut expected = Outcome::default();
        expected
            .fixtures
            .insert("a1".into(), FixtureEnd::Killed("SIGTERM".into()));
        let mut actual = expected.clone();
        actual.fixtures.insert("a1".into(), FixtureEnd::Running);
        assert_eq!(classify(&expected, &actual), "failure");
        assert_eq!(classify(&expected, &expected), "exact");
    }

    #[rstest]
    #[case::argument("error: unexpected argument '-w' found\n")]
    #[case::regex("pgrep: regex parse error:\nerror: backreferences are not supported\n")]
    fn only_explicit_rejections_of_successful_syntax_are_unsupported(#[case] rejection: &str) {
        let actual = Outcome {
            status: 2,
            stderr: rejection.into(),
            ..Outcome::default()
        };
        let invalid = Outcome {
            status: 2,
            stderr: "bad option".into(),
            ..Outcome::default()
        };
        assert_eq!(classify(&invalid, &actual), "failure");
        assert_eq!(classify(&Outcome::default(), &actual), "unsupported");
    }
}
