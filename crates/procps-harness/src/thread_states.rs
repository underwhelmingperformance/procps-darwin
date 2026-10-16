// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::io;

use rustix::process::Pid;

/// What the kernel reports about the threads of a process.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ThreadStates {
    /// Every thread is sleeping.
    Asleep,
    /// At least one thread is not sleeping. The string has a letter for the
    /// state of each thread, in the order that the kernel lists the threads,
    /// with the meanings that Linux gives the letters in `/proc/<pid>/stat`,
    /// or `?` for a Darwin state that darwin-proc does not know.
    Awake(String),
    /// The process has exited or is exiting.
    Ended,
}

impl ThreadStates {
    /// The states that the letters in `states` describe, one for each thread.
    fn from_letters(states: String) -> Self {
        if states.is_empty() || states.contains(['Z', 'X', 'x']) {
            return Self::Ended;
        }

        if states.chars().all(|state| state == 'S') {
            return Self::Asleep;
        }

        Self::Awake(states)
    }

    /// Reads the state of each thread of `pid` from `/proc/<pid>/task`.
    #[cfg(target_os = "linux")]
    pub(crate) fn of(pid: Pid) -> io::Result<Self> {
        let tasks = match std::fs::read_dir(format!("/proc/{}/task", pid.as_raw_nonzero())) {
            Ok(tasks) => tasks,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::Ended),
            Err(error) => return Err(error),
        };
        let mut states = String::new();

        for task in tasks {
            // A thread that has exited since the listing has no `stat` file, or
            // reading the file fails with `ESRCH`. Skip that thread.
            let stat = match std::fs::read_to_string(task?.path().join("stat")) {
                Ok(stat) => stat,
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound
                        || error.raw_os_error() == Some(rustix::io::Errno::SRCH.raw_os_error()) =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            };

            // The name in parentheses can contain spaces and parentheses, so
            // the state is the first field after the last parenthesis.
            let state = stat
                .rsplit_once(')')
                .and_then(|(_, fields)| fields.trim_start().chars().next())
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, format!("no state in {stat:?}"))
                })?;
            states.push(state);
        }

        Ok(Self::from_letters(states))
    }

    /// Reads the state of each thread of `pid` with darwin-proc.
    #[cfg(target_os = "macos")]
    pub(crate) fn of(pid: Pid) -> io::Result<Self> {
        use darwin_proc::{Error, RunState};

        let threads = match darwin_proc::Pid::from(pid.as_raw_nonzero().get()).threads() {
            Ok(threads) => threads,
            // `threads` reports a zombie as unsupported.
            Err(Error::Exited { .. } | Error::Unsupported { .. }) => return Ok(Self::Ended),
            Err(error) => return Err(io::Error::other(error)),
        };
        let states = threads
            .iter()
            .map(|thread| match thread.run_state {
                RunState::Running => 'R',
                RunState::Stopped => 'T',
                RunState::Waiting => 'S',
                RunState::Uninterruptible => 'D',
                RunState::Halted => 'X',
                RunState::Other(_) => '?',
            })
            .collect();

        Ok(Self::from_letters(states))
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::ThreadStates;

    #[rstest]
    #[case::asleep("SSS", ThreadStates::Asleep)]
    #[case::running("SRS", ThreadStates::Awake("SRS".to_owned()))]
    #[case::uninterruptible("SD", ThreadStates::Awake("SD".to_owned()))]
    #[case::stopped("TS", ThreadStates::Awake("TS".to_owned()))]
    #[case::zombie("ZS", ThreadStates::Ended)]
    #[case::dead("SX", ThreadStates::Ended)]
    #[case::no_threads("", ThreadStates::Ended)]
    fn the_letters_give_the_states(#[case] letters: &str, #[case] expected: ThreadStates) {
        assert_eq!(ThreadStates::from_letters(letters.to_owned()), expected);
    }
}
