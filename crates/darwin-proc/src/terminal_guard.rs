// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Terminal settings translated from procps-ng v4.0.8 src/top/top.c
// (`whack_terminal`).

use std::{
    io::{self, Read},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd},
        unix::net::UnixStream,
    },
    ptr,
    sync::{
        Arc, Mutex, MutexGuard, TryLockError,
        atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicUsize, Ordering},
    },
};

use rustix::termios::{
    InputModes, LocalModes, OptionalActions, OutputModes, QueueSelector, SpecialCodeIndex, Termios,
    tcflush, tcgetattr, tcsetattr,
};

use crate::catch::{self, Installer, Kernel, SIGNAL_COUNT};

/// Work for the terminal loop, not for the signal handler.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalEvent {
    /// Restore the terminal and exit.
    Quit = 1,
    /// Restore the terminal before stopping the process.
    Suspend = 2,
    /// Resume input and repaint the screen.
    Continue = 4,
    /// Read the new screen dimensions and repaint.
    Resize = 8,
}

impl TerminalEvent {
    /// Returns whether the loop needs a wakeup. As with pending signals,
    /// a continue cancels an outstanding stop and vice versa.
    fn queue(self, pending: &AtomicU8) -> bool {
        let cancel = match self {
            Self::Continue => Self::Suspend as u8,
            Self::Suspend => Self::Continue as u8,
            Self::Quit | Self::Resize => 0,
        };
        pending.update(Ordering::Release, Ordering::Relaxed, |bits| {
            (bits & !cancel) | self as u8
        }) == 0
    }
}

fn take_events(pending: &AtomicU8) -> Vec<TerminalEvent> {
    let bits = pending.swap(0, Ordering::Acquire);
    [
        TerminalEvent::Quit,
        TerminalEvent::Suspend,
        TerminalEvent::Continue,
        TerminalEvent::Resize,
    ]
    .into_iter()
    .filter(|event| bits & *event as u8 != 0)
    .collect()
}

/// How the interactive terminal owner responds to a signal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TerminalSignal {
    /// Wake the main loop to handle this event.
    Notify(TerminalEvent),
    /// Restore the terminal immediately, try to report the signal and take
    /// its default action. If the process survives, exit with status 1.
    Default {
        /// A diagnostic prepared before installing the handler.
        message: Vec<u8>,
    },
}

/// Only the owner takes this lock. A handler can interrupt any thread,
/// including the owner, so it must never wait for the lock.
static OWNER: Mutex<()> = Mutex::new(());
static CURRENT: AtomicPtr<Session> = AtomicPtr::new(ptr::null_mut());
static HANDLERS: AtomicUsize = AtomicUsize::new(0);

/// Only the atomic flags change after publication. The socket wakes the
/// reader once per batch, so a burst of signals cannot displace a quit.
struct Session {
    stdin: io::Stdin,
    original: Termios,
    active: AtomicBool,
    emergency_reset: Vec<u8>,
    responses: [Option<TerminalSignal>; SIGNAL_COUNT],
    pending: AtomicU8,
    writer: UnixStream,
}

impl Session {
    fn notify(&self, event: TerminalEvent) {
        if event.queue(&self.pending) {
            catch::write_bytes(self.writer.as_raw_fd(), &[1]);
        }
    }

    /// A background job's tcsetattr would itself generate SIGTTOU, even
    /// with TOSTOP clear. Block it only while returning the tty, not when
    /// entering interactive mode. The emergency handler already blocks it.
    fn restore_input(&self) -> io::Result<()> {
        let mut block = 0;
        let mut previous = 0;
        // SAFETY: both signal sets are valid Darwin sigset_t values and
        // pthread_sigmask writes the old mask to `previous` on success.
        let result = unsafe {
            libc::sigaddset(&raw mut block, libc::SIGTTOU);
            libc::pthread_sigmask(libc::SIG_BLOCK, &raw const block, &raw mut previous)
        };
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result));
        }
        let restored = rustix::io::retry_on_intr(|| {
            tcsetattr(&self.stdin, OptionalActions::Flush, &self.original)
        });
        // SAFETY: restore this thread's previous mask without requesting
        // the temporary one.
        let result = unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &raw const previous, ptr::null_mut())
        };
        restored?;
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result));
        }
        Ok(())
    }

    fn emergency_exit(&self, signal: libc::c_int, message: &[u8]) -> ! {
        if self.active.load(Ordering::Acquire) {
            // TCSAFLUSH waits for output. Restore immediately, then flush
            // input to clear the PENDIN that Darwin sets on entering ICANON.
            if tcsetattr(&self.stdin, OptionalActions::Now, &self.original).is_ok() {
                let _ = tcflush(&self.stdin, QueueSelector::IFlush);
            }
            emergency_write(libc::STDOUT_FILENO, &self.emergency_reset);
        }
        emergency_write(libc::STDERR_FILENO, message);
        catch::take_default_action(signal);
    }
}

/// Try one small write if the descriptor is ready. `O_NONBLOCK` would also
/// affect the parent's copies. Readiness is only a hint if writers compete.
fn emergency_write(fd: libc::c_int, bytes: &[u8]) {
    let mut output = libc::pollfd {
        fd,
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: poll has one writable entry and write reads at most bytes.len().
    // Both calls are async-signal-safe.
    unsafe {
        if !bytes.is_empty()
            && libc::poll(&raw mut output, 1, 0) == 1
            && output.revents == libc::POLLOUT
        {
            libc::write(fd, bytes.as_ptr().cast(), bytes.len().min(libc::PIPE_BUF));
        }
    }
}

extern "C" fn handle(signal: libc::c_int) {
    // SAFETY: `__error` returns this thread's errno, valid until return.
    let errno = unsafe { libc::__error() };
    // SAFETY: save errno before any system call can change it.
    let saved = unsafe { *errno };
    HANDLERS.fetch_add(1, Ordering::SeqCst);
    let session = CURRENT.load(Ordering::SeqCst);
    // SAFETY: the owner keeps the session and both socket ends alive until
    // CURRENT is null and all handlers that could have seen it have left.
    if let Some(session) = unsafe { session.as_ref() }
        && let Some(response) = catch::index(signal).and_then(|i| session.responses[i].as_ref())
    {
        match response {
            TerminalSignal::Notify(event) => session.notify(*event),
            TerminalSignal::Default { message } => session.emergency_exit(signal, message),
        }
    }
    HANDLERS.fetch_sub(1, Ordering::SeqCst);
    // SAFETY: the pointer still belongs to this thread.
    unsafe { *errno = saved };
}

/// Owns stdin's terminal settings and the process-wide interactive handlers
/// on the UI thread. Poll this guard for readability, then call
/// [`drain`](Self::drain). Do not read the descriptor directly.
///
/// Drop restores the terminal if necessary and reinstates the prior signal
/// dispositions. No handler can provide recovery from `SIGKILL` or `SIGSTOP`.
#[must_use]
pub struct TerminalGuard {
    session: Arc<Session>,
    reader: UnixStream,
    previous: Vec<(libc::c_int, libc::sigaction)>,
    _owner: MutexGuard<'static, ()>,
}

impl TerminalGuard {
    /// Saves stdin's exact settings and installs the given handlers without
    /// changing the terminal. The last response for a signal wins. Do not
    /// combine this with [`crate::catch_signals`]. Keep stdin and the signal
    /// dispositions unchanged for the lifetime of the guard.
    /// `emergency_reset` resets the screen on an abnormal signal or unwinding.
    /// An abnormal signal can truncate or skip the reset and diagnostic if
    /// either is longer than `PIPE_BUF` or the output is not ready.
    ///
    /// ```no_run
    /// use darwin_proc::{TerminalEvent, TerminalGuard, TerminalSignal};
    ///
    /// let quit = TerminalSignal::Notify(TerminalEvent::Quit);
    /// let mut guard = TerminalGuard::install([(libc::SIGHUP, quit)], vec![])?;
    /// guard.enter()?;
    /// guard.restore()?;
    /// # Ok::<(), std::io::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns `EBUSY` for a second owner, `EINVAL` for an uncatchable or
    /// invalid signal, or the error reading stdin's settings, creating the
    /// wakeup socket or installing a handler. A failure undoes prior installs.
    #[tracing::instrument(level = "debug", skip_all, err(level = "debug"))]
    pub fn install(
        responses: impl IntoIterator<Item = (libc::c_int, TerminalSignal)>,
        emergency_reset: Vec<u8>,
    ) -> io::Result<Self> {
        let mut table = [const { None }; SIGNAL_COUNT];
        let mut signals = Vec::new();
        for (signal, response) in responses {
            let index = catch::index(signal)
                .filter(|_| !matches!(signal, libc::SIGKILL | libc::SIGSTOP))
                .ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))?;
            if table[index].replace(response).is_none() {
                signals.push(signal);
            }
        }
        let owner = match OWNER.try_lock() {
            Ok(owner) => owner,
            Err(TryLockError::Poisoned(error)) => error.into_inner(),
            Err(TryLockError::WouldBlock) => return Err(io::Error::from_raw_os_error(libc::EBUSY)),
        };
        let stdin = io::stdin();
        let original = tcgetattr(&stdin)?;
        let (reader, writer) = UnixStream::pair()?;
        reader.set_nonblocking(true)?;
        writer.set_nonblocking(true)?;
        let session = Arc::new(Session {
            stdin,
            original,
            active: AtomicBool::new(false),
            emergency_reset,
            responses: table,
            pending: AtomicU8::new(0),
            writer,
        });
        let mut guard = Self {
            session,
            reader,
            previous: Vec::with_capacity(signals.len()),
            _owner: owner,
        };
        CURRENT.store(Arc::as_ptr(&guard.session).cast_mut(), Ordering::SeqCst);
        for signal in signals {
            let previous = Kernel(handle).install(signal)?;
            guard.previous.push((signal, previous));
        }
        Ok(guard)
    }

    /// Returns the `VERASE` byte saved at installation, or `None` if the
    /// terminal had the erase character disabled.
    ///
    /// ```no_run
    /// # let guard = darwin_proc::TerminalGuard::install([], vec![])?;
    /// let erase = guard.erase_byte();
    /// assert_ne!(erase, Some(libc::_POSIX_VDISABLE));
    /// # Ok::<(), std::io::Error>(())
    /// ```
    #[must_use]
    pub fn erase_byte(&self) -> Option<u8> {
        let byte = self.session.original.special_codes[SpecialCodeIndex::VERASE];
        (byte != libc::_POSIX_VDISABLE).then_some(byte)
    }

    /// Enables single-byte input with signals, without echo or canonical
    /// input. Call again after resuming from suspension.
    ///
    /// ```no_run
    /// # let mut guard = darwin_proc::TerminalGuard::install([], vec![])?;
    /// guard.enter()?;
    /// # Ok::<(), std::io::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the error of `tcsetattr` if it fails.
    pub fn enter(&mut self) -> io::Result<()> {
        let mut mode = self.session.original.clone();
        mode.local_modes.insert(LocalModes::ISIG);
        mode.local_modes.remove(
            LocalModes::ECHO
                | LocalModes::ECHOCTL
                | LocalModes::ECHOE
                | LocalModes::ICANON
                | LocalModes::NOFLSH,
        );
        mode.input_modes.insert(InputModes::BRKINT);
        mode.input_modes.remove(InputModes::IGNBRK);
        mode.output_modes
            .remove(OutputModes::from_bits_retain(libc::TAB3));
        mode.special_codes[SpecialCodeIndex::VMIN] = 1;
        mode.special_codes[SpecialCodeIndex::VTIME] = 0;
        // Arm emergency restoration before the kernel changes the mode.
        // A failed re-entry must not disarm an earlier successful entry.
        let was_active = self.session.active.swap(true, Ordering::AcqRel);
        if let Err(error) = tcsetattr(&self.session.stdin, OptionalActions::Flush, &mode) {
            self.session.active.store(was_active, Ordering::Release);
            return Err(error.into());
        }
        Ok(())
    }

    /// Restores stdin to its original mode, leaving handlers installed for
    /// continuation. The caller handles normal screen output separately.
    ///
    /// ```no_run
    /// # let mut guard = darwin_proc::TerminalGuard::install([], vec![])?;
    /// # guard.enter()?;
    /// guard.restore()?;
    /// # Ok::<(), std::io::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if `tcsetattr` or `pthread_sigmask` fails. Drop will
    /// retry.
    pub fn restore(&mut self) -> io::Result<()> {
        if self.session.active.load(Ordering::Acquire) {
            self.session.restore_input()?;
            self.session.active.store(false, Ordering::Release);
        }
        Ok(())
    }

    /// Takes the pending events without waiting. Repeated notifications
    /// coalesce and only the latest suspension or continuation remains.
    /// A quit comes first so it can take precedence over suspension.
    ///
    /// ```no_run
    /// # let mut guard = darwin_proc::TerminalGuard::install([], vec![])?;
    /// let events = guard.drain()?;
    /// # Ok::<(), std::io::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if reading the wakeup socket fails.
    pub fn drain(&mut self) -> io::Result<Vec<TerminalEvent>> {
        // Exactly one wakeup per transition from empty to non-empty. Take
        // the events *after* consuming the byte so the next event wakes us.
        loop {
            match self.reader.read(&mut [0]) {
                Ok(_) => break,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(Vec::new()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(take_events(&self.session.pending))
    }
}

impl AsFd for TerminalGuard {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.reader.as_fd()
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.session.active.load(Ordering::Acquire) {
            let _ = self.restore();
            catch::write_bytes(libc::STDOUT_FILENO, &self.session.emergency_reset);
        }
        for (signal, previous) in self.previous.iter().rev() {
            Kernel(handle).restore(*signal, previous);
        }
        // sigaction does not wait for a handler running on another thread.
        // Sequential consistency pairs the following store/load with the
        // handler's increment/load: either it sees null or we wait for it.
        CURRENT.store(ptr::null_mut(), Ordering::SeqCst);
        while HANDLERS.load(Ordering::SeqCst) != 0 {
            std::thread::yield_now();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU8;

    use pretty_assertions::assert_eq;

    use super::TerminalEvent::{Continue, Quit, Resize, Suspend};

    #[test]
    fn a_burst_needs_one_wakeup_and_only_the_latest_job_control_event() {
        let pending = AtomicU8::new(0);
        let wakeups = [Resize, Suspend, Resize, Quit, Continue].map(|event| event.queue(&pending));
        assert_eq!(wakeups, [true, false, false, false, false]);
        assert_eq!(super::take_events(&pending), [Quit, Continue, Resize]);
        assert!(Continue.queue(&pending));
        assert!(!Suspend.queue(&pending));
        assert_eq!(super::take_events(&pending), [Suspend]);
    }
}
