// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The tools' logging.

use std::{
    ffi::OsStr,
    io::{self, IsTerminal, Write},
    sync::atomic::{AtomicU64, Ordering},
};

use tracing_subscriber::{EnvFilter, filter::ParseError};

/// The environment variable that turns on logging. Its value is an
/// `EnvFilter` directive.
const LOG: &str = "PROCPS_DARWIN_LOG";

static TERMINAL_LOG_WRITES: AtomicU64 = AtomicU64::new(0);

/// Number of non-empty log writes to a terminal.
pub(crate) fn terminal_log_writes() -> u64 {
    TERMINAL_LOG_WRITES.load(Ordering::Acquire)
}

struct TerminalLog<'a, W> {
    writer: W,
    writes: &'a AtomicU64,
}

impl<W: Write> Write for TerminalLog<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.writer.write(bytes)?;
        if written != 0 {
            self.writes.fetch_add(1, Ordering::Release);
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

/// When `PROCPS_DARWIN_LOG` is set, installs a subscriber that writes to
/// standard error, in a readable format on a terminal and as JSON otherwise.
/// A value that is not a valid `EnvFilter` directive is reported on standard
/// error, and no subscriber is installed. With the variable unset, the tools
/// print only what procps-ng prints.
///
/// ```
/// procps::observability::init();
/// ```
pub fn init() {
    let Some(directive) = std::env::var_os(LOG) else {
        return;
    };
    let filter = match filter(&directive) {
        Ok(filter) => filter,
        Err(error) => {
            let _ = writeln!(
                io::stderr(),
                "{LOG} is not a valid filter directive: {error}"
            );
            return;
        }
    };
    let subscriber = tracing_subscriber::fmt().with_env_filter(filter);

    let installed = if io::stderr().is_terminal() {
        subscriber
            .pretty()
            .with_writer(|| TerminalLog {
                writer: io::stderr().lock(),
                writes: &TERMINAL_LOG_WRITES,
            })
            .try_init()
    } else {
        subscriber.json().with_writer(io::stderr).try_init()
    };

    if let Err(error) = installed {
        let _ = writeln!(
            io::stderr(),
            "cannot install the logging subscriber: {error}"
        );
    }
}

/// The filter that `directive` describes.
fn filter(directive: &OsStr) -> Result<EnvFilter, ParseError> {
    EnvFilter::try_new(directive.to_string_lossy())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        io::{self, Write},
        sync::atomic::{AtomicU64, Ordering},
    };

    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{TERMINAL_LOG_WRITES, TerminalLog, filter};

    pub(crate) fn helper_warning() {
        let subscriber = tracing_subscriber::fmt()
            .pretty()
            .with_writer(|| TerminalLog {
                writer: io::sink(),
                writes: &TERMINAL_LOG_WRITES,
            })
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!("the helper failed, switching to local reads");
        });
    }

    #[test]
    fn terminal_log_counts_only_writes_that_reach_the_terminal() -> io::Result<()> {
        let writes = AtomicU64::new(0);
        let mut bytes = [0; 3];
        let mut log = TerminalLog {
            writer: &mut bytes[..],
            writes: &writes,
        };
        assert_eq!(log.write(b"warning")?, 3);
        assert_eq!(log.write(b"more")?, 0);
        log.flush()?;
        assert_eq!((bytes, writes.load(Ordering::Relaxed)), (*b"war", 1));
        Ok(())
    }

    #[rstest]
    #[case::level("debug", Ok("debug"))]
    #[case::target("procps_core=trace", Ok("procps_core=trace"))]
    #[case::bad_level(
        "procps=loud",
        Err(r#"error parsing level filter: expected one of "off", "error", "warn", "info", "debug", "trace", or a number 0-5"#)
    )]
    fn a_directive_is_checked(#[case] directive: &str, #[case] expected: Result<&str, &str>) {
        let parsed = filter(directive.as_ref())
            .map(|filter| filter.to_string())
            .map_err(|error| error.to_string());

        assert_eq!(parsed, expected.map(str::to_owned).map_err(str::to_owned));
    }
}
