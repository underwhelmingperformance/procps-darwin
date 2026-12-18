// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Exercise the terminal runner with a scripted sequence of screen updates.

use std::{
    env,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};

use assert_matches::assert_matches;
use pretty_assertions::assert_eq;
use procps_harness::{Error, FixtureEnd, Outcome, Runner, Scenario, ScenarioFile};
use rstest::rstest;

const SESSION: &str = r#"
description = "a private terminal"
command = ["top", "-1", "-p", "{one}"]

[[fixture]]
name = "one"
comm = "harness-alpha"

[terminal]
rows = 4
columns = 12
steps = [{ resize = [3, 11] }, { enter = "exit" }]
"#;

#[test]
fn the_session_leader_supplies_a_controlling_terminal() -> Result<(), Box<dyn std::error::Error>> {
    let scenario: Scenario = SESSION.parse()?;
    assert_eq!(toml::to_string(&scenario)?.parse::<Scenario>()?, scenario);
    let tools = tempfile::tempdir()?;
    let path = tools.path().join("top");
    std::fs::write(
        &path,
        r#"#!/bin/sh
[ -t 0 ] && [ -t 1 ] && [ ! -t 2 ] || exit 1
echo "$TERM $LC_ALL $TZ $3" >&2
exec 2>&-
trap 'printf "\033[3;1Hresized\r"' WINCH
printf '\033[?25l\033[7mPID\033[m\r\n%s test\r\n' "$3" >/dev/tty
read -r line || read -r line || exit 2
printf '\033[H\033[2J\033[?25hDone'
exit 3
"#,
    )?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    let runner = Runner::new(tools.path(), env!("CARGO_BIN_EXE_procps-harness"));
    assert_eq!(
        runner.run(&scenario)?,
        Outcome {
            status: 3,
            stdout: "monitor 12x4 cursor 2,0 hidden\n\
                 |PID         | 0..3:inverse\n\
                 |{one} test  |\n\
                 |            |\n\
                 |            |\n\
                 monitor 11x3 cursor 2,0 hidden\n\
                 |PID        | 0..3:inverse\n\
                 |{one} test |\n\
                 |resized    |\n\
                 exit 11x3 cursor 0,4 visible\n\
                 |Done       |\n\
                 |           |\n\
                 |           |\n"
                .to_owned(),
            stderr: "xterm-256color C UTC {one}\n".to_owned(),
            fixtures: [("one".to_owned(), FixtureEnd::Running)].into(),
        }
    );
    Ok(())
}

fn link_tool(tools: &Path, name: &str) -> std::io::Result<()> {
    let tool = env::split_paths(&env::var_os("PATH").expect("test PATH"))
        .map(|directory| directory.join(name))
        .find(|path| path.is_file())
        .expect("test tool is in PATH");
    symlink(tool, tools.join(name))
}

#[test]
fn a_split_refresh_must_finish_before_the_next_input() -> Result<(), Box<dyn std::error::Error>> {
    let tools = tempfile::tempdir()?;
    link_tool(tools.path(), "stty")?;
    link_tool(tools.path(), "sleep")?;
    let path = tools.path().join("top");
    std::fs::write(
        &path,
        r#"#!/bin/sh
saved=$(stty -g) && stty -echo || exit 1
printf '\033[?25lPID old\r\n%s test\r\n' "$3"
read -r line || exit 2
printf '\033['
sleep 0.1 || exit 3
printf '3;1H\033['
sleep 0.1 || exit 3
printf 'HPID new'
sleep 0.1 || exit 4
printf '\033[2;7H\033[1mdone\033[m\r\n'
read -r line || exit 5
printf '\033[3;1H'
read -r line || exit 6
stty "$saved"
"#,
    )?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    let runner = Runner::new(tools.path(), env!("CARGO_BIN_EXE_procps-harness"));
    let scenario = SESSION
        .replace(
            "{ resize = [3, 11] }",
            r#"{ enter = "monitor" }, { enter = "monitor" }"#,
        )
        .parse()?;
    assert_eq!(
        runner.run(&scenario)?,
        Outcome {
            status: 0,
            stdout: "monitor 12x4 cursor 2,0 hidden\n\
                 |PID old     |\n\
                 |{one} test  |\n\
                 |            |\n\
                 |            |\n\
                 monitor 12x4 cursor 2,0 hidden\n\
                 |PID new     |\n\
                 |{one} done  | 6..10:bold\n\
                 |            |\n\
                 |            |\n\
                 monitor 12x4 cursor 2,0 hidden\n\
                 |PID new     |\n\
                 |{one} done  | 6..10:bold\n\
                 |            |\n\
                 |            |\n\
                 exit 12x4 cursor 2,0 hidden\n\
                 |PID new     |\n\
                 |{one} done  | 6..10:bold\n\
                 |            |\n\
                 |            |\n"
                .to_owned(),
            stderr: String::new(),
            fixtures: [("one".to_owned(), FixtureEnd::Running)].into(),
        }
    );
    Ok(())
}

#[test]
fn a_missing_command_is_not_a_missed_checkpoint() -> Result<(), Box<dyn std::error::Error>> {
    let tools = tempfile::tempdir()?;
    let runner = Runner::new(tools.path(), env!("CARGO_BIN_EXE_procps-harness"));
    let scenario = SESSION.parse()?;
    assert_matches!(runner.run(&scenario), Err(Error::Session { .. }));

    let path = tools.path().join("top");
    std::fs::write(&path, "#!/bin/sh\nexit 0\n")?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    assert_matches!(runner.run(&scenario), Err(Error::PtyRun { message }) if message.starts_with("waiting for monitor:"));
    Ok(())
}

#[test]
fn a_command_must_restore_the_original_terminal_attributes()
-> Result<(), Box<dyn std::error::Error>> {
    let tools = tempfile::tempdir()?;
    link_tool(tools.path(), "stty")?;
    let path = tools.path().join("top");
    std::fs::write(
        &path,
        r#"#!/bin/sh
stty -echo || exit 1
printf '\033[?25lPID\r\n%s test' "$3"
read -r line
"#,
    )?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    let runner = Runner::new(tools.path(), env!("CARGO_BIN_EXE_procps-harness"));
    let scenario = SESSION
        .replace("rows = 4", "rows = 2")
        .replace("{ resize = [3, 11] }, ", "")
        .parse()?;
    assert_matches!(runner.run(&scenario), Err(Error::PtyRun { message }) if message == "top did not restore the terminal attributes");
    Ok(())
}

#[rstest]
#[case("top", "pkill")]
#[case("{one}", "{session}")]
#[case("{one}", "0")]
#[case("{one}", "{one},{session}")]
#[case("{one}", "{one},0")]
#[case("{one}", "{one},{one}")]
#[case("{one}", "{one},")]
#[case("-1", r#"-1", "-o", "-b"#)]
#[case("{ resize = [3, 11] }", r#"{ sort = "fields" }"#)]
#[case(
    "{ resize = [3, 11] }",
    r#"{ fields = "fields" }, { reverse = "reordered" }"#
)]
#[case("{ resize = [3, 11] }", r#"{ down = "rows" }"#)]
#[case("{ resize = [3, 11] }", r#"{ reverse = "reordered" }"#)]
#[case::visible_thread_ids("{ resize = [3, 11] }", r#"{ threads = "monitor" }"#)]
#[case::colour_target_outside_editor("{ resize = [3, 11] }", r#"{ colour-target = "H" }"#)]
#[case::invalid_colour_target(
    "{ resize = [3, 11] }",
    r#"{ colour-map = "colours" }, { colour-target = "k" }, { quit = "monitor" }"#
)]
#[case::invalid_colour_value(
    "{ resize = [3, 11] }",
    r#"{ colour-map = "colours" }, { colour-value = 8 }, { enter = "monitor" }"#
)]
#[case::display_key_at_prompt(
    "{ resize = [3, 11] }",
    r#"{ delay = "prompt" }, { colour = "monitor" }"#
)]
#[case("-p", "-b")]
#[case::missing_summary_toggle("-1", "-c")]
#[case::repeated_summary_toggle("-1", r#"-1", "-1"#)]
#[case("rows = 4", "rows = 0")]
#[case("columns = 12", "columns = 65535")]
#[case::initial_size("[3, 11]", "[4, 12]")]
#[case::current_size("{ resize = [3, 11] }", "{ resize = [3, 11] }, { resize = [3, 11] }")]
#[case("enter", "signal")]
#[case("exit", "monitor")]
fn scripts_are_bounded_and_confined_to_top_and_its_fixture(#[case] from: &str, #[case] to: &str) {
    assert!(SESSION.replace(from, to).parse::<Scenario>().is_err());
}

const SECURE: &str = r#"
description = "secure mode refusal"
command = ["top", "-1", "-c", "-s", "-n", "2", "-p", "{one}"]

[[fixture]]
name = "one"
comm = "harness-alpha"

[terminal]
rows = 12
columns = 80
steps = [{ secure-refusal = "k" }]
"#;

#[rstest]
#[case("k")]
#[case("r")]
#[case("d")]
#[case("s")]
#[case::ctrl_r(r"\u0012")]
fn a_secure_refusal_is_the_only_input(#[case] key: &str) -> Result<(), toml::de::Error> {
    let script = SECURE.replace(r#""k""#, &format!(r#""{key}""#));
    script.parse::<Scenario>()?;
    for required in [r#""-s", "#, r#""-n", "2", "#] {
        assert!(script.replace(required, "").parse::<Scenario>().is_err());
    }
    assert!(monitor_script(&format!(r#"{{ secure-refusal = "{key}" }}"#)).is_err());
    Ok(())
}

#[rstest]
#[case::missing_selection(r#", "-p", "{one}""#, "")]
#[case::session_leader("{one}", "{session}")]
#[case::literal_pid("{one}", "12345")]
#[case::mixed_selection("{one}", "{one},0")]
#[case::extra_selection(r#""-s""#, r#""-s", "-p", "12345""#)]
#[case::option_value(r#""-s""#, r#""-o", "-s""#)]
#[case::end_of_options(r#""-s""#, r#""--", "-s""#)]
#[case::other_key(r#""k""#, r#""=""#)]
#[case::control_key(r#""k""#, r#""\r""#)]
#[case::ctrl_r_then_quit(r#""k""#, r#""\u0012" }, { quit = "exit""#)]
#[case::enter(r#""k""#, r#""k" }, { enter = "exit""#)]
#[case::number(r#""k""#, r#""r" }, { seconds = 1 }, { enter = "exit""#)]
#[case::preceding_input("{ secure-refusal", r#"{ space = "monitor" }, { secure-refusal"#)]
fn secure_refusals_reject_unconfined_scripts(#[case] from: &str, #[case] to: &str) {
    let script = SECURE.replace(from, to);
    assert_ne!(script, SECURE);
    assert!(script.parse::<Scenario>().is_err());
}

#[rstest]
#[case::session_leader("{one}", "{session}")]
#[case::option_value(r#""-s""#, r#""-o", "-s""#)]
#[case::refusal_command(r#""-s""#, r#""-s", "-n", "2""#)]
#[case::extra_input("{ help", r#"{ space = "monitor" }, { help"#)]
#[case::enter(r#"quit = "monitor""#, r#"enter = "monitor""#)]
#[case::missing_quit(r#", { quit = "exit" }"#, "")]
fn secure_help_only_allows_help_return_and_quit(
    #[case] from: &str,
    #[case] to: &str,
) -> Result<(), toml::de::Error> {
    let help = SECURE.replace(r#""-n", "2", "#, "").replace(
        r#"{ secure-refusal = "k" }"#,
        r#"{ help = "help" }, { quit = "monitor" }, { quit = "exit" }"#,
    );
    help.parse::<Scenario>()?;
    let script = help.replace(from, to);
    assert_ne!(script, help);
    assert!(script.parse::<Scenario>().is_err());
    Ok(())
}

#[test]
fn inspections_only_use_the_fixed_private_configuration() -> Result<(), Box<dyn std::error::Error>>
{
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("scenarios");
    let script = std::fs::read_to_string(root.join("top/interactive-inspect-entries.toml"))?;
    let scenario: Scenario = script.parse()?;
    assert_eq!(toml::to_string(&scenario)?.parse::<Scenario>()?, scenario);
    assert!(
        format!("toprc = 'other'\n{script}")
            .parse::<Scenario>()
            .is_err()
    );
    assert!(script.replace("\"-s\", ", "").parse::<Scenario>().is_err());
    assert!(script.replace("D.D", "xxx").parse::<Scenario>().is_err());
    Ok(())
}

#[rstest]
#[case::too_long(60, false)]
#[case::fits(80, true)]
fn criterion_length_depends_on_the_resized_width(#[case] columns: u16, #[case] fits: bool) {
    let steps = format!(
        r#"{{ resize = [12, {columns}] }}, {{ filter = "filter" }}, {{ criterion = "COMMAND=aaaaaaaaaaaaaaaaaaaaaaaa" }}, {{ enter = {{ filtered = 1 }} }}"#
    );
    assert_eq!(monitor_script(&steps).is_ok(), fits);
}

fn monitor_script(steps: &str) -> Result<Scenario, toml::de::Error> {
    SESSION
        .replace("{ resize = [3, 11] }", steps)
        .replace("columns = 12", "columns = 80")
        .replace("enter = \"exit\"", "quit = \"exit\"")
        .parse()
}

#[rstest]
#[case::locate_query_without_prompt(r#"{ query = "D.D" }, { enter = { located = 1 } }"#)]
#[case::locate_at_user_prompt(
    r#"{ any-user = "user" }, { query = "D.D" }, { enter = { located = 1 } }"#
)]
#[case::locate_injection(
    r#"{ locate = "locate" }, { query = "D.D\r=" }, { enter = { located = 1 } }"#
)]
#[case::locate_escape(
    r#"{ locate = "locate" }, { query = "\u001bk" }, { enter = { located = 1 } }"#
)]
#[case::locate_other_command(
    r#"{ locate = "locate" }, { query = "=" }, { enter = { located = 1 } }"#
)]
#[case::locate_too_narrow(r#"{ resize = [12, 18] }, { locate = "locate" }, { query = "D.D" }, { enter = { located = 1 } }"#)]
#[case::locate_next_at_prompt(r#"{ locate = "locate" }, { locate-next = { located = 1 } }"#)]
#[case::locate_count(r#"{ locate = "locate" }, { query = "D.D" }, { enter = { located = 2 } }"#)]
#[case::locate_resume_without_message("{ resume = { located = 1 } }")]
#[case::choose_without_prompt(r#"{ choose = { key = "1", wait = "monitor" } }"#)]
#[case::reset_at_prompt(r#"{ group = "group" }, { choose = { key = "=", wait = "monitor" } }"#)]
#[case::choose_changes_mode(
    r#"{ group = "group" }, { choose = { key = "a", wait = { windows = 4 } } }"#
)]
#[case::too_many_windows("{ alternate = { windows = 5 } }")]
#[case::toggle_in_single_mode("{ toggle-window = { windows = 3 } }")]
#[case::reset_all_clears_pid_selection(
    "{ alternate = { windows = 4 } }, { reset-all = { windows = 4 } }"
)]
#[case::reset_clears_pid_selection(r#"{ reset = "monitor" }"#)]
#[case::user_submission_clears_pid_selection(
    r#"{ effective-user = "user" }, { enter = "monitor" }"#
)]
#[case::no_criterion_at_user_prompt(
    r#"{ any-user = "user" }, { criterion = "root" }, { enter = { filtered = 0 } }"#
)]
#[case::no_injected_keys(
    r#"{ filter = "filter" }, { criterion = "COMMAND=a\r=" }, { enter = { filtered = 0 } }"#
)]
#[case::impossible_task_count(
    r#"{ filter = "filter" }, { criterion = "COMMAND=a" }, { enter = { filtered = 2 } }"#
)]
fn scripts_reject_unsafe_or_invalid_input(#[case] steps: &str) {
    assert!(monitor_script(steps).is_err());
}

#[rstest]
#[case::user_prompts(r#"{ effective-user = "user" }, { escape = "monitor" }, { any-user = "user" }, { escape = "monitor" }"#)]
#[case::idle(r#"{ idle = { filtered = 0 } }, { idle = "monitor" }"#)]
#[case::other_filters(r#"{ filter = "filter" }, { criterion = "COMMAND=ALPHA" }, { enter = { filtered = 1 } }, { filter-case = "filter" }, { criterion = "!COMMAND=alpha" }, { enter = { filtered = 0 } }, { show-filters = "filters" }, { enter = { filtered = 0 } }"#)]
fn filter_scripts_keep_the_original_pid_selection(
    #[case] steps: &str,
) -> Result<(), toml::de::Error> {
    monitor_script(steps)?;
    Ok(())
}

#[rstest]
#[case::locate_and_repeat(r#"{ locate = "locate" }, { query = "D.D" }, { enter = { located = 1 } }, { locate-next = "message" }, { resume = { located = 1 } }"#)]
#[case::missing_and_clear(r#"{ locate = "locate" }, { query = "D.D" }, { enter = "message" }, { resume = { located = 1 } }, { locate = "locate" }, { enter = { located = 1 } }, { locate-next = "message" }, { resume = { located = 1 } }"#)]
fn locate_scripts_wait_for_the_prompt_and_message_expiry(
    #[case] steps: &str,
) -> Result<(), toml::de::Error> {
    monitor_script(steps)?;
    Ok(())
}

#[test]
fn a_resize_can_change_one_dimension_or_restore_the_initial_size() -> Result<(), toml::de::Error> {
    SESSION
        .replace(
            "{ resize = [3, 11] }",
            "{ resize = [3, 12] }, { resize = [3, 11] }, { resize = [4, 12] }",
        )
        .parse::<Scenario>()?;
    Ok(())
}

#[test]
fn interactive_scenarios_survive_the_request_round_trip() -> Result<(), Box<dyn std::error::Error>>
{
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("scenarios");
    for file in ScenarioFile::discover(&root)? {
        if file.tool == "top" && file.name.starts_with("interactive-") {
            assert_eq!(
                toml::to_string(&file.scenario)?.parse::<Scenario>()?,
                file.scenario
            );
        }
    }
    Ok(())
}
