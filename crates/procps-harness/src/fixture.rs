// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, BufRead, BufReader, Read, Write},
    os::{fd::AsFd, unix::process::CommandExt},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, ExitCode, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    thread::{self, Thread},
    time::{Duration, Instant},
};

use nix::sys::signal::{SigSet, SigmaskHow};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    process::{Pid, Signal, WaitOptions},
};

use crate::{
    Credentials, Error, FixtureEnd, Scenario, scenario::FixtureSpec, signal, spawn::SpawnAlone,
    thread_states::ThreadStates,
};

/// The argument that makes a host binary run as a fixture process.
pub(crate) const FIXTURE_ARGUMENT: &str = "--procps-harness-fixture";

const PARENT: &str = "--parent";
const READY: &str = "ready\n";

/// The time that a fixture has to report that it is ready, and then the time
/// that its threads have to fall asleep. Each is as long as a run's default
/// timeout, so that a fixture on a heavily loaded machine has time to start.
const READY_LIMIT: Duration = Duration::from_secs(60);

/// The options that a fixture process receives after [`FIXTURE_ARGUMENT`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct FixtureOptions {
    /// The number of threads to start in addition to the main thread.
    threads: u8,
    /// The signals to catch.
    catch: Vec<Signal>,
}

impl FixtureOptions {
    const THREADS: &str = "--threads=";
    const CATCH: &str = "--catch=";

    /// The options for the process that `spec` describes. Parsing the scenario
    /// has already rejected the signals that cannot be caught.
    fn for_spec(spec: &FixtureSpec) -> Self {
        Self {
            threads: spec.threads,
            catch: spec
                .catch
                .iter()
                .filter_map(|name| signal::catchable(name))
                .collect(),
        }
    }

    /// The arguments that encode these options. Golden files record the
    /// fixtures' command lines. An option on every fixture would change each
    /// golden file that shows a fixture's command line, so a fixture receives
    /// only the options that differ from the default.
    fn arguments(&self) -> Vec<String> {
        let threads = (self.threads > 0).then(|| format!("{}{}", Self::THREADS, self.threads));
        let catch = self
            .catch
            .iter()
            .map(|signal| format!("{}{}", Self::CATCH, signal::name(signal.as_raw())));

        threads.into_iter().chain(catch).collect()
    }

    /// Reads the options from `arguments`, or returns `None` if one of them is
    /// not an option that [`FixtureOptions::arguments`] writes.
    fn parse(arguments: impl IntoIterator<Item = OsString>) -> Option<Self> {
        let mut options = Self::default();

        for argument in arguments {
            let argument = argument.into_string().ok()?;

            if let Some(count) = argument.strip_prefix(Self::THREADS) {
                options.threads = count.parse().ok()?;
                continue;
            }

            let name = argument.strip_prefix(Self::CATCH)?;
            options.catch.push(signal::catchable(name)?);
        }

        Some(options)
    }
}

/// Runs as a fixture process: catches the signals and starts the threads that
/// its options specify, waits until each thread has started, then reports that
/// it is ready and waits until its standard input closes. It then writes a
/// [`FixtureEnd`] to standard output: the signals that its handlers caught, or
/// `running`.
pub(crate) fn fixture_main() -> ExitCode {
    let mut arguments = std::env::args_os().skip(2).peekable();
    let result = if arguments.len() == 1 && arguments.peek().is_some_and(|arg| arg == PARENT) {
        run_parent()
    } else if let Some(options) = FixtureOptions::parse(arguments) {
        run_fixture(&options)
    } else {
        return ExitCode::FAILURE;
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

/// A tree's parent uses the usual readiness and shutdown protocol for each
/// child. It relays their pids before its own `ready` and their final states
/// after its own, both in scenario order. The leader keeps the input open
/// after the NUL-terminated scenario so the parent sleeps until shutdown.
fn run_parent() -> io::Result<()> {
    let mut request = Vec::new();
    io::stdin().lock().read_until(0, &mut request)?;
    let Some(text) = request.strip_suffix(&[0]) else {
        return Err(io::Error::other("incomplete fixture tree request"));
    };
    let scenario: Scenario = toml::from_slice(text).map_err(io::Error::other)?;
    let Some((parent, children)) = scenario.fixture_tree() else {
        return Err(io::Error::other("expected a fixture tree"));
    };
    let fixtures =
        Fixtures::start(children, &std::env::current_dir()?, None).map_err(io::Error::other)?;
    for (_, pid) in fixtures.pids() {
        writeln!(io::stdout(), "{pid}")?;
    }

    run_fixture(&FixtureOptions::for_spec(parent))?;

    let ends = fixtures.finish().map_err(io::Error::other)?;
    for child in children {
        writeln!(io::stdout(), "{}", ends[&child.name])?;
    }
    Ok(())
}

/// Runs as a fixture with `options`, as [`fixture_main`] describes.
fn run_fixture(options: &FixtureOptions) -> io::Result<()> {
    let caught = options
        .catch
        .iter()
        .map(|&signal| {
            let flag = Arc::new(AtomicBool::new(false));
            signal_hook::flag::register(signal.as_raw(), Arc::clone(&flag))?;
            Ok((signal, flag))
        })
        .collect::<io::Result<Vec<_>>>()?;

    // A signal sent to the process goes to a thread that does not block it,
    // and the handler runs on that thread. The other threads inherit this mask
    // and block every signal, so each handler runs on the main thread before
    // its read of standard input returns, and the flags are complete when the
    // main thread reads them.
    let unblocked = SigSet::all().thread_swap_mask(SigmaskHow::SIG_BLOCK)?;

    // Each thread reports that it has started just before it parks. A thread
    // that sleeps after `ready` is therefore parked, and not waiting briefly
    // during its start-up, for example for a lock.
    start_threads(options.threads, || {})?;
    unblocked.thread_set_mask()?;

    let mut stdout = io::stdout().lock();
    stdout.write_all(READY.as_bytes())?;
    stdout.flush()?;

    io::copy(&mut io::stdin().lock(), &mut io::sink())?;

    let caught: Vec<String> = caught
        .iter()
        .filter(|(_, flag)| flag.load(Ordering::Relaxed))
        .map(|(signal, _)| signal::name(signal.as_raw()))
        .collect();
    let end = if caught.is_empty() {
        FixtureEnd::Running
    } else {
        FixtureEnd::Caught(caught)
    };

    writeln!(stdout, "{end}")?;
    stdout.flush()
}

/// Starts `count` threads that park for ever, and returns once each of them
/// has called `before_report` and reported that it has started.
fn start_threads(count: u8, before_report: impl Fn() + Clone + Send + 'static) -> io::Result<()> {
    let starts = Starts::new();

    for _ in 0..count {
        let (starts, before_report) = (Arc::clone(&starts), before_report.clone());

        thread::Builder::new().spawn(move || {
            before_report();
            starts.report();

            loop {
                thread::park();
            }
        })?;
    }

    starts.wait_for(count);
    Ok(())
}

/// Counts the start-up reports of threads, and unparks the thread that waits
/// for them.
struct Starts {
    /// The number of threads that have reported.
    count: AtomicU8,
    /// The thread that waits for the reports.
    waiter: Thread,
}

impl Starts {
    /// Creates a counter of start-up reports for the current thread to wait
    /// for.
    fn new() -> Arc<Self> {
        Arc::new(Self {
            count: AtomicU8::new(0),
            waiter: thread::current(),
        })
    }

    /// Reports that the calling thread has started.
    fn report(&self) {
        self.count.fetch_add(1, Ordering::Release);
        self.waiter.unpark();
    }

    /// Waits until `count` threads have reported. Only the thread that called
    /// [`Starts::new`] may call this, because a report unparks that thread.
    fn wait_for(&self, count: u8) {
        while self.count.load(Ordering::Acquire) < count {
            thread::park();
        }
    }
}

/// What a fixture wrote before its readiness deadline.
#[derive(Debug, Eq, PartialEq)]
enum Reading {
    /// A line, or the text before the end of the output.
    Line(String),
    /// The text that had arrived when the deadline passed, without a newline.
    TimedOut(String),
}

/// Reads a line from `reader` until `deadline`. Once the deadline has passed,
/// the read returns what it has read, even if more output is available, so a
/// writer cannot make it run past the deadline.
fn read_line_by<R: Read + AsFd>(
    reader: &mut BufReader<R>,
    deadline: Instant,
) -> io::Result<Reading> {
    let mut line = Vec::new();

    loop {
        if reader.buffer().is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            let wait = Timespec::try_from(left).map_err(io::Error::other)?;
            let mut ready = [PollFd::new(reader.get_ref(), PollFlags::IN)];

            if poll(&mut ready, Some(&wait))? == 0 {
                return Ok(Reading::TimedOut(
                    String::from_utf8_lossy(&line).into_owned(),
                ));
            }
        }

        let available = reader.fill_buf()?;

        if available.is_empty() {
            return Ok(Reading::Line(String::from_utf8_lossy(&line).into_owned()));
        }

        if let Some(end) = available.iter().position(|&byte| byte == b'\n') {
            line.extend_from_slice(&available[..=end]);
            reader.consume(end + 1);
            return Ok(Reading::Line(String::from_utf8_lossy(&line).into_owned()));
        }

        let length = available.len();
        line.extend_from_slice(available);
        reader.consume(length);

        if Instant::now() >= deadline {
            return Ok(Reading::TimedOut(
                String::from_utf8_lossy(&line).into_owned(),
            ));
        }
    }
}

/// What a fixture was doing when the runner stopped waiting for it, as
/// `waitpid` reports it.
#[derive(Clone, Debug, Eq, PartialEq, derive_more::Display)]
pub enum FixtureState {
    /// The fixture was still running.
    #[display("was still running")]
    Running,
    /// A signal, such as `SIGSTOP`, had stopped the fixture.
    #[display("was stopped by {_0}")]
    Stopped(String),
    /// A signal, such as `SIGKILL`, had terminated the fixture.
    #[display("was killed by {_0}")]
    Killed(String),
    /// The fixture had exited with this status.
    #[display("had exited with status {_0}")]
    Exited(i32),
}

/// Running fixture processes. Dropping this kills the ones that are still
/// running.
pub(crate) struct Fixtures(Vec<Fixture>);

struct Fixture {
    name: String,
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: Option<BufReader<ChildStdout>>,
    reaped: bool,
    children: Vec<(String, u32)>,
}

impl Fixtures {
    /// Only the session needs a tree. The runner keeps direct ownership of
    /// every decoy, including those with the children's names.
    pub(crate) fn in_session(scenario: &Scenario, directory: &Path) -> Result<Self, Error> {
        if let Some((parent, _)) = scenario.fixture_tree() {
            return Ok(Self(vec![Fixture::start(
                parent,
                directory,
                None,
                Some(scenario),
            )?]));
        }
        Self::start(&scenario.fixtures, directory, None)
    }

    /// Starts one process for each spec, from the program `<directory>/<comm>`.
    /// The system reports the program's file name as the process name.
    pub(crate) fn start(
        specs: &[FixtureSpec],
        directory: &Path,
        credentials: Option<Credentials>,
    ) -> Result<Self, Error> {
        let mut fixtures = Self(Vec::with_capacity(specs.len()));

        for spec in specs {
            fixtures
                .0
                .push(Fixture::start(spec, directory, credentials, None)?);
        }

        Ok(fixtures)
    }

    /// Each fixture's name and pid, in the order that they started.
    pub(crate) fn pids(&self) -> impl Iterator<Item = (String, u32)> {
        self.0.iter().flat_map(|fixture| {
            std::iter::once((fixture.name.clone(), fixture.child.id()))
                .chain(fixture.children.iter().cloned())
        })
    }

    /// Closes each fixture's standard input and reports what had happened to
    /// it. A running fixture exits when its input closes. A fixture that a
    /// signal had already terminated or stopped reports that signal.
    pub(crate) fn finish(mut self) -> Result<BTreeMap<String, FixtureEnd>, Error> {
        let mut ends = BTreeMap::new();
        for fixture in &mut self.0 {
            let end = fixture.finish(&mut ends)?;
            ends.insert(fixture.name.clone(), end);
        }
        Ok(ends)
    }
}

/// Starts `program` as a fixture called `name`, with standard input read from
/// `/dev/null`, waits until it reports that it is ready, and then kills it.
#[cfg(target_os = "macos")]
pub(crate) fn run_until_ready(program: &Path, name: &str) -> Result<(), Error> {
    let name = name.to_owned();
    let mut child = Command::new(program)
        .arg(FIXTURE_ARGUMENT)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn_alone()
        .map_err(|source| Error::Fixture {
            name: name.clone(),
            source,
        })?;
    let stdout = child.stdout.take().map(BufReader::new);
    let mut fixture = Fixture {
        name,
        child,
        stdin: None,
        stdout,
        reaped: false,
        children: Vec::new(),
    };

    fixture.wait_for_report(READY_LIMIT)
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.kill();
    }
}

impl Fixture {
    fn start(
        spec: &FixtureSpec,
        directory: &Path,
        credentials: Option<Credentials>,
        tree: Option<&Scenario>,
    ) -> Result<Self, Error> {
        let failure = |source| Error::Fixture {
            name: spec.name.clone(),
            source,
        };
        let mut command = Command::new(directory.join(&spec.comm));
        command.arg0(&spec.comm).arg(FIXTURE_ARGUMENT);
        if tree.is_some() {
            command.arg(PARENT);
        } else {
            command.args(FixtureOptions::for_spec(spec).arguments());
        }
        command
            .env_clear()
            .envs(&spec.environment)
            .current_dir(directory)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        if let Some(credentials) = credentials {
            credentials.apply(&mut command);
        }

        let mut child = command.spawn_alone().map_err(failure)?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().map(BufReader::new);
        let mut fixture = Self {
            name: spec.name.clone(),
            child,
            stdin,
            stdout,
            reaped: false,
            children: Vec::new(),
        };

        if let Some(tree) = tree {
            let input = fixture
                .stdin
                .as_mut()
                .ok_or_else(|| failure(io::Error::other("no fixture input")))?;
            write!(input, "{}\0", toml::to_string(tree)?).map_err(failure)?;
            for child in tree.fixtures.iter().skip(1) {
                let line = fixture.report_line(READY_LIMIT)?;
                let pid = line.trim_end().parse().map_err(|_| {
                    failure(io::Error::other(format!(
                        "expected child pid, got {line:?}"
                    )))
                })?;
                fixture.children.push((child.name.clone(), pid));
            }
        }
        fixture.wait_until_ready(READY_LIMIT)?;

        Ok(fixture)
    }

    /// Waits at most `limit` for the fixture to report that it is ready, and
    /// then at most `limit` until all of its threads sleep. A fixture that is
    /// not ready by then is killed.
    fn wait_until_ready(&mut self, limit: Duration) -> Result<(), Error> {
        self.wait_for_report(limit)?;

        let pid = Pid::from_child(&self.child);
        self.wait_until_asleep(limit, || ThreadStates::of(pid))
    }

    /// Waits at most `limit` for the fixture to report that it is ready. A
    /// fixture that has not reported it by then is killed.
    fn wait_for_report(&mut self, limit: Duration) -> Result<(), Error> {
        let line = self.report_line(limit)?;
        if line != READY {
            // The fixture closes its standard output only when it exits.
            drop(self.stdin.take());
            let status = self.child.wait().map_err(|source| Error::Fixture {
                name: self.name.clone(),
                source,
            })?;
            self.reaped = true;

            return Err(Error::FixtureNotReady {
                name: self.name.clone(),
                output: line,
                status,
            });
        }

        Ok(())
    }

    fn report_line(&mut self, limit: Duration) -> Result<String, Error> {
        let name = self.name.clone();
        let failure = |source| Error::Fixture {
            name: name.clone(),
            source,
        };
        let deadline = Instant::now() + limit;
        let reading = self
            .stdout
            .as_mut()
            .map(|stdout| read_line_by(stdout, deadline))
            .transpose()
            .map_err(failure)?
            .unwrap_or(Reading::Line(String::new()));

        match reading {
            Reading::Line(line) => Ok(line),
            Reading::TimedOut(output) => {
                let state = self.state()?;
                self.kill();

                Err(Error::FixtureNotReadyInTime {
                    name: self.name.clone(),
                    after: limit,
                    state,
                    output,
                })
            }
        }
    }

    /// Waits at most `limit` until `read` reports that every thread of the
    /// fixture sleeps or that the fixture has ended. [`Fixture::finish`] later
    /// reports how an ended fixture ended. If a thread is still awake when the
    /// limit passes, the fixture is killed.
    ///
    /// The main thread writes `ready` and then blocks in its read of standard
    /// input, so receiving `ready` does not show that the threads are asleep.
    /// The loop therefore reads the states again, after it yields the
    /// processor, until every thread sleeps. Linux can report another thread's
    /// context switches through `perf_event_open`, but a switch can be a brief
    /// wait, so the harness would still have to read the state afterwards.
    /// macOS has no unprivileged interface that reports them.
    fn wait_until_asleep(
        &mut self,
        limit: Duration,
        mut read: impl FnMut() -> io::Result<ThreadStates>,
    ) -> Result<(), Error> {
        let deadline = Instant::now() + limit;

        loop {
            let states = match read() {
                Ok(ThreadStates::Asleep | ThreadStates::Ended) => return Ok(()),
                Ok(ThreadStates::Awake(states)) => states,
                Err(source) => {
                    return Err(Error::Fixture {
                        name: self.name.clone(),
                        source,
                    });
                }
            };

            if Instant::now() >= deadline {
                self.kill();

                return Err(Error::FixtureAwake {
                    name: self.name.clone(),
                    after: limit,
                    states,
                });
            }

            thread::yield_now();
        }
    }

    fn finish(&mut self, ends: &mut BTreeMap<String, FixtureEnd>) -> Result<FixtureEnd, Error> {
        let failure = |source: rustix::io::Errno| Error::Fixture {
            name: self.name.clone(),
            source: source.into(),
        };
        let pid = Pid::from_child(&self.child);

        drop(self.stdin.take());

        // `Child::wait` blocks while the fixture is stopped. `waitpid` with
        // `WUNTRACED` returns and reports the stop.
        let Some((_, status)) =
            rustix::process::waitpid(Some(pid), WaitOptions::UNTRACED).map_err(failure)?
        else {
            return Err(failure(rustix::io::Errno::CHILD));
        };
        self.reaped = !status.stopped();

        // A stopped or killed parent cannot report its children's states.
        if self.children.is_empty() {
            if let Some(signal) = status.stopping_signal() {
                self.kill();
                return Ok(FixtureEnd::Stopped(signal::name(signal)));
            }

            if let Some(signal) = status.terminating_signal() {
                return Ok(FixtureEnd::Killed(signal::name(signal)));
            }
        }

        if status.exit_status() == Some(0) {
            return self.read_end(ends);
        }

        Err(Error::FixtureExited {
            name: self.name.clone(),
            status: status.as_raw(),
        })
    }

    /// Reads what the fixture wrote when its standard input closed: `running`,
    /// or the signals that its handlers caught, followed by any child reports.
    fn read_end(&mut self, ends: &mut BTreeMap<String, FixtureEnd>) -> Result<FixtureEnd, Error> {
        let mut text = String::new();

        if let Some(stdout) = &mut self.stdout {
            stdout
                .read_to_string(&mut text)
                .map_err(|source| Error::Fixture {
                    name: self.name.clone(),
                    source,
                })?;
        }

        let mut lines = text.split_terminator('\n');
        let own = lines.next().unwrap_or_default().parse()?;
        for (name, _) in &self.children {
            let end = lines.next().unwrap_or_default().parse()?;
            ends.insert(name.clone(), end);
        }
        if lines.next().is_some() {
            return Err(Error::UnknownFixtureEnd(text));
        }
        match own {
            end @ (FixtureEnd::Running | FixtureEnd::Caught(_)) => Ok(end),
            FixtureEnd::Killed(_) | FixtureEnd::Stopped(_) => Err(Error::UnknownFixtureEnd(text)),
        }
    }

    /// What the fixture is doing now. A fixture that has ended is reaped.
    fn state(&mut self) -> Result<FixtureState, Error> {
        let pid = Pid::from_child(&self.child);
        let status =
            rustix::process::waitpid(Some(pid), WaitOptions::UNTRACED | WaitOptions::NOHANG)
                .map_err(|source| Error::Fixture {
                    name: self.name.clone(),
                    source: source.into(),
                })?;
        let Some((_, status)) = status else {
            return Ok(FixtureState::Running);
        };

        if let Some(signal) = status.stopping_signal() {
            return Ok(FixtureState::Stopped(signal::name(signal)));
        }

        self.reaped = true;

        if let Some(signal) = status.terminating_signal() {
            return Ok(FixtureState::Killed(signal::name(signal)));
        }

        Ok(FixtureState::Exited(status.exit_status().unwrap_or(-1)))
    }

    /// Kills and reaps the fixture if it has not been reaped.
    fn kill(&mut self) {
        if self.reaped {
            return;
        }

        drop(self.stdin.take());

        let pid = Pid::from_child(&self.child);
        let _ = rustix::process::kill_process(pid, Signal::KILL);
        let _ = rustix::process::waitpid(Some(pid), WaitOptions::empty());

        self.reaped = true;
    }
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::OsString,
        io::{self, BufReader, Write},
        os::unix::process::CommandExt,
        process::{Command, Stdio},
        sync::{Arc, Mutex, PoisonError, mpsc},
        thread,
        time::{Duration, Instant},
    };

    use assert_matches::assert_matches;
    use pretty_assertions::assert_eq;
    use rstest::rstest;
    use rustix::{
        event::{PollFd, PollFlags, Timespec, poll},
        process::{Pid, Signal, WaitId, WaitIdOptions},
    };

    use super::{
        Fixture, FixtureOptions, FixtureState, Reading, Starts, read_line_by, run_fixture,
        start_threads,
    };
    use crate::{
        Error,
        spawn::{self, SpawnAlone},
        thread_states::ThreadStates,
    };

    #[rstest]
    #[case::default(FixtureOptions::default(), &[])]
    #[case::threads(FixtureOptions { threads: 2, catch: vec![] }, &["--threads=2"])]
    #[case::catch(
        FixtureOptions { threads: 0, catch: vec![Signal::HUP, Signal::USR1] },
        &["--catch=SIGHUP", "--catch=SIGUSR1"],
    )]
    fn the_options_round_trip_through_their_arguments(
        #[case] options: FixtureOptions,
        #[case] expected: &[&str],
    ) {
        let arguments = options.arguments();

        assert_eq!(
            (
                arguments.clone(),
                FixtureOptions::parse(arguments.into_iter().map(OsString::from))
            ),
            (
                expected
                    .iter()
                    .map(|&argument| argument.to_owned())
                    .collect(),
                Some(options)
            )
        );
    }

    #[rstest]
    #[case::unknown("--other")]
    #[case::count("--threads=many")]
    #[case::uncatchable("--catch=SIGKILL")]
    fn an_invalid_argument_is_rejected(#[case] argument: &str) {
        assert_eq!(FixtureOptions::parse([OsString::from(argument)]), None);
    }

    // A deadline that has passed returns what has arrived. A later deadline is
    // never reached, because each case ends before it.
    #[rstest]
    #[case::line(b"ready\n", true, false, Reading::Line("ready\n".to_owned()))]
    #[case::line_after_the_deadline(b"ready\n", true, true, Reading::Line("ready\n".to_owned()))]
    #[case::closed(b"", false, false, Reading::Line(String::new()))]
    #[case::partial_then_closed(b"rea", false, false, Reading::Line("rea".to_owned()))]
    #[case::silent(b"", true, true, Reading::TimedOut(String::new()))]
    #[case::partial(b"rea", true, true, Reading::TimedOut("rea".to_owned()))]
    #[case::more_output_after_the_deadline(
        &[b'x'; 64],
        true,
        true,
        Reading::TimedOut("x".repeat(16))
    )]
    fn a_line_is_read_only_if_it_ends_in_time(
        #[case] written: &[u8],
        #[case] stays_open: bool,
        #[case] deadline_passed: bool,
        #[case] expected: Reading,
    ) -> io::Result<()> {
        let (reader, mut writer) = io::pipe()?;
        writer.write_all(written)?;
        let open = stays_open.then_some(writer);
        let deadline = if deadline_passed {
            Instant::now()
        } else {
            Instant::now() + Duration::from_secs(60)
        };

        assert_eq!(
            read_line_by(&mut BufReader::with_capacity(16, reader), deadline)?,
            expected
        );

        drop(open);
        Ok(())
    }

    /// The variable that makes [`waits_for_its_input`], [`runs_as_a_fixture`],
    /// [`runs_as_a_busy_fixture`] and [`stops_a_waiting_fixture`] run as
    /// children.
    const CHILD: &str = "PROCPS_HARNESS_TEST_CHILD";

    /// How long a test waits for output from a child test, counted from the
    /// child's start. Every wait for output from one child ends by the same
    /// deadline. libtest in the child writes a line of its own once the child's
    /// test has run for a minute. A fixture that writes a line other than
    /// `ready` is taken to be exiting, and the test then waits for it to exit.
    /// A child that is stuck never exits, so with a limit of a minute or more,
    /// its test would hang instead of failing.
    const CHILD_LIMIT: Duration = Duration::from_secs(30);

    /// The line that [`waits_for_its_input`] writes to standard error and then
    /// to standard output once it waits.
    const WAITING: &str = "waiting\n";

    /// The line that [`stops_a_waiting_fixture`] writes before the pid of the
    /// fixture that it has stopped.
    const STOPPED: &str = "stopped\n";

    /// The line that [`runs_as_a_fixture`] and [`runs_as_a_busy_fixture`] write
    /// before they start the fixture.
    const STARTING: &str = "starting\n";

    /// Whether this test runs as a child of another test. On Linux, a child
    /// also asks for `SIGKILL` when the thread that started it exits, for the
    /// reason that [`child_fixture`] gives.
    fn runs_as_child() -> bool {
        let child = std::env::var_os(CHILD).is_some();

        #[cfg(target_os = "linux")]
        if child {
            rustix::process::set_parent_process_death_signal(Some(Signal::KILL))
                .expect("Linux accepts SIGKILL as the parent-death signal");
        }

        child
    }

    /// Runs as a child of the tests below. It writes [`WAITING`], then waits
    /// until its standard input closes.
    #[test]
    #[ignore = "the tests below run it as a child"]
    fn waits_for_its_input() -> io::Result<()> {
        if !runs_as_child() {
            return Ok(());
        }

        // A test can stop this process as soon as it reads the line from
        // standard output, so the line goes to standard error first.
        io::stderr().write_all(WAITING.as_bytes())?;

        let mut stdout = io::stdout().lock();
        stdout.write_all(WAITING.as_bytes())?;
        stdout.flush()?;

        io::copy(&mut io::stdin().lock(), &mut io::sink())?;
        Ok(())
    }

    /// Runs as a child of the tests below: a fixture with two extra threads.
    #[test]
    #[ignore = "the tests below run it as a child"]
    fn runs_as_a_fixture() -> io::Result<()> {
        if !runs_as_child() {
            return Ok(());
        }

        let mut stdout = io::stdout().lock();
        stdout.write_all(STARTING.as_bytes())?;
        stdout.flush()?;
        drop(stdout);

        run_fixture(&FixtureOptions {
            threads: 2,
            catch: vec![],
        })
    }

    /// Runs as a child of the tests below: a fixture with one more thread,
    /// which keeps running.
    #[test]
    #[ignore = "the tests below run it as a child"]
    fn runs_as_a_busy_fixture() -> io::Result<()> {
        if !runs_as_child() {
            return Ok(());
        }

        let starts = Starts::new();
        let running = Arc::clone(&starts);
        thread::spawn(move || {
            running.report();

            loop {
                std::hint::spin_loop();
            }
        });
        starts.wait_for(1);

        let mut stdout = io::stdout().lock();
        stdout.write_all(STARTING.as_bytes())?;
        stdout.flush()?;
        drop(stdout);

        run_fixture(&FixtureOptions::default())
    }

    /// Why a test could not start a child test as a fixture.
    #[derive(Debug, thiserror::Error)]
    enum ChildError {
        #[error("cannot start the child or read its output")]
        Io(#[from] io::Error),
        #[error("the child exited before it wrote {0:?}; its output was {1:?}")]
        Exited(&'static str, String),
        #[error("the child did not write {0:?} by its deadline; its output was {1:?}")]
        TimedOut(&'static str, String),
    }

    /// A fixture that runs the ignored test `test` as a child, once the child
    /// has written the line `marker`, which it must do by `deadline`. libtest
    /// writes its own lines first. The child's standard error is `/dev/null`.
    ///
    /// The child has a process group of its own. A stopped child never sees its
    /// standard input close, so it needs another way to end if the test process
    /// dies while a test has it stopped. On macOS, launchd adopts the child.
    /// launchd is outside the test's session, so the child's group becomes
    /// orphaned, and because the group has a stopped member, the kernel sends
    /// it `SIGHUP` and `SIGCONT`, which end the child. On Linux, the process
    /// that adopts the child can be in the test's session, such as a
    /// container's init or a subreaper, and the group then does not become
    /// orphaned. Each child test therefore asks Linux for `SIGKILL` when the
    /// thread that started it exits, which happens at the latest when the test
    /// process dies.
    fn child_fixture(
        test: &str,
        marker: &'static str,
        deadline: Instant,
    ) -> Result<Fixture, ChildError> {
        child_fixture_with(test, marker, Stdio::null(), deadline)
    }

    /// Like [`child_fixture`], but the child's standard error is `stderr`.
    fn child_fixture_with(
        test: &str,
        marker: &'static str,
        stderr: Stdio,
        deadline: Instant,
    ) -> Result<Fixture, ChildError> {
        let mut child = Command::new(std::env::current_exe()?)
            .args(["--ignored", "--exact", "--quiet", test])
            .env(CHILD, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .process_group(0)
            .spawn_alone()?;
        let mut fixture = Fixture {
            name: "a1".to_owned(),
            stdin: child.stdin.take(),
            stdout: child.stdout.take().map(BufReader::new),
            child,
            reaped: false,
            children: Vec::new(),
        };
        let mut output = String::new();

        while let Some(stdout) = fixture.stdout.as_mut() {
            match read_line_by(stdout, deadline)? {
                Reading::Line(line) if line == marker => return Ok(fixture),
                Reading::Line(line) if line.is_empty() => {
                    return Err(ChildError::Exited(marker, output));
                }
                Reading::Line(line) => output.push_str(&line),
                Reading::TimedOut(line) => {
                    output.push_str(&line);
                    return Err(ChildError::TimedOut(marker, output));
                }
            }
        }

        Err(ChildError::Exited(marker, output))
    }

    /// Runs as a child of the tests below. It starts [`waits_for_its_input`] as
    /// a fixture with this process's standard error, stops it, writes
    /// [`STOPPED`] and the fixture's pid, then waits until its standard input
    /// closes.
    #[test]
    #[ignore = "the tests below run it as a child"]
    fn stops_a_waiting_fixture() -> Result<(), Box<dyn std::error::Error>> {
        if !runs_as_child() {
            return Ok(());
        }

        let fixture = child_fixture_with(
            "fixture::tests::waits_for_its_input",
            WAITING,
            Stdio::inherit(),
            Instant::now() + CHILD_LIMIT,
        )?;
        let pid = Pid::from_child(&fixture.child);
        rustix::process::kill_process(pid, Signal::STOP)?;
        wait_for_change(&fixture, WaitIdOptions::STOPPED | WaitIdOptions::EXITED)?;

        let mut stdout = io::stdout().lock();
        writeln!(stdout, "{STOPPED}{}", pid.as_raw_nonzero())?;
        stdout.flush()?;
        drop(stdout);

        io::copy(&mut io::stdin().lock(), &mut io::sink())?;
        Ok(())
    }

    /// A fixture that runs [`waits_for_its_input`], once the child has reported
    /// that it waits.
    fn waiting_fixture() -> Result<Fixture, ChildError> {
        child_fixture(
            "fixture::tests::waits_for_its_input",
            WAITING,
            Instant::now() + CHILD_LIMIT,
        )
    }

    /// Waits until the fixture's process has ended or stopped, without reaping
    /// it.
    fn wait_for_change(fixture: &Fixture, change: WaitIdOptions) -> io::Result<()> {
        let pid = Pid::from_child(&fixture.child);
        rustix::process::waitid(WaitId::Pid(pid), change | WaitIdOptions::NOWAIT)?;

        Ok(())
    }

    // Each wait also returns when the child exits, so a child that exits too
    // early fails the test and does not hang it.
    #[test]
    fn a_fixture_s_state_is_what_waitpid_reports() -> Result<(), Box<dyn std::error::Error>> {
        let mut running = waiting_fixture()?;
        let mut killed = waiting_fixture()?;
        let mut exited = waiting_fixture()?;
        let mut states = Vec::new();

        states.push((running.state()?, running.reaped));
        rustix::process::kill_process(Pid::from_child(&running.child), Signal::STOP)?;
        wait_for_change(&running, WaitIdOptions::STOPPED | WaitIdOptions::EXITED)?;
        states.push((running.state()?, running.reaped));

        rustix::process::kill_process(Pid::from_child(&killed.child), Signal::TERM)?;
        wait_for_change(&killed, WaitIdOptions::EXITED)?;
        states.push((killed.state()?, killed.reaped));

        drop(exited.stdin.take());
        wait_for_change(&exited, WaitIdOptions::EXITED)?;
        states.push((exited.state()?, exited.reaped));

        for fixture in [&mut running, &mut killed, &mut exited] {
            fixture.kill();
        }

        assert_eq!(
            states,
            [
                (FixtureState::Running, false),
                (FixtureState::Stopped("SIGSTOP".to_owned()), false),
                (FixtureState::Killed("SIGTERM".to_owned()), true),
                (FixtureState::Exited(0), true),
            ]
        );

        Ok(())
    }

    // The test kills the child that stopped a fixture, so the child cannot kill
    // the fixture. The fixture's standard error is the write end of `reader`,
    // so the fixture's line arrives there, and the next read ends at end of
    // file once the fixture has ended.
    #[test]
    fn a_stopped_fixture_ends_with_the_test_that_started_it()
    -> Result<(), Box<dyn std::error::Error>> {
        let (reader, writer) = {
            let _spawning = spawn::lock();
            io::pipe()?
        };
        let deadline = Instant::now() + CHILD_LIMIT;
        let mut parent = child_fixture_with(
            "fixture::tests::stops_a_waiting_fixture",
            STOPPED,
            Stdio::from(writer),
            deadline,
        )?;
        let pid = match parent.stdout.as_mut() {
            Some(stdout) => read_line_by(stdout, deadline)?,
            None => Reading::Line(String::new()),
        };
        // `kill` closes the child's standard input first, which would let the
        // child kill the fixture itself.
        rustix::process::kill_process(Pid::from_child(&parent.child), Signal::KILL)?;
        parent.kill();

        let mut errors = BufReader::new(reader);
        let deadline = Instant::now() + CHILD_LIMIT;
        let written = read_line_by(&mut errors, deadline)?;
        let end = read_line_by(&mut errors, deadline)?;

        if end != Reading::Line(String::new())
            && let Reading::Line(pid) = &pid
            && let Some(stopped) = pid.trim().parse().ok().and_then(Pid::from_raw)
        {
            let _ = rustix::process::kill_process(stopped, Signal::KILL);
        }

        assert_eq!(
            (written, end),
            (
                Reading::Line(WAITING.to_owned()),
                Reading::Line(String::new())
            )
        );

        Ok(())
    }

    #[test]
    fn a_fixture_that_is_not_ready_in_time_is_killed() -> Result<(), Box<dyn std::error::Error>> {
        let mut fixture = waiting_fixture()?;

        let result = fixture.wait_until_ready(Duration::ZERO);

        assert_matches!(
            (result, fixture.reaped),
            (
                Err(Error::FixtureNotReadyInTime { name, after, state, output }),
                true
            ) if name == "a1"
                && after == Duration::ZERO
                && state == FixtureState::Running
                && output.is_empty()
        );

        Ok(())
    }

    #[test]
    fn a_fixture_is_ready_once_each_of_its_threads_sleeps() -> Result<(), Box<dyn std::error::Error>>
    {
        let deadline = Instant::now() + CHILD_LIMIT;
        let mut fixture = child_fixture("fixture::tests::runs_as_a_fixture", STARTING, deadline)?;

        fixture.wait_until_ready(deadline.saturating_duration_since(Instant::now()))?;

        assert_eq!(
            ThreadStates::of(Pid::from_child(&fixture.child))?,
            ThreadStates::Asleep
        );

        Ok(())
    }

    // The libtest child has its main thread, the fixture's main thread and the
    // running thread.
    #[test]
    fn a_fixture_with_a_running_thread_is_not_ready() -> Result<(), Box<dyn std::error::Error>> {
        let deadline = Instant::now() + CHILD_LIMIT;
        let mut fixture =
            child_fixture("fixture::tests::runs_as_a_busy_fixture", STARTING, deadline)?;
        let limit = Duration::from_millis(100);
        wait_for_output(&mut fixture, deadline)?;

        let result = fixture.wait_until_ready(limit);

        assert_matches!(
            (result, fixture.reaped),
            (Err(Error::FixtureAwake { name, after, states }), true)
                if name == "a1" && after == limit && sorted(&states) == "RSS"
        );

        Ok(())
    }

    /// Waits until `deadline` for the fixture to write output that the test
    /// has not read, and leaves that output unread. A short limit in a test
    /// then applies only to the wait for the fixture's threads. A fixture that
    /// writes nothing by `deadline` is an error.
    fn wait_for_output(fixture: &mut Fixture, deadline: Instant) -> io::Result<()> {
        let Some(stdout) = fixture.stdout.as_mut() else {
            return Ok(());
        };

        if !stdout.buffer().is_empty() {
            return Ok(());
        }

        let mut ready = [PollFd::new(stdout.get_ref(), PollFlags::IN)];
        let limit = Timespec::try_from(deadline.saturating_duration_since(Instant::now()))
            .map_err(io::Error::other)?;

        if poll(&mut ready, Some(&limit))? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the fixture wrote nothing by its deadline",
            ));
        }

        Ok(())
    }

    /// The letters of `states`, sorted.
    fn sorted(states: &str) -> String {
        let mut letters: Vec<char> = states.chars().collect();
        letters.sort_unstable();
        letters.into_iter().collect()
    }

    // The threads report only once the test releases them. The thread that
    // calls `start_threads` unparks itself first, so its first `park` returns
    // before any report arrives, and `Starts::wait_for` has to check the count
    // again.
    #[test]
    fn the_threads_start_before_the_fixture_reports() -> Result<(), Box<dyn std::error::Error>> {
        let (release, gate) = mpsc::channel::<()>();
        let gate = Arc::new(Mutex::new(gate));
        let (done, returned) = mpsc::channel();

        thread::spawn(move || {
            thread::current().unpark();
            let result = start_threads(2, move || {
                let _ = gate.lock().unwrap_or_else(PoisonError::into_inner).recv();
            });
            let _ = done.send(result.map_err(|error| error.to_string()));
        });

        let before = returned.recv_timeout(Duration::from_millis(100));
        release.send(())?;
        release.send(())?;
        let after = returned.recv_timeout(Duration::from_secs(60));

        assert_eq!(
            (before, after),
            (Err(mpsc::RecvTimeoutError::Timeout), Ok(Ok(())))
        );

        Ok(())
    }

    /// A reader that returns each of `readings` in turn, then fails.
    fn reading(mut readings: Vec<ThreadStates>) -> impl FnMut() -> io::Result<ThreadStates> {
        readings.reverse();

        move || {
            readings
                .pop()
                .ok_or_else(|| io::Error::other("no more readings"))
        }
    }

    #[test]
    fn the_states_are_read_again_until_every_thread_sleeps()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut fixture = waiting_fixture()?;
        let mut read = reading(vec![
            ThreadStates::Awake("RR".to_owned()),
            ThreadStates::Awake("SR".to_owned()),
            ThreadStates::Asleep,
        ]);

        let result = fixture.wait_until_asleep(Duration::from_secs(60), &mut read);

        assert_matches!(
            (result, read().map_err(|error| error.to_string())),
            (Ok(()), Err(message)) if message == "no more readings"
        );

        Ok(())
    }

    #[test]
    fn a_fixture_whose_threads_stay_awake_is_killed() -> Result<(), Box<dyn std::error::Error>> {
        let mut fixture = waiting_fixture()?;

        let result = fixture.wait_until_asleep(
            Duration::ZERO,
            reading(vec![ThreadStates::Awake("SR".to_owned())]),
        );

        assert_matches!(
            (result, fixture.reaped),
            (Err(Error::FixtureAwake { name, after, states }), true)
                if name == "a1" && after == Duration::ZERO && states == "SR"
        );

        Ok(())
    }

    // The fixture stays a zombie until it is reaped, so the kernel reports
    // that it has ended at each read.
    #[test]
    fn a_fixture_that_has_ended_is_not_waited_for() -> Result<(), Box<dyn std::error::Error>> {
        let mut fixture = waiting_fixture()?;
        let pid = Pid::from_child(&fixture.child);
        drop(fixture.stdin.take());
        wait_for_change(&fixture, WaitIdOptions::EXITED)?;

        let states = ThreadStates::of(pid)?;
        let result = fixture.wait_until_asleep(Duration::from_secs(60), || ThreadStates::of(pid));

        assert_matches!((states, result), (ThreadStates::Ended, Ok(())));

        Ok(())
    }
}
