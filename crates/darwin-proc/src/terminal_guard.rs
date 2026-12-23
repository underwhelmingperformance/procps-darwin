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
        atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU8, AtomicUsize, Ordering},
    },
};

use rustix::{
    process::{Signal, getpid, kill_process},
    termios::{
        InputModes, LocalModes, OptionalActions, OutputModes, QueueSelector, SpecialCodeIndex,
        Termios, tcflush, tcgetattr, tcsetattr,
    },
};

use crate::{
    SignalSet,
    catch::{self, Installer, Kernel, SIGNAL_COUNT},
};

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
    /// Interrupt the foreground operation or quit the monitor.
    Interrupt = 16,
}

impl TerminalEvent {
    /// Returns whether the loop needs a wakeup. As with pending signals,
    /// a continue cancels an outstanding stop and vice versa.
    fn queue(self, pending: &AtomicU8) -> bool {
        let cancel = match self {
            Self::Continue => Self::Suspend as u8,
            Self::Suspend => Self::Continue as u8,
            Self::Quit | Self::Resize | Self::Interrupt => 0,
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
        TerminalEvent::Interrupt,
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
    /// Restore the terminal, try to report the signal and take its default
    /// action. If another thread is entering interactive mode, it finishes
    /// the mode change and handles the exit. If the process survives the
    /// default action, exit with status 1.
    Default {
        /// A diagnostic prepared before installing the handler.
        message: Vec<u8>,
    },
}

/// Darwin can prepare a call to `handle` on another thread and delay it
/// until after Drop, before it increments HANDLERS. Never publish a second
/// session. Only the owner takes this lock; the flag records publication.
static OWNER: Mutex<bool> = Mutex::new(false);
static CURRENT: AtomicPtr<Session> = AtomicPtr::new(ptr::null_mut());
static HANDLERS: AtomicUsize = AtomicUsize::new(0);

/// A positive state is a fatal signal. Once recorded, it rules out every
/// subsequent entry, including a resume after emergency restoration.
struct Entry {
    owner: libc::pthread_t,
    state: AtomicI32,
}

const IDLE: i32 = 0;
const ENTERING: i32 = -1;

impl Entry {
    fn new() -> Self {
        Self {
            // SAFETY: pthread_self takes no arguments. The guard cannot
            // move to another thread because it owns a MutexGuard.
            owner: unsafe { libc::pthread_self() },
            state: AtomicI32::new(IDLE),
        }
    }

    fn begin(&self) -> bool {
        self.state
            .compare_exchange(IDLE, ENTERING, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    fn finish(&self) -> Result<(), i32> {
        self.state
            .compare_exchange(ENTERING, IDLE, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
    }

    /// True if this handler should restore and exit. An interrupted owner
    /// cannot resume the mode change once it exits. On another thread the
    /// first handler either prevents entry or hands its signal to `finish`.
    fn request_exit(&self, signal: i32) -> bool {
        let previous = self
            .state
            .try_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                (state <= IDLE).then_some(signal)
            });
        // SAFETY: pthread_self is async-signal-safe. Darwin's pthread_t
        // identifies the thread for the lifetime of the guard.
        previous == Ok(IDLE) || unsafe { libc::pthread_self() } == self.owner
    }
}

/// Only the atomic flags change after publication. The socket wakes the
/// reader once per batch, so a burst of signals cannot displace a quit.
struct Session {
    stdin: io::Stdin,
    original: Termios,
    entry: Entry,
    active: AtomicBool,
    emergency_reset: Vec<u8>,
    responses: [Option<TerminalSignal>; SIGNAL_COUNT],
    pending: AtomicU8,
    writer: UnixStream,
}

fn wake(writer: &UnixStream) {
    if rustix::io::retry_on_intr(|| rustix::io::write(writer, &[1])) != Ok(1) {
        // A pending event suppresses later wakeups. EOF must wake the
        // reader even when the kernel cannot allocate a socket buffer.
        // SAFETY: shutdown is async-signal-safe and the socket is open.
        unsafe { libc::shutdown(writer.as_raw_fd(), libc::SHUT_WR) };
    }
}

struct PreviousMask(libc::sigset_t);

impl PreviousMask {
    fn restore(&self) -> io::Result<()> {
        // SAFETY: restore this thread's previous mask without requesting
        // the temporary one.
        let result =
            unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &raw const self.0, ptr::null_mut()) };
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result));
        }
        Ok(())
    }
}

impl Drop for PreviousMask {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

fn with_blocked<T>(signal: i32, action: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    let mut block = 0;
    let mut previous = 0;
    // SAFETY: both signal sets are valid Darwin sigset_t values and
    // pthread_sigmask writes the old mask to `previous` on success.
    let result = unsafe {
        libc::sigaddset(&raw mut block, signal);
        libc::pthread_sigmask(libc::SIG_BLOCK, &raw const block, &raw mut previous)
    };
    if result != 0 {
        return Err(io::Error::from_raw_os_error(result));
    }
    let mask = PreviousMask(previous);
    let value = action()?;
    mask.restore()?;
    // Drop handles errors and unwinding only.
    std::mem::forget(mask);
    Ok(value)
}

impl Session {
    fn notify(&self, event: TerminalEvent) {
        if event.queue(&self.pending) {
            wake(&self.writer);
        }
    }

    fn reset_input(&self) -> rustix::io::Result<()> {
        // TCSAFLUSH waits for output. Restore immediately, then flush
        // input to clear the PENDIN that Darwin sets on entering ICANON.
        tcsetattr(&self.stdin, OptionalActions::Now, &self.original)?;
        tcflush(&self.stdin, QueueSelector::IFlush)
    }

    /// A background job's tcsetattr would itself generate SIGTTOU, even
    /// with TOSTOP clear. Block it only while returning the tty, not when
    /// entering interactive mode. The emergency handler already blocks it.
    fn restore_input(&self) -> io::Result<()> {
        with_blocked(libc::SIGTTOU, || {
            Ok(rustix::io::retry_on_intr(|| self.reset_input())?)
        })
    }

    fn finish_entry(&self) {
        if let Err(signal) = self.entry.finish() {
            // A worker received the signal during tcsetattr. Block all
            // signals here as in the handler, particularly SIGTTOU.
            let mut mask = 0;
            // SAFETY: sigfillset initialises the mask. We do not need the
            // old mask because emergency_exit never returns.
            unsafe {
                libc::sigfillset(&raw mut mask);
                libc::pthread_sigmask(libc::SIG_BLOCK, &raw const mask, ptr::null_mut());
            }
            let message = match catch::index(signal).and_then(|i| self.responses[i].as_ref()) {
                Some(TerminalSignal::Default { message }) => message.as_slice(),
                _ => &[],
            };
            self.emergency_exit(signal, message);
        }
    }

    fn emergency_exit(&self, signal: libc::c_int, message: &[u8]) -> ! {
        if self.active.load(Ordering::Acquire) {
            let _ = self.reset_input();
            emergency_write(libc::STDOUT_FILENO, &self.emergency_reset);
        }
        emergency_write(libc::STDERR_FILENO, message);
        // A process-directed kill can reach a different thread too late:
        // the fallback _exit then wins even for a terminating signal.
        // Raise it on this thread instead.
        let mut only = 0;
        // SAFETY: SIG_DFL installs no handler. `only` is an empty Darwin
        // signal set; we need no previous mask. raise and _exit are
        // async-signal-safe and take no pointers.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::sigaddset(&raw mut only, signal);
            libc::pthread_sigmask(libc::SIG_UNBLOCK, &raw const only, ptr::null_mut());
            libc::raise(signal);
            libc::_exit(1);
        }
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
            TerminalSignal::Default { message } => {
                if session.entry.request_exit(signal) {
                    session.emergency_exit(signal, message);
                }
                // Only a worker can reach here. Do not return to a faulting
                // instruction. The owner needs no worker lock to finish
                // tcsetattr and exit, and never waits for this handler.
                loop {
                    // SAFETY: pause is async-signal-safe and takes no
                    // arguments.
                    unsafe { libc::pause() };
                }
            }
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
    owner: MutexGuard<'static, bool>,
}

impl TerminalGuard {
    /// Saves stdin's exact settings and installs the given handlers without
    /// changing the terminal. The last response for a signal wins. Only
    /// one guard per process can install handlers. Reuse it across stops
    /// and resumes: Darwin can still dispatch a handler after Drop. Do not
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
    /// Returns `EBUSY` for a concurrent owner or a second attempt to install
    /// handlers, `EINVAL` for an uncatchable or invalid signal, or the error
    /// reading stdin's settings, creating the wakeup socket or installing a
    /// handler. A failed handler installation restores earlier dispositions
    /// but still counts as the process's one attempt.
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
        if !signals.is_empty() && *owner {
            return Err(io::Error::from_raw_os_error(libc::EBUSY));
        }
        let stdin = io::stdin();
        let original = tcgetattr(&stdin)?;
        let (reader, writer) = UnixStream::pair()?;
        reader.set_nonblocking(true)?;
        writer.set_nonblocking(true)?;
        let session = Arc::new(Session {
            stdin,
            original,
            entry: Entry::new(),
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
            owner,
        };
        if !signals.is_empty() {
            *guard.owner = true;
            CURRENT.store(Arc::as_ptr(&guard.session).cast_mut(), Ordering::SeqCst);
        }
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
    /// Returns `EINTR` if emergency exit has begun, or the error of
    /// `tcflush` or `tcsetattr` if either fails.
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
        // Darwin consumes Ctrl-O as VDISCARD even outside canonical mode.
        mode.special_codes[SpecialCodeIndex::VDISCARD] = libc::_POSIX_VDISABLE;
        // Discard input separately: TCSAFLUSH could leave a worker's fatal
        // signal waiting indefinitely for output to drain. Between begin
        // and finish use only operations safe if a worker was interrupted.
        if !self.session.entry.begin() {
            return Err(io::Error::from_raw_os_error(libc::EINTR));
        }
        // A failed re-entry must not disarm an earlier successful entry.
        let was_active = self.session.active.swap(true, Ordering::AcqRel);
        let result = match tcsetattr(&self.session.stdin, OptionalActions::Now, &mode) {
            Ok(()) => tcflush(&self.session.stdin, QueueSelector::IFlush),
            Err(error) => {
                self.session.active.store(was_active, Ordering::Release);
                Err(error)
            }
        };
        self.session.finish_entry();
        Ok(result?)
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

    /// Blocks `SIGCONT` while starting a worker, so the worker inherits the
    /// block and only the terminal owner can run the continue handler.
    /// Restores the caller's previous mask even if the operation fails.
    ///
    /// ```
    /// use darwin_proc::TerminalGuard;
    ///
    /// let worker = TerminalGuard::with_continue_blocked(|| std::thread::Builder::new().spawn(|| ()))?;
    /// worker.join().expect("the worker finished");
    /// # Ok::<(), std::io::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error from `pthread_sigmask` or the operation.
    pub fn with_continue_blocked<T>(action: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        with_blocked(libc::SIGCONT, action)
    }

    /// Sends this process `SIGSTOP` unless a continue or quit has been
    /// queued since the last drain. Leaves events for the loop to drain.
    /// Start all workers with [`Self::with_continue_blocked`] and call this
    /// on the owner after restoring the terminal.
    ///
    /// ```no_run
    /// # let mut guard = darwin_proc::TerminalGuard::install([], vec![])?;
    /// guard.restore()?;
    /// guard.stop_unless_continued()?;
    /// # Ok::<(), std::io::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error from `pthread_sigmask`, `sigpending` or `kill`.
    pub fn stop_unless_continued(&self) -> io::Result<()> {
        let owner = getpid();
        Self::with_continue_blocked(|| {
            // No continue handler can run between this check and SIGSTOP.
            // Check the bits, not the socket: a wakeup may be in flight.
            let cancel = TerminalEvent::Continue as u8
                | TerminalEvent::Quit as u8
                | TerminalEvent::Interrupt as u8;
            if self.session.pending.load(Ordering::Acquire) & cancel != 0 {
                return Ok(());
            }
            // A blocked SIGCONT can still be pending in the kernel.
            // Restoring the mask lets the handler queue Continue.
            let mut pending = 0;
            // SAFETY: sigpending writes one Darwin sigset_t on success.
            if unsafe { libc::sigpending(&raw mut pending) } == -1 {
                return Err(io::Error::last_os_error());
            }
            if !SignalSet::from(pending).contains(libc::SIGCONT) {
                kill_process(owner, Signal::STOP)?;
            }
            Ok(())
        })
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
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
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
            emergency_write(libc::STDOUT_FILENO, &self.session.emergency_reset);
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
    use std::{
        io::{self, Read, Write},
        os::unix::net::UnixStream,
        sync::atomic::AtomicU8,
    };

    use pretty_assertions::assert_eq;

    use super::{
        Entry,
        TerminalEvent::{Continue, Quit, Resize, Suspend},
        TerminalGuard,
    };

    fn mask() -> libc::sigset_t {
        let mut current = 0;
        // SAFETY: a null new mask leaves the calling thread's mask
        // unchanged. The old mask fits in `current`.
        let result =
            unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &raw mut current) };
        assert_eq!(result, 0);
        current
    }

    #[test]
    fn only_the_worker_keeps_sigcont_blocked() -> io::Result<()> {
        crate::unblock_signal(libc::SIGCONT).expect("unblock SIGCONT on the owner");
        let original = mask();
        let worker =
            TerminalGuard::with_continue_blocked(|| std::thread::Builder::new().spawn(mask))?;
        let inherited = worker.join().expect("the worker read its mask");
        assert_eq!(
            (inherited, mask()),
            (original | (1 << (libc::SIGCONT - 1)), original)
        );
        let failed =
            TerminalGuard::with_continue_blocked(|| Err::<(), _>(io::ErrorKind::Other.into()));
        assert_eq!((failed.is_err(), mask()), (true, original));
        Ok(())
    }

    #[test]
    fn a_failed_wakeup_makes_the_reader_observe_eof() -> io::Result<()> {
        let (mut reader, mut writer) = UnixStream::pair()?;
        writer.set_nonblocking(true)?;
        reader.set_nonblocking(true)?;
        loop {
            match writer.write(&[0]) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(_) => (),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
        super::wake(&writer);
        let mut bytes = [0; 4096];
        while reader.read(&mut bytes)? != 0 {}
        Ok(())
    }

    #[test]
    fn a_worker_can_prevent_entry_or_leave_exit_to_the_owner() {
        let entry = Entry::new();
        std::thread::scope(|scope| {
            scope.spawn(|| assert!(entry.request_exit(libc::SIGTERM)));
        });
        assert!(!entry.begin());

        let entry = Entry::new();
        assert!(entry.begin());
        std::thread::scope(|scope| {
            scope.spawn(|| assert!(!entry.request_exit(libc::SIGTERM)));
        });
        assert_eq!(entry.finish(), Err(libc::SIGTERM));
        assert!(!entry.begin());
    }

    #[test]
    fn an_interrupted_owner_can_exit_immediately() {
        let entry = Entry::new();
        assert!(entry.begin());
        assert!(entry.request_exit(libc::SIGTERM));
    }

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
