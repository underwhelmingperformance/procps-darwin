// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Runs the procps-ng reference scenarios against this package's binaries and
//! compares each result with the golden file that procps-ng produced.
//!
//! Each scenario is a separate test. The expected result is the contents of
//! the golden file unless `differences` specifies both outcomes. `ADDITIONS`
//! lists the lines that this port appends to
//! procps-ng's standard output in some scenarios, and the test appends them to
//! the expected result.
//!
//! A scenario marked `pending` is for a tool that does not yet behave as
//! procps-ng does. Its test passes while the result differs, and fails once
//! the result matches, so that the mark is removed when the tool is ready.

use std::{collections::BTreeMap, io::Write, path::Path, process::ExitCode, sync::Arc};

use libtest_mimic::{Arguments, Failed, Trial};
use pretty_assertions::{Comparison, assert_eq};
use procps_harness::{FixtureEnd, Outcome, Runner, ScenarioFile};

#[derive(Debug, thiserror::Error)]
enum ReferenceError {
    #[error(transparent)]
    Harness(#[from] procps_harness::Error),
    #[error("cannot find this test's executable: {0}")]
    CurrentExe(std::io::Error),
    #[error("no reference scenario for the approved difference in {0}")]
    Unused(&'static str),
}

fn main() -> ExitCode {
    procps_harness::host(|| {
        let arguments = Arguments::from_args();

        match trials() {
            Ok(trials) => libtest_mimic::run(&arguments, trials).exit_code(),
            Err(error) => {
                let _ = writeln!(std::io::stderr().lock(), "reference: {error}");
                ExitCode::FAILURE
            }
        }
    })
}

fn trials() -> Result<Vec<Trial>, ReferenceError> {
    let harness = Path::new(env!("CARGO_MANIFEST_DIR")).join("../procps-harness");
    let tools = Path::new(env!("CARGO_BIN_EXE_pgrep"))
        .parent()
        .unwrap_or_else(|| Path::new("."));
    let host = std::env::current_exe().map_err(ReferenceError::CurrentExe)?;
    let runner = Arc::new(Runner::new(tools, host));
    let golden = harness.join("golden");

    let mut exceptions = differences(&golden)?;
    let trials = ScenarioFile::discover(&harness.join("scenarios"))?
        .into_iter()
        .map(|file| {
            let runner = Arc::clone(&runner);
            let path = file.golden_path(&golden);
            let kind = if file.scenario.is_pending() {
                "pending"
            } else {
                ""
            };

            let key = format!("{}/{}", file.tool, file.name);
            let difference = exceptions.remove(key.as_str());
            Trial::test(key, move || {
                compare(&runner, &file, &path, difference.as_ref())
            })
            .with_kind(kind)
        })
        .collect();

    if let Some((key, _)) = exceptions.pop_first() {
        return Err(ReferenceError::Unused(key));
    }

    Ok(trials)
}

/// The lines that this port adds to procps-ng's standard output, by tool and
/// scenario. In the output of `ps L`, the Darwin columns follow procps-ng's
/// specifiers. In the output of `top -O`, the Darwin fields follow
/// procps-ng's fields.
const ADDITIONS: [(&str, &str, &str); 2] = [
    (
        "ps",
        "list-specifiers",
        concat!(
            "arch         ARCH    \n",
            "csw          CSW     \n",
            "cycles       CYCLES  \n",
            "energy       ENERGY  \n",
            "footprint    FOOTPRIN\n",
            "instrs       INSTRS  \n",
            "maxfootprint MAXFOOTP\n",
            "wired        WIRED   \n",
        ),
    ),
    (
        "top",
        "list-fields",
        "ARCH\nCSW\nCYCLES\nENERGY\nFOOT\nINSTRS\nMAXFOOT\n",
    ),
];

struct Difference {
    linux: Outcome,
    darwin: Outcome,
}

fn running(fixtures: &[&str], stdout: &str) -> Outcome {
    Outcome {
        stdout: stdout.to_owned(),
        fixtures: fixtures
            .iter()
            .map(|id| ((*id).to_owned(), FixtureEnd::Running))
            .collect(),
        ..Outcome::default()
    }
}

fn interactive_colour(golden: &Path) -> Result<Difference, ReferenceError> {
    let linux = Outcome::read(&golden.join("top/interactive-colour.toml"))?;
    let mut darwin = linux.clone();
    let cursor = "colours 80x24 cursor 23,68 visible";
    let footer = format!(
        "|{:<80}|",
        "   'a' or 'w' to commit & change another, <Enter> to commit and end "
    );
    let local = format!(
        "|{:<80}|",
        "   Press <Enter> to commit the colour settings and return "
    );
    assert_eq!(linux.stdout.matches(cursor).count(), 12);
    assert_eq!(linux.stdout.matches(&footer).count(), 12);
    darwin.stdout = linux
        .stdout
        .replace(cursor, "colours 80x24 cursor 23,58 visible")
        .replace(&footer, &local);
    Ok(Difference { linux, darwin })
}

fn interactive_help(golden: &Path) -> Result<Difference, ReferenceError> {
    let linux = Outcome::read(&golden.join("top/interactive-help.toml"))?;
    let mut darwin = linux.clone();
    let (before, page) = linux
        .stdout
        .split_once("help 80x26 cursor 24,30 visible\n")
        .expect("the Linux help screen");
    let (help, after) = page
        .split_once("monitor 80x26 cursor")
        .expect("monitor after help");
    let rows: Vec<_> = help.lines().collect();
    assert_eq!(rows.len(), 26);
    let title = rows[..3].join("\n");
    let footer = rows[24];
    let blank = format!("|{:80}|\n", "");
    let commands = [
        "  h,?          Show this help",
        "  Enter,Space  Refresh the display",
        "  d,s          Set delay",
        "  <,>,R        Previous or next sort column; reverse sort order",
        "  M,N,P,T      Sort by memory, PID, CPU or time",
        "  f            Manage fields and select the sort field",
        "  Arrows,C     Scroll rows and columns; toggle coordinates",
        "  PgUp/PgDn    Scroll a page; Home/End go to the start or end",
        "  o,O,Ctrl-O   Filter by column (ignore or match case); list filters",
        "  u,U          Filter by effective user or any user",
        "  i,=          Toggle idle tasks; reset selection and filters",
        "  c,H,V        Toggle command lines, threads and forest view",
        "  x,y,z,Z      Highlight sort column or running tasks; toggle or edit colours",
        "  1,5,t,m      CPUs, core types, task states and memory",
        "  W            Write configuration",
        "  q            Quit",
    ]
    .map(|line| format!("|{line:80}|\n"))
    .concat();
    darwin.stdout = format!(
        "{before}help 80x26 cursor 20,30 visible\n{title}\n{commands}{blank}{footer}\n{}monitor 80x26 cursor{after}",
        blank.repeat(5)
    );
    Ok(Difference { linux, darwin })
}

fn differences(golden: &Path) -> Result<BTreeMap<&'static str, Difference>, ReferenceError> {
    let one = |text: &str| running(&["a1"], text);
    let both = |text: &str| running(&["a1", "b1"], text);
    let header = "  PID COMMAND\n";
    let alpha = "{a1} harness-alpha\n";
    let beta = "{b1} harness-beta\n";
    let thread = "    - -\n";
    let group = format!("{alpha}{}", thread.repeat(3));
    let usage = Outcome::read(&golden.join("pkill/help.toml"))?.stdout;
    let unknown = |signal: &str| Outcome {
        status: 2,
        stderr: format!("Unknown signal \"{signal}\".{usage}"),
        ..Outcome::default()
    };

    Ok(BTreeMap::from([
        ("top/interactive-colour", interactive_colour(golden)?),
        ("top/interactive-help", interactive_help(golden)?),
        (
            "ps/threads-quick-pid-repeated",
            Difference {
                linux: both(&format!(
                    "{header}{}{beta}{}",
                    alpha.repeat(3),
                    alpha.repeat(3)
                )),
                darwin: both(&format!(
                    "{header}{}{beta}{}",
                    alpha.repeat(6),
                    alpha.repeat(3)
                )),
            },
        ),
        (
            "ps/threads-bsd-m-quick-pid-repeated",
            Difference {
                linux: both(&format!(
                    "{header}{alpha}{}{beta}{thread}",
                    thread.repeat(6)
                )),
                darwin: both(&format!("{header}{group}{group}{beta}{thread}{group}")),
            },
        ),
        (
            "ps/threads-sorted",
            Difference {
                linux: both(
                    "  PID NLWP COMMAND\n{b1}    1 harness-beta\n{a1}    3 harness-alpha\n",
                ),
                darwin: both(
                    &[
                        "  PID NLWP COMMAND\n{b1}    1 harness-beta\n",
                        &"{a1}    3 harness-alpha\n".repeat(3),
                    ]
                    .concat(),
                ),
            },
        ),
        (
            "ps/threads-bsd-m-sorted",
            Difference {
                linux: one("  PID STAT COMMAND\n{a1} -    harness-alpha\n"),
                darwin: one(&[
                    "  PID STAT COMMAND\n{a1} -    harness-alpha\n",
                    &"    - Sl   -\n".repeat(3),
                ]
                .concat()),
            },
        ),
        (
            "ps/signal-names-with-thread-rows",
            Difference {
                linux: Outcome {
                    status: 1,
                    stderr: "ps:src/ps/display.c:252: please report this bug\n".to_owned(),
                    ..one("")
                },
                darwin: one("  PID CAUGHT\n{a1} -\n    - HUP,BUS,SEGV,TERM\n"),
            },
        ),
        (
            "pkill/signal-option-before-signal-value",
            Difference {
                linux: unknown("harness-alpha"),
                darwin: unknown("-9"),
            },
        ),
    ]))
}

fn compare(
    runner: &Runner,
    file: &ScenarioFile,
    golden: &Path,
    difference: Option<&Difference>,
) -> Result<(), Failed> {
    let mut expected = Outcome::read(golden)?;

    if let Some(difference) = difference {
        if file.scenario.is_pending() || difference.linux == difference.darwin {
            return Err("a permanent difference must be distinct and not pending".into());
        }
        if expected != difference.linux {
            return Err(Comparison::new(&difference.linux, &expected).into());
        }
        expected.clone_from(&difference.darwin);
    }

    for (_, _, lines) in ADDITIONS
        .iter()
        .filter(|(tool, name, _)| *tool == file.tool && *name == file.name)
    {
        expected.stdout.push_str(lines);
    }

    let actual = runner.run(&file.scenario)?;

    match (file.scenario.is_pending(), expected == actual) {
        (false, true) | (true, false) => Ok(()),
        (false, false) => Err(Comparison::new(&expected, &actual).into()),
        (true, true) => {
            Err("the result matches procps-ng, so remove `pending` from the scenario".into())
        }
    }
}
