// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    time::{Duration, Instant},
};

use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::Errno,
    net::{SocketAddrUnix, connect},
};

/// A connection whose reads and writes must all finish before a deadline.
///
/// A socket timeout limits each call separately, so a peer that sends one byte
/// at a time could keep a connection open for as long as it liked. This type
/// sets each call's timeout to the time that remains. On a connection that the
/// peer has closed, a read returns the data that the peer sent before it
/// closed and then end-of-file. A write fails with
/// [`io::ErrorKind::BrokenPipe`] or, when the peer closes during the write,
/// sometimes with [`io::ErrorKind::NotConnected`]. A write that fails with
/// `BrokenPipe` also raises `SIGPIPE`, unless the socket has `SO_NOSIGPIPE` or
/// the process ignores the signal.
///
/// ```
/// use std::{io::Read, os::unix::net::UnixStream, time::Duration};
///
/// use procps_core::helper::Deadline;
///
/// let (_ours, theirs) = UnixStream::pair()?;
/// let error = Deadline::new(&theirs, Duration::from_millis(10))
///     .read(&mut [0; 1])
///     .map_err(|error| error.kind());
///
/// assert_eq!(error, Err(std::io::ErrorKind::TimedOut));
/// # Ok::<(), std::io::Error>(())
/// ```
#[derive(Debug)]
pub struct Deadline<'a> {
    stream: &'a UnixStream,
    until: Instant,
    nonblocking: bool,
}

impl<'a> Deadline<'a> {
    /// Wraps `stream` so that every read and write must finish within `limit`
    /// from now.
    ///
    /// ```
    /// use std::{io::Write, os::unix::net::UnixStream, time::Duration};
    ///
    /// use procps_core::helper::Deadline;
    ///
    /// let (_ours, theirs) = UnixStream::pair()?;
    ///
    /// assert_eq!(
    ///     Deadline::new(&theirs, Duration::from_secs(1)).write(&[0])?,
    ///     1
    /// );
    /// # Ok::<(), std::io::Error>(())
    /// ```
    #[must_use]
    pub fn new(stream: &'a UnixStream, limit: Duration) -> Self {
        let now = Instant::now();

        Self {
            stream,
            until: now.checked_add(limit).unwrap_or(now),
            nonblocking: false,
        }
    }

    /// An interactive attempt includes the connection wait. Keep the socket
    /// nonblocking so that even a partial write returns control to the caller
    /// before the next wait.
    pub(super) fn connect(
        stream: &'a UnixStream,
        address: &SocketAddrUnix,
        until: Instant,
    ) -> io::Result<Self> {
        let connection = Self {
            stream,
            until,
            nonblocking: true,
        };
        stream.set_nonblocking(true)?;
        connection.remaining()?;
        match connect(stream, address) {
            Ok(()) => {}
            Err(Errno::INPROGRESS | Errno::INTR) => {
                connection.wait(PollFlags::OUT)?;
                // A failed connection also makes the socket writable.
                if let Some(error) = stream.take_error()? {
                    return Err(error);
                }
            }
            Err(error) => return Err(error.into()),
        }
        connection.remaining()?;
        Ok(connection)
    }

    fn wait(&self, events: PollFlags) -> io::Result<()> {
        let mut ready = [PollFd::new(self.stream, events)];
        loop {
            let timeout = Timespec::try_from(self.remaining()?).map_err(io::Error::other)?;
            match poll(&mut ready, Some(&timeout)) {
                Err(Errno::INTR) | Ok(0) => {}
                Err(error) => return Err(error.into()),
                Ok(_) => return Ok(()),
            }
        }
    }

    fn try_io(
        &self,
        events: PollFlags,
        mut operation: impl FnMut(&UnixStream) -> io::Result<usize>,
    ) -> io::Result<usize> {
        loop {
            self.remaining()?;
            match operation(self.stream) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => self.wait(events)?,
                result => return result,
            }
        }
    }

    /// The time that remains, or [`io::ErrorKind::TimedOut`] if the deadline
    /// has passed.
    pub(super) fn remaining(&self) -> io::Result<Duration> {
        let remaining = self.until.saturating_duration_since(Instant::now());

        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }

        Ok(remaining)
    }
}

impl Read for Deadline<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.nonblocking {
            return self.try_io(PollFlags::IN, |mut stream| stream.read(buffer));
        }
        match self.stream.set_read_timeout(Some(self.remaining()?)) {
            // Darwin refuses a timeout on a socket that the peer has closed.
            // The read cannot block then, and returns any data that the peer
            // sent before it closed.
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => {}
            result => result?,
        }

        timed_out(self.stream.read(buffer))
    }
}

impl Write for Deadline<'_> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.nonblocking {
            return self.try_io(PollFlags::OUT, |mut stream| stream.write(buffer));
        }
        match self.stream.set_write_timeout(Some(self.remaining()?)) {
            // Darwin refuses a timeout on a socket that the peer has closed.
            // The write cannot block then, and fails with `EPIPE`.
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => {}
            result => result?,
        }

        timed_out(self.stream.write(buffer))
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut stream = self.stream;

        stream.flush()
    }
}

/// `result`, with the error that a socket timeout produces replaced by
/// [`io::ErrorKind::TimedOut`]. Darwin reports a timeout as `EAGAIN`, which
/// Rust maps to [`io::ErrorKind::WouldBlock`].
fn timed_out<T>(result: io::Result<T>) -> io::Result<T> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            Err(io::ErrorKind::TimedOut.into())
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{self, Read, Write},
        os::unix::net::{UnixListener, UnixStream},
        time::{Duration, Instant},
    };

    use assert_matches::assert_matches;
    use pretty_assertions::assert_eq;
    use rustix::net::{AddressFamily, SocketAddrUnix, SocketType, socket};

    use super::Deadline;

    #[test]
    fn an_expired_attempt_does_not_connect() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("socket");
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        let stream = UnixStream::from(socket(AddressFamily::UNIX, SocketType::STREAM, None)?);
        assert_matches!(
            Deadline::connect(&stream, &SocketAddrUnix::new(&path)?, Instant::now()),
            Err(error) if error.kind() == io::ErrorKind::TimedOut
        );
        assert_matches!(listener.accept(), Err(error) if error.kind() == io::ErrorKind::WouldBlock);
        Ok(())
    }

    #[test]
    fn connecting_writing_and_reading_share_one_deadline() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("socket");
        let _listener = UnixListener::bind(&path)?;
        let stream = UnixStream::from(socket(AddressFamily::UNIX, SocketType::STREAM, None)?);
        let until = Instant::now() + Duration::from_millis(100);
        let mut connection = Deadline::connect(&stream, &SocketAddrUnix::new(&path)?, until)?;
        assert_eq!(connection.until, until);
        let write = connection
            .write_all(&vec![0; 1 << 20])
            .map_err(|error| error.kind());
        let read = connection.read(&mut [0]).map_err(|error| error.kind());
        assert_eq!(
            (write, read),
            (Err(io::ErrorKind::TimedOut), Err(io::ErrorKind::TimedOut))
        );
        Ok(())
    }
}
