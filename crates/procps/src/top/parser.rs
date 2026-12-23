// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.7 src/top/top.c.

use std::{
    ffi::{OsStr, OsString},
    num::NonZeroU32,
    os::unix::ffi::OsStrExt,
    time::Duration,
};

use darwin_proc::Pid;

use crate::{
    c_number::{Base, strtol, whole_strtoul},
    system::System,
    top::{
        config::Config,
        error::{TopError, UsageError},
        fields::Field,
        getopt::{Found, Getopt, HasArgument, LongOption},
        number::make_float,
        options::{
            Command, Filter, Mode, Options, Scale, Tasks, UserFilter, UserMatch, Width, WindowFlags,
        },
    },
};

/// procps-ng's short options (`sopts`).
const SHORT: &[u8] = b"Abcd:E:e:Hhin:Oo:p:SsU:u:Vw::1";

/// A long option, which returns the short option `value`.
const fn long(name: &'static str, has_argument: HasArgument, value: u8) -> LongOption {
    LongOption {
        name,
        has_argument,
        value,
    }
}

/// procps-ng's long options, in its order (`lopts`).
const LONG: &[LongOption] = &[
    long("apply-defaults", HasArgument::No, b'A'),
    long("batch-mode", HasArgument::No, b'b'),
    long("cmdline-toggle", HasArgument::No, b'c'),
    long("delay", HasArgument::Required, b'd'),
    long("scale-summary-mem", HasArgument::Required, b'E'),
    long("scale-task-mem", HasArgument::Required, b'e'),
    long("threads-show", HasArgument::No, b'H'),
    long("help", HasArgument::No, b'h'),
    long("idle-toggle", HasArgument::No, b'i'),
    long("iterations", HasArgument::Required, b'n'),
    long("list-fields", HasArgument::No, b'O'),
    long("sort-override", HasArgument::Required, b'o'),
    long("pid", HasArgument::Required, b'p'),
    long("accum-time-toggle", HasArgument::No, b'S'),
    long("secure-mode", HasArgument::No, b's'),
    long("filter-any-user", HasArgument::Required, b'U'),
    long("filter-only-euser", HasArgument::Required, b'u'),
    long("version", HasArgument::No, b'V'),
    long("width", HasArgument::Optional, b'w'),
    long("single-cpu-toggle", HasArgument::No, b'1'),
];

/// The most pids that `-p` accepts (`MONPIDMAX`).
const MONPIDMAX: usize = 20;

/// The narrowest width that `-w` accepts (`W_MIN_COL`).
const MINIMUM_COLUMNS: f32 = 3.0;

/// The widest width that `-w` accepts (`SCREENMAX`).
const MAXIMUM_COLUMNS: f32 = 512.0;

/// What the parser reads from outside the command line.
pub(crate) struct Context<'a> {
    /// The users and the environment.
    pub(crate) system: &'a dyn System,
    /// The pid of `top` itself, which `-p 0` selects.
    pub(crate) myself: i32,
    pub(crate) restrictions: Restrictions,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum Restrictions {
    #[default]
    None,
    Secure(Duration),
}

impl Restrictions {
    // configs_reads uses two fgets calls with SMLBUFSIZ (128).
    pub(crate) const LIMIT: u64 = 254;

    pub(crate) fn read(uid: u32, file: Option<&[u8]>) -> Self {
        let Some(bytes) = file.filter(|bytes| uid != 0 && !bytes.is_empty()) else {
            return Self::None;
        };
        let first = bytes
            .iter()
            .take(127)
            .position(|&b| b == b'\n')
            .map_or(127, |n| n + 1);
        let seconds = bytes.get(first..).and_then(|line| {
            let end = line
                .iter()
                .take(127)
                .position(|&b| b == b'\n')
                .unwrap_or(line.len().min(127));
            super::number::strtof(&line[..end])
        });
        let interval = seconds
            .and_then(|(s, _)| delay(s))
            .unwrap_or_else(|| Options::default().delay);
        Self::Secure(interval)
    }

    fn apply(self, mut options: Options) -> Options {
        if let Self::Secure(interval) = self {
            options.secure = true;
            options.delay = interval;
        }
        options
    }
}

/// The unit that the first character of `argument` selects from `units`, if
/// `argument` is one character, as `-E` and `-e` read it.
fn scale(argument: &[u8], units: &[u8]) -> Option<Scale> {
    const SCALES: [Scale; 6] = [
        Scale::Kibibytes,
        Scale::Mebibytes,
        Scale::Gibibytes,
        Scale::Tebibytes,
        Scale::Pebibytes,
        Scale::Exbibytes,
    ];

    let [unit] = argument else {
        return None;
    };
    let index = units
        .iter()
        .position(|&known| known == unit.to_ascii_lowercase())?;

    SCALES.get(index).copied()
}

/// Adds the pids of the list `argument` to `pids`, as procps-ng's `-p`
/// reads them. A pid of 0 is `myself`, and a pid that is already in `pids`
/// is left out.
fn add_pids(pids: &mut Vec<Pid>, argument: &[u8], myself: i32) -> Result<(), UsageError> {
    let mut rest = argument;

    loop {
        if pids.len() >= MONPIDMAX {
            return Err(UsageError::PidLimit(MONPIDMAX));
        }

        let bad = || UsageError::Pid(OsStr::from_bytes(rest).to_owned());

        // `sscanf` with `%d` reads a `long` and stores it in an `int`.
        #[expect(
            clippy::cast_possible_truncation,
            reason = "glibc's sscanf truncates the long to an int"
        )]
        let pid = strtol(rest, Base::Decimal)
            .map(|number| number.value as i32)
            .ok_or_else(bad)?;

        if pid < 0 || rest.iter().any(|byte| b"+-.".contains(byte)) {
            return Err(bad());
        }

        let pid = Pid::from(if pid == 0 { myself } else { pid });

        if !pids.contains(&pid) {
            pids.push(pid);
        }

        let Some(comma) = rest.iter().position(|&byte| byte == b',') else {
            return Ok(());
        };

        rest = &rest[comma + 1..];

        if rest.is_empty() {
            return Ok(());
        }
    }
}

/// The user that `argument` selects, as procps-ng's `user_certify` reads
/// it: a user ID in C's notation for `strtoul` with base 0, or a user name,
/// after an optional `!` that excludes the user.
pub(super) fn user_filter(
    argument: &[u8],
    matching: UserMatch,
    system: &dyn System,
) -> Result<UserFilter, UsageError> {
    let (include, user) = match argument.strip_prefix(b"!") {
        Some(user) => (false, user),
        None => (true, argument),
    };

    // A user ID that has no user is accepted, for a user from outside a
    // chroot.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "procps-ng casts the unsigned long to a uid_t"
    )]
    let uid = match whole_strtoul(user, Base::Prefixed) {
        Some(uid) => uid as u32,
        None => system
            .user(OsStr::from_bytes(user))
            .ok_or(UsageError::InvalidUser)?,
    };

    Ok(UserFilter {
        uid,
        matching,
        include,
    })
}

/// What an option leaves the parser to do.
enum Outcome {
    /// Read the next option.
    Next,
    /// Stop with this command.
    Done(Command),
}

/// The state of procps-ng's `parse_args`.
struct Parser<'a, 'c> {
    getopt: Getopt,
    options: Options,
    /// `-d`, which procps-ng checks against secure mode after the loop.
    delay: Option<Duration>,
    context: &'a Context<'c>,
}

impl Parser<'_, '_> {
    /// The value of an option, after procps-ng's fixes for `getopt_long`
    /// (`GETOPTFIX_NO` is not defined): an option without an argument takes
    /// the next argument when it does not start with `-`, a `=` before a
    /// value is skipped, and an empty value takes the next argument.
    fn value(
        &mut self,
        character: u8,
        argument: Option<OsString>,
    ) -> Result<Option<OsString>, UsageError> {
        let next_is_value = self
            .getopt
            .argument(self.getopt.index())
            .is_some_and(|next| next.as_bytes().first() != Some(&b'-'));
        let value = match argument {
            None if next_is_value => self.getopt.take(),
            argument => argument,
        };
        let Some(value) = value else {
            return Ok(None);
        };
        let value = value
            .as_bytes()
            .strip_prefix(b"=")
            .map_or_else(|| value.clone(), |rest| OsStr::from_bytes(rest).to_owned());

        if !value.is_empty() {
            return Ok(Some(value));
        }

        self.getopt
            .take()
            .map(Some)
            .ok_or(UsageError::MissingArgument(character))
    }

    /// Applies an option that takes no value, or returns `None` if
    /// `character` takes one.
    fn flag(&mut self, character: u8) -> Option<Result<Outcome, TopError>> {
        let options = &mut self.options;
        let flags = &mut options.window.flags;

        match character {
            b'1' => {
                flags.insert(WindowFlags::VIEW_STATES);
                flags.remove(WindowFlags::VIEW_CPUNOD);
                flags.toggle(WindowFlags::VIEW_CPUSUM);
                options.window.combine_cpus = 0;
                if let Some(config) = &mut options.saved {
                    let window = &mut config.windows[config.current];
                    window.core_types = 0;
                    window.cores_vs_cpus = false;
                }
            }
            b'A' => return Some(self.defaults()),
            b'b' => options.mode = Mode::Batch,
            b'c' => flags.toggle(WindowFlags::SHOW_CMDLIN),
            b'H' => options.tasks = Tasks::Threads,
            b'h' => return Some(Ok(Outcome::Done(Command::Help))),
            b'i' => {
                flags.toggle(WindowFlags::SHOW_IDLEPS);
                options.window.max_tasks = 0;
            }
            b'O' => return Some(Ok(Outcome::Done(Command::ListFields))),
            b'S' => flags.toggle(WindowFlags::SHOW_CTIMES),
            b's' => options.secure = true,
            b'V' => return Some(Ok(Outcome::Done(Command::Version))),
            _ => return None,
        }

        Some(Ok(Outcome::Next))
    }

    /// `-A`: procps-ng's defaults, without the configuration files. procps-ng
    /// refuses it with other arguments, and its message quotes the argument
    /// before `optind`, which is `argv[0]` when `-A` starts a cluster. `-A`
    /// replaces only procps-ng's `Rc`, so the options of the same cluster that
    /// set the globals `Batch`, `Thread_mode` and `Secure_mode` keep their
    /// effect.
    fn defaults(&self) -> Result<Outcome, TopError> {
        if self.getopt.count() > 2 {
            let named = self
                .getopt
                .argument(self.getopt.index().saturating_sub(1))
                .cloned()
                .unwrap_or_default();

            return Err(UsageError::Alone(named).into());
        }

        Ok(Outcome::Done(Command::Run(Options {
            mode: self.options.mode,
            tasks: self.options.tasks,
            secure: self.options.secure,
            delay: if self.options.secure {
                self.options.delay
            } else {
                Options::default().delay
            },
            saved: self.options.saved.as_ref().map(|config| {
                Box::new(Config {
                    trailing: config.trailing.clone(),
                    ..Config::default()
                })
            }),
            ..Options::default()
        })))
    }

    /// Applies an option that takes a value.
    fn valued(&mut self, character: u8, value: Option<&OsStr>) -> Result<(), TopError> {
        let text = value.map_or(&[][..], OsStr::as_bytes);
        let owned = || value.map_or_default(OsStr::to_owned);
        let options = &mut self.options;

        match character {
            b'd' => {
                let seconds = make_float(text, false);
                if seconds.is_some_and(|s| s < 0.0) {
                    return Err(UsageError::NegativeDelay.into());
                }

                let interval = seconds
                    .and_then(delay)
                    .ok_or_else(|| UsageError::Delay(owned()))?;
                self.delay = Some(interval);
            }
            b'E' => {
                options.summary_scale =
                    scale(text, b"kmgtpe").ok_or_else(|| UsageError::Scale(owned()))?;
            }
            b'e' => {
                options.task_scale =
                    scale(text, b"kmgtp").ok_or_else(|| UsageError::Scale(owned()))?;
            }
            b'n' => {
                let count = make_float(text, true)
                    .filter(|&count| count >= 1.0)
                    .ok_or_else(|| UsageError::Iterations(owned()))?;

                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "procps-ng converts the float to an int, and it is at least 1"
                )]
                let count = count as u32;

                options.iterations =
                    Some(NonZeroU32::new(count).ok_or_else(|| UsageError::Iterations(owned()))?);
            }
            b'o' => self.sort(text)?,
            b'p' => {
                if options.filter == Filter::All {
                    options.filter = Filter::Pids(Vec::new());
                }
                let Filter::Pids(pids) = &mut options.filter else {
                    return Err(UsageError::SelectionClash.into());
                };
                add_pids(pids, text, self.context.myself)?;
            }
            b'U' | b'u' => {
                if options.filter != Filter::All {
                    return Err(UsageError::SelectionClash.into());
                }

                let matching = if character == b'U' {
                    UserMatch::Any
                } else {
                    UserMatch::Effective
                };

                options.filter = Filter::User(user_filter(text, matching, self.context.system)?);
            }
            b'w' => options.width = width(value)?,
            _ => return Err(TopError::Getopt(Vec::new())),
        }

        Ok(())
    }

    /// `-o`: the field to sort by, after an optional `+` for high to low or
    /// `-` for low to high. It turns off the forest view.
    fn sort(&mut self, text: &[u8]) -> Result<(), UsageError> {
        let window = &mut self.options.window;
        let name = match text.first() {
            Some(b'+') => {
                window.flags.insert(WindowFlags::QSRT_NORMAL);
                &text[1..]
            }
            Some(b'-') => {
                window.flags.remove(WindowFlags::QSRT_NORMAL);
                &text[1..]
            }
            _ => text,
        };
        let field = Field::named(name)
            .ok_or_else(|| UsageError::UnknownField(OsStr::from_bytes(name).to_owned()))?;

        window.flags.remove(WindowFlags::SHOW_FOREST);
        window.sort = field;

        Ok(())
    }
}

/// The wait between frames for `seconds`, as procps-ng converts its `float`
/// into a `struct timespec`. The calculation of `tv_nsec` casts the whole
/// seconds to `int`, even for `/etc/toprc` values that bypass `mkfloat`.
pub(super) fn delay(seconds: f32) -> Option<Duration> {
    if !(0.0..f64::from(i32::MAX)).contains(&f64::from(seconds)) {
        return None;
    }

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "procps-ng converts the non-negative float to whole seconds and nanoseconds"
    )]
    let (whole, nanoseconds) = (seconds as u64, (seconds.fract() * 1_000_000_000.0) as u32);

    Some(Duration::new(whole, nanoseconds))
}

/// `-w`: without a number, the width of `COLUMNS` and the rows of `LINES`,
/// and otherwise a number of columns from 3 to 512.
fn width(value: Option<&OsStr>) -> Result<Width, UsageError> {
    let Some(value) = value else {
        return Ok(Width::Environment);
    };
    let columns = make_float(value.as_bytes(), true)
        .filter(|columns| (MINIMUM_COLUMNS..=MAXIMUM_COLUMNS).contains(columns))
        .ok_or_else(|| UsageError::Width(value.to_owned()))?;

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "procps-ng converts the float to an int, from 3 to 512"
    )]
    let columns = columns as usize;

    Ok(Width::Columns(columns))
}

/// Reads `top`'s command line, `arguments`, which start with `argv[0]`, as
/// procps-ng's `parse_args` reads it. procps-ng reads `toprc` first, and the
/// command-line options then override the defaults within the system
/// restrictions.
pub(crate) fn parse(
    arguments: Vec<OsString>,
    context: &Context<'_>,
    initial: Options,
) -> Result<Command, TopError> {
    let posixly_correct = context.system.variable("POSIXLY_CORRECT").is_some();
    let mut parser = Parser {
        getopt: Getopt::new(arguments, SHORT, LONG, posixly_correct),
        options: context.restrictions.apply(initial),
        delay: None,
        context,
    };

    loop {
        let (character, argument) = match parser.getopt.next() {
            Found::End => break,
            Found::Error(message) => return Err(TopError::Getopt(message)),
            Found::Option {
                character,
                argument,
            } => (character, argument),
        };
        let value = parser.value(character, argument)?;

        match parser.flag(character) {
            Some(outcome) => {
                if let Outcome::Done(command) = outcome? {
                    return Ok(command);
                }

                if let Some(value) = value {
                    return Err(UsageError::UnknownOption(value).into());
                }
            }
            None => parser.valued(character, value.as_deref())?,
        }
    }

    if let Some(extra) = parser.getopt.argument(parser.getopt.index()) {
        return Err(UsageError::UnknownOption(extra.clone()).into());
    }

    let mut options = parser.options;

    if let Some(interval) = parser.delay {
        if options.secure {
            return Err(UsageError::SecureDelay.into());
        }

        options.delay = interval;
    }

    Ok(Command::Run(options))
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, ffi::OsString, num::NonZeroU32, time::Duration};

    use assert_matches::assert_matches;
    use darwin_proc::Pid;
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{Context, delay, parse};
    use crate::{
        system::testing::FakeSystem,
        top::{
            error::{TopError, UsageError},
            fields::Field,
            options::{
                Command, Filter, Mode, Options, Scale, Tasks, UserFilter, UserMatch, Width,
                WindowFlags,
            },
        },
    };

    #[rstest]
    #[case::missing(None, 501, None)]
    #[case::empty(Some(""), 501, None)]
    #[case::first_line(Some("s"), 501, Some(1500))]
    #[case::empty_line(Some("\n"), 501, Some(1500))]
    #[case::system_delay(Some("s\n 0.75\n"), 501, Some(750))]
    #[case::zero(Some("s\n0"), 501, Some(0))]
    #[case::invalid(Some("s\ninvalid"), 501, Some(1500))]
    #[case::negative(Some("s\n-1"), 501, Some(1500))]
    #[case::non_finite(Some("s\ninf"), 501, Some(1500))]
    #[case::largest_whole_seconds(Some("s\n2147483520"), 501, Some(2_147_483_520_000))]
    #[case::int_overflow(Some("s\n2147483648"), 501, Some(1500))]
    #[case::large_exponent(Some("s\n1e30\n"), 501, Some(1500))]
    #[case::root(Some("s\n5\n"), 0, None)]
    fn restrictions_precede_the_command_line(
        #[case] file: Option<&str>,
        #[case] uid: u32,
        #[case] expected: Option<u64>,
    ) -> Result<(), TopError> {
        let restrictions = super::Restrictions::read(uid, file.map(str::as_bytes));
        let system = FakeSystem::default();
        let context = Context {
            system: &system,
            myself: MYSELF,
            restrictions,
        };
        let actual = parse(vec!["top".into()], &context, Options::default())?;
        assert_eq!(
            actual,
            run(|options| {
                if let Some(ms) = expected {
                    options.secure = true;
                    options.delay = Duration::from_millis(ms);
                }
            })
        );
        let delay = parse(
            vec!["top".into(), "-d0".into()],
            &context,
            Options::default(),
        );
        if expected.is_some() {
            assert_matches!(delay, Err(TopError::Usage(UsageError::SecureDelay)));
        } else {
            assert_eq!(delay?, run(|options| options.delay = Duration::ZERO));
        }
        Ok(())
    }

    #[rstest]
    #[case::normal("-A", false, 1500)]
    #[case::explicit_secure("-sA", true, 750)]
    fn defaults_keep_the_configured_delay_only_in_secure_mode(
        #[case] flag: &str,
        #[case] secure: bool,
        #[case] millis: u64,
    ) -> Result<(), TopError> {
        let system = FakeSystem::default();
        let context = Context {
            system: &system,
            myself: MYSELF,
            restrictions: super::Restrictions::None,
        };
        let initial = Options {
            delay: Duration::from_millis(750),
            task_scale: Scale::Gibibytes,
            ..Options::default()
        };
        assert_eq!(
            parse(vec!["top".into(), flag.into()], &context, initial)?,
            run(|options| {
                options.secure = secure;
                options.delay = Duration::from_millis(millis);
            })
        );
        Ok(())
    }

    #[test]
    fn defaults_reset_the_windows_but_keep_inspection_entries() -> Result<(), TopError> {
        use crate::top::config::Config;
        let system = FakeSystem::default();
        let context = Context {
            system: &system,
            myself: MYSELF,
            restrictions: super::Restrictions::None,
        };
        let trailing = b"\nfile\tEmpty\t/dev/null\n".to_vec();
        let saved = Config {
            current: 2,
            alternate: true,
            trailing: trailing.clone(),
            ..Config::default()
        };
        let reset = Config {
            trailing,
            ..Config::default()
        };
        assert_eq!(
            parse(
                vec!["top".into(), "-A".into()],
                &context,
                Options::from(saved)
            )?,
            Command::Run(Options::from(reset))
        );
        Ok(())
    }

    #[test]
    fn defaults_preserve_the_system_delay() -> Result<(), TopError> {
        let system = FakeSystem::default();
        let context = Context {
            system: &system,
            myself: MYSELF,
            restrictions: super::Restrictions::Secure(Duration::from_secs(5)),
        };
        assert_eq!(
            parse(
                vec!["top".into(), "-A".into()],
                &context,
                Options::default()
            )?,
            run(|options| {
                options.secure = true;
                options.delay = Duration::from_secs(5);
            })
        );
        Ok(())
    }

    /// The pid of `top` in the tests.
    const MYSELF: i32 = 4321;

    fn parsed_with(arguments: &[&str], system: &FakeSystem) -> Result<Command, TopError> {
        let arguments = std::iter::once("top")
            .chain(arguments.iter().copied())
            .map(OsString::from)
            .collect();
        let context = Context {
            system,
            myself: MYSELF,
            restrictions: super::Restrictions::None,
        };

        parse(arguments, &context, Options::default())
    }

    fn parsed(arguments: &[&str]) -> Result<Command, TopError> {
        parsed_with(arguments, &FakeSystem::default())
    }

    fn run(change: impl FnOnce(&mut Options)) -> Command {
        let mut options = Options::default();
        change(&mut options);

        Command::Run(options)
    }

    #[rstest]
    #[case::none(&[], run(|_| {}))]
    #[case::batch(&["-b", "-n", "2"], run(|options| {
        options.mode = Mode::Batch;
        options.iterations = NonZeroU32::new(2);
    }))]
    #[case::clustered(&["-bn1"], run(|options| {
        options.mode = Mode::Batch;
        options.iterations = NonZeroU32::new(1);
    }))]
    #[case::value_with_equals(&["-n=3", "-d=0.5"], run(|options| {
        options.iterations = NonZeroU32::new(3);
        options.delay = Duration::from_millis(500);
    }))]
    #[case::long_options(&["--batch-mode", "--iterations", "4", "--delay=2"], run(|options| {
        options.mode = Mode::Batch;
        options.iterations = NonZeroU32::new(4);
        options.delay = Duration::from_secs(2);
    }))]
    #[case::abbreviated(&["--it", "4"], run(|options| options.iterations = NonZeroU32::new(4)))]
    #[case::float_rounding(&["-d", "0.1"], run(|options| options.delay = Duration::from_millis(100)))]
    #[case::zero_delay(&["-d", "0"], run(|options| options.delay = Duration::ZERO))]
    #[case::comma_for_point(&["-d", "1,25"], run(|options| options.delay = Duration::from_millis(1_250)))]
    #[case::pids(&["-p", "10,20", "-p10", "-p", "0"], run(|options| {
        options.filter = Filter::Pids(vec![Pid::from(10), Pid::from(20), Pid::from(MYSELF)]);
    }))]
    #[case::sort(&["-o", "-PID"], run(|options| {
        options.window.flags.remove(WindowFlags::QSRT_NORMAL | WindowFlags::SHOW_FOREST);
        options.window.sort = Field::Pid;
    }))]
    #[case::toggles(&["-c", "-i", "-S", "-1", "-H", "-s"], run(|options| {
        options.window.flags.toggle(
            WindowFlags::SHOW_CMDLIN
                | WindowFlags::SHOW_IDLEPS
                | WindowFlags::SHOW_CTIMES
                | WindowFlags::VIEW_CPUSUM,
        );
        options.tasks = Tasks::Threads;
        options.secure = true;
    }))]
    #[case::scales(&["-E", "K", "-e", "p"], run(|options| {
        options.summary_scale = Scale::Kibibytes;
        options.task_scale = Scale::Pebibytes;
    }))]
    #[case::width_without_number(&["-w", "-b"], run(|options| {
        options.width = Width::Environment;
        options.mode = Mode::Batch;
    }))]
    #[case::width_separate(&["-w", "100"], run(|options| options.width = Width::Columns(100)))]
    #[case::width_long(&["--width=40"], run(|options| options.width = Width::Columns(40)))]
    #[case::user_id(&["-u", "0x10"], run(|options| {
        options.filter = Filter::User(UserFilter { uid: 16, matching: UserMatch::Effective, include: true });
    }))]
    #[case::excluded_user(&["-U", "!root"], run(|options| {
        options.filter = Filter::User(UserFilter { uid: 0, matching: UserMatch::Any, include: false });
    }))]
    #[case::exclude_without_name(&["-u", "!"], run(|options| {
        options.filter = Filter::User(UserFilter { uid: 0, matching: UserMatch::Effective, include: false });
    }))]
    #[case::help(&["-h", "-x"], Command::Help)]
    #[case::help_before_secure_delay_check(&["-s", "-d1", "-h"], Command::Help)]
    #[case::version(&["-V"], Command::Version)]
    #[case::fields(&["-O"], Command::ListFields)]
    #[case::defaults(&["-A"], run(|_| {}))]
    #[case::defaults_in_cluster(&["-Ab"], run(|_| {}))]
    #[case::defaults_after_globals(&["-bHsA"], run(|options| {
        options.mode = Mode::Batch;
        options.tasks = Tasks::Threads;
        options.secure = true;
    }))]
    #[case::defaults_after_window_options(&["-c1A"], run(|_| {}))]
    fn options_are_read_as_procps_ng_reads_them(
        #[case] arguments: &[&str],
        #[case] expected: Command,
    ) -> Result<(), TopError> {
        assert_eq!(parsed(arguments)?, expected);

        Ok(())
    }

    fn usage(error: UsageError) -> String {
        TopError::Usage(error).to_string()
    }

    #[rstest]
    #[case::invalid(&["-x"], "invalid option -- 'x'".to_owned())]
    #[case::missing(&["-n"], "option requires an argument -- 'n'".to_owned())]
    #[case::ambiguous(
        &["--i", "1"],
        "option '--i' is ambiguous; possibilities: '--idle-toggle' '--iterations'".to_owned()
    )]
    #[case::value_for_a_flag(&["-b", "5"], usage(UsageError::UnknownOption("5".into())))]
    #[case::operand(&["extra", "-b"], usage(UsageError::UnknownOption("extra".into())))]
    #[case::iterations(&["-n", "0"], usage(UsageError::Iterations("0".into())))]
    #[case::negative_delay(&["-d", "-1"], usage(UsageError::NegativeDelay))]
    #[case::bad_delay(&["-d", "abc"], usage(UsageError::Delay("abc".into())))]
    #[case::large_exponent(&["-d", "1e30"], usage(UsageError::Delay("1e30".into())))]
    #[case::empty_value(&["-d", "="], usage(UsageError::MissingArgument(b'd')))]
    #[case::scale(&["-E", "kk"], usage(UsageError::Scale("kk".into())))]
    #[case::task_scale(&["-e", "e"], usage(UsageError::Scale("e".into())))]
    #[case::field(&["-o", "+FOO"], usage(UsageError::UnknownField("FOO".into())))]
    #[case::clash(&["-p", "1", "-u", "root"], usage(UsageError::SelectionClash))]
    #[case::clash_reversed(&["-u", "root", "-p", "1"], usage(UsageError::SelectionClash))]
    #[case::two_users(&["-u", "root", "-U", "root"], usage(UsageError::SelectionClash))]
    #[case::unknown_user(&["-u", "nosuchuser"], usage(UsageError::InvalidUser))]
    #[case::bad_pid(&["-p", "1,abc"], usage(UsageError::Pid("abc".into())))]
    #[case::signed_pid(&["-p", "5,-6"], usage(UsageError::Pid("5,-6".into())))]
    #[case::empty_pid(&["-p", "1,,2"], usage(UsageError::Pid(",2".into())))]
    #[case::pid_limit(
        &["-p", "1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21"],
        usage(UsageError::PidLimit(20))
    )]
    #[case::narrow(&["-w", "2"], usage(UsageError::Width("2".into())))]
    #[case::wide(&["-w", "513"], usage(UsageError::Width("513".into())))]
    #[case::alone(&["-A", "-b"], usage(UsageError::Alone("-A".into())))]
    #[case::alone_in_cluster(&["-Ab", "x"], usage(UsageError::Alone("top".into())))]
    #[case::secure_delay(&["-d", "1", "-s"], usage(UsageError::SecureDelay))]
    #[case::secure_first(&["--secure-mode", "--delay=0"], usage(UsageError::SecureDelay))]
    #[case::secure_bad_delay(&["-s", "-dabc"], usage(UsageError::Delay("abc".into())))]
    fn errors_are_found_where_procps_ng_finds_them(
        #[case] arguments: &[&str],
        #[case] expected: String,
    ) {
        assert_matches!(
            parsed(arguments),
            Err(error) if error.to_string() == expected,
            "expected {expected:?}"
        );
    }

    #[test]
    fn posixly_correct_stops_at_the_first_operand() {
        let system = FakeSystem {
            variables: HashMap::from([("POSIXLY_CORRECT", "1")]),
            ..FakeSystem::default()
        };

        assert_matches!(
            parsed_with(&["extra", "-b"], &system),
            Err(TopError::Usage(UsageError::UnknownOption(extra))) if extra == "extra"
        );
    }
    #[test]
    fn the_delay_is_split_into_seconds_and_nanoseconds() {
        assert_eq!(
            (delay(1.5), delay(0.0), delay(2.25), delay(0.1)),
            (
                Some(Duration::new(1, 500_000_000)),
                Some(Duration::ZERO),
                Some(Duration::new(2, 250_000_000)),
                Some(Duration::new(0, 100_000_000)),
            )
        );
    }
}
