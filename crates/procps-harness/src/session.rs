// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    io::{Read, Write},
    os::unix::{
        fs::OpenOptionsExt,
        process::{CommandExt, ExitStatusExt},
    },
    path::PathBuf,
    process::{Command, ExitCode, ExitStatus, Stdio},
};

use serde::{Deserialize, Serialize};

use crate::{
    Error, Outcome, Scenario,
    fixture::Fixtures,
    outcome::Stream,
    pids::{MASKED_PIDS, PidNames},
    scenario::{COMMAND, SESSION},
    spawn::SpawnAlone,
    terminal::{Pty, RunError, Terminal},
};

/// The argument that makes a host binary run as a session leader.
pub(crate) const LEADER_ARGUMENT: &str = "--procps-harness-session";

/// The session leader's process name.
pub(crate) const LEADER_COMM: &str = "session-leader";

/// What a session leader runs, sent on its standard input.
#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Request {
    /// The directory that contains the scenario's tools.
    pub(crate) tools: PathBuf,
    /// The directory that contains a program for each fixture name.
    pub(crate) programs: PathBuf,
    /// The command's home and working directory.
    pub(crate) home: PathBuf,
    /// The scenario.
    pub(crate) scenario: Scenario,
}

impl Request {
    fn write_command_files(&self, names: &PidNames) -> Result<(), Error> {
        if let Some(contents) = &self.scenario.pidfile {
            let path = self.home.join("pids");
            std::fs::write(&path, contents.with_pids(names)?)
                .map_err(|source| Error::Io { path, source })?;
        }

        let inspection = self
            .scenario
            .terminal
            .as_ref()
            .and_then(Terminal::inspection_rc);
        if let Some(contents) = inspection.as_ref().or(self.scenario.toprc.as_ref()) {
            let path = self.home.join(".toprc");
            std::fs::File::options()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&path)
                .and_then(|mut file| file.write_all(contents.as_bytes()))
                .map_err(|source| Error::Io { path, source })?;
        }

        Ok(())
    }
}

/// What a session leader reports on its standard output.
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "report", rename_all = "kebab-case")]
pub(crate) enum Report {
    /// The command finished.
    Finished {
        /// What the command did, with known pids masked.
        outcome: Outcome,
    },
    /// A process of the run got a pid outside [`MASKED_PIDS`], or a pid
    /// lower than the previous process's, so the run must start again.
    PidOutOfRange {
        /// The pid.
        pid: u32,
    },
    /// The scenario could not be run.
    Failed {
        /// Why.
        failure: Failure,
    },
}

/// An [`Error`] in a form that the session leader can report.
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub(crate) enum Failure {
    FixtureNotReady {
        name: String,
        output: String,
        status: i32,
    },
    FixtureExited {
        name: String,
        status: i32,
    },
    NotUtf8 {
        stream: Stream,
    },
    PtyRun {
        message: String,
    },
    UnknownFixture {
        argument: String,
        name: String,
    },
    Other {
        message: String,
    },
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        match error {
            Error::FixtureNotReady {
                name,
                output,
                status,
            } => Self::FixtureNotReady {
                name,
                output,
                status: status.into_raw(),
            },
            Error::FixtureExited { name, status } => Self::FixtureExited { name, status },
            Error::NotUtf8 { stream } => Self::NotUtf8 { stream },
            Error::PtyRun { message } => Self::PtyRun { message },
            Error::UnknownFixture { argument, name } => Self::UnknownFixture { argument, name },
            error => Self::Other {
                message: error.to_string(),
            },
        }
    }
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::FixtureNotReady {
                name,
                output,
                status,
            } => Self::FixtureNotReady {
                name,
                output,
                status: ExitStatus::from_raw(status),
            },
            Failure::FixtureExited { name, status } => Self::FixtureExited { name, status },
            Failure::NotUtf8 { stream } => Self::NotUtf8 { stream },
            Failure::PtyRun { message } => Self::PtyRun { message },
            Failure::UnknownFixture { argument, name } => Self::UnknownFixture { argument, name },
            Failure::Other { message } => Self::Session { message },
        }
    }
}

/// Runs as a session leader: starts a new session, runs the request's
/// scenario in it, and writes a [`Report`] to standard output.
pub(crate) fn leader_main() -> ExitCode {
    let report = lead().unwrap_or_else(|error| Report::Failed {
        failure: error.into(),
    });
    let written = toml::to_string(&report)
        .map_err(std::io::Error::other)
        .and_then(|text| std::io::stdout().lock().write_all(text.as_bytes()));

    match written {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

fn lead() -> Result<Report, Error> {
    rustix::process::setsid().map_err(|source| Error::Session {
        message: format!("cannot start a session: {source}"),
    })?;

    let mut text = String::new();
    std::io::stdin()
        .lock()
        .read_to_string(&mut text)
        .map_err(|source| Error::Session {
            message: format!("cannot read the request: {source}"),
        })?;
    let request: Request = toml::from_str(&text).map_err(|source| Error::Session {
        message: format!("cannot parse the request: {source}"),
    })?;

    let session = std::process::id();
    let mut previous = session;

    if !MASKED_PIDS.contains(&session) {
        return Ok(Report::PidOutOfRange { pid: session });
    }

    let fixtures = Fixtures::in_session(&request.scenario, &request.programs)?;
    let mut names: PidNames = fixtures.pids().collect();

    for pid in fixtures.pids().map(|(_, pid)| pid) {
        if !MASKED_PIDS.contains(&pid) || pid <= previous {
            return Ok(Report::PidOutOfRange { pid });
        }

        previous = pid;
    }

    names.extend([(SESSION.to_owned(), session)]);

    request.write_command_files(&names)?;

    let arguments = request
        .scenario
        .command
        .iter()
        .map(|argument| argument.with_pids(&names))
        .collect::<Result<Vec<_>, _>>()?;
    let Some((program, arguments)) = arguments.split_first() else {
        return Err(Error::Session {
            message: "the scenario has no command".to_owned(),
        });
    };
    let path = request.tools.join(program);

    let mut command = Command::new(&path);
    command
        .arg0(program)
        .args(arguments)
        .env_clear()
        .env("PATH", &request.tools)
        .env("HOME", &request.home)
        .env("TZ", "UTC");

    // `LC_ALL` overrides `LANG` and every `LC_` variable.
    if !request.scenario.sets_locale() {
        command.env("LC_ALL", "C");
    }

    // Do not give the command its own process group: the runner ends a run by
    // killing the leader's group.
    command
        .envs(&request.scenario.environment)
        .current_dir(&request.home);
    let io_error = |source| Error::Io {
        path: path.clone(),
        source,
    };
    let mut pty;
    let (command, output) = if let Some(script) = &request.scenario.terminal {
        pty = Pty::open(script).map_err(io_error)?;
        let pid = arguments.last().expect("validated terminal selection");
        pty.run(
            &mut command,
            script,
            &request.scenario.mask,
            pid,
            &mut names,
        )
        .map_err(|error| match error {
            RunError::Check(message) => Error::PtyRun { message },
            RunError::Io(source) => io_error(source),
        })?
    } else {
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn_alone()
            .map_err(io_error)?;
        (child.id(), child.wait_with_output().map_err(io_error)?)
    };

    if !MASKED_PIDS.contains(&command) || command <= previous {
        return Ok(Report::PidOutOfRange { pid: command });
    }

    let mut outcome = Outcome::try_from(output)?;
    if request.scenario.terminal.is_some() {
        // The terminal masks stdout separately for each checkpoint.
        outcome.stderr = names.mask(&outcome.stderr);
    } else {
        names.extend([(COMMAND.to_owned(), command)]);
        outcome.stdout = request.scenario.mask.apply(&outcome.stdout);
        outcome = outcome.masked(&names);
    }
    outcome.fixtures = fixtures.finish()?;

    Ok(Report::Finished { outcome })
}
