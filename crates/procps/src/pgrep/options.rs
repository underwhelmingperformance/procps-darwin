// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2009-2026 Craig Small <csmall@dropbear.xyz>
// SPDX-FileCopyrightText: 2013-2023 Jim Warner <james.warner@comcast.net>
// SPDX-FileCopyrightText: 2011-2012 Sami Kerola <kerolasa@iki.fi>
// SPDX-FileCopyrightText: 2012 Roberto Polli <rpolli@babel.it>
// SPDX-FileCopyrightText: 2002-2007 Albert Cahalan
// SPDX-FileCopyrightText: 2000 Kjetil Torgrim Homme <kjetilho@ifi.uio.no>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.7 src/pgrep.c.

use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

use clap::{Arg, ArgAction, ArgMatches, value_parser};
use darwin_proc::{CaseFolding, Gid, Locale, Pid, Regex, Uid};

use crate::{
    c_number::atoi,
    pgrep::{
        Mode, PgrepError,
        error::LinuxOption,
        getopt::{self, Stop},
        pidfile,
        table::{FlagId, OPTIONS, OptionId, Takes, ValueId},
    },
    signal::{self, ActionSignal, Form, Lookup},
};

/// The namespaces that procps-ng's `--nslist` accepts.
const NAMESPACES: [&str; 8] = ["cgroup", "ipc", "mnt", "net", "pid", "time", "user", "uts"];

/// What the command line asks the tool to do.
#[derive(Debug)]
pub enum Command {
    /// Print the usage text on standard output and exit with status 0.
    Help(Mode),
    /// Print the version and exit with status 0.
    Version,
    /// Select processes as the [`Options`] describe.
    Run(Box<Options>),
}

/// Which of the selected processes the tool keeps.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Pick {
    /// Every process that matches.
    #[default]
    All,
    /// The complement of the conjunction (`-v`).
    Inverse,
    /// Only the process that started most recently (`-n`).
    Newest,
    /// Only the process that started least recently (`-o`).
    Oldest,
}

/// Which tasks the tool selects and lists.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Tasks {
    /// Processes.
    #[default]
    Processes,
    /// Each thread of each process (`-w`).
    Threads,
}

/// How the pattern is matched.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Matching {
    /// `-f`: match the full command line.
    pub(crate) full: bool,
    /// `-i`: match without regard to case.
    pub(crate) ignore_case: bool,
    /// `-x`: match the whole name or command line.
    pub(crate) exact: bool,
}

/// An accepted number outside the Darwin type's range is still a filter,
/// but cannot match any record. In particular it must not wrap to a valid ID.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Id<T> {
    Value(T),
    OutOfRange(i64),
}

impl<T> Id<T> {
    fn checked<U: TryFrom<i64>>(number: i64, convert: impl FnOnce(U) -> T) -> Self {
        U::try_from(number).map_or(Self::OutOfRange(number), |id| Self::Value(convert(id)))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ProcessGroup(pub(super) Pid);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Session(pub(super) Pid);

/// The criteria other than the pattern. Each list keeps the values in the
/// order of the command line, and a later occurrence of an option replaces the
/// list of an earlier one, as in procps-ng.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Filters {
    /// `-G`: real group IDs.
    pub(super) real_groups: Option<Vec<Id<Gid>>>,
    /// `-p`, or the pid from the pid file of `-F`: process IDs.
    pub(super) pids: Option<Vec<Id<Pid>>>,
    /// `-P`: parent process IDs.
    pub(super) parents: Option<Vec<Id<Pid>>>,
    /// `-U`: real user IDs.
    pub(super) real_users: Option<Vec<Id<Uid>>>,
    /// `-u`: effective user IDs.
    pub(super) effective_users: Option<Vec<Id<Uid>>>,
    /// `-g`: process group IDs, with 0 replaced by the tool's own process
    /// group.
    pub(super) process_groups: Option<Vec<Id<ProcessGroup>>>,
    /// `-s`: session IDs, with 0 replaced by the tool's own session.
    pub(super) sessions: Option<Vec<Id<Session>>>,
    /// `-t`: terminal names.
    pub(crate) terminals: Option<Vec<OsString>>,
    /// `--env`: `NAME` or `NAME=value` entries.
    pub(crate) environment: Option<Vec<OsString>>,
    /// `-r`: the process states to select.
    pub(crate) states: Option<OsString>,
    /// `-O`: inclusive age in whole seconds, including an explicit zero.
    pub(super) older: Option<u32>,
    /// `-A`: leave out the tool's ancestors.
    pub(crate) ignore_ancestors: bool,
}

impl Filters {
    fn has_criterion(&self) -> bool {
        self.real_groups.is_some()
            || self.pids.is_some()
            || self.parents.is_some()
            || self.real_users.is_some()
            || self.effective_users.is_some()
            || self.process_groups.is_some()
            || self.sessions.is_some()
            || self.terminals.is_some()
            || self.environment.is_some()
            || self.states.is_some()
            || self.older.is_some()
    }
}

/// `pkill -e` uses the task's name unless `--list-full` selects its command
/// line.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Listing {
    /// The task's ID.
    #[default]
    Ids,
    /// The ID and the name (`-l`).
    Names,
    /// The ID and the command line (`-a`, which wins over `-l`).
    CommandLines,
}

/// What `pgrep` prints about the selected tasks.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Report {
    /// Each task, as [`Output::listing`] decides, separated by
    /// [`Output::delimiter`].
    #[default]
    List,
    /// The number of selected tasks (`-c`, which wins over `--quiet`).
    Count,
    /// Nothing (`--quiet`).
    Quiet,
}

/// How the tool prints what it selected.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Output {
    /// What `pgrep` prints.
    pub(crate) report: Report,
    /// `-l` or `-a`. With `-c`, `pgrep` prints only the count, and `pkill -e`
    /// still prints what `-l` or `-a` selects.
    pub(crate) listing: Listing,
    /// `-d`: the delimiter between tasks.
    pub(crate) delimiter: OsString,
    /// `-Q`: quote names and command lines for the shell.
    pub(crate) shell_quote: bool,
}

impl Default for Output {
    fn default() -> Self {
        Self {
            report: Report::default(),
            listing: Listing::default(),
            delimiter: OsString::from("\n"),
            shell_quote: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Operation {
    List {
        tasks: Tasks,
        handler: Option<libc::c_int>,
    },
    Action(Action),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Action {
    pub(super) signal: ActionSignal,
    pub(super) echo: bool,
    require_handler: bool,
}

impl Operation {
    pub(super) const fn mode(self) -> Mode {
        match self {
            Self::List { .. } => Mode::Pgrep,
            Self::Action(_) => Mode::Pkill,
        }
    }

    pub(super) const fn tasks(self) -> Tasks {
        match self {
            Self::List { tasks, .. } => tasks,
            Self::Action(_) => Tasks::Processes,
        }
    }

    pub(super) fn handler(self) -> Option<libc::c_int> {
        match self {
            Self::List { handler, .. } => handler,
            Self::Action(action) => action.require_handler.then_some(action.signal.number()),
        }
    }
}

/// The operation and its shared selection and output settings.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Settings {
    pub(super) operation: Operation,
    pub(super) pattern: Option<OsString>,
    pub(super) matching: Matching,
    pub(super) pick: Pick,
    pub(super) filters: Filters,
    pub(super) output: Output,
    pub(super) opened_pid_file: bool,
}

/// A validated `pgrep` or `pkill` invocation, including the compiled pattern.
#[derive(Debug)]
pub struct Options {
    settings: Settings,
    regex: Option<Regex>,
}

/// What [`Options::parse`] reads from outside the command line.
pub(crate) trait Inputs {
    /// Whether `POSIXLY_CORRECT` is set, which makes `getopt_long` stop at the
    /// first operand.
    fn posixly_correct(&self) -> bool;

    /// The pid at the start of the pid file `path`, which must be locked by
    /// another process if `lock` is set.
    fn read_pidfile(&self, path: &Path, lock: bool) -> Result<i64, PgrepError>;

    /// The tool's own process group, which `-g 0` selects.
    fn process_group(&self) -> i64;

    /// The tool's own session, which `-s 0` selects.
    fn session(&self) -> i64;

    /// The user ID of the user called `name`, if there is one.
    fn user_id(&self, name: &OsStr) -> Option<u32>;

    /// The group ID of the group called `name`, if there is one.
    fn group_id(&self, name: &OsStr) -> Option<u32>;

    /// How the locale folds case, which decides how signal names compare.
    fn case_folding(&self) -> CaseFolding;
}

/// The inputs of the running tool: its environment, process group and session,
/// the file system, and the user and group databases.
struct LiveInputs;

impl Inputs for LiveInputs {
    fn posixly_correct(&self) -> bool {
        std::env::var_os("POSIXLY_CORRECT").is_some()
    }

    fn read_pidfile(&self, path: &Path, lock: bool) -> Result<i64, PgrepError> {
        pidfile::read(path, lock)
    }

    fn process_group(&self) -> i64 {
        i64::from(rustix::process::getpgrp().as_raw_nonzero().get())
    }

    fn session(&self) -> i64 {
        rustix::process::getsid(None).map_or(0, |session| i64::from(session.as_raw_nonzero().get()))
    }

    fn user_id(&self, name: &OsStr) -> Option<u32> {
        Uid::from_name(name).ok().flatten().map(Uid::as_raw)
    }

    fn group_id(&self, name: &OsStr) -> Option<u32> {
        Gid::from_name(name).ok().flatten().map(Gid::as_raw)
    }

    fn case_folding(&self) -> CaseFolding {
        Locale::current().case_folding()
    }
}

impl Options {
    pub(super) const fn settings(&self) -> &Settings {
        &self.settings
    }

    pub(super) const fn regex(&self) -> Option<&Regex> {
        self.regex.as_ref()
    }

    /// Reads the command line `arguments`, which start with the program name.
    ///
    /// A pid file that `-F` gives is read here, at the point where procps-ng
    /// reads it: after the checks of `-L` without `-F` and of `-F` with `-p`,
    /// and before the checks of `--quiet` with `-a` or `-l` and of the number
    /// of patterns. An error in reading the pid file therefore comes before the
    /// errors of those later checks.
    ///
    /// ```
    /// use assert_matches::assert_matches;
    /// use procps::pgrep::{Command, Mode, Options};
    ///
    /// let command = Options::parse(Mode::Pgrep, ["pgrep", "-c", "sshd"].map(Into::into))?;
    ///
    /// assert_matches!(command, Command::Run(_));
    /// # Ok::<(), procps::pgrep::PgrepError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a [`PgrepError`] if the command line is not valid, with the
    /// message and exit status that procps-ng gives.
    pub fn parse(
        mode: Mode,
        arguments: impl IntoIterator<Item = OsString>,
    ) -> Result<Command, PgrepError> {
        Self::parse_with(mode, arguments, &LiveInputs)
    }

    /// Reads the command line `arguments`, as [`Options::parse`] does, with
    /// `inputs` in place of the live process.
    pub(crate) fn parse_with(
        mode: Mode,
        arguments: impl IntoIterator<Item = OsString>,
        inputs: &impl Inputs,
    ) -> Result<Command, PgrepError> {
        let mut arguments = arguments.into_iter();
        let program = arguments.next().unwrap_or_default();
        let require_order = inputs.posixly_correct();
        let prepared = getopt::prepare(
            mode,
            &arguments.collect::<Vec<_>>(),
            require_order,
            inputs.case_folding(),
        );
        let arguments: Vec<_> = std::iter::once(program.clone())
            .chain(prepared.arguments)
            .collect();
        let command = command(mode);
        let mut replay = Replay::new(mode, inputs);
        let error = match command.clone().try_get_matches_from(&arguments) {
            Ok(matches) => {
                if let Some(command) = replay.run_loop(&matches)? {
                    return Ok(command);
                }
                if let Some(argument) = prepared.ambiguous {
                    return Err(PgrepError::AmbiguousSignal(argument));
                }
                return replay.finish(&matches);
            }
            Err(error) => error,
        };

        let Stop::Error(found) =
            getopt::scan(mode, arguments.get(1..).unwrap_or_default(), require_order)
        else {
            tracing::warn!(%error, "clap rejected a command line that getopt_long accepts");
            return Err(PgrepError::Usage);
        };

        // `getopt_long` returns each option before the error to procps-ng's
        // loop, which handles it before `getopt_long` reports the error. One
        // of those options can end the loop or fail.
        let before = std::iter::once(program.clone()).chain(found.before);

        if let Ok(matches) = command.try_get_matches_from(before)
            && let Some(command) = replay.run_loop(&matches)?
        {
            return Ok(command);
        }

        Err(PgrepError::Getopt {
            program,
            message: found.message,
        })
    }
}

/// The `clap` command for the tool that `mode` selects, built from
/// [`OPTIONS`].
fn command(mode: Mode) -> clap::Command {
    let options = OPTIONS.iter().map(|spec| {
        // The replay needs the position of every occurrence. `Count` keeps
        // only the last position, and `SetTrue` rejects a repeated flag.
        let mut argument = Arg::new(spec.clap_id()).action(ArgAction::Append);

        if let Some(long) = spec.long {
            argument = argument.long(long);
        }

        if let Some(short) = spec.short(mode) {
            argument = argument.short(char::from(short));
        }

        match spec.takes() {
            Takes::Argument => argument
                .allow_hyphen_values(true)
                .value_parser(value_parser!(OsString)),
            Takes::Nothing => argument
                .num_args(0)
                .default_missing_value("true")
                .value_parser(value_parser!(bool)),
        }
    });

    clap::Command::new(mode.name())
        .disable_help_flag(true)
        .disable_version_flag(true)
        .infer_long_args(true)
        .args(options)
        .arg(
            Arg::new(PATTERNS)
                .num_args(1..)
                .action(ArgAction::Append)
                .value_parser(value_parser!(OsString)),
        )
}

/// The ID of the `clap` argument for the patterns.
const PATTERNS: &str = "patterns";

/// One option on the command line.
#[derive(Clone, Copy, Debug)]
enum Occurrence<'a> {
    Flag(FlagId),
    Value(ValueId, &'a OsStr),
}

/// procps-ng's option loop, run over the occurrences in command-line order.
struct Replay<'a, I> {
    mode: Mode,
    inputs: &'a I,
    matching: Matching,
    filters: Filters,
    pick: Pick,
    tasks: Tasks,
    output: Output,
    echo: bool,
    require_handler: bool,
    list_signal: libc::c_int,
    action_signal: Option<ActionSignal>,
    pidfile: Option<PathBuf>,
    lock: bool,
    reports: HashSet<FlagId>,
    /// Deferred refusals, in command-line order.
    unsupported: Vec<LinuxOption>,
}

impl<'a, I: Inputs> Replay<'a, I> {
    fn new(mode: Mode, inputs: &'a I) -> Self {
        Self {
            mode,
            inputs,
            matching: Matching::default(),
            filters: Filters::default(),
            pick: Pick::All,
            tasks: Tasks::Processes,
            output: Output::default(),
            echo: false,
            require_handler: false,
            list_signal: libc::SIGTERM,
            action_signal: None,
            pidfile: None,
            lock: false,
            reports: HashSet::new(),
            unsupported: Vec::new(),
        }
    }

    /// Complete procps-ng's checks before constructing executable settings.
    fn finish(mut self, matches: &ArgMatches) -> Result<Command, PgrepError> {
        let patterns: Vec<&OsString> = matches
            .get_many::<OsString>(PATTERNS)
            .into_iter()
            .flatten()
            .collect();

        if self.lock && self.pidfile.is_none() {
            return Err(PgrepError::LockWithoutPidfile);
        }

        let mut opened_pid_file = false;
        if let Some(pidfile) = &self.pidfile {
            if self.filters.pids.is_some() {
                return Err(PgrepError::PidfileAndPid);
            }

            self.filters.pids = Some(vec![pid_id(self.inputs.read_pidfile(pidfile, self.lock)?)]);
            opened_pid_file = pidfile.as_os_str() != "-";
        }

        let given = |id| self.reports.contains(&id);

        if given(FlagId::Quiet) && given(FlagId::ListFull) {
            return Err(PgrepError::QuietAndListFull);
        }

        if given(FlagId::Quiet) && given(FlagId::ListName) {
            return Err(PgrepError::QuietAndListName);
        }

        let report = if given(FlagId::Count) {
            Report::Count
        } else if given(FlagId::Quiet) {
            Report::Quiet
        } else {
            Report::List
        };
        let listing = if given(FlagId::ListFull) {
            Listing::CommandLines
        } else if given(FlagId::ListName) {
            Listing::Names
        } else {
            Listing::Ids
        };
        self.output.report = report;
        self.output.listing = listing;

        let pattern = match patterns.as_slice() {
            [pattern] => Some((*pattern).clone()),
            [] => None,
            _ => return Err(PgrepError::TwoPatterns),
        };

        // A rejected selector still needs its own diagnostic, not a missing
        // criterion error. Action-only switches retain procps-ng's precedence.
        if pattern.is_none()
            && !self.filters.has_criterion()
            && !self.require_handler
            && !matches!(self.pick, Pick::Newest | Pick::Oldest)
            && !self
                .unsupported
                .iter()
                .any(|item| matches!(item, LinuxOption::Ns | LinuxOption::Cgroup))
        {
            return Err(PgrepError::NoCriteria);
        }

        let regex = pattern
            .as_deref()
            .map(|pattern| compile(pattern, self.matching))
            .transpose()?;
        if self.mode == Mode::Pgrep && !self.require_handler {
            self.withdraw_signal();
        }
        if let Some(option) = self.unsupported.first() {
            return Err(PgrepError::Unsupported(*option));
        }

        let operation = match self.mode {
            Mode::Pgrep => Operation::List {
                tasks: self.tasks,
                handler: self.require_handler.then_some(self.list_signal),
            },
            Mode::Pkill => Operation::Action(Action {
                signal: self.action_signal.unwrap_or(ActionSignal::TERM),
                echo: self.echo,
                require_handler: self.require_handler,
            }),
        };
        let settings = Settings {
            operation,
            pattern,
            matching: self.matching,
            pick: self.pick,
            filters: self.filters,
            output: self.output,
            opened_pid_file,
        };
        Ok(Command::Run(Box::new(Options { settings, regex })))
    }

    /// Runs procps-ng's option loop over every occurrence. Returns the
    /// command that ends the loop early, such as [`Command::Help`] for
    /// `--help`, or `None` if the loop finishes.
    fn run_loop(&mut self, matches: &ArgMatches) -> Result<Option<Command>, PgrepError> {
        for occurrence in occurrences(matches) {
            if let Some(command) = self.apply(occurrence)? {
                return Ok(Some(command));
            }
        }

        Ok(None)
    }

    fn unsupported(&mut self, option: LinuxOption) {
        if !self.unsupported.contains(&option) {
            self.unsupported.push(option);
        }
    }

    fn withdraw_signal(&mut self) {
        self.unsupported
            .retain(|option| !matches!(option, LinuxOption::Signal(_)));
    }

    /// Applies one occurrence, as one pass of procps-ng's `switch` does.
    /// Returns the command that ends the loop, such as [`Command::Help`] for
    /// `--help`.
    fn apply(&mut self, occurrence: Occurrence<'_>) -> Result<Option<Command>, PgrepError> {
        match occurrence {
            Occurrence::Flag(id) => self.apply_flag(id),
            Occurrence::Value(id, value) => {
                self.apply_value(id, value)?;
                Ok(None)
            }
        }
    }

    /// Applies an option that takes no argument.
    fn apply_flag(&mut self, id: FlagId) -> Result<Option<Command>, PgrepError> {
        match id {
            FlagId::Echo => self.echo = true,
            FlagId::Logpidfile => self.lock = true,
            FlagId::Version => return Ok(Some(Command::Version)),
            FlagId::Count | FlagId::ListName | FlagId::ListFull | FlagId::Quiet => {
                self.reports.insert(id);
            }
            FlagId::Full => self.matching.full = true,
            FlagId::IgnoreCase if self.matching.ignore_case => {
                return Ok(Some(Command::Help(self.mode)));
            }
            FlagId::IgnoreCase => self.matching.ignore_case = true,
            FlagId::IgnoreAncestors => self.filters.ignore_ancestors = true,
            FlagId::Newest | FlagId::Oldest | FlagId::Inverse if self.pick != Pick::All => {
                return Err(PgrepError::Usage);
            }
            FlagId::Newest => self.pick = Pick::Newest,
            FlagId::Oldest => self.pick = Pick::Oldest,
            FlagId::Inverse => self.pick = Pick::Inverse,
            FlagId::Lightweight if self.mode == Mode::Pkill => {
                self.unsupported(LinuxOption::Lightweight);
            }
            FlagId::Lightweight => self.tasks = Tasks::Threads,
            FlagId::Exact => self.matching.exact = true,
            FlagId::RequireHandler => self.require_handler = true,
            // `pgrep` accepts `--mrelease` and ignores it, as procps-ng does,
            // because the option only changes what `pkill` does.
            FlagId::Mrelease if self.mode == Mode::Pgrep => {}
            FlagId::Mrelease => self.unsupported(LinuxOption::Mrelease),
            FlagId::ShellQuote => self.output.shell_quote = true,
            FlagId::Help => return Ok(Some(Command::Help(self.mode))),
            FlagId::Question => return Err(PgrepError::Usage),
        }

        Ok(None)
    }

    /// Applies an option that takes the argument `value`.
    fn apply_value(&mut self, id: ValueId, value: &OsStr) -> Result<(), PgrepError> {
        let inputs = self.inputs;
        let text = |text: &OsStr| Ok(text.to_owned());

        match id {
            ValueId::Signal => self.apply_signal(value)?,
            ValueId::Pidfile => self.pidfile = Some(PathBuf::from(value)),
            ValueId::Group => {
                self.filters.real_groups = Some(list(value, |text| group_id(inputs, text))?);
            }
            ValueId::Pid => self.filters.pids = Some(list(value, |text| number(text).map(pid_id))?),
            ValueId::Parent => {
                self.filters.parents = Some(list(value, |text| number(text).map(pid_id))?);
            }
            ValueId::Uid => {
                self.filters.real_users = Some(list(value, |text| user_id(inputs, text))?);
            }
            ValueId::Delimiter => value.clone_into(&mut self.output.delimiter),
            ValueId::Pgroup => {
                self.filters.process_groups =
                    Some(list(value, |text| process_group(inputs, text))?);
            }
            ValueId::Older => {
                let age = value
                    .to_str()
                    .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
                    .and_then(|s| s.parse::<u32>().ok())
                    .filter(|&age| i32::try_from(age).is_ok())
                    .ok_or_else(|| PgrepError::InvalidAge(value.to_owned()))?;
                self.filters.older = Some(age);
            }
            ValueId::Session => {
                self.filters.sessions = Some(list(value, |text| session(inputs, text))?);
            }
            ValueId::Terminal => self.filters.terminals = Some(list(value, text)?),
            ValueId::Euid => {
                self.filters.effective_users = Some(list(value, |text| user_id(inputs, text))?);
            }
            ValueId::Ns => self.unsupported(LinuxOption::Ns),
            ValueId::Runstates => self.filters.states = Some(value.to_owned()),
            ValueId::Nslist => {
                list(value, namespace)?;
                self.unsupported(LinuxOption::Nslist);
            }
            // `pgrep` accepts `--queue` and ignores it, as procps-ng does,
            // because the option only changes what `pkill` does.
            ValueId::Queue if self.mode == Mode::Pgrep => {}
            ValueId::Queue => self.unsupported(LinuxOption::Queue),
            ValueId::Cgroup => {
                list(value, text)?;
                self.unsupported(LinuxOption::Cgroup);
            }
            ValueId::Env => self.filters.environment = Some(list(value, text)?),
        }

        Ok(())
    }

    fn apply_signal(&mut self, value: &OsStr) -> Result<(), PgrepError> {
        let unknown = || PgrepError::UnknownSignal(value.to_owned());
        if self.mode == Mode::Pkill
            && (self.action_signal.is_some()
                || self
                    .unsupported
                    .iter()
                    .any(|option| matches!(option, LinuxOption::Signal(_))))
        {
            return Err(PgrepError::MultipleSignals);
        }
        self.withdraw_signal();
        match signal_value(self.mode, value, self.inputs.case_folding()) {
            Lookup::Signal(number) if self.mode == Mode::Pgrep => self.list_signal = number,
            Lookup::Signal(number) => {
                self.action_signal = Some(ActionSignal::new(number).ok_or_else(unknown)?);
            }
            Lookup::LinuxOnly(signal) => self.unsupported(LinuxOption::Signal(signal)),
            Lookup::Unknown => return Err(unknown()),
        }
        Ok(())
    }
}

/// procps-ng compiles the pattern before refusing unsupported options.
fn compile(pattern: &OsStr, matching: Matching) -> Result<Regex, PgrepError> {
    let exact;
    let pattern = if matching.exact {
        exact = OsString::from_vec([b"^(", pattern.as_bytes(), b")$"].concat());
        &exact
    } else {
        pattern
    };
    Regex::new(pattern, matching.ignore_case).map_err(PgrepError::Regex)
}

/// Every option on the command line, in command-line order.
fn occurrences(matches: &ArgMatches) -> Vec<Occurrence<'_>> {
    let mut occurrences: Vec<(usize, Occurrence<'_>)> = Vec::new();

    for spec in &OPTIONS {
        let id = spec.clap_id();

        if matches.value_source(id) != Some(clap::parser::ValueSource::CommandLine) {
            continue;
        }

        let indices = matches.indices_of(id).into_iter().flatten();

        match spec.id {
            OptionId::Value(id) => occurrences.extend(
                indices
                    .zip(
                        matches
                            .get_many::<OsString>(spec.clap_id())
                            .into_iter()
                            .flatten(),
                    )
                    .map(|(index, value)| (index, Occurrence::Value(id, value))),
            ),
            OptionId::Flag(id) => {
                occurrences.extend(indices.map(|index| (index, Occurrence::Flag(id))));
            }
        }
    }

    occurrences.sort_by_key(|&(index, _)| index);

    occurrences
        .into_iter()
        .map(|(_, occurrence)| occurrence)
        .collect()
}

/// Only `pgrep` retains procps-ng's `atoi` fallback for digit-prefixed values.
fn signal_value(mode: Mode, value: &OsStr, folding: CaseFolding) -> Lookup {
    match signal::lookup(value, Form::Value, folding) {
        Lookup::Unknown
            if mode == Mode::Pgrep && value.as_bytes().first().is_some_and(u8::is_ascii_digit) =>
        {
            signal::from_number(atoi(value.as_bytes()))
        }
        lookup => lookup,
    }
}

/// The elements of a comma-separated `value`, each converted by `convert`, as
/// procps-ng's `split_list` reads them. Empty elements are skipped. A list of
/// only commas is [`PgrepError::EmptyList`], and an empty value is
/// [`PgrepError::Usage`].
fn list<T>(
    value: &OsStr,
    convert: impl Fn(&OsStr) -> Result<T, PgrepError>,
) -> Result<Vec<T>, PgrepError> {
    let mut rest = value.as_bytes();
    let mut elements = Vec::new();

    while !rest.is_empty() {
        if elements.is_empty() && rest == b"," {
            return Err(PgrepError::EmptyList);
        }

        let separator = rest.iter().position(|&byte| byte == b',');

        if separator == Some(0) {
            rest = &rest[1..];
            continue;
        }

        let end = separator.unwrap_or(rest.len());
        elements.push(convert(OsStr::from_bytes(&rest[..end]))?);
        rest = rest.get(end + 1..).unwrap_or_default();
    }

    if elements.is_empty() {
        return Err(PgrepError::Usage);
    }

    Ok(elements)
}

/// A number as procps-ng's `strict_atol` reads it: an optional sign and only
/// decimal digits. A sign alone, or the empty string, reads as 0. Like
/// `strict_atol`, it rejects some numbers below `i64::MAX`, from
/// 9223372036854775800 upwards.
fn strict_number(value: &OsStr) -> Option<i64> {
    let bytes = value.as_bytes();
    let (negative, digits) = match bytes.first() {
        Some(b'-') => (true, &bytes[1..]),
        Some(b'+') => (false, &bytes[1..]),
        _ => (false, bytes),
    };
    let mut magnitude: i64 = 0;

    for &byte in digits {
        if !byte.is_ascii_digit() || magnitude >= i64::MAX / 10 {
            return None;
        }

        let digit = i64::from(byte - b'0');
        magnitude *= 10;

        if magnitude >= i64::MAX - digit {
            return None;
        }

        magnitude += digit;
    }

    Some(if negative { -magnitude } else { magnitude })
}

fn number(value: &OsStr) -> Result<i64, PgrepError> {
    strict_number(value).ok_or_else(|| PgrepError::NotANumber(value.to_owned()))
}

fn pid_id(number: i64) -> Id<Pid> {
    Id::checked::<i32>(number, Pid::from)
}

fn user_id(inputs: &impl Inputs, value: &OsStr) -> Result<Id<Uid>, PgrepError> {
    strict_number(value)
        .or_else(|| inputs.user_id(value).map(i64::from))
        .map(|id| Id::checked::<u32>(id, Uid::from))
        .ok_or_else(|| PgrepError::UnknownUser(value.to_owned()))
}

fn group_id(inputs: &impl Inputs, value: &OsStr) -> Result<Id<Gid>, PgrepError> {
    strict_number(value)
        .or_else(|| inputs.group_id(value).map(i64::from))
        .map(|id| Id::checked::<u32>(id, Gid::from))
        .ok_or_else(|| PgrepError::UnknownGroup(value.to_owned()))
}

fn process_group(inputs: &impl Inputs, value: &OsStr) -> Result<Id<ProcessGroup>, PgrepError> {
    let id = match strict_number(value) {
        Some(0) => inputs.process_group(),
        Some(id) => id,
        None => return Err(PgrepError::InvalidProcessGroup(value.to_owned())),
    };
    Ok(Id::checked::<i32>(id, |raw| ProcessGroup(Pid::from(raw))))
}

fn session(inputs: &impl Inputs, value: &OsStr) -> Result<Id<Session>, PgrepError> {
    let id = match strict_number(value) {
        Some(0) => inputs.session(),
        Some(id) => id,
        None => return Err(PgrepError::InvalidSession(value.to_owned())),
    };
    Ok(Id::checked::<i32>(id, |raw| Session(Pid::from(raw))))
}

/// A namespace name, which procps-ng's `conv_ns` checks.
fn namespace(value: &OsStr) -> Result<(), PgrepError> {
    if NAMESPACES
        .iter()
        .any(|known| known.as_bytes() == value.as_bytes())
    {
        return Ok(());
    }

    Err(PgrepError::UnknownNamespace)
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::{OsStr, OsString},
        os::unix::ffi::OsStrExt,
        path::Path,
    };

    use assert_matches::assert_matches;
    use darwin_proc::{CaseFolding, Gid, Pid, Uid};
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{
        Action, ActionSignal, Command, Filters, Id, Inputs, Listing, Matching, Operation, Options,
        Output, Pick, ProcessGroup, Report, Session, Settings, Tasks, command, list, strict_number,
    };
    use crate::pgrep::{
        LinuxOption, LinuxSignal, Mode, PgrepError,
        getopt::{self, Stop},
    };

    /// Inputs with a fixed `POSIXLY_CORRECT`, a pid file that contains `pid`,
    /// or is not valid if `pid` is `None`, and a locale that folds case as
    /// `case_folding` does.
    struct FakeInputs {
        posixly_correct: bool,
        pid: Option<i64>,
        case_folding: CaseFolding,
    }

    impl Inputs for FakeInputs {
        fn posixly_correct(&self) -> bool {
            self.posixly_correct
        }

        fn read_pidfile(&self, _path: &Path, _lock: bool) -> Result<i64, PgrepError> {
            self.pid.ok_or(PgrepError::InvalidPidfile)
        }

        fn process_group(&self) -> i64 {
            4242
        }

        fn session(&self) -> i64 {
            4343
        }

        fn user_id(&self, name: &OsStr) -> Option<u32> {
            (name == "alice").then_some(501)
        }

        fn group_id(&self, name: &OsStr) -> Option<u32> {
            (name == "staff").then_some(20)
        }

        fn case_folding(&self) -> CaseFolding {
            self.case_folding
        }
    }

    #[test]
    fn names_and_zeros_are_resolved_through_the_inputs() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            options(
                Mode::Pgrep,
                &[
                    "pgrep", "-g", "0,7", "-s", "0", "-u", "alice,0", "-U", "alice", "-G", "staff"
                ],
            )?,
            Settings {
                filters: Filters {
                    process_groups: Some(vec![
                        Id::Value(ProcessGroup(Pid::from(4242))),
                        Id::Value(ProcessGroup(Pid::from(7)))
                    ]),
                    sessions: Some(vec![Id::Value(Session(Pid::from(4343)))]),
                    effective_users: Some(vec![Id::Value(Uid::from(501)), Id::Value(Uid::from(0))]),
                    real_users: Some(vec![Id::Value(Uid::from(501))]),
                    real_groups: Some(vec![Id::Value(Gid::from(20))]),
                    ..Filters::default()
                },
                ..initial()
            }
        );

        Ok(())
    }

    #[rstest]
    #[case::user(&["pgrep", "-u", "bob"], "invalid user name: bob")]
    #[case::group(&["pgrep", "-G", "wheelz"], "invalid group name: wheelz")]
    fn an_unknown_name_is_an_error(#[case] arguments: &[&str], #[case] expected: &str) {
        assert_matches!(
            parse(Mode::Pgrep, arguments),
            Err(error @ (PgrepError::UnknownUser(_) | PgrepError::UnknownGroup(_)))
                if error.to_string() == expected
        );
    }

    /// An error in a form that tests can compare. procps-ng prints no message
    /// for [`PgrepError::Usage`] or [`PgrepError::UnknownNamespace`], so those
    /// errors are compared by variant, and every other error by its message.
    #[derive(Debug, PartialEq, Eq)]
    enum Failure {
        Usage,
        UnknownNamespace,
        Message(String),
    }

    impl From<PgrepError> for Failure {
        fn from(error: PgrepError) -> Self {
            match error {
                PgrepError::Usage => Self::Usage,
                PgrepError::UnknownNamespace => Self::UnknownNamespace,
                other => Self::Message(other.to_string()),
            }
        }
    }

    fn message(text: &str) -> Failure {
        Failure::Message(text.to_owned())
    }

    const INPUTS: FakeInputs = FakeInputs {
        posixly_correct: false,
        pid: Some(5),
        case_folding: CaseFolding::Ascii,
    };

    fn parse_with(
        mode: Mode,
        arguments: &[&str],
        inputs: &FakeInputs,
    ) -> Result<Command, PgrepError> {
        Options::parse_with(mode, arguments.iter().map(OsString::from), inputs)
    }

    fn parse(mode: Mode, arguments: &[&str]) -> Result<Command, PgrepError> {
        parse_with(mode, arguments, &INPUTS)
    }

    fn options(mode: Mode, arguments: &[&str]) -> Result<Settings, Box<dyn std::error::Error>> {
        match parse(mode, arguments)? {
            Command::Run(options) => Ok(options.settings),
            other => Err(format!("expected options, got {other:?}").into()),
        }
    }

    fn initial() -> Settings {
        Settings {
            operation: Operation::List {
                tasks: Tasks::Processes,
                handler: None,
            },
            pattern: None,
            matching: Matching::default(),
            pick: Pick::All,
            filters: Filters::default(),
            output: Output::default(),
            opened_pid_file: false,
        }
    }

    /// The options of a command line that has only the pattern `x`.
    fn with_pattern() -> Settings {
        Settings {
            pattern: Some(OsString::from("x")),
            ..initial()
        }
    }

    #[rstest]
    #[case::pids(&[], Report::List, Listing::Ids)]
    #[case::names(&["-l"], Report::List, Listing::Names)]
    #[case::command_lines_over_names(&["-l", "-a"], Report::List, Listing::CommandLines)]
    #[case::quiet(&["--quiet"], Report::Quiet, Listing::Ids)]
    #[case::count_over_quiet(&["--quiet", "-c"], Report::Count, Listing::Ids)]
    #[case::count_over_names(&["-c", "-l"], Report::Count, Listing::Names)]
    fn the_report_follows_procps_ng_s_precedence(
        #[case] flags: &[&str],
        #[case] report: Report,
        #[case] listing: Listing,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let arguments: Vec<&str> = ["pgrep"]
            .iter()
            .chain(flags)
            .chain(&["x"])
            .copied()
            .collect();

        assert_eq!(
            options(Mode::Pgrep, &arguments)?,
            Settings {
                output: Output {
                    report,
                    listing,
                    ..Output::default()
                },
                ..with_pattern()
            }
        );

        Ok(())
    }

    // procps-ng counts most selection options as a matching criterion, so
    // pgrep runs with one of them and no pattern. The delimiter, the signal,
    // the namespace types of `--nslist` and pkill's queue value do not count.
    // Nor do the flags that change how the tool matches or prints, such as
    // `-A`, `-x` and `-l`, but `-n`, `-o` and `-H` count.
    #[rstest]
    #[case::delimiter(Mode::Pgrep, &["pgrep", "-d", "x"], false)]
    #[case::signal(Mode::Pgrep, &["pgrep", "--signal", "9"], false)]
    #[case::namespace_list(Mode::Pgrep, &["pgrep", "--nslist", "net"], false)]
    #[case::queue(Mode::Pkill, &["pkill", "-q", "1"], false)]
    #[case::ignore_ancestors(Mode::Pgrep, &["pgrep", "-A"], false)]
    #[case::exact(Mode::Pgrep, &["pgrep", "-x"], false)]
    #[case::echo(Mode::Pkill, &["pkill", "-e"], false)]
    #[case::count(Mode::Pgrep, &["pgrep", "-c"], false)]
    #[case::full(Mode::Pgrep, &["pgrep", "-f"], false)]
    #[case::ignore_case(Mode::Pgrep, &["pgrep", "-i"], false)]
    #[case::list_name(Mode::Pgrep, &["pgrep", "-l"], false)]
    #[case::list_full(Mode::Pgrep, &["pgrep", "-a"], false)]
    #[case::inverse(Mode::Pgrep, &["pgrep", "-v"], false)]
    #[case::lightweight(Mode::Pgrep, &["pgrep", "-w"], false)]
    #[case::quiet(Mode::Pgrep, &["pgrep", "--quiet"], false)]
    #[case::shell_quote(Mode::Pgrep, &["pgrep", "-Q"], false)]
    #[case::newest(Mode::Pgrep, &["pgrep", "-n"], true)]
    #[case::oldest(Mode::Pgrep, &["pgrep", "-o"], true)]
    #[case::require_handler(Mode::Pgrep, &["pgrep", "-H"], true)]
    #[case::older(Mode::Pgrep, &["pgrep", "-O", "0"], true)]
    #[case::run_states(Mode::Pgrep, &["pgrep", "-r", "S"], true)]
    #[case::environment(Mode::Pgrep, &["pgrep", "--env", "A"], true)]
    fn an_option_counts_as_a_criterion_as_in_procps_ng(
        #[case] mode: Mode,
        #[case] arguments: &[&str],
        #[case] counts: bool,
    ) {
        let parsed = parse(mode, arguments);

        if counts {
            assert_matches!(parsed, Ok(Command::Run(_)));
        } else {
            assert_matches!(parsed, Err(PgrepError::NoCriteria));
        }
    }

    #[test]
    fn invalid_age_keeps_non_utf8_bytes() {
        let args = [OsStr::new("pgrep"), OsStr::from_bytes(b"-O1\xff")];
        let error = Options::parse_with(Mode::Pgrep, args.map(OsStr::to_owned), &INPUTS)
            .expect_err("the age contains a non-digit");
        let mut stderr = Vec::new();
        let status = error.report(Mode::Pgrep, args[0], &mut stderr);
        assert_eq!(
            (status, stderr),
            (
                std::process::ExitCode::from(2),
                b"pgrep: invalid age: 1\xff\n".to_vec()
            )
        );
    }

    #[rstest]
    #[case::empty("")]
    #[case::negative("-1")]
    #[case::sign("+2")]
    #[case::non_numeric("sleep")]
    #[case::junk("12x")]
    #[case::overflow("2147483648")]
    #[case::overflow_long("18446744073709551616")]
    fn invalid_ages_are_rejected_in_both_tools(
        #[case] value: &str,
        #[values(Mode::Pgrep, Mode::Pkill)] mode: Mode,
    ) {
        let error = parse(mode, &[mode.name(), "-O", value, "-h"]).expect_err("invalid age");
        let mut stderr = Vec::new();
        let status = error.report(mode, mode.name().as_ref(), &mut stderr);
        assert_eq!(
            (status, stderr),
            (
                std::process::ExitCode::from(2),
                format!("{}: invalid age: {value}\n", mode.name()).into_bytes()
            )
        );
    }

    #[rstest]
    #[case::zero(&["--ns", "0"])]
    #[case::invalid(&["--ns=S"])]
    #[case::repeated(&["--ns", "1", "--ns", "0"])]
    fn namespaces_never_become_states(
        #[case] args: &[&str],
        #[values(Mode::Pgrep, Mode::Pkill)] mode: Mode,
    ) {
        let error =
            parse(mode, &[&[mode.name()][..], args].concat()).expect_err("namespace selection");
        let mut stderr = Vec::new();
        let name = mode.name();
        let status = error.report(mode, name.as_ref(), &mut stderr);
        assert_eq!((status, stderr), (std::process::ExitCode::from(2), format!("{name}: --ns is not supported on macOS\nTry `{name} --help' for more information.\n").into_bytes()));
    }

    #[test]
    fn a_posix_operand_is_not_a_signal_option() {
        let inputs = FakeInputs {
            posixly_correct: true,
            ..INPUTS
        };
        let result = parse_with(Mode::Pkill, &["pkill", "sleep", "-9"], &inputs);
        assert_matches!(result, Err(error) if error.status() == 2);
    }

    #[test]
    fn every_selection_option_is_read() -> Result<(), Box<dyn std::error::Error>> {
        let options = options(
            Mode::Pgrep,
            &[
                "pgrep", "-c", "-f", "-i", "-x", "-l", "-a", "-w", "-Q", "-d", ",", "-u", "0,1",
                "-U", "2", "-G", "3", "-p", "4,,5", "-P", "6", "-t", "ttys000", "-O", "7", "-s",
                "8", "-g", "9", "--env", "A=1,B", "-r", "S", "-A", "-H", "-n", "pattern",
            ],
        )?;

        assert_eq!(
            options,
            Settings {
                operation: Operation::List {
                    tasks: Tasks::Threads,
                    handler: Some(libc::SIGTERM)
                },
                pattern: Some(OsString::from("pattern")),
                matching: Matching {
                    full: true,
                    ignore_case: true,
                    exact: true,
                },
                pick: Pick::Newest,
                filters: Filters {
                    real_groups: Some(vec![Id::Value(Gid::from(3))]),
                    pids: Some(vec![Id::Value(Pid::from(4)), Id::Value(Pid::from(5))]),
                    parents: Some(vec![Id::Value(Pid::from(6))]),
                    real_users: Some(vec![Id::Value(Uid::from(2))]),
                    effective_users: Some(vec![Id::Value(Uid::from(0)), Id::Value(Uid::from(1))]),
                    process_groups: Some(vec![Id::Value(ProcessGroup(Pid::from(9)))]),
                    sessions: Some(vec![Id::Value(Session(Pid::from(8)))]),
                    terminals: Some(vec![OsString::from("ttys000")]),
                    environment: Some(vec![OsString::from("A=1"), OsString::from("B")]),
                    states: Some(OsString::from("S")),
                    older: Some(7),
                    ignore_ancestors: true,
                },
                output: Output {
                    report: Report::Count,
                    listing: Listing::CommandLines,
                    delimiter: OsString::from(","),
                    shell_quote: true,
                },
                opened_pid_file: false,
            }
        );

        Ok(())
    }

    #[rstest]
    #[case::first(&["pkill", "-9", "x"], libc::SIGKILL)]
    #[case::after_the_pattern(&["pkill", "x", "-HUP"], libc::SIGHUP)]
    #[case::negative_zero(&["pkill", "--0", "x"], 0)]
    #[case::vertical_tab(&["pkill", "-\x0b9", "x"], libc::SIGKILL)]
    #[case::long_name(&["pkill", "--signal", "SIGUSR1", "x"], libc::SIGUSR1)]
    #[case::long_negative_zero(&["pkill", "--signal=-0", "x"], 0)]
    #[case::maximum(&["pkill", "-31", "x"], 31)]
    #[case::abbreviated(&["pkill", "--sig=0", "x"], 0)]
    #[case::prefixed(&["pkill", "-sigusr1", "x"], libc::SIGUSR1)]
    #[case::darwin_value(&["pkill", "--signal", "INFO", "x"], libc::SIGINFO)]
    #[case::default(&["pkill", "x"], libc::SIGTERM)]
    fn pkill_reads_its_signal(
        #[case] arguments: &[&str],
        #[case] signal: libc::c_int,
    ) -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            options(Mode::Pkill, arguments)?,
            Settings {
                operation: Operation::Action(Action {
                    signal: ActionSignal::new(signal).expect("valid signal"),
                    require_handler: false,
                    echo: false,
                }),
                ..with_pattern()
            }
        );
        Ok(())
    }

    #[rstest]
    #[case::number_with_letters("9x", 9)]
    #[case::truncated("4294967305", 9)]
    #[case::large_number("99", 99)]
    fn pgrep_retains_its_signal_number_rules(
        #[case] value: &str,
        #[case] signal: libc::c_int,
    ) -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            options(Mode::Pgrep, &["pgrep", "-H", "--signal", value])?.operation,
            Operation::List {
                tasks: Tasks::Processes,
                handler: Some(signal)
            }
        );
        Ok(())
    }

    #[test]
    fn pgrep_ignores_a_linux_signal_without_require_handler()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            options(Mode::Pgrep, &["pgrep", "--signal", "RTMIN", "x"])?,
            with_pattern()
        );

        Ok(())
    }

    #[test]
    fn pgrep_reads_no_signal_option() {
        assert_matches!(
            parse(Mode::Pgrep, &["pgrep", "-9", "x"]),
            Err(PgrepError::Getopt { program, message })
                if program == "pgrep" && message == b"invalid option -- '9'"
        );
    }

    #[rstest]
    #[case::separate(&["pkill", "-p", "-9"])]
    #[case::separator(&["pkill", "--", "-9", "x"])]
    fn an_ambiguous_argument_is_never_removed(#[case] arguments: &[&str]) {
        assert_matches!(parse(Mode::Pkill, arguments), Err(PgrepError::AmbiguousSignal(value)) if value == "-9");
    }

    #[rstest]
    #[case::queue(Mode::Pkill, &["pkill", "-q", "1", "x"], LinuxOption::Queue)]
    #[case::mrelease(Mode::Pkill, &["pkill", "--mrelease", "x"], LinuxOption::Mrelease)]
    #[case::cgroup(Mode::Pgrep, &["pgrep", "--cgroup", "a"], LinuxOption::Cgroup)]
    #[case::ns(Mode::Pgrep, &["pgrep", "--ns", "1"], LinuxOption::Ns)]
    #[case::nslist(Mode::Pkill, &["pkill", "--nslist", "net", "x"], LinuxOption::Nslist)]
    #[case::first(Mode::Pgrep, &["pgrep", "--ns", "1", "--cgroup", "a"], LinuxOption::Ns)]
    #[case::emt_option(Mode::Pkill, &["pkill", "-emt", "pts/0"], LinuxOption::Mrelease)]
    #[case::signal_first(
        Mode::Pkill,
        &["pkill", "--signal", "PWR", "--cgroup", "a", "x"],
        LinuxOption::Signal(LinuxSignal::Power)
    )]
    #[case::handler_signal(
        Mode::Pgrep,
        &["pgrep", "-H", "--signal", "RTMIN", "x"],
        LinuxOption::Signal(LinuxSignal::RealTime)
    )]
    #[case::power(Mode::Pkill, &["pkill", "-PWR", "x"], LinuxOption::Signal(LinuxSignal::Power))]
    #[case::real_time(Mode::Pkill, &["pkill", "-rtmin", "x"], LinuxOption::Signal(LinuxSignal::RealTime))]
    #[case::long_signal(
        Mode::Pkill,
        &["pkill", "--signal", "SIGSTKFLT", "x"],
        LinuxOption::Signal(LinuxSignal::StackFault)
    )]
    #[case::lightweight(Mode::Pkill, &["pkill", "--lightweight", "x"], LinuxOption::Lightweight)]
    fn a_linux_only_option_cannot_reach_execution(
        #[case] mode: Mode,
        #[case] arguments: &[&str],
        #[case] expected: LinuxOption,
    ) {
        assert_matches!(parse(mode, arguments), Err(PgrepError::Unsupported(option)) if option == expected);
    }

    fn early(command: &Command) -> &'static str {
        match command {
            Command::Version => "version",
            Command::Help(mode) => mode.name(),
            Command::Run(_) => "run",
        }
    }

    #[rstest]
    #[case::signal_value(Mode::Pkill, &["pkill", "--signal", "-9", "x"], Err(message("Unknown signal \"-9\".")))]
    #[case::help_before_ambiguity(Mode::Pkill, &["pkill", "-hp", "-9", "x"], Ok("pkill"))]
    #[case::version_before_conflict(Mode::Pkill, &["pkill", "-0", "-V", "-9", "x"], Ok("version"))]
    #[case::error_before_ambiguity(Mode::Pkill, &["pkill", "-pbad", "-p", "-9"], Err(message("not a number: bad")))]
    #[case::ambiguity_before_help(Mode::Pkill, &["pkill", "-p", "-9", "-h"], Err(message("ambiguous signal argument: -9")))]
    #[case::conflict_before_help(Mode::Pkill, &["pkill", "--signal=0", "-9", "-h"], Err(message("only one signal can be provided")))]
    #[case::earlier_unsupported(Mode::Pkill, &["pkill", "--ns", "0", "-PWR", "x"], Err(message("--ns is not supported on macOS")))]
    #[case::help(Mode::Pkill, &["pkill", "-q", "1", "-h"], Ok("pkill"))]
    #[case::help_after_signal(Mode::Pkill, &["pkill", "-RTMAX", "-h"], Ok("pkill"))]
    #[case::info_option(Mode::Pkill, &["pkill", "-info", "x"], Err(Failure::Usage))]
    #[case::emt_missing_argument(Mode::Pkill, &["pkill", "-emt"], Err(message("option requires an argument -- 't'")))]
    #[case::conversion(Mode::Pgrep, &["pgrep", "--cgroup", "a", "-p", "z"], Err(message("not a number: z")))]
    #[case::empty_list(Mode::Pgrep, &["pgrep", "--cgroup", ","], Err(message("invalid empty list")))]
    #[case::namespace(Mode::Pgrep, &["pgrep", "--nslist", "bogus", "x"], Err(Failure::UnknownNamespace))]
    #[case::two_patterns(Mode::Pkill, &["pkill", "-m", "a", "b"], Err(message("only one pattern can be provided")))]
    fn pkill_and_deferred_errors_follow_option_order(
        #[case] mode: Mode,
        #[case] arguments: &[&str],
        #[case] expected: Result<&str, Failure>,
    ) {
        assert_eq!(
            parse(mode, arguments)
                .map(|command| early(&command))
                .map_err(Failure::from),
            expected
        );
    }

    // procps-ng checks `--quiet` with `-a` before `--quiet` with `-l`, whatever
    // their order on the command line.
    #[rstest]
    #[case::list_name_first(&["pgrep", "--quiet", "-l", "-a", "x"])]
    #[case::list_full_first(&["pgrep", "--quiet", "-a", "-l", "x"])]
    fn quiet_with_both_listings_is_the_list_full_error(#[case] arguments: &[&str]) {
        assert_eq!(
            parse(Mode::Pgrep, arguments)
                .map(|command| early(&command))
                .map_err(Failure::from),
            Err(message(
                "Cannot use --quiet and -a,--list-full options together"
            ))
        );
    }

    #[rstest]
    #[case::queue(&["pgrep", "--queue", "1", "x"])]
    #[case::mrelease(&["pgrep", "--mrelease", "x"])]
    #[case::echo(&["pgrep", "--echo", "x"])]
    fn pgrep_ignores_the_long_options_that_only_change_pkill(
        #[case] arguments: &[&str],
    ) -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(options(Mode::Pgrep, arguments)?, with_pattern());
        Ok(())
    }

    #[rstest]
    #[case::version_first(&["pgrep", "-V", "-p", "abc"], Ok("version"))]
    #[case::help_first(&["pgrep", "-h", "-p", "abc"], Ok("pgrep"))]
    #[case::repeated_pick(&["pgrep", "-nn"], Err(Failure::Usage))]
    #[case::repeated_inverse(&["pgrep", "-vv", "x"], Err(Failure::Usage))]
    #[case::incompatible_pick(&["pgrep", "-vo", "x"], Err(Failure::Usage))]
    #[case::list_first(&["pgrep", "-p", "abc", "-V"], Err(message("not a number: abc")))]
    #[case::question_mark(&["pgrep", "-?"], Err(Failure::Usage))]
    #[case::version_before_invalid(&["pgrep", "-V", "-z"], Ok("version"))]
    #[case::help_in_cluster(&["pgrep", "-iiz"], Ok("pgrep"))]
    #[case::question_before_invalid(&["pgrep", "-?", "-z"], Err(Failure::Usage))]
    #[case::list_before_missing(&["pgrep", "-p", "abc", "-d"], Err(message("not a number: abc")))]
    #[case::invalid_before_version(&["pgrep", "-z", "-V"], Err(message("invalid option -- 'z'")))]
    fn options_take_effect_in_command_line_order(
        #[case] arguments: &[&str],
        #[case] expected: Result<&str, Failure>,
    ) {
        assert_eq!(
            parse(Mode::Pgrep, arguments)
                .map(|command| early(&command))
                .map_err(Failure::from),
            expected
        );
    }

    #[rstest]
    #[case::invalid(&["pgrep", "-z"], "invalid option -- 'z'")]
    #[case::colon(&["pgrep", "-c:", "x"], "invalid option -- ':'")]
    #[case::unrecognized(&["pgrep", "--bogus"], "unrecognized option '--bogus'")]
    #[case::ambiguous(
        &["pgrep", "--pi", "1"],
        "option '--pi' is ambiguous; possibilities: '--pid' '--pidfile'"
    )]
    #[case::unwanted(&["pgrep", "--count=1"], "option '--count' doesn't allow an argument")]
    #[case::missing(&["pgrep", "-d"], "option requires an argument -- 'd'")]
    #[case::other_tool(&["pgrep", "-e", "x"], "invalid option -- 'e'")]
    fn a_getopt_error_has_glibc_s_message(#[case] arguments: &[&str], #[case] expected: &str) {
        assert_matches!(
            parse(Mode::Pgrep, arguments),
            Err(PgrepError::Getopt { program, message })
                if program == "pgrep" && message == expected.as_bytes()
        );
    }

    #[rstest]
    fn getopt_and_clap_reject_the_same_arguments(
        #[values(Mode::Pgrep, Mode::Pkill)] mode: Mode,
        #[values(&b"-"[..], &b"-c"[..], &b"--"[..])] prefix: &[u8],
    ) {
        let disagreements: Vec<Vec<u8>> = (1..=u8::MAX)
            .map(|byte| [prefix, &[byte]].concat())
            .filter(|argument| {
                let arguments = [
                    OsString::from("pgrep"),
                    OsStr::from_bytes(argument).to_owned(),
                ];
                let rejected = command(mode).try_get_matches_from(&arguments).is_err();
                let found = matches!(getopt::scan(mode, &arguments[1..], false), Stop::Error(_));

                rejected != found
            })
            .collect();

        assert_eq!(disagreements, Vec::<Vec<u8>>::new());
    }

    /// The options of a successful parse, or the error.
    fn outcome(parsed: Result<Command, PgrepError>) -> Result<Settings, Failure> {
        match parsed {
            Ok(Command::Run(options)) => Ok(options.settings),
            Ok(other) => Err(Failure::Message(format!("{other:?}"))),
            Err(error) => Err(Failure::from(error)),
        }
    }

    #[rstest]
    #[case::read(&["pgrep", "-F", "daemon.pid"], Some(5), Ok((Some(vec![5]), true)))]
    #[case::standard_input(&["pgrep", "-F", "-"], Some(5), Ok((Some(vec![5]), false)))]
    #[case::before_later_checks(&["pgrep", "-F", "daemon.pid", "a", "b"], None, Err(message("pidfile not valid")))]
    #[case::with_pid(&["pgrep", "-F", "daemon.pid", "-p", "1"], Some(5), Err(message("Cannot use pidfile and pid option together")))]
    #[case::lock_without(&["pgrep", "-L", "x"], Some(5), Err(message("-L without -F makes no sense")))]
    fn the_pid_file_is_read_where_procps_ng_reads_it(
        #[case] arguments: &[&str],
        #[case] pid: Option<i64>,
        #[case] expected: Result<(Option<Vec<i64>>, bool), Failure>,
    ) {
        let inputs = FakeInputs {
            posixly_correct: false,
            pid,
            case_folding: CaseFolding::Ascii,
        };
        let expected = expected.map(|(pids, opened_pid_file)| Settings {
            filters: Filters {
                pids: pids.map(|pids| pids.into_iter().map(super::pid_id).collect()),
                ..Filters::default()
            },
            opened_pid_file,
            ..initial()
        });

        assert_eq!(
            outcome(parse_with(Mode::Pgrep, arguments, &inputs)),
            expected
        );
    }

    // In a Turkish locale, procps-ng's `strcasecmp` does not match `i` with
    // `I`, so `-int` is not a signal and getopt reads it as `-i -n -t`.
    #[rstest]
    #[case::signal_option(&["pkill", "-int", "foo"], Ok(&["pkill", "-i", "-n", "-t", "foo"][..]))]
    #[case::signal_value(&["pkill", "--signal", "int", "foo"], Err(Failure::from(PgrepError::UnknownSignal("int".into()))))]
    #[case::upper_case(&["pkill", "-INT", "foo"], Ok(&["pkill", "--signal", "INT", "foo"][..]))]
    fn a_turkish_locale_reads_lower_case_i_as_procps_ng_reads_it(
        #[case] arguments: &[&str],
        #[case] expected: Result<&[&str], Failure>,
    ) {
        let turkish = FakeInputs {
            case_folding: CaseFolding::TurkishUtf8,
            ..INPUTS
        };

        assert_eq!(
            outcome(parse_with(Mode::Pkill, arguments, &turkish)),
            expected.and_then(|same| outcome(parse(Mode::Pkill, same)))
        );
    }

    #[rstest]
    #[case::permuted(false, Ok(Report::Count))]
    #[case::posixly_correct(true, Err(message("only one pattern can be provided")))]
    fn posixly_correct_ends_the_options_at_the_first_operand(
        #[case] posixly_correct: bool,
        #[case] expected: Result<Report, Failure>,
    ) {
        let inputs = FakeInputs {
            posixly_correct,
            pid: None,
            case_folding: CaseFolding::Ascii,
        };
        let expected = expected.map(|report| Settings {
            output: Output {
                report,
                ..Output::default()
            },
            ..with_pattern()
        });

        assert_eq!(
            outcome(parse_with(Mode::Pgrep, &["pgrep", "x", "-c"], &inputs)),
            expected
        );
    }

    #[rstest]
    #[case::short(&["pgrep", "-t", "-p=x"])]
    #[case::long(&["pgrep", "--terminal", "-p=x"])]
    fn an_option_s_value_is_not_split_at_its_equals_sign(
        #[case] arguments: &[&str],
    ) -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            options(Mode::Pgrep, arguments)?,
            Settings {
                filters: Filters {
                    terminals: Some(vec![OsString::from("-p=x")]),
                    ..Filters::default()
                },
                ..initial()
            }
        );

        Ok(())
    }

    #[rstest]
    #[case::alone(&["pgrep", "-d=x", "y"], Report::List)]
    #[case::clustered(&["pgrep", "-cd=x", "y"], Report::Count)]
    fn an_attached_value_keeps_its_equals_sign(
        #[case] arguments: &[&str],
        #[case] report: Report,
    ) -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            options(Mode::Pgrep, arguments)?,
            Settings {
                output: Output {
                    report,
                    delimiter: OsString::from("=x"),
                    ..Output::default()
                },
                pattern: Some(OsString::from("y")),
                ..initial()
            }
        );

        Ok(())
    }

    #[rstest]
    #[case::number("-O5", 5)]
    #[case::zero("--older=0", 0)]
    #[case::maximum("-O2147483647", 2_147_483_647)]
    fn older_accepts_complete_ages(
        #[case] argument: &str,
        #[case] age: u32,
        #[values(Mode::Pgrep, Mode::Pkill)] mode: Mode,
    ) -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            options(mode, &[mode.name(), argument])?.filters.older,
            Some(age)
        );
        Ok(())
    }

    #[rstest]
    #[case::one("4", Ok(vec!["4"]))]
    #[case::empty_elements(",4,,5,", Ok(vec!["4", "5"]))]
    #[case::only_a_comma(",", Err(message("invalid empty list")))]
    #[case::only_commas(",,", Err(message("invalid empty list")))]
    #[case::empty("", Err(Failure::Usage))]
    fn a_list_is_split_as_split_list_splits_it(
        #[case] value: &str,
        #[case] expected: Result<Vec<&str>, Failure>,
    ) {
        let outcome = list(value.as_ref(), |element| Ok(element.to_owned())).map_err(Failure::from);
        let expected = expected.map(|elements| elements.into_iter().map(OsString::from).collect());

        assert_eq!(outcome, expected);
    }

    #[rstest]
    #[case::signed("-12", Some(-12))]
    #[case::sign_only("+", Some(0))]
    #[case::letters("1x", None)]
    #[case::largest("9223372036854775799", Some(9_223_372_036_854_775_799))]
    #[case::below_maximum("9223372036854775800", None)]
    fn a_strict_number_has_strict_atol_s_limits(
        #[case] value: &str,
        #[case] expected: Option<i64>,
    ) {
        assert_eq!(strict_number(value.as_ref()), expected);
    }
}
