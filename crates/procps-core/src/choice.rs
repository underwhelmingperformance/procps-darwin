// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    cell::Cell,
    ffi::{OsStr, OsString},
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use darwin_proc::Uid;

use crate::{
    Budget, ErrorChain, LocalSource, ProcessSource, Snapshot, SnapshotRequest, SourceError,
    helper::{HelperError, HelperSource, SOCKET},
};

/// The environment variable that forces a source: `local` or `helper`.
///
/// ```
/// assert_eq!(procps_core::SOURCE_VARIABLE, "PROCPS_DARWIN_SOURCE");
/// ```
pub const SOURCE_VARIABLE: &str = "PROCPS_DARWIN_SOURCE";

/// The source that a tool reads process data from.
///
/// ```
/// use procps_core::{LocalSource, ProcessSource, SnapshotRequest, Source};
///
/// let source = Source::Local(LocalSource);
///
/// assert!(source.snapshot(&SnapshotRequest::default()).is_ok());
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Source {
    /// Reads process data in the tool itself.
    Local(LocalSource),
    /// Reads process data through the helper, and returns the helper's errors.
    Helper(HelperSource),
    /// Reads process data through the helper, or in the tool itself when the
    /// helper fails.
    HelperOrLocal(HelperOrLocal),
}

impl ProcessSource for Source {
    fn snapshot(&self, request: &SnapshotRequest) -> Result<Snapshot, SourceError> {
        self.snapshot_within(request, Budget::UNLIMITED)
    }

    fn snapshot_within(
        &self,
        request: &SnapshotRequest,
        budget: Budget,
    ) -> Result<Snapshot, SourceError> {
        match self {
            Self::Local(source) => source.snapshot_within(request, budget),
            Self::Helper(source) => source.snapshot_within(request, budget),
            Self::HelperOrLocal(source) => source.snapshot_within(request, budget),
        }
    }
}

/// Reads process data through the helper, or in the tool itself when the
/// helper fails.
///
/// After an error that the helper would repeat for every request, such as an
/// untrusted socket or another protocol version, the source stops asking the
/// helper. A tool such as `top` then reads every later snapshot itself, so it
/// does not wait for a failing helper on each refresh.
///
/// ```
/// use procps_core::{HelperOrLocal, ProcessSource, SnapshotRequest, helper::HelperSource};
///
/// let source = HelperOrLocal::new(HelperSource::new("/nonexistent/helper.sock"));
/// source.snapshot(&SnapshotRequest::default())?;
///
/// assert!(!source.uses_helper());
/// # Ok::<(), procps_core::SourceError>(())
/// ```
#[derive(Debug)]
pub struct HelperOrLocal {
    helper: HelperSource,
    abandoned: AtomicBool,
}

impl Clone for HelperOrLocal {
    fn clone(&self) -> Self {
        Self {
            helper: self.helper.clone(),
            abandoned: AtomicBool::new(self.abandoned.load(Ordering::Relaxed)),
        }
    }
}

impl PartialEq for HelperOrLocal {
    fn eq(&self, other: &Self) -> bool {
        self.helper == other.helper && self.uses_helper() == other.uses_helper()
    }
}

impl Eq for HelperOrLocal {}

impl HelperOrLocal {
    /// A source that reads through `helper` until the helper fails in a way
    /// that it would repeat.
    ///
    /// ```
    /// use procps_core::{
    ///     HelperOrLocal,
    ///     helper::{HelperSource, SOCKET},
    /// };
    ///
    /// assert!(HelperOrLocal::new(HelperSource::new(SOCKET)).uses_helper());
    /// ```
    #[must_use]
    pub const fn new(helper: HelperSource) -> Self {
        Self {
            helper,
            abandoned: AtomicBool::new(false),
        }
    }

    /// Whether the source still asks the helper for snapshots.
    ///
    /// ```
    /// use procps_core::{
    ///     HelperOrLocal,
    ///     helper::{HelperSource, SOCKET},
    /// };
    ///
    /// assert!(HelperOrLocal::new(HelperSource::new(SOCKET)).uses_helper());
    /// ```
    #[must_use]
    pub fn uses_helper(&self) -> bool {
        !self.abandoned.load(Ordering::Relaxed)
    }
}

impl ProcessSource for HelperOrLocal {
    fn snapshot(&self, request: &SnapshotRequest) -> Result<Snapshot, SourceError> {
        self.snapshot_within(request, Budget::UNLIMITED)
    }

    fn snapshot_within(
        &self,
        request: &SnapshotRequest,
        budget: Budget,
    ) -> Result<Snapshot, SourceError> {
        if !self.uses_helper() {
            return LocalSource.snapshot_within(request, budget);
        }

        match self.helper.snapshot_within(request, budget) {
            Err(SourceError::Helper(error)) if error.is_persistent() => {
                tracing::warn!(
                    error = %ErrorChain(&error),
                    "the helper failed, so reading process data in the tool itself from now on"
                );
                self.abandoned.store(true, Ordering::Relaxed);
                LocalSource.snapshot_within(request, budget)
            }
            Err(error) => {
                tracing::debug!(
                    error = %ErrorChain(&error),
                    "the helper failed, so reading process data in the tool itself"
                );
                LocalSource.snapshot_within(request, budget)
            }
            result => result,
        }
    }
}

/// The inputs that decide a tool's source at start-up.
///
/// ```
/// use std::path::PathBuf;
///
/// use darwin_proc::Uid;
/// use procps_core::{Source, SourceChoice};
///
/// let choice = SourceChoice {
///     variable: None,
///     euid: Uid::from(0),
///     socket: PathBuf::from("/nonexistent"),
/// };
///
/// assert!(matches!(choice.choose()?, Source::Local(_)));
/// # Ok::<(), procps_core::ChoiceError>(())
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceChoice {
    /// The value of [`SOURCE_VARIABLE`], if it is set.
    pub variable: Option<OsString>,
    /// The tool's effective user ID.
    pub euid: Uid,
    /// The path of the helper's socket.
    pub socket: PathBuf,
}

/// An error in the choice of a source.
#[derive(Debug, thiserror::Error)]
pub enum ChoiceError {
    /// [`SOURCE_VARIABLE`] has a value other than `local`, `helper` or the
    /// empty string.
    #[error("{SOURCE_VARIABLE} is {0:?}, but it must be \"local\", \"helper\" or empty")]
    Unknown(OsString),
}

impl SourceChoice {
    /// The choice for this process: the value of [`SOURCE_VARIABLE`], the
    /// process's effective user ID and [`SOCKET`].
    ///
    /// ```
    /// use procps_core::{SourceChoice, helper::SOCKET};
    ///
    /// assert_eq!(SourceChoice::current().socket.as_os_str(), SOCKET);
    /// ```
    #[must_use]
    pub fn current() -> Self {
        Self {
            variable: std::env::var_os(SOURCE_VARIABLE),
            euid: Uid::from(rustix::process::geteuid().as_raw()),
            socket: PathBuf::from(SOCKET),
        }
    }

    /// The source to use.
    ///
    /// [`SOURCE_VARIABLE`] forces a source when it is `local` or `helper`, and
    /// an empty value counts as unset. Root reads process data itself. A user
    /// other than root reads through the helper when its socket exists, and
    /// reads process data itself when the helper fails.
    ///
    /// ```
    /// use std::{ffi::OsString, path::PathBuf};
    ///
    /// use darwin_proc::Uid;
    /// use procps_core::{Source, SourceChoice};
    ///
    /// let choice = SourceChoice {
    ///     variable: Some(OsString::from("helper")),
    ///     euid: Uid::from(501),
    ///     socket: PathBuf::from("/nonexistent"),
    /// };
    ///
    /// assert!(matches!(choice.choose()?, Source::Helper(_)));
    /// # Ok::<(), procps_core::ChoiceError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`ChoiceError::Unknown`] if [`SOURCE_VARIABLE`] has another
    /// non-empty value.
    pub fn choose(&self) -> Result<Source, ChoiceError> {
        let helper = || HelperSource::new(&self.socket);

        match self.variable.as_deref().filter(|value| !value.is_empty()) {
            Some(value) if value == OsStr::new("local") => Ok(Source::Local(LocalSource)),
            Some(value) if value == OsStr::new("helper") => Ok(Source::Helper(helper())),
            Some(value) => Err(ChoiceError::Unknown(value.to_owned())),
            None if self.euid.as_raw() == 0 => Ok(Source::Local(LocalSource)),
            None if self.socket.exists() => Ok(Source::HelperOrLocal(HelperOrLocal::new(helper()))),
            None => Ok(Source::Local(LocalSource)),
        }
    }

    /// Chooses a source as [`Self::choose`] does, but limits each helper
    /// attempt to one second. Local reads have no deadline, including when
    /// the helper fails.
    ///
    /// Keep the source across refreshes. In automatic mode a temporary helper
    /// failure delays the next attempt by one second. Each further failure
    /// doubles the delay up to 30 seconds. Success resets the delay. A
    /// persistent failure switches to local reads for good. A forced helper
    /// returns its errors instead.
    ///
    /// ```
    /// use procps_core::{ProcessSource, SnapshotRequest, SourceChoice};
    ///
    /// let mut choice = SourceChoice::current();
    /// choice.variable = Some("local".into());
    /// let source = choice.choose_interactive()?;
    /// let snapshot = source.snapshot(&SnapshotRequest::default().for_processes([]))?;
    /// assert!(snapshot.processes.is_empty());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`ChoiceError::Unknown`] for an unknown [`SOURCE_VARIABLE`]
    /// value.
    pub fn choose_interactive(&self) -> Result<impl ProcessSource + use<>, ChoiceError> {
        self.choose().map(InteractiveSource::new)
    }
}

const INTERACTIVE_HELPER_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);

#[derive(Clone, Copy)]
struct Retry {
    at: Instant,
    delay: Duration,
}

struct InteractiveSource {
    source: Source,
    retry: Cell<Option<Retry>>,
}

impl InteractiveSource {
    const fn new(source: Source) -> Self {
        Self {
            source,
            retry: Cell::new(None),
        }
    }

    fn collect(
        &self,
        now: impl Fn() -> Instant,
        helper: impl FnOnce(&HelperSource, Instant) -> Result<Snapshot, HelperError>,
        local: impl FnOnce(Budget) -> Result<Snapshot, SourceError>,
    ) -> Result<Snapshot, SourceError> {
        let read_local = || local(Budget::UNLIMITED);
        let automatic = match &self.source {
            Source::Local(_) => return read_local(),
            Source::Helper(source) => {
                return Ok(helper(source, now() + INTERACTIVE_HELPER_TIMEOUT)?);
            }
            Source::HelperOrLocal(source) => source,
        };
        let retry = self.retry.get();
        let start = now();
        if !automatic.uses_helper() || retry.is_some_and(|retry| start < retry.at) {
            return read_local();
        }

        match helper(&automatic.helper, start + INTERACTIVE_HELPER_TIMEOUT) {
            Ok(snapshot) => {
                self.retry.set(None);
                return Ok(snapshot);
            }
            Err(error) if error.is_persistent() => {
                automatic.abandoned.store(true, Ordering::Relaxed);
                tracing::warn!(
                    error = %ErrorChain(&error),
                    "the helper failed, switching to local reads"
                );
            }
            Err(error) => {
                let delay = retry.map_or(Duration::from_secs(1), |retry| {
                    (retry.delay * 2).min(MAX_RETRY_DELAY)
                });
                self.retry.set(Some(Retry {
                    at: now() + delay,
                    delay,
                }));
                tracing::debug!(
                    error = %ErrorChain(&error),
                    ?delay,
                    "the helper failed, delaying the next attempt"
                );
            }
        }
        read_local()
    }
}

impl ProcessSource for InteractiveSource {
    fn snapshot(&self, request: &SnapshotRequest) -> Result<Snapshot, SourceError> {
        self.collect(
            Instant::now,
            |helper, until| helper.interactive_snapshot(request, until),
            |budget| LocalSource.snapshot_within(request, budget),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::Cell,
        io,
        os::unix::net::UnixListener,
        thread,
        time::{Duration, Instant, SystemTime},
    };

    use assert_matches::assert_matches;
    use pretty_assertions::assert_eq;
    use rustix::event::{PollFd, PollFlags, Timespec, poll};

    use super::{HelperOrLocal, InteractiveSource, Source, SourceChoice};
    use crate::{
        Budget, FixtureSource, LocalSource, ProcessSource, SnapshotRequest, SourceError,
        helper::{
            Deadline, HelperError, HelperSource, ProtocolError, ReadMessage, Refusal, Request,
            Response, WriteMessage,
        },
    };

    fn automatic() -> InteractiveSource {
        InteractiveSource::new(Source::HelperOrLocal(HelperOrLocal::new(
            HelperSource::new("/nonexistent"),
        )))
    }

    #[test]
    fn interactive_local_collection_has_no_deadline() -> Result<(), SourceError> {
        let source = InteractiveSource::new(Source::Local(LocalSource));
        let local = FixtureSource::new(SystemTime::UNIX_EPOCH, Duration::ZERO, vec![])?;
        let request = SnapshotRequest::default();
        let snapshot = source.collect(
            Instant::now,
            |_, _| panic!("local collection must not contact the helper"),
            |budget| {
                assert_eq!(budget, Budget::UNLIMITED);
                local.snapshot_within(&request, budget)
            },
        )?;
        assert_eq!(snapshot, local.snapshot(&request)?);
        Ok(())
    }

    #[test]
    fn retries_start_at_failure_and_reset_after_success() -> Result<(), SourceError> {
        let source = automatic();
        let now = Cell::new(Instant::now());
        let request = SnapshotRequest::default();
        let local = FixtureSource::new(SystemTime::UNIX_EPOCH, Duration::ZERO, vec![])?;
        let helper = FixtureSource::new(SystemTime::UNIX_EPOCH, Duration::from_secs(3), vec![])?;
        let fallback = |budget| {
            assert_eq!(budget, Budget::UNLIMITED);
            local.snapshot_within(&request, budget)
        };
        let fail = || {
            source.collect(
                || now.get(),
                |_, until| {
                    assert_eq!(until, now.get() + Duration::from_secs(1));
                    now.set(until);
                    Err(HelperError::Refused(Refusal::Busy))
                },
                fallback,
            )
        };
        for delay in [1, 2, 4, 8, 16, 30, 30] {
            let start = now.get();
            assert_eq!(fail()?, local.snapshot(&request)?);
            assert_eq!(now.get(), start + Duration::from_secs(1));
            let retry = now.get() + Duration::from_secs(delay);
            now.set(
                retry
                    .checked_sub(Duration::from_nanos(1))
                    .expect("positive delay"),
            );
            assert_eq!(
                source.collect(|| now.get(), |_, _| panic!("early retry"), fallback)?,
                local.snapshot(&request)?
            );
            now.set(retry);
        }
        let reply = helper.snapshot(&request)?;
        let succeed = || source.collect(|| now.get(), |_, _| Ok(reply.clone()), fallback);
        assert_eq!(succeed()?, reply);
        assert_eq!(fail()?, local.snapshot(&request)?);
        now.set(now.get() + Duration::from_secs(1));
        assert_eq!(succeed()?, reply);
        Ok(())
    }

    #[test]
    fn a_persistent_failure_stops_retries_even_if_local_reads_fail() {
        let source = automatic();
        let later = Instant::now() + Duration::from_secs(60);
        assert_matches!(
            source.collect(
                Instant::now,
                |_, _| Err(HelperError::Protocol(ProtocolError::Version { peer: 0 })),
                |_| Err(SourceError::TimedOut),
            ),
            Err(SourceError::TimedOut)
        );
        assert_matches!(
            source.collect(
                || later,
                |_, _| panic!("abandoned helper"),
                |_| Err(SourceError::TimedOut)
            ),
            Err(SourceError::TimedOut)
        );
    }

    #[test]
    fn forcing_a_missing_helper_never_falls_back() -> Result<(), super::ChoiceError> {
        let choice = SourceChoice {
            variable: Some("helper".into()),
            euid: 0.into(),
            socket: "/nonexistent/helper.sock".into(),
        };
        let source = choice.choose_interactive()?;
        for _ in 0..2 {
            assert_matches!(
                source.snapshot(&SnapshotRequest::default().for_processes([])),
                Err(SourceError::Helper(HelperError::Connect(error))) if error.kind() == io::ErrorKind::NotFound
            );
        }
        Ok(())
    }

    #[test]
    fn automatic_mode_reads_the_helpers_reply() -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("socket");
        let listener = UnixListener::bind(&path)?;
        let helper = HelperSource::new(path).owned_by(rustix::process::geteuid().as_raw().into());
        let request = SnapshotRequest::default().for_processes([]);
        let reply = FixtureSource::new(SystemTime::UNIX_EPOCH, Duration::ZERO, vec![])?
            .snapshot(&request)?;
        let expected = request.clone();
        let client = thread::spawn(move || {
            let source = InteractiveSource::new(Source::HelperOrLocal(HelperOrLocal::new(helper)));
            source.snapshot(&request)
        });

        let limit = Duration::from_secs(5);
        let mut ready = [PollFd::new(&listener, PollFlags::IN)];
        assert_eq!(poll(&mut ready, Some(&Timespec::try_from(limit)?))?, 1);
        let (stream, _) = listener.accept()?;
        let mut connection = Deadline::new(&stream, limit);
        assert_eq!(
            connection.read_message::<Request>()?,
            Request::Snapshot(expected)
        );
        connection.write_message(&Response::Snapshot(Box::new(reply.clone())))?;
        assert_eq!(client.join().expect("interactive client finished")?, reply);
        Ok(())
    }

    #[test]
    fn a_forced_interactive_helper_that_stalls_times_out() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("socket");
        let _listener = UnixListener::bind(&path)?;
        let helper = HelperSource::new(path).owned_by(rustix::process::geteuid().as_raw().into());
        let source = InteractiveSource::new(Source::Helper(helper));
        let start = Instant::now();
        assert_matches!(
            source.snapshot(&SnapshotRequest::default()),
            Err(SourceError::Helper(HelperError::Protocol(ProtocolError::Io(error)))) if error.kind() == io::ErrorKind::TimedOut
        );
        assert!((Duration::from_secs(1)..Duration::from_secs(5)).contains(&start.elapsed()));
        Ok(())
    }
}
