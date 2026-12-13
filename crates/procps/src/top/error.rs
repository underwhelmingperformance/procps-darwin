// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2011-2025 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated in part from procps-ng v4.0.7 src/top/top_nls.c.
// The library diagnostics include __LINE__ from procps-ng v4.0.8 src/top/top.c.

use std::{
    ffi::{OsStr, OsString},
    io::Write,
    os::unix::ffi::OsStrExt,
    path::PathBuf,
    process::ExitCode,
};

use procps_core::SourceError;

use crate::{output::WriteFailure, strerror::describe};

/// An error in `top`'s command line, with procps-ng's message.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub(crate) enum UsageError {
    /// `-d` without a number (`BAD_delayint_fmt`).
    #[error("bad delay interval '{}'", .0.to_string_lossy())]
    Delay(OsString),
    /// `-d` with a negative number (`DELAY_badarg_txt`).
    #[error("-d requires positive argument")]
    NegativeDelay,
    /// `-d` in secure mode (`DELAY_secure_txt`).
    #[error("-d disallowed in \"secure\" mode")]
    SecureDelay,
    /// `-n` without a number of at least 1 (`BAD_niterate_fmt`).
    #[error("bad iterations argument '{}'", .0.to_string_lossy())]
    Iterations(OsString),
    /// `-p` with more than 20 pids (`LIMIT_exceed_fmt`).
    #[error("pid limit ({0}) exceeded")]
    PidLimit(usize),
    /// `-p` with something that is not a pid (`BAD_mon_pids_fmt`).
    #[error("bad pid '{}'", .0.to_string_lossy())]
    Pid(OsString),
    /// An option without its argument (`MISSING_args_fmt`).
    #[error("-{} argument missing", char::from(*.0))]
    MissingArgument(u8),
    /// `-w` with a number outside 3 to 512 (`BAD_widtharg_fmt`).
    #[error("bad width arg '{}'", .0.to_string_lossy())]
    Width(OsString),
    /// An argument that no option takes (`UNKNOWN_opts_fmt`).
    #[error("unknown option '{}'", .0.to_string_lossy())]
    UnknownOption(OsString),
    /// `-E` or `-e` without a unit (`BAD_memscale_fmt`).
    #[error("bad memory scaling arg '{}'", .0.to_string_lossy())]
    Scale(OsString),
    /// `-o` with an unknown field (`XTRA_badflds_fmt`).
    #[error("unrecognized field name '{}'", .0.to_string_lossy())]
    UnknownField(OsString),
    /// More than one of `-p`, `-u` and `-U` (`SELECT_clash_txt`).
    #[error("conflicting process selections (U/p/u)")]
    SelectionClash,
    /// `-u` or `-U` with an unknown user name (`BAD_username_txt`).
    #[error("Invalid user")]
    InvalidUser,
    /// `-A` with other arguments (`XTRA_args_no_fmt`). It contains the
    /// argument before `optind`, which is not always `-A`.
    #[error("option '{}' must be used alone", .0.to_string_lossy())]
    Alone(OsString),
}

impl UsageError {
    /// The message, with the bytes of the arguments that it contains.
    fn message(&self) -> Vec<u8> {
        let quoted = |start: &str, argument: &OsStr, end: &str| {
            [start.as_bytes(), argument.as_bytes(), end.as_bytes()].concat()
        };

        match self {
            Self::Delay(argument) => quoted("bad delay interval '", argument, "'"),
            Self::Iterations(argument) => quoted("bad iterations argument '", argument, "'"),
            Self::Pid(argument) => quoted("bad pid '", argument, "'"),
            Self::Width(argument) => quoted("bad width arg '", argument, "'"),
            Self::UnknownOption(argument) => quoted("unknown option '", argument, "'"),
            Self::Scale(argument) => quoted("bad memory scaling arg '", argument, "'"),
            Self::UnknownField(argument) => quoted("unrecognized field name '", argument, "'"),
            Self::Alone(argument) => quoted("option '", argument, "' must be used alone"),
            Self::NegativeDelay
            | Self::SecureDelay
            | Self::PidLimit(_)
            | Self::MissingArgument(_)
            | Self::SelectionClash
            | Self::InvalidUser => self.to_string().into_bytes(),
        }
    }
}

/// The exit status of every error, as procps-ng's `error_exit` and
/// `bye_bye` give it.
const STATUS: u8 = 1;

/// An error that ends `top`.
#[derive(Debug, thiserror::Error)]
pub(crate) enum TopError {
    /// glibc's `getopt_long` rejected an argument. The message is what glibc
    /// prints after `argv[0]`.
    #[error("{}", String::from_utf8_lossy(.0))]
    Getopt(Vec<u8>),
    /// The command line has an error.
    #[error(transparent)]
    Usage(#[from] UsageError),
    #[error("{reason}: {}", path.display())]
    Config {
        path: PathBuf,
        reason: super::config::Invalid,
    },
    /// Interactive mode could not use a terminal description for `TERM`.
    /// ncurses writes its message to standard error, which procps-ng has
    /// redirected to `/dev/null` by then, and exits with status 1.
    #[error("no usable terminal description for TERM")]
    UnknownTerminal,
    /// The standard input of interactive mode is not a terminal
    /// (`FAIL_tty_get_txt`).
    #[error("failed tty get")]
    NoTerminal,
    #[error(transparent)]
    Terminal(#[from] std::io::Error),
    /// `PROCPS_DARWIN_SOURCE` is set to a value that is not a source.
    #[error(transparent)]
    Choice(#[from] procps_core::ChoiceError),
    /// The source could not take a snapshot.
    #[error(transparent)]
    Source(#[from] SourceError),
    /// A write to standard output or standard error failed.
    #[error(transparent)]
    Write(#[from] WriteFailure),
}

impl TopError {
    /// The bytes that procps-ng writes on standard error for this error.
    /// `argument_zero` is `argv[0]`, and `program` is the name that `top` was
    /// run as, without its directory. glibc's `getopt_long` and procps-ng's
    /// `close_stdout` start their messages with `argv[0]`, because procps-ng's
    /// `top` does not set `program_invocation_name`, and `error_exit` starts
    /// its messages with the name.
    fn render(&self, argument_zero: &OsStr, program: &OsStr) -> Vec<u8> {
        let line = |message: &[u8]| [program.as_bytes(), b": ", message, b"\n"].concat();
        let full_line = |message: &[u8]| [argument_zero.as_bytes(), b": ", message, b"\n"].concat();

        match self {
            Self::Getopt(message) => full_line(message),
            Self::Usage(error) => line(&error.message()),
            Self::Config { path, reason } => {
                let advice = match reason {
                    super::config::Invalid::File => ", you should delete '",
                    super::config::Invalid::Window(_) => ", please delete '",
                };
                line(
                    &[
                        reason.to_string().as_bytes(),
                        advice.as_bytes(),
                        path.as_os_str().as_bytes(),
                        b"'",
                    ]
                    .concat(),
                )
            }
            Self::NoTerminal | Self::Terminal(_) => line(self.to_string().as_bytes()),
            Self::Choice(error) => line(describe(error).as_bytes()),
            // procps-ng's message contains the line of `top.c` with the failed
            // call, which differs for the processor statistics.
            Self::Source(error @ SourceError::System(_)) => line(
                format!(
                    "library failed cpu statistics, at 2763: {}",
                    describe(error)
                )
                .as_bytes(),
            ),
            Self::Source(error) => line(
                format!(
                    "library failed pids statistics, at 2852: {}",
                    describe(error)
                )
                .as_bytes(),
            ),
            Self::Write(WriteFailure::Stdout(Some(error))) => full_line(
                [
                    b"write error: ".as_slice(),
                    crate::strerror::strerror(error.raw_os_error().unwrap_or_default()).as_bytes(),
                ]
                .concat()
                .as_slice(),
            ),
            Self::Write(WriteFailure::Stdout(None)) => full_line(b"write error"),
            Self::UnknownTerminal | Self::Write(WriteFailure::Stderr) => Vec::new(),
        }
    }

    /// Writes the error as procps-ng does, and returns the exit status.
    /// `argument_zero` is `argv[0]`, and `program` is the name that `top` was
    /// run as, without its directory.
    pub(crate) fn report(
        &self,
        argument_zero: &OsStr,
        program: &OsStr,
        stderr: &mut impl Write,
    ) -> ExitCode {
        // A failed write to standard error changes only the exit status,
        // which is already 1.
        let _ = stderr.write_all(&self.render(argument_zero, program));

        ExitCode::from(STATUS)
    }
}

#[cfg(test)]
mod tests {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};

    use pretty_assertions::assert_eq;
    use procps_core::SourceError;
    use rstest::rstest;

    use super::{TopError, UsageError};
    use crate::output::WriteFailure;

    #[rstest]
    #[case::getopt(
        TopError::Getopt(b"invalid option -- 'x'".to_vec()),
        &b"/usr/bin/top: invalid option -- 'x'\n"[..]
    )]
    #[case::raw_bytes(
        TopError::Usage(UsageError::Delay(OsString::from_vec(b"\xff".to_vec()))),
        &b"top: bad delay interval '\xff'\n"[..]
    )]
    #[case::missing(
        TopError::Usage(UsageError::MissingArgument(b'd')),
        &b"top: -d argument missing\n"[..]
    )]
    #[case::secure(
        TopError::Usage(UsageError::SecureDelay),
        &b"top: -d disallowed in \"secure\" mode\n"[..]
    )]
    #[case::alone(
        TopError::Usage(UsageError::Alone(OsString::from("-A"))),
        &b"top: option '-A' must be used alone\n"[..]
    )]
    #[case::system(
        TopError::Source(SourceError::System(darwin_proc::Error::Mach {
            call: darwin_proc::Call::Processors,
            code: 5,
        })),
        &b"top: library failed cpu statistics, at 2763: cannot read system statistics: host_processor_info PROCESSOR_CPU_LOAD_INFO: Mach error 5\n"[..]
    )]
    #[case::source(
        TopError::Source(SourceError::TimedOut),
        &b"top: library failed pids statistics, at 2852: the snapshot reached its time limit\n"[..]
    )]
    #[case::write(
        TopError::Write(WriteFailure::Stdout(None)),
        &b"/usr/bin/top: write error\n"[..]
    )]
    #[case::unknown_terminal(TopError::UnknownTerminal, &b""[..])]
    fn an_error_is_written_as_procps_ng_writes_it(
        #[case] error: TopError,
        #[case] expected: &[u8],
    ) {
        assert_eq!(
            error.render("/usr/bin/top".as_ref(), "top".as_ref()),
            expected
        );
    }
}
