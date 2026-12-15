// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Scripted input for `top` on the session leader's private terminal.

use std::{
    fs::File,
    io::{self, Read, Write},
    num::NonZeroU16,
    os::fd::{AsFd, OwnedFd},
    process::{Child, ChildStderr, Command, ExitStatus, Output, Stdio},
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

use nix::{pty::openpty, sys::termios::tcgetattr};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    io::{FdFlags, fcntl_setfd},
    process::{Signal, ioctl_tiocsctty},
    termios::{Winsize, tcsetwinsize},
};
use serde::{Deserialize, Serialize};

use crate::{
    mask::{Mask, TopSummary},
    pids::PidNames,
    scenario::{COMMAND, FixtureSpec},
    screen,
    spawn::SpawnAlone,
};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Terminal {
    rows: NonZeroU16,
    columns: NonZeroU16,
    steps: Vec<Step>,
}

const LOCATE_PROMPT: &str = "Locate string ";
// Neither byte is a top command, even if the prompt is interrupted.
const LOCATE_QUERY: &str = "D.D";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Inspection {
    Enable,
    Demo,
    Entries,
}

/// Wait for the specified screen after each keystroke.
/// A resize is [rows, columns] in the monitoring window.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Step {
    Space(Checkpoint),
    Enter(Checkpoint),
    Quit(Checkpoint),
    Help(Checkpoint),
    Delay(Checkpoint),
    SecureRefusal(char),
    Inspect(Inspection),
    Alternate(Checkpoint),
    NextWindow(Checkpoint),
    PreviousWindow(Checkpoint),
    ToggleWindow(Checkpoint),
    InvertWindows(Checkpoint),
    Group(Checkpoint),
    Choose { key: char, wait: Checkpoint },
    Idle(Checkpoint),
    TaskStates(Checkpoint),
    Memory(Checkpoint),
    Processors(Checkpoint),
    CommandLine(Checkpoint),
    Threads(Checkpoint),
    Forest(Checkpoint),
    HighlightColumn(Checkpoint),
    HighlightRows(Checkpoint),
    Colour(Checkpoint),
    ColourMap(Checkpoint),
    ColourTarget(char),
    ColourValue(u8),
    EffectiveUser(Checkpoint),
    AnyUser(Checkpoint),
    Escape(Checkpoint),
    Filter(Checkpoint),
    FilterCase(Checkpoint),
    Criterion(String),
    ShowFilters(Checkpoint),
    Locate(Checkpoint),
    Query(String),
    LocateNext(Checkpoint),
    Resume(Checkpoint),
    Reverse(Checkpoint),
    SortLeft(Checkpoint),
    SortRight(Checkpoint),
    Fields(Checkpoint),
    Sort(Checkpoint),
    Home(Checkpoint),
    Up(Checkpoint),
    Down(Checkpoint),
    Left(Checkpoint),
    Right(Checkpoint),
    Seconds(u16),
    Resize([NonZeroU16; 2]),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
enum Checkpoint {
    #[display("monitor")]
    Monitor,
    #[display("windows {_0}")]
    Windows(u8),
    #[display("group")]
    Group,
    #[display("filtered {_0}")]
    Filtered(usize),
    #[display("user")]
    User,
    #[display("filter")]
    Filter,
    #[display("criterion")]
    Criterion(usize),
    #[display("filters")]
    Filters,
    #[display("enable")]
    Enable,
    #[display("inspect")]
    Inspect,
    #[display("menu")]
    Menu,
    #[display("view")]
    View,
    #[display("search")]
    Search,
    #[display("match")]
    Match,
    #[display("locate")]
    Locate,
    #[display("query")]
    Query,
    #[display("located {_0}")]
    Located(usize),
    #[display("reordered")]
    Reordered,
    #[display("rows")]
    Rows,
    #[display("columns")]
    Columns,
    #[display("fields")]
    Fields,
    #[display("colours")]
    Colours,
    #[display("help")]
    Help,
    #[display("prompt")]
    Prompt,
    #[display("message")]
    Message,
    #[display("seconds {_0}")]
    Seconds(u16),
    #[display("exit")]
    Exit,
}

/// With space to spare, top leaves the cursor below the final task. On a full
/// screen the cursor follows the task text or rests in the last column.
fn monitor_cursor(screen: &vt100::Screen, task: u16) -> bool {
    let (rows, columns) = screen.size();
    let (row, column) = screen.cursor_position();
    if task + 1 < rows.get() {
        return (row, column) == (task + 1, 0);
    }
    row == task
        && (column..columns.get() - 1).all(|x| {
            !screen
                .cell(task, x)
                .expect("within the screen")
                .has_contents()
        })
}

/// A refresh may leave every cell unchanged. Replay it from home so the
/// update itself must position the cursor, even for a cursor-only refresh.
fn update_complete(screen: &vt100::Screen, bytes: &[u8]) -> bool {
    let (rows, columns) = screen.size();
    let mut parser = vt100::Parser::new(rows, columns, 0);
    parser.process(bytes);
    let cursor = screen.cursor_position();
    if parser.screen().cursor_position() != cursor {
        return false;
    }
    // vt100 does not expose its parser state. A space moves the cursor in
    // text but is consumed inside an unfinished control sequence. Probe only
    // the replay, leaving the real parser ready for the rest of the sequence.
    parser.process(b" ");
    parser.screen().cursor_position() != cursor
}

/// A PID can occur once per window, not twice within the same window.
fn task_order<'a>(
    lines: &mut impl Iterator<Item = (u16, String)>,
    pids: &[&'a str],
    visible: usize,
    header: u16,
) -> Option<(u16, Vec<&'a str>)> {
    let mut last = header;
    let mut order = Vec::new();
    for _ in 0..visible {
        let (row, line) = lines.next()?;
        last = row;
        let pid = line.split_whitespace().next()?;
        let &selected = pids.iter().find(|&&selected| selected == pid)?;
        if order.contains(&selected) {
            return None;
        }
        order.push(selected);
    }
    Some((last, order))
}

/// Scrolling and filtering can leave fewer tasks than selected PIDs.
/// Do not accept a partial repaint with duplicate PIDs or stale rows.
fn monitor_order(screen: &vt100::Screen, pids: &[&str], visible: usize) -> Option<String> {
    let (rows, columns) = screen.size();
    let mut lines = (0..rows.get()).zip(screen.rows(0, columns.get()));
    let (header, _) = lines.find(|(_, line)| line.split_whitespace().next() == Some("PID"))?;
    let (last, order) = task_order(&mut lines, pids, visible, header)?;
    if visible < pids.len() && lines.any(|(_, line)| !line.trim().is_empty()) {
        return None;
    }
    monitor_cursor(screen, last).then(|| order.join(","))
}

/// The alternate-window scripts leave room for the full PID selection in
/// each visible group. Even with all groups hidden the message row remains.
fn windows_ready(screen: &vt100::Screen, pids: &[&str], visible: u8) -> bool {
    let (rows, columns) = screen.size();
    let mut lines = (0..rows.get()).zip(screen.rows(0, columns.get()));
    let Some((mut last, _)) = lines.find(|(_, line)| line.trim().is_empty()) else {
        return false;
    };
    let mut previous = 0;
    for _ in 0..visible {
        let Some((row, header)) = lines.next() else {
            return false;
        };
        let mut fields = header.split_whitespace();
        let Some(number) = fields.next().and_then(|n| n.parse::<u8>().ok()) else {
            return false;
        };
        if number <= previous || number > 4 || fields.next() != Some("PID") {
            return false;
        }
        previous = number;
        let Some((task, _)) = task_order(&mut lines, pids, pids.len(), row) else {
            return false;
        };
        last = task;
    }
    lines.all(|(_, line)| line.trim().is_empty()) && monitor_cursor(screen, last)
}

fn columns_ready(screen: &vt100::Screen) -> bool {
    let (rows, columns) = screen.size();
    let mut lines = (0..rows.get()).zip(screen.rows(0, columns.get()));
    let Some((_, header)) = lines.find(|(_, line)| line.starts_with("USER ")) else {
        return false;
    };
    screen.hide_cursor()
        && lines.next().is_some_and(|(task, line)| {
            header
                .find(" S ")
                .is_some_and(|state| line.find(" S ") == Some(state))
                && monitor_cursor(screen, task)
        })
}

/// `show_msg` pads the text on both sides and hides the cursor at its end.
/// Compare the message itself in the golden file.
fn message_ready(screen: &vt100::Screen, text: &str) -> bool {
    let (row, column) = screen.cursor_position();
    let mut lines = text.lines().skip(usize::from(row));
    screen.hide_cursor()
        && lines.next().is_some_and(|line| {
            line.starts_with(' ')
                && line.ends_with(' ')
                && !line.trim().is_empty()
                && line.len() == usize::from(column)
        })
        && lines
            .next()
            .is_some_and(|line| line.trim_start().starts_with("PID "))
}

impl Checkpoint {
    /// Group selection takes one key and returns to the same display mode.
    /// Neither selection nor cycling changes the number of visible windows.
    fn window_step(self, step: &Step, group_from: &mut Self) -> Option<Self> {
        use Checkpoint::{Group, Monitor, Windows};
        match (self, step) {
            (Monitor, Step::Alternate(next @ Windows(0..=4))) => Some(*next),
            (Windows(_), Step::Alternate(Monitor)) => Some(Monitor),
            (Windows(_), Step::NextWindow(next) | Step::PreviousWindow(next)) if *next == self => {
                Some(self)
            }
            (Windows(count), Step::ToggleWindow(Windows(next @ 0..=4)))
                if count.abs_diff(*next) == 1 =>
            {
                Some(Windows(*next))
            }
            (Windows(count), Step::InvertWindows(Windows(next))) if 4 - count == *next => {
                Some(Windows(*next))
            }
            (Monitor | Windows(_), Step::Group(Group)) => {
                *group_from = self;
                Some(Group)
            }
            (
                Group,
                Step::Choose {
                    key: '1'..='4' | 'a' | 'w',
                    wait,
                },
            ) if *wait == *group_from => Some(*wait),
            _ => None,
        }
    }

    fn locate_step(self, step: &Step, count: usize, columns: NonZeroU16) -> Option<Self> {
        use Checkpoint::{Exit, Locate, Located, Message, Monitor, Query};
        match (self, step) {
            (Monitor | Located(_), Step::Locate(Locate))
                if usize::from(columns.get()) >= LOCATE_PROMPT.len() + LOCATE_QUERY.len() + 2 =>
            {
                Some(Locate)
            }
            (Locate, Step::Query(value)) if value == LOCATE_QUERY => Some(Query),
            (Query, Step::Enter(Message)) | (Located(_), Step::LocateNext(Message)) => {
                Some(Message)
            }
            (Locate | Query, Step::Enter(Located(rows)))
            | (Located(_), Step::LocateNext(Located(rows)))
            | (Message, Step::Resume(Located(rows)))
                if (1..=count).contains(rows) =>
            {
                Some(Located(*rows))
            }
            (Located(_), Step::Quit(Exit)) => Some(Exit),
            _ => None,
        }
    }

    fn record(self, screen: &vt100::Screen, mask: &Mask, names: &PidNames, output: &mut String) {
        // The colour preview contains example tasks, not live data. Even
        // their five-digit PIDs may coincide with the session's PIDs.
        if self == Self::Colours {
            screen::record(screen, &self.to_string(), &Mask::default(), output);
        } else {
            let mut frame = String::new();
            screen::record(screen, &self.to_string(), mask, &mut frame);
            output.push_str(&names.mask(&frame));
        }
    }

    fn before(self, screen: &vt100::Screen, pids: &[&str]) -> String {
        match self {
            Self::Reordered => monitor_order(screen, pids, pids.len()).unwrap_or_default(),
            // Navigation often changes only the highlight, not the text.
            Self::Fields | Self::Menu => screen.contents_formatted_basic(),
            Self::Colours => screen.contents(),
            _ => String::new(),
        }
    }

    fn reached(self, screen: &vt100::Screen, pids: &[&str], before: &str) -> bool {
        let text = screen.contents();
        let prompt = text
            .lines()
            .find(|line| line.starts_with("Change delay from "));
        let input = || {
            let (row, column) = screen.cursor_position();
            text.lines()
                .nth(usize::from(row))
                .filter(|line| !screen.hide_cursor() && usize::from(column) == line.len())
        };
        match self {
            Self::Monitor | Self::Rows | Self::Reordered | Self::Filtered(_) | Self::Located(_) => {
                let visible = match self {
                    Self::Filtered(count) | Self::Located(count) => count,
                    Self::Rows => pids.len() - 1,
                    _ => pids.len(),
                };
                prompt.is_none()
                    && screen.hide_cursor()
                    && monitor_order(screen, pids, visible)
                        .is_some_and(|order| self != Self::Reordered || order != before)
            }
            Self::Windows(count) => screen.hide_cursor() && windows_ready(screen, pids, count),
            Self::Group => input() == Some("Choose field group (1 - 4) "),
            Self::User => input() == Some("Which user (blank for all) "),
            Self::Enable => input().is_some_and(|s| s.starts_with("to enable 'Y'")),
            Self::Inspect => {
                input().is_some_and(|s| s.starts_with("inspect at PID [default pid = "))
            }
            Self::Menu => {
                screen.hide_cursor()
                    && text.contains("Options:")
                    && screen.contents_formatted_basic() != before
            }
            Self::View => {
                screen.hide_cursor()
                    && text.contains("Inspection View")
                    && text.contains("bytes read")
            }
            Self::Match => {
                screen.hide_cursor()
                    && text.contains("Locating: D.D")
                    && text.contains("bytes read")
            }
            Self::Locate | Self::Search => input() == Some(LOCATE_PROMPT),
            Self::Query => {
                input().and_then(|line| line.strip_prefix(LOCATE_PROMPT)) == Some(LOCATE_QUERY)
            }
            Self::Filters => input().is_some_and(|line| {
                line.strip_prefix("<Enter> to resume, filters: ")
                    .is_some_and(|list| {
                        list == "none "
                            || list.ends_with("' ")
                            || (line.len() + 1 == usize::from(screen.size().1.get())
                                && line.ends_with(' '))
                    })
            }),
            Self::Filter => input().is_some_and(|line| {
                line.starts_with("add filter #") && line.ends_with("[!]FLD?VAL ")
            }),
            Self::Criterion(length) => input().is_some_and(|line| {
                line.starts_with("add filter #")
                    && line
                        .split_once("[!]FLD?VAL ")
                        .is_some_and(|(_, value)| value.len() == length)
            }),
            Self::Columns => prompt.is_none() && columns_ready(screen),
            Self::Fields => {
                text.contains("Fields Management")
                    && text.contains("* PID")
                    && screen.contents_formatted_basic() != before
            }
            Self::Colours => {
                // A stale footer may still be visible during a repaint.
                // Wait for the cursor at its end. Darwin does not yet offer
                // window switching, so its final instruction differs.
                text.starts_with("Help for color mapping")
                    && text != before
                    && input().is_some_and(|line| {
                        line.ends_with("<Enter> to commit and end ")
                            || line.ends_with("<Enter> to commit the colour settings and return ")
                    })
            }
            Self::Help => {
                !screen.hide_cursor()
                    && text.contains("Help")
                    && text.contains("Type 'q' or <Esc> to continue")
            }
            Self::Prompt => {
                !screen.hide_cursor() && prompt.is_some_and(|line| line.trim_end().ends_with(" to"))
            }
            Self::Message => message_ready(screen, &text),
            Self::Seconds(seconds) => {
                !screen.hide_cursor()
                    && prompt.is_some_and(|line| line.trim_end().ends_with(&format!(" {seconds}")))
            }
            Self::Exit => false,
        }
    }
}

enum Script {
    Monitor(usize),
    SecureRefusal,
    SecureInteractive,
}

fn validate_command(command: &[String], fixtures: &[FixtureSpec]) -> Result<Script, &'static str> {
    let [tool, options @ .., select, pid] = command else {
        return Err("expected top ... -p {fixture}");
    };
    if tool != "top" || select != "-p" {
        return Err("expected top ... -p {fixture}");
    }
    let mut selected = Vec::new();
    for value in pid.split(',') {
        if selected.len() == 20
            || selected.contains(&value)
            || !fixtures.iter().any(|f| value == format!("{{{}}}", f.name))
        {
            return Err("expected top ... -p with 1 to 20 distinct fixtures");
        }
        selected.push(value);
    }
    // A secure refusal runs for two frames so it needs no further input,
    // even to quit. Never infer secure mode from an option's value.
    if options == ["-1", "-c", "-s", "-n", "2"] {
        return Ok(Script::SecureRefusal);
    }
    if options == ["-1", "-c", "-s"] {
        return Ok(Script::SecureInteractive);
    }
    let mut summary_toggles = 0;
    let mut options = options.iter().map(String::as_str);
    while let Some(option) = options.next() {
        match option {
            "-1" => summary_toggles += 1,
            "-c" => (),
            "-o" if matches!(options.next(), Some("COMMAND" | "PID" | "PR")) => (),
            "-n" | "-d" if options.next().is_some_and(|v| v.parse::<u16>().is_ok()) => (),
            _ => return Err("expected -1, -c, -o FIELD, -n COUNT or -d SECONDS"),
        }
    }
    if summary_toggles != 1 {
        return Err("use -1 exactly once to show all processors in one summary row");
    }
    Ok(Script::Monitor(selected.len()))
}

impl Terminal {
    fn checked_size(
        rows: NonZeroU16,
        columns: NonZeroU16,
    ) -> Result<(NonZeroU16, NonZeroU16), &'static str> {
        if rows.get() > 100 || columns.get() > 256 {
            return Err("terminal exceeds 100 rows or 256 columns");
        }
        Ok((rows, columns))
    }

    // Never send Y with a scenario-supplied command or file path.
    pub(crate) fn inspection_rc(&self) -> Option<String> {
        use std::fmt::Write as _;

        let Step::Inspect(kind @ (Inspection::Demo | Inspection::Entries)) = self.steps.first()?
        else {
            return None;
        };
        let mut rc =
            "top\nId:o, Mode_altscr=0, Mode_irixps=1, Delay_time=1.500, Curwin=0\n".to_owned();
        for group in ["Def", "Job", "Mem", "Usr"] {
            write!(rc, "{group}\tfieldscur= 75 103").expect("write fields");
            for field in (76..=272).step_by(2).filter(|&field| field != 102) {
                write!(rc, " {field}").expect("write field");
            }
            rc.push_str("\n\twinflags=163254, sortindx=0, maxtasks=0, graph_cpus=2, graph_mems=2, double_up=1, combine_cpus=0\n\tsummclr=1, msgsclr=1, headclr=3, taskclr=-1, task_xy=1, core_types=0, cores_vs_cpus=0, swap_off=0\n");
        }
        rc.push_str(
            "Fixed_widest=0, Summ_mscale=2, Task_mscale=1, Zero_suppress=0, Tics_scaled=0\n",
        );
        if *kind == Inspection::Entries {
            rc.push_str(
                "\npipe\tSample\tprintf 'sample %d\\nD.D\\nend\\n'\nfile\tEmpty\t/dev/null\n",
            );
        }
        Some(rc)
    }

    pub(crate) fn validate(
        &self,
        command: &[String],
        fixtures: &[FixtureSpec],
        mask: &Mask,
        has_config: bool,
    ) -> Result<(), &'static str> {
        let script = validate_command(command, fixtures)?;
        if mask.top_summary == TopSummary::Collapsed {
            return Err("use top-summary = 'labels' to preserve screen rows");
        }
        if !(1..=16).contains(&self.steps.len()) {
            return Err("expected 1 to 16 steps");
        }
        let size = Self::checked_size(self.rows, self.columns)?;
        match script {
            Script::Monitor(count) => self.validate_steps(count, size),
            Script::SecureRefusal => match self.steps.as_slice() {
                [Step::SecureRefusal('k' | 'r' | 'd' | 's' | '\x12')] => Ok(()),
                _ => Err("expected a single secure refusal key: k, r, d, s or Ctrl-R"),
            },
            Script::SecureInteractive if matches!(self.steps.first(), Some(Step::Inspect(_))) => {
                use Checkpoint::{Exit, Match, Menu, Monitor, Search, View};
                use Step::{Enter, Inspect, Locate, Query, Quit, Right};
                if has_config || size.1.get() < 80 {
                    return Err("inspection requires a private configuration and 80 columns");
                }
                match self.steps.as_slice() {
                    [Inspect(Inspection::Enable), Enter(Monitor), Quit(Exit)]
                    | [
                        Inspect(Inspection::Demo),
                        Enter(Menu),
                        Enter(View),
                        Quit(Monitor),
                        Quit(Exit),
                    ] => Ok(()),
                    [
                        Inspect(Inspection::Entries),
                        Enter(Menu),
                        Enter(View),
                        Locate(Search),
                        Query(value),
                        Enter(Match),
                        Enter(Menu),
                        Right(Menu),
                        Enter(View),
                        Quit(Monitor),
                        Quit(Exit),
                    ] if value == LOCATE_QUERY => Ok(()),
                    _ => Err("expected a fixed inspection script"),
                }
            }
            Script::SecureInteractive => match self.steps.as_slice() {
                [
                    Step::Help(Checkpoint::Help),
                    Step::Quit(Checkpoint::Monitor),
                    Step::Quit(Checkpoint::Exit),
                ] => Ok(()),
                _ => Err("expected h to open secure help, q to return and q to quit"),
            },
        }
    }

    fn validate_steps(
        &self,
        count: usize,
        mut size: (NonZeroU16, NonZeroU16),
    ) -> Result<(), &'static str> {
        let mut current = Checkpoint::Monitor;
        let mut group_from = Checkpoint::Monitor;
        let mut criterion_room = 0;
        for step in &self.steps {
            use Checkpoint::{
                Colours, Columns, Criterion, Exit, Fields, Filter, Filtered, Filters, Help,
                Monitor, Prompt, Reordered, Rows, Seconds, User, Windows,
            };
            current = match (current, step) {
                (Monitor, Step::Resize([rows, columns])) => {
                    let (rows, columns) = Self::checked_size(*rows, *columns)?;
                    // Linux sends no SIGWINCH if the size stays the same.
                    if size == (rows, columns) {
                        return Err("a resize must change the number of rows or columns");
                    }
                    size = (rows, columns);
                    Monitor
                }
                (Monitor, Step::Space(next @ (Monitor | Exit)))
                | (Monitor | Prompt | Seconds(_), Step::Enter(next @ (Monitor | Exit))) => *next,
                (Monitor, Step::Delay(Prompt)) => Prompt,
                (Prompt, Step::Seconds(value)) => Seconds(*value),
                // Thread IDs differ between systems. Compare the thread counts
                // with all sleeping rows filtered out, not a masked PID column.
                (Monitor, Step::Idle(Filtered(0))) | (Filtered(0), Step::Threads(Filtered(0))) => {
                    Filtered(0)
                }
                // procps-ng 4.0.8 clears -p on every user submission, even
                // empty or invalid input. Only Escape preserves the selection.
                (Monitor, Step::EffectiveUser(User) | Step::AnyUser(User)) => User,
                (Monitor | Filtered(_), Step::Filter(Filter) | Step::FilterCase(Filter)) => {
                    let case = if matches!(step, Step::FilterCase(_)) {
                        "case sensitive"
                    } else {
                        "ignoring case"
                    };
                    // At most five criteria fit in a 16-step script.
                    let prompt = format!("add filter #1 ({case}) as: [!]FLD?VAL ");
                    criterion_room = usize::from(size.1.get()).saturating_sub(prompt.len() + 2);
                    Filter
                }
                (Filter, Step::Criterion(value))
                    if (1..=criterion_room.min(32)).contains(&value.len())
                        && value.bytes().all(|byte| byte.is_ascii_graphic()) =>
                {
                    Criterion(value.len())
                }
                (Filtered(_), Step::ShowFilters(Filters)) => Filters,
                (Criterion(_) | Filters, Step::Enter(Filtered(visible))) if *visible <= count => {
                    Filtered(*visible)
                }
                (Monitor, Step::Help(Help)) => Help,
                (Monitor, Step::ColourMap(Colours))
                | (
                    Colours,
                    Step::ColourTarget('S' | 'M' | 'H' | 'T' | 'X')
                    | Step::ColourValue(0..=7)
                    | Step::Down(Colours),
                ) => Colours,
                (
                    Monitor,
                    Step::Reverse(Reordered)
                    | Step::SortLeft(Reordered)
                    | Step::SortRight(Reordered),
                ) if count > 1 => Monitor,
                (Monitor, Step::Down(Rows)) if count > 1 => Rows,
                (Monitor, Step::Right(Columns)) if count == 1 => Columns,
                (Monitor, Step::Fields(Fields))
                | (
                    Fields,
                    Step::Home(Fields)
                    | Step::Down(Fields)
                    | Step::Right(Fields)
                    | Step::Enter(Fields)
                    | Step::Space(Fields)
                    | Step::Sort(Fields),
                ) => Fields,
                (
                    Monitor,
                    Step::TaskStates(Monitor)
                    | Step::Memory(Monitor)
                    | Step::Processors(Monitor)
                    | Step::CommandLine(Monitor)
                    | Step::Forest(Monitor)
                    | Step::HighlightColumn(Monitor)
                    | Step::HighlightRows(Monitor)
                    | Step::Colour(Monitor),
                )
                | (Filtered(0), Step::Idle(Monitor))
                | (User, Step::Escape(Monitor))
                | (Rows, Step::Up(Monitor))
                | (Columns, Step::Left(Monitor))
                | (Colours, Step::Enter(Monitor))
                | (Fields | Help | Colours, Step::Quit(Monitor)) => Monitor,
                (Monitor | Windows(_) | Filtered(_), Step::Quit(Exit)) => Exit,
                _ => current
                    .window_step(step, &mut group_from)
                    .or_else(|| current.locate_step(step, count, size.1))
                    .ok_or("unexpected input or checkpoint for this screen")?,
            };
        }
        if current != Checkpoint::Exit {
            return Err("the final step must wait for exit");
        }
        Ok(())
    }
}

fn nonblocking(fd: &impl AsFd) -> io::Result<()> {
    fcntl_setfl(fd, fcntl_getfl(fd)? | OFlags::NONBLOCK)?;
    Ok(())
}

/// Retain the slave for the final termios check and the controller until
/// after the fixtures have reported their states (closing it sends SIGHUP).
pub(crate) struct Pty {
    controller: File,
    slave: OwnedFd,
    parser: vt100::Parser,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum RunError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("{0}")]
    Check(String),
}

impl Pty {
    pub(crate) fn open(script: &Terminal) -> io::Result<Self> {
        let pair = openpty(None, None)?;
        for fd in [&pair.master, &pair.slave] {
            fcntl_setfd(fd, FdFlags::CLOEXEC)?;
        }
        nonblocking(&pair.master)?;
        // The session leader still has to send its report after the hangup.
        signal_hook::flag::register(Signal::HUP.as_raw(), Arc::new(AtomicBool::new(false)))?;
        ioctl_tiocsctty(&pair.slave)?;
        let mut pty = Self {
            controller: pair.master.into(),
            slave: pair.slave,
            parser: vt100::Parser::new(script.rows, script.columns, 0),
        };
        pty.resize(script.rows, script.columns)?;
        Ok(pty)
    }

    fn resize(&mut self, rows: NonZeroU16, columns: NonZeroU16) -> io::Result<()> {
        tcsetwinsize(
            &self.slave,
            Winsize {
                ws_row: rows.get(),
                ws_col: columns.get(),
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
        )?;
        self.parser.set_size(rows, columns);
        Ok(())
    }

    fn send(&mut self, step: &Step) -> io::Result<Checkpoint> {
        let (bytes, next): (&[u8], _) = match *step {
            Step::Space(next) => (b" ", next),
            Step::Enter(next) => (b"\r", next),
            Step::Quit(next) => (b"q", next),
            Step::Help(next) => (b"h", next),
            Step::Inspect(Inspection::Enable) => (b"Y", Checkpoint::Enable),
            Step::Inspect(_) => (b"Y", Checkpoint::Inspect),
            Step::Delay(next) => (b"d", next),
            Step::SecureRefusal(key) => (
                &[u8::try_from(key).expect("validated secure refusal key")],
                Checkpoint::Message,
            ),
            Step::Alternate(next) => (b"A", next),
            Step::NextWindow(next) => (b"a", next),
            Step::PreviousWindow(next) => (b"w", next),
            Step::ToggleWindow(next) => (b"-", next),
            Step::InvertWindows(next) => (b"_", next),
            Step::Group(next) => (b"g", next),
            Step::Choose { key, wait } => (&[u8::try_from(key).expect("ASCII group key")], wait),
            Step::Idle(next) => (b"i", next),
            Step::TaskStates(next) => (b"t", next),
            Step::Memory(next) => (b"m", next),
            Step::Processors(next) => (b"1", next),
            Step::CommandLine(next) => (b"c", next),
            Step::Threads(next) => (b"H", next),
            Step::Forest(next) => (b"V", next),
            Step::HighlightColumn(next) => (b"x", next),
            Step::HighlightRows(next) => (b"y", next),
            Step::Colour(next) => (b"z", next),
            Step::ColourMap(next) => (b"Z", next),
            Step::ColourTarget(target) => (
                &[u8::try_from(target).expect("ASCII target")],
                Checkpoint::Colours,
            ),
            Step::ColourValue(value) => (&[b'0' + value], Checkpoint::Colours),
            Step::EffectiveUser(next) => (b"u", next),
            Step::AnyUser(next) => (b"U", next),
            Step::Escape(next) => (b"\x1b", next),
            Step::Filter(next) => (b"o", next),
            Step::FilterCase(next) => (b"O", next),
            Step::Criterion(ref value) => (value.as_bytes(), Checkpoint::Criterion(value.len())),
            Step::ShowFilters(next) => (b"\x0f", next),
            Step::Locate(next) => (b"L", next),
            Step::Query(_) => (LOCATE_QUERY.as_bytes(), Checkpoint::Query),
            Step::LocateNext(next) => (b"&", next),
            // Let the timed message expire without dismissing it with a key.
            Step::Resume(next) => return Ok(next),
            Step::Reverse(next) => (b"R", next),
            Step::SortLeft(next) => (b"<", next),
            Step::SortRight(next) => (b">", next),
            Step::Fields(next) => (b"f", next),
            Step::Sort(next) => (b"s", next),
            // xterm-256color in application cursor mode.
            Step::Home(next) => (b"\x1bOH", next),
            Step::Up(next) => (b"\x1bOA", next),
            Step::Down(next) => (b"\x1bOB", next),
            Step::Left(next) => (b"\x1bOD", next),
            Step::Right(next) => (b"\x1bOC", next),
            Step::Seconds(value) => {
                write!(self.controller, "{value}")?;
                return Ok(Checkpoint::Seconds(value));
            }
            Step::Resize([rows, columns]) => {
                self.resize(rows, columns)?;
                return Ok(Checkpoint::Monitor);
            }
        };
        self.controller.write_all(bytes)?;
        Ok(next)
    }

    pub(crate) fn run(
        &mut self,
        command: &mut Command,
        script: &Terminal,
        mask: &Mask,
        selection: &str,
        names: &mut PidNames,
    ) -> Result<(u32, Output), RunError> {
        let pids: Vec<_> = selection.split(',').collect();
        let original = tcgetattr(&self.slave).map_err(io::Error::from)?;
        let mut child = command
            .env("TERM", "xterm-256color")
            .stdin(self.slave.try_clone()?)
            .stdout(self.slave.try_clone()?)
            .stderr(Stdio::piped())
            .spawn_alone()?;
        names.extend([(COMMAND.to_owned(), child.id())]);
        let errors = child.stderr.take().expect("piped stderr");
        nonblocking(&errors)?;
        let mut session = Session {
            pty: self,
            child,
            errors,
            stderr: Vec::new(),
            remaining: 1024 * 1024,
        };
        let mut stdout = String::new();
        let mut steps = script.steps.iter();
        let mut next = Checkpoint::Monitor;
        let status = loop {
            let status = session.wait(next, &pids)?;
            // Field grids differ in size on Darwin. Synchronise each key on
            // a visible change, then compare the entire resulting monitor.
            if next != Checkpoint::Fields || status.is_some() {
                next.record(session.pty.parser.screen(), mask, names, &mut stdout);
            }
            if let Some(status) = status {
                break status;
            }
            next = match steps.next() {
                Some(step) => session.pty.send(step)?,
                // After the refusal, -n 2 exits without another keystroke.
                None => Checkpoint::Exit,
            };
        };
        if tcgetattr(&session.pty.slave).map_err(io::Error::from)? != original {
            return Err(RunError::Check(
                "top did not restore the terminal attributes".into(),
            ));
        }
        Ok((
            session.child.id(),
            Output {
                status,
                stdout: stdout.into_bytes(),
                stderr: session.stderr,
            },
        ))
    }
}

struct Session<'a> {
    pty: &'a mut Pty,
    child: Child,
    errors: ChildStderr,
    stderr: Vec<u8>,
    remaining: usize,
}

impl Session<'_> {
    /// Drain the rest of the update after the expected state appears.
    /// The outer runner bounds the whole group.
    fn wait(&mut self, next: Checkpoint, pids: &[&str]) -> Result<Option<ExitStatus>, RunError> {
        let before = next.before(self.pty.parser.screen(), pids);
        let deadline = Instant::now() + Duration::from_secs(5);
        let settle = Timespec::try_from(Duration::from_millis(25)).map_err(io::Error::other)?;
        let mut polled = 2;
        let mut changed = false;
        let mut update = matches!(
            next,
            Checkpoint::Monitor
                | Checkpoint::Windows(_)
                | Checkpoint::Filtered(_)
                | Checkpoint::Located(_)
                | Checkpoint::Reordered
                | Checkpoint::Rows
                | Checkpoint::Columns
                | Checkpoint::Colours
        )
        .then(Vec::new);
        loop {
            let status = self.child.try_wait()?;
            changed |= drain(&mut self.pty.controller, &mut self.remaining, |bytes| {
                self.pty.parser.process(bytes);
                if let Some(update) = &mut update {
                    update.extend_from_slice(bytes);
                }
            })?;
            drain(&mut self.errors, &mut self.remaining, |bytes| {
                self.stderr.extend_from_slice(bytes);
            })?;
            if status.is_some()
                && (next == Checkpoint::Exit || status.is_some_and(|s| !s.success()))
            {
                return Ok(status);
            }
            if status.is_some() || Instant::now() >= deadline {
                return Err(RunError::Check(format!(
                    "waiting for {next}: {status:?}; screen: {:?}; stderr: {:?}",
                    self.pty.parser.screen().contents(),
                    String::from_utf8_lossy(&self.stderr)
                )));
            }
            let mut fds = [
                PollFd::new(&self.pty.controller, PollFlags::IN),
                PollFd::new(&self.errors, PollFlags::IN),
            ];
            let ready = poll(&mut fds[..polled], Some(&settle)).map_err(io::Error::from)?;
            // A closed stderr pipe stays readable forever. Drain it once
            // more above, but do not let it prevent the screen settling.
            if fds[1].revents().contains(PollFlags::HUP) {
                polled = 1;
            }
            if ready != 0 || !changed {
                continue;
            }
            changed = false;
            let screen = self.pty.parser.screen();
            if next.reached(screen, pids, &before)
                && update
                    .as_deref()
                    .is_none_or(|bytes| update_complete(screen, bytes))
            {
                return Ok(None);
            }
        }
    }
}

fn drain(
    reader: &mut impl Read,
    remaining: &mut usize,
    mut consume: impl FnMut(&[u8]),
) -> Result<bool, RunError> {
    let mut bytes = [0; 8192];
    let mut received = false;
    loop {
        match reader.read(&mut bytes) {
            Ok(0) => break,
            Ok(count) => {
                *remaining = remaining
                    .checked_sub(count)
                    .ok_or_else(|| RunError::Check("terminal output exceeds 1 MiB".into()))?;
                consume(&bytes[..count]);
                received = true;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(received)
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::Checkpoint;
    use crate::{mask::Mask, pids::PidNames};

    #[test]
    fn messages_require_padding_and_a_hidden_cursor_above_the_task_header() {
        let mut parser = vt100::Parser::new(
            4.try_into().expect("rows"),
            80.try_into().expect("columns"),
            0,
        );
        let message = Checkpoint::Message;
        parser.process(b"\r\n  PID USER\x1b[HPID to renice ");
        assert!(!message.reached(parser.screen(), &[], ""));
        parser.process(b"\r Unavailable in secure mode ");
        assert!(!message.reached(parser.screen(), &[], ""));
        parser.process(b"\x1b[?25l");
        assert!(message.reached(parser.screen(), &[], ""));
        parser.process(b"\x08\x1b[K");
        assert!(!message.reached(parser.screen(), &[], ""));
        parser.process(b" \x1b[J");
        assert!(!message.reached(parser.screen(), &[], ""));
    }

    #[test]
    fn colours_wait_for_a_changed_preview_and_the_cursor_at_the_end_of_the_footer() {
        let mut parser = vt100::Parser::new(
            24.try_into().expect("rows"),
            80.try_into().expect("columns"),
            0,
        );
        let colours = Checkpoint::Colours;
        parser.process(b"Help for color mapping\r\ncurrent target is T\x1b[24;1H");
        assert!(!colours.reached(parser.screen(), &[], ""));
        parser.process(b"   <Enter> to commit ");
        assert!(!colours.reached(parser.screen(), &[], ""));
        parser.process(b"and end ");
        assert!(colours.reached(parser.screen(), &[], ""));
        let before = colours.before(parser.screen(), &[]);
        assert!(!colours.reached(parser.screen(), &[], &before));
        parser.process(b"\x1b[2;1Hcurrent target is H\x1b[24;1H   <Enter> to commit ");
        assert!(!colours.reached(parser.screen(), &[], &before));
        parser.process(b"and end ");
        assert!(colours.reached(parser.screen(), &[], &before));
    }

    #[test]
    fn colours_keep_sample_pids_and_values_even_when_they_match_the_fixture() {
        let mut parser = vt100::Parser::new(
            2.try_into().expect("rows"),
            12.try_into().expect("columns"),
            0,
        );
        parser.process(b"  PID VIRT\r\n\x1b[34m17284 1380");
        let names: PidNames = [("one".to_owned(), 17284)].into_iter().collect();
        let mask = Mask {
            top_columns: vec!["VIRT".to_owned()],
            ..Mask::default()
        };
        let mut output = String::new();
        Checkpoint::Colours.record(parser.screen(), &mask, &names, &mut output);
        Checkpoint::Monitor.record(parser.screen(), &mask, &names, &mut output);
        assert_eq!(
            output,
            "colours 12x2 cursor 1,10 visible\n|  PID VIRT  |\n|17284 1380  | 0..10:fg=4\n\
             monitor 12x2 cursor 1,10 visible\n|  PID VIRT  |\n|{one} ******| 0..10:fg=4\n"
        );
    }

    #[test]
    fn filter_list_accepts_none_or_a_full_width_truncation() {
        for listing in ["none", "'COMMAND=alpha' + '!COMMAND=beta"] {
            let text = format!("<Enter> to resume, filters: {listing} ");
            let mut parser = vt100::Parser::new(
                4.try_into().expect("rows"),
                u16::try_from(text.len() + 1)
                    .expect("short listing")
                    .try_into()
                    .expect("nonzero columns"),
                0,
            );
            parser.process(text.as_bytes());
            assert!(Checkpoint::Filters.reached(parser.screen(), &[], ""));
            parser.process(b"\r");
            assert!(!Checkpoint::Filters.reached(parser.screen(), &[], ""));
        }
    }

    #[test]
    fn windows_wait_for_the_full_selection_in_each_visible_group() {
        let mut parser = vt100::Parser::new(
            10.try_into().expect("rows"),
            20.try_into().expect("columns"),
            0,
        );
        let pids = ["12345", "23456"];
        let windows = Checkpoint::Windows(2);
        parser.process(b"\x1b[?25lTasks:\r\n\r\n1  PID\r\n 12345\r\n 23456\r\n");
        assert!(!windows.reached(parser.screen(), &pids, ""));
        parser.process(b"3  PID\r\n 23456\r\n 23456\r\n");
        assert!(!windows.reached(parser.screen(), &pids, ""));
        parser.process(b"\x1b[8;1H 12345\r\n");
        assert!(windows.reached(parser.screen(), &pids, ""));
        parser.process(b"\x1b[3;1H");
        assert!(!Checkpoint::Windows(0).reached(parser.screen(), &pids, ""));
        parser.process(b"\x1b[J");
        assert!(Checkpoint::Windows(0).reached(parser.screen(), &pids, ""));
    }

    #[test]
    fn group_selection_waits_for_the_one_key_prompt() {
        let mut parser = vt100::Parser::new(
            4.try_into().expect("rows"),
            40.try_into().expect("columns"),
            0,
        );
        parser.process(b"Choose field group (1 - 4)");
        assert!(!Checkpoint::Group.reached(parser.screen(), &[], ""));
        parser.process(b" ");
        assert!(Checkpoint::Group.reached(parser.screen(), &[], ""));
        parser.process(b"\x1b[?25l");
        assert!(!Checkpoint::Group.reached(parser.screen(), &[], ""));
    }

    #[test]
    fn a_sort_waits_for_the_complete_new_pid_order() {
        let mut parser = vt100::Parser::new(
            4.try_into().expect("rows"),
            12.try_into().expect("columns"),
            0,
        );
        let pids = ["12345", "23456"];
        parser.process(b"\x1b[?25lPID\r\n12345\r\n23456\r\n");
        let before = Checkpoint::Reordered.before(parser.screen(), &pids);
        parser.process(b"\x1b[2;7Hnew\x1b[4;1H");
        assert!(!Checkpoint::Reordered.reached(parser.screen(), &pids, &before));
        parser.process(b"\x1b[2;1H23456\x1b[4;1H");
        assert!(!Checkpoint::Reordered.reached(parser.screen(), &pids, &before));
        parser.process(b"\x1b[3;1H12345\x1b[4;1H");
        assert!(Checkpoint::Reordered.reached(parser.screen(), &pids, &before));
    }

    #[test]
    fn scrolling_waits_for_the_task_rows_to_change() {
        let mut parser = vt100::Parser::new(
            4.try_into().expect("rows"),
            24.try_into().expect("columns"),
            0,
        );
        parser
            .process(b"\x1b[?25lPID   USER S COMMAND\r\n12345 jane S alpha\r\n23456 jane S beta\r");
        assert!(!Checkpoint::Rows.reached(parser.screen(), &["12345", "23456"], ""));
        parser.process(b"\x1b[2;1H23456 jane S beta\x1b[K\r\n\x1b[J");
        assert!(Checkpoint::Rows.reached(parser.screen(), &["12345", "23456"], ""));
        parser.process(b"\x1b[HUSER S COMMAND\x1b[K\x1b[3;1H");
        assert!(!Checkpoint::Columns.reached(parser.screen(), &["23456"], ""));
        parser.process(b"\x1b[2;1Hjane S beta\x1b[K\r\n");
        assert!(Checkpoint::Columns.reached(parser.screen(), &["23456"], ""));
    }

    #[test]
    fn filtering_waits_for_the_last_stale_row_to_disappear() {
        let mut parser = vt100::Parser::new(
            4.try_into().expect("rows"),
            12.try_into().expect("columns"),
            0,
        );
        let pids = ["12345", "23456"];
        parser.process(b"\x1b[?25lPID\r\n12345\r\n23456\r");
        assert!(!Checkpoint::Filtered(1).reached(parser.screen(), &pids, ""));
        parser.process(b"\x1b[J");
        assert!(Checkpoint::Filtered(1).reached(parser.screen(), &pids, ""));
        parser.process(b"\x1b[2;1H99999\r\n");
        assert!(!Checkpoint::Filtered(1).reached(parser.screen(), &pids, ""));
        parser.process(b"\x1b[2;1H");
        assert!(!Checkpoint::Filtered(0).reached(parser.screen(), &pids, ""));
        parser.process(b"\x1b[J");
        assert!(Checkpoint::Filtered(0).reached(parser.screen(), &pids, ""));
    }

    #[test]
    fn locate_waits_for_the_exact_prompt_and_echo_with_a_visible_cursor() {
        let mut parser = vt100::Parser::new(
            4.try_into().expect("rows"),
            80.try_into().expect("columns"),
            0,
        );
        parser.process(b"\x1b[?25lLocate string ");
        assert!(!Checkpoint::Locate.reached(parser.screen(), &[], ""));
        parser.process(b"\x1b[?25h");
        assert!(Checkpoint::Locate.reached(parser.screen(), &[], ""));
        parser.process(b"D.");
        assert!(!Checkpoint::Query.reached(parser.screen(), &[], ""));
        parser.process(b"d");
        assert!(!Checkpoint::Query.reached(parser.screen(), &[], ""));
        parser.process(b"\x08D");
        assert!(Checkpoint::Query.reached(parser.screen(), &[], ""));
        parser.process(b"\r");
        assert!(!Checkpoint::Query.reached(parser.screen(), &[], ""));
    }

    #[test]
    fn a_filter_waits_for_the_prompt_and_the_complete_echo() {
        let mut parser = vt100::Parser::new(
            4.try_into().expect("rows"),
            80.try_into().expect("columns"),
            0,
        );
        parser.process(b"add filter #1 (ignoring case) as: ");
        assert!(!Checkpoint::Filter.reached(parser.screen(), &[], ""));
        parser.process(b"[!]FLD?VAL ");
        assert!(Checkpoint::Filter.reached(parser.screen(), &[], ""));
        let echoed = Checkpoint::Criterion("COMMAND=ALPHA".len());
        parser.process(b"COMMAND=A");
        assert!(!echoed.reached(parser.screen(), &[], ""));
        parser.process(b"LPHA");
        assert!(echoed.reached(parser.screen(), &[], ""));
    }

    #[test]
    fn fields_wait_for_visible_changes_including_focus_attributes() {
        let mut parser = vt100::Parser::new(
            4.try_into().expect("rows"),
            20.try_into().expect("columns"),
            0,
        );
        parser.process(b"Fields Management\r\n");
        assert!(!Checkpoint::Fields.reached(parser.screen(), &[], ""));
        parser.process(b"* PID");
        let before = Checkpoint::Fields.before(parser.screen(), &[]);
        parser.process(b"\x1b[2;3H");
        assert!(!Checkpoint::Fields.reached(parser.screen(), &[], &before));
        parser.process(b"\x1b[7mPID\x1b[m");
        assert!(Checkpoint::Fields.reached(parser.screen(), &[], &before));
    }
}
