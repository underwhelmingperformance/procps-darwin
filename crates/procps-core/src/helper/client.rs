// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    fs, io,
    os::unix::{
        fs::{FileTypeExt, MetadataExt},
        net::UnixStream,
    },
    path::PathBuf,
    time::{Duration, Instant},
};

use darwin_proc::{PeerCredentials, Uid};
use rustix::{
    io::{FdFlags, fcntl_setfd},
    net::{
        AddressFamily, SocketAddrUnix, SocketType, connect, socket, sockopt::set_socket_nosigpipe,
    },
};

use crate::{
    Field, FieldGroup, Process, ProcessSource, Snapshot, SnapshotRequest, SourceError,
    helper::{Deadline, ProtocolError, ReadMessage, Refusal, Request, Response, WriteMessage},
};

/// The path of the helper's socket.
///
/// ```
/// assert!(procps_core::helper::SOCKET.starts_with("/var/run/"));
/// ```
pub const SOCKET: &str = "/var/run/procps-helperd.sock";

/// How long a tool waits for the whole exchange with the helper. Keep it above
/// the helper's time limits, whose defaults add up to 21 seconds, so that the
/// tool receives the helper's response or refusal before its own time runs out.
const PATIENCE: Duration = Duration::from_secs(30);

/// Takes snapshots through the helper daemon, which reads other users'
/// processes as root.
///
/// Before it connects, the source checks that the path is a socket that root
/// owns and that has no other links, so that a symbolic or hard link to
/// another socket fails. After it connects, it also checks that `getpeereid`
/// reports root, which means that root called `listen` on the socket. launchd
/// calls `listen` as root for every job's socket, including a user's own launch
/// agent, so the second check alone cannot tell the helper from another job.
///
/// ```
/// use procps_core::{ProcessSource, SnapshotRequest, helper::HelperSource};
///
/// let source = HelperSource::new("/nonexistent/helper.sock");
///
/// assert!(source.snapshot(&SnapshotRequest::default()).is_err());
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HelperSource {
    path: PathBuf,
    owner: Uid,
    patience: Duration,
}

/// An error from taking a snapshot through the helper.
#[derive(Debug, thiserror::Error)]
pub enum HelperError {
    /// The tool could not connect to the helper's socket.
    #[error("cannot connect to the helper")]
    Connect(#[from] io::Error),
    /// The tool could not identify the process that listens on the socket.
    #[error("cannot identify the helper")]
    Peer(#[from] darwin_proc::Error),
    /// The path of the helper's socket is not a socket, for example because
    /// it is a symbolic link.
    #[error("{} is not a socket", path.display())]
    NotSocket {
        /// The path of the helper's socket.
        path: PathBuf,
    },
    /// The helper's socket belongs to another user.
    #[error(
        "the helper's socket belongs to user {}, not user {}",
        found.as_raw(),
        expected.as_raw()
    )]
    Owner {
        /// The user that owns the socket.
        found: Uid,
        /// The user ID that the tool requires.
        expected: Uid,
    },
    /// The helper's socket has more than one link, so the path may be a hard
    /// link to another daemon's socket.
    #[error("{} has {links} links, not 1", path.display())]
    Links {
        /// The path of the helper's socket.
        path: PathBuf,
        /// The number of links to the socket.
        links: u64,
    },
    /// Another user called `listen` on the socket.
    #[error(
        "user {} called listen on the helper's socket, not user {}",
        found.as_raw(),
        expected.as_raw()
    )]
    Untrusted {
        /// The effective user ID of the process that called `listen` on the
        /// socket.
        found: Uid,
        /// The user ID that the tool requires.
        expected: Uid,
    },
    /// The tool could not exchange messages with the helper.
    #[error("cannot exchange messages with the helper")]
    Protocol(#[from] ProtocolError),
    /// The helper sent an inconsistent snapshot or one that did not match the
    /// request.
    #[error("the helper returned an invalid snapshot")]
    InvalidSnapshot,
    /// The helper refused the request.
    #[error("the helper refused the request")]
    Refused(#[source] Refusal),
}

impl HelperError {
    /// Whether the helper will fail in the same way for every later request:
    /// its path is missing or is not a socket, the socket belongs to another
    /// user or has other links, another user called `listen` on it, the tool
    /// cannot identify the process listening on it, or the helper uses another
    /// version of the protocol.
    ///
    /// A refused connection is not persistent, because Darwin refuses
    /// connections to a socket whose listen backlog is full.
    ///
    /// ```
    /// use procps_core::helper::{HelperError, Refusal};
    ///
    /// assert!(!HelperError::Refused(Refusal::Busy).is_persistent());
    /// ```
    #[must_use]
    pub fn is_persistent(&self) -> bool {
        match self {
            Self::Connect(error) => error.kind() == io::ErrorKind::NotFound,
            Self::Untrusted { .. }
            | Self::Peer(_)
            | Self::NotSocket { .. }
            | Self::Owner { .. }
            | Self::Links { .. }
            | Self::Protocol(ProtocolError::Version { .. }) => true,
            Self::Protocol(_) | Self::InvalidSnapshot | Self::Refused(_) => false,
        }
    }
}

impl HelperSource {
    /// A source that connects to the socket at `path`. A process running as
    /// root must listen on the socket.
    ///
    /// ```
    /// use procps_core::{
    ///     ProcessSource, SnapshotRequest, SourceError,
    ///     helper::{HelperError, HelperSource},
    /// };
    ///
    /// let error = HelperSource::new("/nonexistent/helper.sock").snapshot(&SnapshotRequest::default());
    ///
    /// assert!(matches!(
    ///     error,
    ///     Err(SourceError::Helper(HelperError::Connect(_)))
    /// ));
    /// ```
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            owner: Uid::from(0),
            patience: PATIENCE,
        }
    }

    /// Returns a copy of this source that accepts the socket only when the
    /// process listening on it runs as `owner`. Tests call this method to
    /// connect to a helper that runs as the test's own user.
    ///
    /// ```
    /// use darwin_proc::Uid;
    /// use procps_core::{
    ///     ProcessSource, SnapshotRequest, SourceError,
    ///     helper::{HelperError, HelperSource},
    /// };
    ///
    /// let source = HelperSource::new("/nonexistent/helper.sock").owned_by(Uid::from(501));
    ///
    /// assert!(matches!(
    ///     source.snapshot(&SnapshotRequest::default()),
    ///     Err(SourceError::Helper(HelperError::Connect(_)))
    /// ));
    /// ```
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn owned_by(self, owner: Uid) -> Self {
        Self { owner, ..self }
    }

    /// Returns a copy of this source that waits `patience` for the whole
    /// exchange with the helper. Tests call this method to time out quickly.
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use procps_core::{ProcessSource, SnapshotRequest, helper::HelperSource};
    ///
    /// let source = HelperSource::new("/nonexistent/helper.sock").patience(Duration::from_millis(10));
    ///
    /// assert!(source.snapshot(&SnapshotRequest::default()).is_err());
    /// ```
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn patience(self, patience: Duration) -> Self {
        Self { patience, ..self }
    }

    /// Checks that the path is a socket, not a symbolic link, that `owner` owns
    /// it, and that it has no other links.
    fn check_path(&self) -> Result<(), HelperError> {
        // Not `fs::metadata`, which would follow a symbolic link to a socket
        // that another user created.
        let metadata = fs::symlink_metadata(&self.path)?;

        if !metadata.file_type().is_socket() {
            return Err(HelperError::NotSocket {
                path: self.path.clone(),
            });
        }

        let found = Uid::from(metadata.uid());

        if found != self.owner {
            return Err(HelperError::Owner {
                found,
                expected: self.owner,
            });
        }

        if metadata.nlink() != 1 {
            return Err(HelperError::Links {
                path: self.path.clone(),
                links: metadata.nlink(),
            });
        }

        Ok(())
    }

    fn socket(&self) -> io::Result<(UnixStream, SocketAddrUnix)> {
        let stream = socket(AddressFamily::UNIX, SocketType::STREAM, None)?;
        fcntl_setfd(&stream, FdFlags::CLOEXEC)?;

        // Set the option before connecting. The helper may close its end after
        // a refusal sent before it reads the whole request, and Darwin then
        // refuses to set the option.
        set_socket_nosigpipe(&stream, true)?;
        Ok((stream.into(), SocketAddrUnix::new(&self.path)?))
    }

    #[tracing::instrument(level = "debug", skip_all, fields(path = %self.path.display()), err(level = "debug"))]
    pub(crate) fn interactive_snapshot(
        &self,
        request: &SnapshotRequest,
        until: Instant,
    ) -> Result<Snapshot, HelperError> {
        self.request(request, Some(until))
    }

    /// Only interactive requests have a deadline before connecting.
    fn request(
        &self,
        request: &SnapshotRequest,
        until: Option<Instant>,
    ) -> Result<Snapshot, HelperError> {
        self.check_path()?;
        let (stream, address) = self.socket()?;
        let connection = if let Some(until) = until {
            Some(Deadline::connect(&stream, &address, until)?)
        } else {
            connect(&stream, &address).map_err(io::Error::from)?;
            None
        };

        // Use `PeerCredentials`, not `Peer::of`. The helper may already have
        // closed its end after a refusal, and `LOCAL_PEERPID` then fails.
        let found = PeerCredentials::of(&stream)?.uid;

        if found != self.owner {
            return Err(HelperError::Untrusted {
                found,
                expected: self.owner,
            });
        }

        let mut connection = connection.unwrap_or_else(|| Deadline::new(&stream, self.patience));

        match connection.write_message(&Request::Snapshot(request.clone())) {
            Ok(()) => {}
            // The helper closes the connection after a refusal without
            // reading the rest of the request, and the refusal, or a reply in
            // another protocol version, may already be in the receive buffer.
            // Darwin then fails the write with either of these errors.
            Err(ProtocolError::Io(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::BrokenPipe | io::ErrorKind::NotConnected
                ) =>
            {
                return Err(match connection.read_message::<Response>() {
                    Ok(Response::Refused(refusal)) => HelperError::Refused(refusal),
                    Ok(Response::Snapshot(_)) | Err(ProtocolError::Io(_)) => {
                        ProtocolError::Io(error).into()
                    }
                    Err(reply) => reply.into(),
                });
            }
            Err(error) => return Err(error.into()),
        }

        match connection.read_message::<Response>() {
            Ok(Response::Snapshot(snapshot)) => {
                validate(&snapshot, request)?;
                if until.is_some() {
                    connection.remaining().map_err(ProtocolError::Io)?;
                }
                Ok(*snapshot)
            }
            Ok(Response::Refused(refusal)) => Err(HelperError::Refused(refusal)),
            // A domain invariant failed while decoding the snapshot.
            Err(ProtocolError::Encoding(postcard::Error::SerdeDeCustom)) => {
                Err(HelperError::InvalidSnapshot)
            }
            Err(error) => Err(error.into()),
        }
    }
}

/// A process can exit during collection, so the reply need only contain a
/// strictly ordered subset of the selected process IDs.
fn validate(snapshot: &Snapshot, request: &SnapshotRequest) -> Result<(), HelperError> {
    if snapshot.system.is_some() != request.wants_system() {
        return Err(HelperError::InvalidSnapshot);
    }

    for process in &snapshot.processes {
        if !request.selects(process.info.pid)
            || !has_requested_groups(process, request)
            || !regions_fit_address_space(process)
        {
            return Err(HelperError::InvalidSnapshot);
        }
    }
    Ok(())
}

/// An unavailable field is still present when the caller asked for it.
fn has_requested_groups(process: &Process, request: &SnapshotRequest) -> bool {
    FieldGroup::ALL.into_iter().all(|group| {
        let wanted = request.wants(group);
        match group {
            FieldGroup::Arguments => process.arguments.is_some() == wanted,
            FieldGroup::Environment => process.environment.is_some() == wanted,
            FieldGroup::Usage => process.usage.is_some() == wanted,
            FieldGroup::Threads => process.threads.is_some() == wanted,
            FieldGroup::RegionTotals => process.regions.totals().is_some() == wanted,
            FieldGroup::Unique => process.regions.unique().is_some() == wanted,
            FieldGroup::Regions => process.regions.details().is_some() == wanted,
            FieldGroup::FileDescriptorCount => process.file_descriptors.count().is_some() == wanted,
            FieldGroup::FileDescriptors => process.file_descriptors.details().is_some() == wanted,
            FieldGroup::WorkingDirectory => process.working_directory.is_some() == wanted,
            FieldGroup::TaskMemory => process.task_memory.is_some() == wanted,
        }
    })
}

/// Decoding already checked the aggregates against any available details.
/// The regions of one process must also fit in a single address space.
fn regions_fit_address_space(process: &Process) -> bool {
    let Some(Field::Available(regions)) = process.regions.details() else {
        return true;
    };
    regions
        .iter()
        .try_fold(0_u64, |size, region| size.checked_add(region.size))
        .is_some()
}

impl ProcessSource for HelperSource {
    #[tracing::instrument(level = "debug", skip_all, fields(path = %self.path.display()), err(level = "debug"))]
    fn snapshot(&self, request: &SnapshotRequest) -> Result<Snapshot, SourceError> {
        Ok(self.request(request, None)?)
    }
}
