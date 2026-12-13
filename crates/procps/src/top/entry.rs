// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.7 src/top/top.c (`main`, `parse_args` and
// `signals_set`) and src/top/top_nls.c.

use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

use darwin_proc::{CalendarTime, Locale, Pid, SignalResponse};
use procps_core::{Charset, SourceChoice};

use crate::{
    output::Output,
    system::{Host, System},
    top::{
        batch::{self, Sleep},
        config::Config,
        config_file::ConfigFile,
        error::TopError,
        fields::Field,
        frame::Invocation,
        options::{Command, Mode, Options},
        parser::{self, Context},
        terminfo::{self, Capabilities},
    },
};

/// procps-ng's usage text (`HELP_cmdline_fmt`), around the name that `top`
/// was run as.
const USAGE: [&str; 2] = [
    "\nUsage:\n ",
    " [options]\n\
     \n\
     Options:\n \
     -A, --apply-defaults            if present, ignore config file(s)\n \
     -b, --batch-mode                run in non-interactive batch mode\n \
     -c, --cmdline-toggle            reverse last remembered 'c' state\n \
     -d, --delay =SECS [.TENTHS]     iterative delay as SECS [.TENTHS]\n \
     -E, --scale-summary-mem =SCALE  set mem as: k,m,g,t,p,e for SCALE\n \
     -e, --scale-task-mem =SCALE     set mem with: k,m,g,t,p for SCALE\n \
     -H, --threads-show              show tasks plus all their threads\n \
     -i, --idle-toggle               reverse last remembered 'i' state\n \
     -n, --iterations =NUMBER        exit on maximum iterations NUMBER\n \
     -O, --list-fields               output all field names, then exit\n \
     -o, --sort-override =FIELD      force sorting on this named FIELD\n \
     -p, --pid =PIDLIST              monitor only the tasks in PIDLIST\n \
     -S, --accum-time-toggle         reverse last remembered 'S' state\n \
     -s, --secure-mode               run with secure mode restrictions\n \
     -U, --filter-any-user =USER     show only processes owned by USER\n \
     -u, --filter-only-euser =USER   show only processes owned by USER\n \
     -w, --width [=COLUMNS]          change print width [,use COLUMNS]\n \
     -1, --single-cpu-toggle         reverse last remembered '1' state\n\
     \n \
     -h, --help                      display this help text, then exit\n \
     -V, --version                   output version information & exit\n\
     \n\
     For more details see top(1).\n",
];

/// The usage text for `program`, which `-h` prints.
fn usage(program: &OsStr) -> Vec<u8> {
    [USAGE[0].as_bytes(), program.as_bytes(), USAGE[1].as_bytes()].concat()
}

/// The field names, one on each line, which `-O` prints: procps-ng's, and
/// then this project's Darwin fields.
fn field_names() -> Vec<u8> {
    Field::ALL
        .iter()
        .flat_map(|field| [field.spec().name.as_bytes(), b"\n"].concat())
        .collect()
}

/// The signals for which procps-ng's `top` installs `sig_endpgm`, which
/// ends `top` with status 0.
const ENDING: [libc::c_int; 7] = [
    libc::SIGALRM,
    libc::SIGINT,
    libc::SIGPIPE,
    libc::SIGQUIT,
    libc::SIGTERM,
    libc::SIGUSR1,
    libc::SIGUSR2,
];

/// The signals for which procps-ng's `top` installs `sig_abexit`, which
/// reports the signal and then takes its default action. Linux has no
/// `SIGEMT` or `SIGINFO`, so Darwin's keep their default actions.
const ABNORMAL: [libc::c_int; 13] = [
    libc::SIGILL,
    libc::SIGTRAP,
    libc::SIGABRT,
    libc::SIGBUS,
    libc::SIGFPE,
    libc::SIGSEGV,
    libc::SIGSYS,
    libc::SIGURG,
    libc::SIGXCPU,
    libc::SIGXFSZ,
    libc::SIGVTALRM,
    libc::SIGPROF,
    libc::SIGIO,
];

/// What `top` does for each signal that procps-ng's `signals_set` catches.
/// `program` is the name that `top` was run as, without its directory.
fn responses(program: &OsStr) -> Vec<(libc::c_int, SignalResponse)> {
    let ending = ENDING.iter().map(|&signal| {
        (
            signal,
            SignalResponse::Exit {
                message: Vec::new(),
                status: 0,
            },
        )
    });
    let abnormal = ABNORMAL.iter().map(|&signal| {
        let message = [
            format!(
                "\tsignal {signal} ({}) was caught by ",
                crate::signal::name(signal).unwrap_or("-")
            )
            .as_bytes(),
            program.as_bytes(),
            b", please\n\tsend bug reports to <procps@freelists.org>\n",
        ]
        .concat();

        (signal, SignalResponse::Default { message })
    });

    ending.chain(abnormal).collect()
}

fn interactive(
    system: &dyn System,
    read: &dyn Fn(&OsStr, u64) -> Option<Vec<u8>>,
    stdin_is_terminal: impl FnOnce() -> bool,
) -> Result<Capabilities, TopError> {
    let caps = terminfo::load(system, read).ok_or(TopError::UnknownTerminal)?;
    if !stdin_is_terminal() {
        return Err(TopError::NoTerminal);
    }
    Ok(caps)
}

/// Shows tasks with `options`, and returns the exit status.
fn run(
    options: &Options,
    program: &OsStr,
    system: &dyn System,
    file: ConfigFile,
    output: &mut Output,
) -> Result<(), TopError> {
    let invocation = Invocation {
        program,
        euid: rustix::process::geteuid().as_raw(),
        egid: rustix::process::getegid().as_raw(),
        charset: Charset::from_codeset(Locale::current().codeset()),
        calendar: CalendarTime::local,
        system,
    };
    if options.mode == Mode::Interactive {
        let caps = interactive(system, &terminfo::read_prefix, || {
            rustix::termios::isatty(io::stdin())
        })?;
        return super::interactive::run(
            options,
            &invocation,
            &caps,
            responses(program),
            file,
            &mut output.interactive()?,
        );
    }

    // procps-ng ignores a hang-up in batch mode, so that `top` can run
    // under `nohup`.
    if let Err(error) = darwin_proc::ignore_signal(libc::SIGHUP) {
        tracing::warn!(%error, "cannot ignore SIGHUP");
    }

    let source = SourceChoice::current().choose()?;

    batch::run(
        options,
        &invocation,
        &source,
        &mut Sleep,
        output.streams().0,
    )?;

    Ok(())
}

fn command(
    arguments: Vec<OsString>,
    program: &OsStr,
    system: &dyn System,
) -> Result<(Command, ConfigFile), TopError> {
    let context = Context {
        system,
        myself: Pid::current().as_raw(),
        restrictions: parser::Restrictions::read(
            rustix::process::getuid().as_raw(),
            terminfo::read_prefix(OsStr::new("/etc/toprc"), parser::Restrictions::LIMIT).as_deref(),
        ),
    };
    let mut file = ConfigFile::discover(program, system)?;
    let initial = match file.bytes.take() {
        Some(bytes) => {
            let config = Config::decode(&bytes).map_err(|reason| TopError::Config {
                path: file.source.clone(),
                reason,
            })?;
            Options::from(config)
        }
        None => Options::default(),
    };
    Ok((parser::parse(arguments, &context, initial)?, file))
}

/// Runs `top` with the process's arguments, and returns its exit status.
///
/// ```no_run
/// fn main() -> std::process::ExitCode {
///     procps::top::entry()
/// }
/// ```
pub fn entry() -> ExitCode {
    darwin_proc::restore_inherited_state();
    darwin_proc::duplicate_standard_error();
    crate::observability::init();

    // procps-ng sets the locale first, so that its messages and the escaping
    // of command lines follow it.
    let _ = darwin_proc::set_locale(c"");

    let arguments: Vec<OsString> = std::env::args_os().collect();
    let program = crate::program_name(&arguments, "top");
    let argument_zero = arguments.first().cloned().unwrap_or_else(|| "top".into());

    // procps-ng ignores a failure to install its handlers, as `top` does.
    let host = Host::new();
    let command = command(arguments, &program, &host);
    if !matches!(&command, Ok((Command::Run(options), _)) if options.mode == Mode::Interactive)
        && let Err(error) = darwin_proc::catch_signals(responses(&program))
    {
        tracing::warn!(%error, "cannot install the signal handlers");
    }
    let mut output = Output::with_duplicated_standard_error();
    let (stdout, _) = output.streams();

    // A failed write is reported when `top` closes its output, as
    // procps-ng's `close_stdout` reports it.
    let result = match command {
        Ok((Command::Help, _)) => {
            let _ = stdout.write_all(&usage(&program));
            Ok(())
        }
        Ok((Command::Version, _)) => {
            let _ = stdout.write_all(&crate::program::version(&program));
            Ok(())
        }
        Ok((Command::ListFields, _)) => {
            let _ = stdout.write_all(&field_names());
            Ok(())
        }
        Ok((Command::Run(options), file)) => run(&options, &program, &host, file, &mut output),
        Err(error) => Err(error),
    };
    let status = match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(TopError::Terminal(_)) if output.stdout_failed() => ExitCode::SUCCESS,
        Err(error) => error.report(&argument_zero, &program, output.streams().1),
    };

    match output.close() {
        Ok(()) => status,
        Err(failure) => TopError::from(failure).report(&argument_zero, &program, &mut io::stderr()),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use darwin_proc::SignalResponse;
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{field_names, interactive, responses, usage};
    use crate::{system::testing::FakeSystem, top::terminfo::tests::legacy};

    #[test]
    fn the_usage_text_is_procps_ng_s() {
        let text = String::from_utf8_lossy(&usage("top".as_ref())).into_owned();

        assert_eq!(
            (
                text.lines().take(5).collect::<Vec<_>>(),
                text.lines().last(),
                text.lines().count()
            ),
            (
                vec!["", "Usage:", " top [options]", "", "Options:",],
                Some("For more details see top(1)."),
                28
            )
        );
    }

    #[test]
    fn the_field_list_ends_with_the_darwin_fields() {
        let names = String::from_utf8_lossy(&field_names()).into_owned();
        let names: Vec<&str> = names.lines().collect();

        assert_eq!(
            (names.len(), &names[..3], &names[75..]),
            (
                88,
                &["PID", "PPID", "UID"][..],
                &[
                    "%CUC", "nsCGROUP", "nsTIME", "CLS", "Docker", "nFD", "ARCH", "CSW", "CYCLES",
                    "ENERGY", "FOOT", "INSTRS", "MAXFOOT"
                ][..]
            )
        );
    }

    #[test]
    fn top_ends_on_procps_ng_s_signals() {
        let responses = responses("top".as_ref());
        let exit = SignalResponse::Exit {
            message: Vec::new(),
            status: 0,
        };

        assert_eq!(
            (
                responses.len(),
                responses
                    .iter()
                    .find(|(signal, _)| *signal == libc::SIGPIPE),
                responses
                    .iter()
                    .find(|(signal, _)| *signal == libc::SIGSEGV)
                    .map(|(_, response)| response.clone()),
            ),
            (
                20,
                Some(&(libc::SIGPIPE, exit)),
                Some(SignalResponse::Default {
                    message: b"\tsignal 11 (SEGV) was caught by top, please\n\
                               \tsend bug reports to <procps@freelists.org>\n"
                        .to_vec()
                }),
            )
        );
    }

    #[rstest]
    #[case::no_terminal_variable(&[], &[], true, "UnknownTerminal")]
    #[case::unknown_terminal(&[("TERM", "nosuchterm")], &[], true, "UnknownTerminal")]
    #[case::no_terminal_on_input(
        &[("TERM", "xterm")],
        &["/usr/share/terminfo/78/xterm"],
        false,
        "NoTerminal"
    )]
    #[case::terminal(
        &[("TERM", "xterm")],
        &["/usr/share/terminfo/78/xterm"],
        true,
        "ready"
    )]
    fn interactive_mode_needs_a_terminfo_entry_and_a_terminal(
        #[case] variables: &[(&'static str, &'static str)],
        #[case] files: &[&'static str],
        #[case] stdin_is_terminal: bool,
        #[case] expected: &str,
    ) {
        let system = FakeSystem {
            variables: variables.iter().copied().collect(),
            ..FakeSystem::default()
        };
        let read = |path: &OsStr, _: u64| files.contains(&path.to_str()?).then(|| legacy(&[0, 1]));

        assert_eq!(
            interactive(&system, &read, || stdin_is_terminal)
                .map_or_else(|error| format!("{error:?}"), |_| "ready".to_owned()),
            expected
        );
    }
}
