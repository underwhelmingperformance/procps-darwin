// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
// SPDX-FileCopyrightText: 2011-2025 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated in part from procps-ng v4.0.8 src/top/top.c, src/top/top.h
// and src/top/top_nls.c.

use std::time::{Duration, Instant};

use crate::{
    ctype::width,
    program::PROCPS_NG_VERSION,
    top::{
        colour::{ColourEditor, ColourKey},
        field_editor::{EditKey, FieldEditor},
        fields::Field,
        number::make_float,
        options::{Options, UserMatch, Window, WindowFlags},
        parser::delay,
        process_action::{Operation, ProcessPrompt},
        screen::{Line, Style},
        terminfo::{Capabilities, Key as TerminalKey},
        text::delta,
        toggle::Toggle,
        window::Movement,
    },
};

/// `show_msg` pauses for `MSG_USLEEP` microseconds.
const MESSAGE_TIME: Duration = Duration::from_millis(1250);

/// A lone Esc is also the first byte of a cursor key. Give a split key a
/// short time to complete without blocking the terminal loop.
const KEY_TIME: Duration = Duration::from_millis(50);

/// What the terminal loop should do after handling an input event.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Action {
    None,
    /// Repaint the cached frame or help page without sampling.
    Redraw,
    /// Return to monitoring and request a fresh data frame.
    Refresh,
    Save,
    Sort(Sort),
    Toggle(Toggle),
    Colours,
    Palette(ColourEditor, bool),
    Fields,
    Edit(EditKey),
    Scroll(Movement),
    Coordinates,
    Groups(Groups),
    WindowHelp,
    Process(Operation),
    SubmitProcess(ProcessPrompt, String),
    OpenFilter(FilterPrompt),
    ApplyFilter(FilterPrompt, String),
    Idle,
    Reset,
    OpenInspection,
    SelectInspection(i32, String),
    Inspect(Key),
    FindInspection(String),
    OpenLocate,
    Locate(Option<String>),
    Quit,
}

impl Action {
    pub(super) fn needs_visible_window(&self) -> bool {
        matches!(
            self,
            Self::Idle
                | Self::OpenLocate
                | Self::Locate(_)
                | Self::Coordinates
                | Self::Scroll(_)
                | Self::OpenFilter(_)
                | Self::Sort(Sort::Previous | Sort::Next | Sort::Reverse)
                | Self::Toggle(
                    Toggle::Command
                        | Toggle::Column
                        | Toggle::Rows
                        | Toggle::Colours
                        | Toggle::Forest
                )
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Groups {
    Alternate,
    Cycle(bool),
    Select(usize),
    Next,
    Previous,
    Toggle,
    Invert,
    ResetAll,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FilterPrompt {
    User(UserMatch),
    Column { case_sensitive: bool },
    Summary,
}

impl FilterPrompt {
    fn label(self, window: &Window) -> String {
        match self {
            Self::User(_) => "Which user (blank for all)".to_owned(),
            Self::Column { case_sensitive } => {
                let number = window.filters.entries().len() + 1;
                let case = if case_sensitive {
                    "case sensitive"
                } else {
                    "ignoring case"
                };
                format!("add filter #{number} ({case}) as: [!]FLD?VAL")
            }
            Self::Summary => String::from_utf8_lossy(&window.filters.summary()).into_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Sort {
    Previous,
    Next,
    Reverse,
    By(Field),
}

impl Sort {
    fn from_key(key: Key) -> Option<Self> {
        Some(match key {
            Key::Character('<') => Self::Previous,
            Key::Character('>') => Self::Next,
            Key::Character('R') => Self::Reverse,
            Key::Character('M') => Self::By(Field::Memory),
            Key::Character('N') => Self::By(Field::Pid),
            Key::Character('P') => Self::By(Field::Cpu),
            Key::Character('T') => Self::By(Field::TimeHundredths),
            _ => return None,
        })
    }
}

/// The help cursor follows the final line. The prompt cursor is an absolute
/// zero-based column on the message row. Both other views hide the cursor.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum View {
    Monitor,
    Inspection,
    Colours {
        editor: ColourEditor,
        group: Vec<u8>,
    },
    Fields {
        editor: FieldEditor,
        group: Vec<u8>,
    },
    Help {
        lines: Vec<Line>,
    },
    Prompt {
        label: String,
        text: String,
        cursor: usize,
        overwrite: bool,
    },
    Message {
        text: String,
    },
}

#[derive(Clone, Copy, Debug)]
enum Purpose {
    Delay,
    EnableInspection,
    InspectPid(i32),
    InspectSearch,
    Locate,
    Filter(FilterPrompt),
    Process(ProcessPrompt),
}

#[derive(Debug)]
enum Page {
    Monitor,
    Inspection,
    Help,
    Choose,
    Windows([Vec<u8>; 4]),
    Fields(FieldEditor),
    Colours(ColourEditor),
    Editing {
        editor: Editor,
        purpose: Purpose,
        label: String,
    },
    Message {
        text: String,
        until: Option<Instant>,
    },
}

pub(super) struct Input {
    page: Page,
    secure: bool,
    cumulative: bool,
    window: Vec<u8>,
    delay: Duration,
    history: Vec<String>,
    overwrite: bool,
    keys: Vec<(Key, Vec<u8>)>,
    pending: Vec<u8>,
    key_deadline: Option<Instant>,
}

impl Input {
    pub(super) fn new(options: &Options) -> Self {
        Self {
            page: Page::Monitor,
            secure: options.secure,
            cumulative: options.window.flags.contains(WindowFlags::SHOW_CTIMES),
            window: options.group_label(),
            delay: options.delay,
            history: Vec::new(),
            overwrite: false,
            keys: Vec::new(),
            pending: Vec::new(),
            key_deadline: None,
        }
    }

    pub(super) fn with_terminal(options: &Options, caps: &Capabilities) -> Self {
        let mut input = Self::new(options);
        input.keys = caps
            .keys()
            .map(|(key, bytes)| (key.into(), bytes.to_vec()))
            .collect();
        input
    }

    /// `IOKEY_INIT` uses `kbs` only when the terminal disables `VERASE`.
    pub(super) fn set_erase_byte(&mut self, erase: Option<u8>) {
        if let Some(byte) = erase {
            self.keys.retain(|(key, _)| *key != Key::Backspace);
            self.keys.insert(0, (Key::Backspace, vec![byte]));
        }
    }

    fn key(&self) -> Option<Key> {
        for (key, bytes) in &self.keys {
            if *bytes == self.pending {
                // `IOKEY_NEXT` returns printable input before it checks the
                // key table, even when that byte is the erase character.
                if *key == Key::Backspace
                    && matches!(self.page, Page::Editing { .. })
                    && !bytes[0].is_ascii_control()
                {
                    break;
                }
                return Some(*key);
            }
            if bytes.starts_with(&self.pending) {
                return None;
            }
        }
        decode(&self.pending)
    }

    pub(super) const fn delay(&self) -> Duration {
        self.delay
    }

    pub(super) fn inspect_prompt(&mut self, pid: Option<i32>) {
        let (label, purpose) = pid.map_or_else(
            || {
                (
                    "to enable 'Y' press <Enter> then type 'W' and restart top".to_owned(),
                    Purpose::EnableInspection,
                )
            },
            |pid| {
                (
                    format!("inspect at PID [default pid = {pid}]"),
                    Purpose::InspectPid(pid),
                )
            },
        );
        self.page = Page::Editing {
            editor: Editor::default(),
            purpose,
            label,
        };
    }

    pub(super) fn inspect(&mut self) {
        self.page = Page::Inspection;
    }

    pub(super) fn resume(&mut self) {
        self.page = Page::Monitor;
    }

    pub(super) fn inspect_search(&mut self) {
        self.page = Page::Editing {
            editor: Editor::default(),
            purpose: Purpose::InspectSearch,
            label: "Locate string".to_owned(),
        };
    }

    pub(super) fn open_locate(&mut self) {
        self.page = Page::Editing {
            editor: Editor::default(),
            purpose: Purpose::Locate,
            label: "Locate string".to_owned(),
        };
    }

    pub(super) fn open_process(&mut self, prompt: ProcessPrompt) {
        self.page = Page::Editing {
            editor: Editor::default(),
            purpose: Purpose::Process(prompt),
            label: prompt.label(),
        };
    }

    pub(super) fn open_filter(&mut self, prompt: FilterPrompt, window: &Window) {
        self.page = Page::Editing {
            editor: Editor::default(),
            purpose: Purpose::Filter(prompt),
            label: prompt.label(window),
        };
    }

    pub(super) fn open_colours(&mut self, editor: ColourEditor) {
        self.page = Page::Colours(editor);
    }

    fn colour(&mut self, key: ColourKey) -> Action {
        let Page::Colours(editor) = &mut self.page else {
            return Action::None;
        };
        let done = editor.apply(key);
        let result = Action::Palette(*editor, done);
        if done {
            self.page = Page::Monitor;
        }
        result
    }

    pub(super) fn windows(&mut self, groups: [Vec<u8>; 4]) {
        self.page = Page::Windows(groups);
    }

    pub(super) fn change_group(&mut self, options: &Options) -> Action {
        self.window = options.group_label();
        self.cumulative = options.window.flags.contains(WindowFlags::SHOW_CTIMES);
        match self.page {
            Page::Fields(_) => Action::Fields,
            Page::Colours(_) => Action::Colours,
            Page::Windows(_) => Action::Redraw,
            _ => Action::Refresh,
        }
    }

    pub(super) fn open_fields(&mut self, window: &Window) {
        self.page = Page::Fields(FieldEditor::new(window));
    }

    pub(super) fn edit_field(&mut self, key: EditKey, window: &mut Window) -> bool {
        let Page::Fields(editor) = &mut self.page else {
            return false;
        };
        editor.apply(key, window)
    }

    pub(super) fn view(&self, columns: usize) -> View {
        match &self.page {
            Page::Monitor => View::Monitor,
            Page::Inspection => View::Inspection,
            Page::Help => View::Help { lines: self.help() },
            Page::Windows(groups) => View::Help {
                lines: self.window_help(groups),
            },
            Page::Choose => {
                let label = prompt("Choose field group (1 - 4)", columns);
                View::Prompt {
                    cursor: label.len(),
                    label,
                    text: String::new(),
                    overwrite: false,
                }
            }
            Page::Colours(editor) => View::Colours {
                editor: *editor,
                group: self.window.clone(),
            },
            Page::Fields(editor) => View::Fields {
                editor: *editor,
                group: self.window.clone(),
            },
            Page::Message { text, .. } => {
                let end = text.floor_char_boundary(columns.saturating_sub(2));
                View::Message {
                    text: format!(" {} ", &text[..end]),
                }
            }
            Page::Editing {
                editor,
                purpose,
                label,
            } => editor.view(label, *purpose, columns, self.overwrite),
        }
    }

    /// `help_view`, with only commands available in the single window.
    fn help(&self) -> Vec<Line> {
        let on = |value| if value { "On" } else { "Off" };
        let mut title = Line::new(Style::Bold, "Help for Interactive Commands");
        title.push(Style::Normal, format!(" - procps-ng {PROCPS_NG_VERSION}"));

        let mut settings = Line::new(Style::Normal, "Window ");
        settings.push(Style::Header, &self.window);
        settings.push(Style::Normal, ": ");
        settings.push(Style::Summary, "Cumulative mode ");
        settings.push(Style::Bold, on(self.cumulative));
        settings.push(Style::Normal, ".  ");
        settings.push(Style::Header, "System");
        settings.push(Style::Normal, ": ");
        settings.push(Style::Summary, "Delay ");
        settings.push(Style::Bold, format!("{:.1} secs", self.delay.as_secs_f32()));
        settings.push(Style::Normal, "; ");
        settings.push(Style::Summary, "Secure mode ");
        settings.push(Style::Bold, on(self.secure));
        settings.push(Style::Normal, ".");

        let mut lines = vec![
            title,
            settings,
            Line::default(),
            Line::new(Style::Normal, "  h,?          Show this help"),
            Line::new(Style::Normal, "  Enter,Space  Refresh the display"),
        ];
        if !self.secure {
            lines.push(Line::new(Style::Normal, "  d,s          Set delay"));
            lines.push(Line::new(
                Style::Normal,
                "  k,r          Signal a process or change its nice value",
            ));
        }
        lines.extend([
            Line::new(
                Style::Normal,
                "  <,>,R        Previous or next sort column; reverse sort order",
            ),
            Line::new(
                Style::Normal,
                "  M,N,P,T      Sort by memory, PID, CPU or time",
            ),
            Line::new(
                Style::Normal,
                "  f            Manage fields and select the sort field",
            ),
            Line::new(
                Style::Normal,
                "  Arrows,PgUp/PgDn,Home/End  Scroll; C toggles coordinates",
            ),
            Line::new(
                Style::Normal,
                "  L,&          Locate text or find the next occurrence",
            ),
            Line::new(
                Style::Normal,
                "  o,O,Ctrl-O   Filter by column (ignore or match case); list filters",
            ),
            Line::new(
                Style::Normal,
                "  u,U          Filter by effective user or any user",
            ),
            Line::new(
                Style::Normal,
                "  i,=          Toggle idle tasks; reset selection and filters",
            ),
            Line::new(
                Style::Normal,
                "  c,H,V        Toggle command lines, threads and forest view",
            ),
            Line::new(
                Style::Normal,
                "  x,y,z,Z      Highlight sort column or running tasks; toggle or edit colours",
            ),
            Line::new(
                Style::Normal,
                "  1,5,t,m      CPUs, core types, task states and memory",
            ),
            Line::new(
                Style::Normal,
                "  A,g,a,w      Toggle windows, select a group or cycle groups",
            ),
            Line::new(
                Style::Normal,
                "  -,_          Toggle one window or invert all; H for window help",
            ),
            Line::new(Style::Normal, "  Y            Inspect a process"),
            Line::new(Style::Normal, "  W,q          Write configuration; quit"),
            Line::default(),
            Line::new(Style::Normal, "Type 'q' or <Esc> to continue "),
        ]);
        lines
    }

    fn window_help(&self, groups: &[Vec<u8>; 4]) -> Vec<Line> {
        let mut title = Line::new(Style::Bold, "Help for Windows / Field Groups");
        title.push(Style::Normal, " - Current Window: ");
        title.push(Style::Header, &self.window);
        let mut lines = vec![
            title,
            Line::default(),
            Line::new(
                Style::Normal,
                "  A       Switch between single and alternate display",
            ),
            Line::new(Style::Normal, "  g       Choose a field group by number"),
        ];
        for (index, name) in groups.iter().enumerate() {
            let mut group = Line::new(Style::Bold, format!("          {} = ", index + 1));
            group.push(Style::Normal, name);
            lines.push(group);
        }
        lines.extend([
            Line::default(),
            Line::new(Style::Bold, "In alternate display mode:"),
            Line::new(Style::Normal, "  a,w     Select the next or previous group"),
            Line::new(
                Style::Normal,
                "  -,_     Toggle the current window or invert all windows",
            ),
            Line::new(
                Style::Normal,
                "  =,+     Reset the current window or all windows",
            ),
            Line::default(),
            Line::new(
                Style::Normal,
                "Use 1 to 4, a or w now. Press Enter to return ",
            ),
        ]);
        lines
    }

    pub(super) const fn deadline(&self) -> Option<Instant> {
        match self.page {
            Page::Message { until, .. } => until,
            _ => self.key_deadline,
        }
    }

    pub(super) fn expire(&mut self, now: Instant) -> Action {
        if self.deadline().is_none_or(|end| now < end) {
            return Action::None;
        }
        let incomplete = !self.pending.is_empty() && self.pending != b"\x1b";
        self.clear_key();
        // Dismissing a message pauses sampling until the key completes or
        // expires.
        if incomplete && !matches!(self.page, Page::Monitor) {
            return Action::None;
        }
        if matches!(
            self.page,
            Page::Editing {
                purpose: Purpose::InspectSearch,
                ..
            }
        ) {
            self.inspect();
            return Action::Redraw;
        }
        if matches!(self.page, Page::Colours(_)) {
            return self.colour(ColourKey::Escape);
        }
        self.page = Page::Monitor;
        Action::Refresh
    }

    /// `SIGWINCH` interrupts `ioline` like an empty line. `help_view` instead
    /// redisplays the same page.
    pub(super) fn resize(&mut self) -> Action {
        self.clear_key();
        match self.page {
            Page::Editing {
                purpose: Purpose::InspectSearch,
                ..
            } => {
                self.inspect();
                Action::Redraw
            }
            Page::Inspection
            | Page::Help
            | Page::Windows(_)
            | Page::Choose
            | Page::Fields(_)
            | Page::Colours(_)
            | Page::Message { .. } => Action::Redraw,
            Page::Editing {
                purpose: Purpose::Filter(prompt @ FilterPrompt::User(_)),
                ..
            } => {
                self.page = Page::Monitor;
                Action::ApplyFilter(prompt, String::new())
            }
            Page::Monitor | Page::Editing { .. } => {
                self.page = Page::Monitor;
                Action::Refresh
            }
        }
    }

    fn clear_key(&mut self) {
        self.pending.clear();
        self.key_deadline = None;
    }

    /// One terminal read. `IOKEY_ONCE` reads just one command even when
    /// several arrive together. Only `ioline` consumes a whole line. Do not
    /// replay typeahead from one page as commands on the next. `has_tasks`
    /// describes the snapshot (`PIDSmaxt`), not the visible rows.
    pub(super) fn feed(
        &mut self,
        bytes: &[u8],
        now: Instant,
        has_tasks: bool,
        columns: usize,
    ) -> Action {
        if bytes.is_empty() {
            return Action::Quit;
        }
        let mut action = Action::None;
        if matches!(self.page, Page::Message { .. }) {
            self.page = Page::Monitor;
            action = Action::Redraw;
        }
        let mut room = None;
        for &byte in bytes {
            self.pending.push(byte);
            let Some(key) = self.key() else {
                self.key_deadline = Some(now + KEY_TIME);
                continue;
            };
            self.clear_key();
            match &mut self.page {
                Page::Inspection => return Action::Inspect(key),
                Page::Help | Page::Fields(_) if key == Key::Character('q') => {
                    self.page = Page::Monitor;
                    return Action::Refresh;
                }
                Page::Help if key == Key::Character('H') => return Action::WindowHelp,
                Page::Help => return Action::Redraw,
                Page::Choose => {
                    self.page = Page::Monitor;
                    return key.group().map_or(Action::Refresh, Action::Groups);
                }
                Page::Windows(_) if matches!(key, Key::Enter | Key::Character('q')) => {
                    self.page = Page::Monitor;
                    return Action::Refresh;
                }
                Page::Windows(_) => return key.group().map_or(Action::Redraw, Action::Groups),
                Page::Fields(_) | Page::Colours(_) if matches!(key, Key::Character('a' | 'w')) => {
                    return Action::Groups(Groups::Cycle(key == Key::Character('a')));
                }
                Page::Colours(_) => {
                    let command = match key {
                        Key::Up => ColourKey::Up,
                        Key::Down => ColourKey::Down,
                        Key::Enter => ColourKey::Enter,
                        Key::Character(ch) => ColourKey::Character(ch),
                        _ => return Action::Redraw,
                    };
                    return self.colour(command);
                }
                Page::Fields(_) => return key.edit().map_or(Action::Redraw, Action::Edit),
                Page::Editing {
                    editor,
                    purpose,
                    label,
                } => {
                    if key == Key::Enter {
                        if matches!(purpose, Purpose::Process(_) | Purpose::InspectPid(_))
                            && editor.truncated
                        {
                            return self.message("Process input too long", now);
                        }
                        let line = std::mem::take(&mut editor.text);
                        let target = *purpose;
                        return self.submit(target, line, now);
                    }
                    let available = room.get_or_insert_with(|| {
                        // A truncated PID can select another process. Scroll
                        // the input independently of the width of the prompt.
                        if matches!(purpose, Purpose::Process(_) | Purpose::InspectPid(_)) {
                            return usize::MAX;
                        }
                        columns.saturating_sub(cells(&prompt(label, columns)))
                    });
                    editor.edit(key, &self.history, &mut self.overwrite, *available);
                    action = Action::Redraw;
                }
                Page::Monitor | Page::Message { .. } => return self.command(key, now, has_tasks),
            }
        }
        action
    }

    fn command(&mut self, key: Key, now: Instant, has_tasks: bool) -> Action {
        self.page = match key {
            Key::Character('q') => return Action::Quit,
            Key::Character('W') => return Action::Save,
            Key::Character('=') => return Action::Reset,
            _ if !has_tasks => return Action::Refresh,
            Key::Character('Y') => return Action::OpenInspection,
            Key::Character('L') => return Action::OpenLocate,
            Key::Character('&') => return Action::Locate(None),
            Key::Character('i') => return Action::Idle,
            Key::Character(ch @ ('o' | 'O')) => {
                return Action::OpenFilter(FilterPrompt::Column {
                    case_sensitive: ch == 'O',
                });
            }
            Key::Character('u') => {
                return Action::OpenFilter(FilterPrompt::User(UserMatch::Effective));
            }
            Key::Character('U') => return Action::OpenFilter(FilterPrompt::User(UserMatch::Any)),
            Key::ControlO => return Action::OpenFilter(FilterPrompt::Summary),
            Key::Character(' ') | Key::Enter => return Action::Refresh,
            Key::Character('h' | '?') => Page::Help,
            Key::Character('f') => return Action::Fields,
            Key::Character('g') => Page::Choose,
            Key::Character('A') => return Action::Groups(Groups::Alternate),
            Key::Character('a') => return Action::Groups(Groups::Next),
            Key::Character('w') => return Action::Groups(Groups::Previous),
            Key::Character('-') => return Action::Groups(Groups::Toggle),
            Key::Character('_') => return Action::Groups(Groups::Invert),
            Key::Character('+') => return Action::Groups(Groups::ResetAll),
            Key::Character('Z') => return Action::Colours,
            Key::Character('C') => return Action::Coordinates,
            Key::Character('d' | 's' | 'k' | 'r') | Key::ControlR if self.secure => {
                return self.message("Unavailable in secure mode", now);
            }
            Key::Character('k') => return Action::Process(Operation::Signal),
            Key::Character('r') => return Action::Process(Operation::Renice),
            Key::Character('d' | 's') => Page::Editing {
                editor: Editor::default(),
                purpose: Purpose::Delay,
                label: format!("Change delay from {:.1} to", self.delay.as_secs_f32()),
            },
            _ => {
                if let Some(toggle) = key.toggle() {
                    return Action::Toggle(toggle);
                }
                if let Some(movement) = key.movement() {
                    return Action::Scroll(movement);
                }
                if let Some(sort) = Sort::from_key(key) {
                    return Action::Sort(sort);
                }
                return self.message("Unknown command - try 'h' for help", now);
            }
        };
        Action::Redraw
    }

    fn message(&mut self, text: &str, now: Instant) -> Action {
        self.defer_message(text.to_owned());
        self.start_message_timer(now);
        Action::Redraw
    }

    pub(super) fn defer_message(&mut self, text: String) {
        self.page = Page::Message { text, until: None };
    }

    pub(super) fn start_message_timer(&mut self, now: Instant) {
        if let Page::Message { until, .. } = &mut self.page {
            until.get_or_insert_with(|| now + MESSAGE_TIME);
        }
    }

    fn submit(&mut self, purpose: Purpose, line: String, now: Instant) -> Action {
        self.page = Page::Monitor;
        if !line.is_empty() {
            // `ioline` recalls even invalid lines, newest first without
            // duplicates.
            self.history.retain(|saved| *saved != line);
            self.history.insert(0, line.clone());
            self.history.truncate(50);
        }
        match purpose {
            Purpose::InspectPid(pid) => return Action::SelectInspection(pid, line),
            Purpose::InspectSearch => {
                self.inspect();
                return Action::FindInspection(line);
            }
            Purpose::Locate => return Action::Locate(Some(line)),
            Purpose::Process(prompt) => return Action::SubmitProcess(prompt, line),
            Purpose::EnableInspection | Purpose::Filter(FilterPrompt::Summary) => {
                return Action::Refresh;
            }
            Purpose::Filter(prompt) => return Action::ApplyFilter(prompt, line),
            Purpose::Delay if line.is_empty() => return Action::Refresh,
            Purpose::Delay => (),
        }
        let seconds = make_float(line.as_bytes(), false);
        if let Some(interval) = seconds.and_then(delay) {
            self.delay = interval;
            Action::Refresh
        } else {
            self.message("Unacceptable floating point", now)
        }
    }
}

fn prompt(text: &str, columns: usize) -> String {
    let mut label = text[..text.floor_char_boundary(columns.saturating_sub(2))].to_owned();
    label.push(' ');
    label
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Key {
    Character(char),
    ControlO,
    ControlR,
    Enter,
    Backspace,
    Delete,
    Insert,
    Left,
    Right,
    Home,
    End,
    Up,
    Down,
    PageUp,
    PageDown,
    Unknown,
}

impl Key {
    fn group(self) -> Option<Groups> {
        match self {
            Self::Character(ch @ '1'..='4') => Some(Groups::Select(ch as usize - '1' as usize)),
            Self::Character(ch @ ('a' | 'w')) => Some(Groups::Cycle(ch == 'a')),
            _ => None,
        }
    }

    fn toggle(self) -> Option<Toggle> {
        Some(match self {
            Self::Character('c') => Toggle::Command,
            Self::Character('H') => Toggle::Threads,
            Self::Character('V') => Toggle::Forest,
            Self::Character('x') => Toggle::Column,
            Self::Character('y') => Toggle::Rows,
            Self::Character('z') => Toggle::Colours,
            Self::Character('1') => Toggle::Processors,
            Self::Character('5') => Toggle::CoreTypes,
            Self::Character('t') => Toggle::States,
            Self::Character('m') => Toggle::Memory,
            _ => return None,
        })
    }

    fn edit(self) -> Option<EditKey> {
        Some(match self {
            Self::Up => EditKey::Up,
            Self::Down => EditKey::Down,
            Self::Left | Self::Enter => EditKey::Left,
            Self::Right => EditKey::Right,
            Self::Home | Self::PageUp => EditKey::First,
            Self::End | Self::PageDown => EditKey::Last,
            Self::Character(' ' | 'd') => EditKey::Toggle,
            Self::Character('s') => EditKey::Sort,
            _ => return None,
        })
    }

    fn movement(self) -> Option<Movement> {
        Some(match self {
            Self::Up => Movement::Up,
            Self::Down => Movement::Down,
            Self::Left => Movement::Left,
            Self::Right => Movement::Right,
            Self::Home => Movement::Home,
            Self::End => Movement::End,
            Self::PageUp => Movement::PageUp,
            Self::PageDown => Movement::PageDown,
            _ => return None,
        })
    }
}

impl From<TerminalKey> for Key {
    fn from(key: TerminalKey) -> Self {
        match key {
            TerminalKey::Backspace => Self::Backspace,
            TerminalKey::Delete => Self::Delete,
            TerminalKey::Insert => Self::Insert,
            TerminalKey::Left => Self::Left,
            TerminalKey::Right => Self::Right,
            TerminalKey::Home => Self::Home,
            TerminalKey::End => Self::End,
            TerminalKey::Up => Self::Up,
            TerminalKey::Down => Self::Down,
            TerminalKey::PageDown => Self::PageDown,
            TerminalKey::PageUp => Self::PageUp,
            TerminalKey::BackTab => Self::Unknown,
        }
    }
}

/// Cursor keys in normal and keypad modes, plus `iokey`'s Meta aliases.
/// `None` means an incomplete key, never a whole unrecognised sequence.
fn decode(bytes: &[u8]) -> Option<Key> {
    Some(match bytes {
        b"\n" | b"\r" => Key::Enter,
        b"\x0f" => Key::ControlO,
        b"\x12" => Key::ControlR,
        b"\x08" | b"\x7f" => Key::Backspace,
        b"\x1b[2~" => Key::Insert,
        b"\x1b[3~" => Key::Delete,
        b"\x1b[A" | b"\x1bOA" | b"\x1bk" | b"\xc3\xab" => Key::Up,
        b"\x1b[B" | b"\x1bOB" | b"\x1bj" | b"\xc3\xaa" => Key::Down,
        b"\x1b[C" | b"\x1bOC" | b"\x1bl" | b"\xc3\xac" => Key::Right,
        b"\x1b[D" | b"\x1bOD" | b"\x1bh" | b"\xc3\xa8" => Key::Left,
        b"\x1b[H" | b"\x1bOH" | b"\x1b[1~" | b"\x1b\x08" | b"\xc2\x88" => Key::Home,
        b"\x1b[F" | b"\x1bOF" | b"\x1b[4~" | b"\x1b\x0c" | b"\xc2\x8c" => Key::End,
        b"\x1b[5~" | b"\x1b\x0b" | b"\xc2\x8b" => Key::PageUp,
        b"\x1b[6~" | b"\x1b\x0a" | b"\xc2\x8a" => Key::PageDown,
        b"\x1b" | b"\x1bO" => return None,
        [0x1b, b'[', rest @ ..]
            if rest.len() < 16 && rest.iter().all(|b| (0x20..=0x3f).contains(b)) =>
        {
            return None;
        }
        [0x1b, ..] => Key::Unknown,
        _ => match std::str::from_utf8(bytes) {
            Ok(s) => s
                .chars()
                .next()
                .filter(|&c| width(c).is_some())
                .map_or(Key::Unknown, Key::Character),
            Err(error) if error.error_len().is_none() => return None,
            Err(_) => Key::Unknown,
        },
    })
}

fn cells(text: &str) -> usize {
    text.len() - delta(text.as_bytes())
}

/// `ioline` keeps a byte position and counts screen cells separately.
#[derive(Debug, Default)]
struct Editor {
    text: String,
    position: usize,
    recalled: usize,
    truncated: bool,
}

impl Editor {
    fn view(&self, title: &str, purpose: Purpose, columns: usize, overwrite: bool) -> View {
        // A line recalled from a wider window may need the label's space.
        const SHORT_LABEL: &str = "Delay: ";
        let mut label = match purpose {
            Purpose::Process(target) if title.len() + 12 > columns => {
                prompt(&target.short_label(), columns)
            }
            _ => prompt(title, columns),
        };
        let mut text = self.text.as_str();
        let length = cells(text);
        if cells(&label) + length >= columns {
            label.clear();
            if matches!(purpose, Purpose::Delay) && SHORT_LABEL.len() + length < columns {
                label.push_str(SHORT_LABEL);
            }
        }

        let (before, after) = text.split_at(self.position);
        let mut cursor = cells(&label) + cells(before);
        let cursor_width = after.chars().next().and_then(width).unwrap_or(1).max(1);
        for ch in before.chars() {
            if cursor + cursor_width <= columns {
                break;
            }
            text = &text[ch.len_utf8()..];
            cursor -= width(ch).unwrap_or(1);
        }
        View::Prompt {
            label,
            text: text.into(),
            cursor,
            overwrite,
        }
    }

    fn edit(&mut self, key: Key, history: &[String], overwrite: &mut bool, room: usize) {
        match key {
            Key::Insert => *overwrite = !*overwrite,
            Key::Home => self.position = 0,
            Key::End => self.position = self.text.len(),
            Key::Backspace | Key::Left if self.position > 0 => {
                self.position = self.text.floor_char_boundary(self.position - 1);
                if key == Key::Backspace {
                    self.text.remove(self.position);
                }
            }
            Key::Delete if self.position < self.text.len() => {
                self.text.remove(self.position);
            }
            Key::Right if self.position < self.text.len() => {
                self.position = self.text.ceil_char_boundary(self.position + 1);
            }
            Key::Up if self.recalled < history.len() => {
                self.text.clone_from(&history[self.recalled]);
                self.recalled += 1;
                self.position = self.text.len();
            }
            Key::Down => {
                self.recalled = self.recalled.saturating_sub(1);
                if self.recalled == 0 {
                    self.text.clear();
                } else {
                    self.text.clone_from(&history[self.recalled - 1]);
                }
                self.position = self.text.len();
            }
            // Reserve two screen cells and four bytes for the next character
            // as in `scrNXT` and `bufNXT` (`bufMAX` is MEDBUFSIZ - 1).
            Key::Character(c)
                if cells(&self.text) + 2 < room
                    && self.position + 4 < 255
                    && self.text.len() < 255 =>
            {
                if *overwrite && self.position < self.text.len() {
                    self.text.remove(self.position);
                }
                self.text.insert(self.position, c);
                self.position += c.len_utf8();
            }
            Key::Character(_) => self.truncated = true,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use assert_matches::assert_matches;
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{Action, Input, Key, Operation, ProcessPrompt, View};
    use crate::{
        program::PROCPS_NG_VERSION,
        top::options::{Options, WindowFlags},
    };

    fn prompt(text: &str, position: usize, overwrite: bool) -> View {
        let label = "Change delay from 1.5 to ";
        View::Prompt {
            label: label.into(),
            text: text.into(),
            cursor: label.len() + position,
            overwrite,
        }
    }

    #[rstest]
    #[case::quit(b"q", Action::Quit)]
    #[case::line_feed(b"\n", Action::Refresh)]
    #[case::return_key(b"\r", Action::Refresh)]
    #[case::space(b" ", Action::Refresh)]
    #[case::only_first_command(b" q", Action::Refresh)]
    fn commands_while_monitoring(#[case] keys: &[u8], #[case] action: Action) {
        let mut input = Input::new(&Options::default());
        assert_eq!(input.feed(keys, Instant::now(), true, 80), action);
        assert_eq!(input.view(80), View::Monitor);
    }

    #[rstest]
    #[case::signal_pid(Operation::Signal, false, "43")]
    #[case::renice_pid(Operation::Renice, false, "12346")]
    #[case::signal_name(Operation::Signal, true, "KILL")]
    #[case::renice_value(Operation::Renice, true, "-10")]
    fn narrow_process_prompts_submit_the_whole_input(
        #[case] operation: Operation,
        #[case] value: bool,
        #[case] text: &str,
    ) {
        let mut input = Input::new(&Options::default());
        let mut info = procps_core::testing::process(12345, "sample").info;
        info.start_time += Duration::from_secs(1);
        let prompt = if value {
            let target = crate::top::process_action::Target::new(&info).expect("sampled PID");
            ProcessPrompt::Value(operation, target)
        } else {
            ProcessPrompt::Choose(operation, info.pid)
        };
        input.open_process(prompt);
        let now = Instant::now();
        assert_eq!(input.feed(text.as_bytes(), now, true, 40), Action::Redraw);
        let View::Prompt {
            text: displayed,
            cursor,
            ..
        } = input.view(40)
        else {
            panic!("expected a process prompt");
        };
        assert_eq!(displayed, text);
        assert!(cursor < 40);
        assert_eq!(
            input.feed(b"\r", now, true, 40),
            Action::SubmitProcess(prompt, text.to_owned())
        );
    }

    #[test]
    fn overlong_process_input_never_submits_a_valid_prefix() {
        let mut input = Input::new(&Options::default());
        input.open_process(ProcessPrompt::Choose(
            Operation::Signal,
            darwin_proc::Pid::from(42),
        ));
        let bytes = format!("{}43\r", "0".repeat(250));
        assert_eq!(
            input.feed(bytes.as_bytes(), Instant::now(), true, 40),
            Action::Redraw
        );
        assert_matches!(input.view(40), View::Message { .. });
    }

    #[test]
    fn commands_that_need_tasks_do_not_open_a_page_without_them() {
        let now = Instant::now();
        let mut input = Input::new(&Options::default());
        for key in b"h?ds~ <>RMNPTfCoOuUi\x0f" {
            assert_eq!(input.feed(&[*key], now, false, 80), Action::Refresh);
            assert_eq!(input.view(80), View::Monitor);
        }
        assert_eq!(input.feed(b"q", now, false, 80), Action::Quit);
    }

    #[rstest]
    #[case::monitor(b" ")]
    #[case::help(b"h")]
    #[case::editor(b"s")]
    #[case::message(b"~")]
    fn end_of_file_quits_on_every_page(#[case] open: &[u8]) {
        let now = Instant::now();
        let mut input = Input::new(&Options::default());
        input.feed(open, now, true, 80);
        assert_matches!(input.feed(b"", now, true, 80), Action::Quit);
    }

    fn help_text(input: &Input) -> Vec<String> {
        let View::Help { lines } = input.view(80) else {
            panic!("expected the help page")
        };
        lines
            .iter()
            .map(|line| String::from_utf8_lossy(line.as_bytes()).into_owned())
            .collect()
    }

    #[test]
    fn help_reports_live_values_and_only_working_keys() {
        let now = Instant::now();
        let mut options = Options::default();
        options.window.flags.insert(WindowFlags::SHOW_CTIMES);
        let mut input = Input::new(&options);
        input.feed(b"d", now, true, 80);
        input.feed(b"2.25\n", now, true, 80);
        assert_eq!(input.feed(b"hq", now, true, 80), Action::Redraw);
        let help = vec![
            format!("Help for Interactive Commands - procps-ng {PROCPS_NG_VERSION}"),
            "Window 1:Def: Cumulative mode On.  System: Delay 2.2 secs; Secure mode Off.".into(),
            String::new(),
            "  h,?          Show this help".into(),
            "  Enter,Space  Refresh the display".into(),
            "  d,s          Set delay".into(),
            "  k,r          Signal a process or change its nice value".into(),
            "  <,>,R        Previous or next sort column; reverse sort order".into(),
            "  M,N,P,T      Sort by memory, PID, CPU or time".into(),
            "  f            Manage fields and select the sort field".into(),
            "  Arrows,PgUp/PgDn,Home/End  Scroll; C toggles coordinates".into(),
            "  L,&          Locate text or find the next occurrence".into(),
            "  o,O,Ctrl-O   Filter by column (ignore or match case); list filters".into(),
            "  u,U          Filter by effective user or any user".into(),
            "  i,=          Toggle idle tasks; reset selection and filters".into(),
            "  c,H,V        Toggle command lines, threads and forest view".into(),
            "  x,y,z,Z      Highlight sort column or running tasks; toggle or edit colours".into(),
            "  1,5,t,m      CPUs, core types, task states and memory".into(),
            "  A,g,a,w      Toggle windows, select a group or cycle groups".into(),
            "  -,_          Toggle one window or invert all; H for window help".into(),
            "  Y            Inspect a process".into(),
            "  W,q          Write configuration; quit".into(),
            String::new(),
            "Type 'q' or <Esc> to continue ".into(),
        ];
        assert_eq!(help_text(&input), help);
        assert_eq!(input.resize(), Action::Redraw);
        input.feed(b"d", now, true, 80);
        assert_eq!(help_text(&input), help);
        assert_eq!(input.feed(b"q", now, true, 80), Action::Refresh);
        assert_eq!(input.view(80), View::Monitor);
    }

    #[rstest]
    #[case::delay(b"d")]
    #[case::seconds(b"s")]
    #[case::signal(b"k")]
    #[case::renice(b"r")]
    #[case::autogroup(b"\x12")]
    fn secure_mode_omits_and_refuses_restricted_keys(#[case] key: &[u8]) {
        let now = Instant::now();
        let mut input = Input::new(&Options {
            secure: true,
            ..Options::default()
        });
        input.feed(b"?", now, true, 80);
        let lines = help_text(&input);
        assert_eq!(
            lines[1],
            "Window 1:Def: Cumulative mode Off.  System: Delay 1.5 secs; Secure mode On."
        );
        assert!(
            !lines
                .iter()
                .any(|line| line.contains("d,s") || line.contains("k,r"))
        );
        input.feed(b"q", now, true, 80);
        assert_eq!(input.feed(key, now, true, 80), Action::Redraw);
        assert_eq!(
            input.view(80),
            View::Message {
                text: " Unavailable in secure mode ".into()
            }
        );
        assert_eq!(input.delay(), Duration::from_millis(1500));
    }

    #[rstest]
    #[case::system(501, Some("s\n5"), &[], true, 5000)]
    #[case::system_defaults(501, Some("s\n5"), &["-A"], true, 5000)]
    #[case::root(0, Some("s\n5"), &[], false, 750)]
    #[case::root_delay(0, Some("s\n5"), &["-d0"], false, 0)]
    #[case::root_secure(0, Some("s\n5"), &["-s"], true, 750)]
    #[case::root_long_option(0, Some("s\n5"), &["--secure-mode"], true, 750)]
    #[case::secure_then_defaults(501, None, &["-sA"], true, 750)]
    #[case::defaults_first(501, None, &["-As"], false, 1500)]
    fn interactive_policy(
        #[case] uid: u32,
        #[case] policy: Option<&str>,
        #[case] args: &[&str],
        #[case] secure: bool,
        #[case] millis: u64,
    ) {
        use crate::{
            system::testing::FakeSystem,
            top::{
                options::Command,
                parser::{Context, Restrictions, parse},
            },
        };

        let context = Context {
            system: &FakeSystem::default(),
            myself: 4321,
            restrictions: Restrictions::read(uid, policy.map(str::as_bytes)),
        };
        let initial = Options {
            delay: Duration::from_millis(750),
            ..Options::default()
        };
        let argv = std::iter::once("top")
            .chain(args.iter().copied())
            .map(Into::into)
            .collect();
        let Command::Run(options) = parse(argv, &context, initial).expect("valid command") else {
            panic!("expected an interactive command")
        };
        let now = Instant::now();
        let mut input = Input::new(&options);
        let delay = Duration::from_millis(millis);
        assert_eq!((options.secure, input.delay()), (secure, delay));
        let expected = Input::new(&Options {
            delay,
            secure,
            ..Options::default()
        });
        for help in [b"h", b"?"] {
            let mut page = Input::new(&options);
            page.feed(help, now, true, 80);
            assert_eq!(
                page.view(80),
                View::Help {
                    lines: expected.help()
                }
            );
            assert_eq!(page.feed(b"H", now, true, 80), Action::WindowHelp);
            let groups = ["Def", "Job", "Mem", "Usr"].map(|label| label.as_bytes().to_vec());
            page.windows(groups.clone());
            assert_eq!(
                page.view(80),
                View::Help {
                    lines: expected.window_help(&groups)
                }
            );
        }
        if !secure {
            assert_eq!(
                input.feed(b"k", now, true, 80),
                Action::Process(Operation::Signal)
            );
            return;
        }
        for key in [b"k", b"r", b"d", b"s", b"\x12"] {
            let mut input = Input::new(&options);
            let action = input.feed(key, now, true, 80);
            assert_eq!(
                (action, input.view(80), input.delay()),
                (
                    Action::Redraw,
                    View::Message {
                        text: " Unavailable in secure mode ".into()
                    },
                    delay
                )
            );
        }
    }

    #[rstest]
    #[case::unknown(b"~")]
    #[case::autogroup(b"\x12")]
    fn unknown_command_has_a_bounded_non_blocking_message(#[case] key: &[u8]) {
        let now = Instant::now();
        let mut input = Input::new(&Options::default());
        assert_eq!(input.feed(key, now, true, 80), Action::Redraw);
        let end = now + Duration::from_millis(1250);
        assert_eq!(input.deadline(), Some(end));
        assert_matches!(
            input.expire(now + Duration::from_millis(1249)),
            Action::None
        );
        assert_eq!(
            input.view(80),
            View::Message {
                text: " Unknown command - try 'h' for help ".into()
            }
        );
        assert_eq!(input.resize(), Action::Redraw);
        assert_eq!(
            input.view(9),
            View::Message {
                text: " Unknown ".into()
            }
        );
        assert_eq!(input.expire(end), Action::Refresh);
        assert_eq!((input.view(80), input.deadline()), (View::Monitor, None));
        input.feed(b"W", end, true, 80);
        assert_eq!(input.feed(b"q", end, true, 80), Action::Quit);
    }

    #[test]
    fn a_partial_key_that_dismisses_a_message_resumes_monitoring_on_expiry() {
        let now = Instant::now();
        let mut input = Input::new(&Options::default());
        assert_eq!(input.feed(b"~", now, true, 80), Action::Redraw);
        assert_eq!(input.feed(b"\x1b[", now, true, 80), Action::Redraw);
        let end = input.deadline().expect("a partial key sets a deadline");
        assert_eq!(input.expire(end), Action::Refresh);
        assert_eq!((input.view(80), input.deadline()), (View::Monitor, None));
    }

    #[rstest]
    #[case::empty(b"\n", 1_500_000_000)]
    #[case::comma(b",25\n", 250_000_000)]
    #[case::precision(b".125\r", 125_000_000)]
    #[case::exponent(b"1e-1\n", 100_000_000)]
    #[case::hex(b"0x1p-1\n", 500_000_000)]
    #[case::zero(b"0\n", 0)]
    #[case::ignore_rest_of_line(b"2\nq", 2_000_000_000)]
    fn get_float_reuses_the_command_line_conversion(#[case] keys: &[u8], #[case] nanos: u64) {
        let now = Instant::now();
        let mut input = Input::new(&Options::default());
        assert_eq!(input.feed(b"s123\n", now, true, 80), Action::Redraw);
        assert_eq!(input.view(80), prompt("", 0, false));
        assert_eq!(input.feed(keys, now, true, 80), Action::Refresh);
        assert_eq!(
            (input.view(80), input.delay()),
            (View::Monitor, Duration::from_nanos(nanos))
        );
    }

    #[rstest]
    #[case::negative(b"-1\n")]
    #[case::invalid(b"q\n")]
    #[case::overflow(b"2147483647\n")]
    #[case::large_exponent(b"1e30\n")]
    #[case::trailing_space(b"1 \n")]
    #[case::non_finite(b"nan\n")]
    fn invalid_edits_leave_the_delay_unchanged(#[case] keys: &[u8]) {
        let now = Instant::now();
        let mut input = Input::new(&Options::default());
        input.feed(b"d", now, true, 80);
        assert_eq!(input.feed(keys, now, true, 80), Action::Redraw);
        assert_eq!(
            input.view(80),
            View::Message {
                text: " Unacceptable floating point ".into()
            }
        );
        assert_eq!(input.delay(), Duration::from_millis(1500));
    }

    #[rstest]
    #[case::editor(b"d")]
    #[case::help(b"?")]
    #[case::monitor(b" ")]
    fn a_lone_escape_returns_to_monitoring(#[case] open: &[u8]) {
        let now = Instant::now();
        let mut input = Input::new(&Options::default());
        input.feed(open, now, true, 80);
        assert_eq!(input.feed(b"\x1b", now, true, 80), Action::None);
        let end = input.deadline().expect("wait briefly for a function key");
        assert_matches!(input.expire(now), Action::None);
        assert_eq!(input.expire(end), Action::Refresh);
        assert_eq!((input.view(80), input.deadline()), (View::Monitor, None));
    }

    #[rstest]
    #[case::cursor_key(b"\x1b[")]
    #[case::utf8(b"\xe7")]
    fn a_partial_key_is_not_a_lone_escape(#[case] bytes: &[u8]) {
        let now = Instant::now();
        let mut input = Input::new(&Options::default());
        input.feed(b"d", now, true, 80);
        input.feed(b"2", now, true, 80);
        assert_matches!(input.feed(bytes, now, true, 80), Action::None);
        let end = input.deadline().expect("a partial key sets a deadline");
        assert_matches!(input.expire(end), Action::None);
        assert_eq!(
            (input.view(80), input.deadline()),
            (prompt("2", 1, false), None)
        );
    }

    #[test]
    fn ioline_recognises_a_split_cursor_key_and_preserves_overwrite_mode() {
        let now = Instant::now();
        let mut input = Input::new(&Options::default());
        input.feed(b"d", now, true, 80);
        input.feed(b"12", now, true, 80);
        for byte in b"\x1b[" {
            assert_eq!(input.feed(&[*byte], now, true, 80), Action::None);
        }
        assert_eq!(input.feed(b"D", now, true, 80), Action::Redraw);
        assert_eq!(
            (input.view(80), input.deadline()),
            (prompt("12", 1, false), None)
        );
        input.feed(b".", now, true, 80);
        assert_eq!(input.view(80), prompt("1.2", 2, false));
        input.feed(b"\x1b[2~", now, true, 80);
        input.feed(b"5", now, true, 80);
        assert_eq!(input.view(80), prompt("1.5", 3, true));
        input.feed(b"\n", now, true, 80);
        input.feed(b"s", now, true, 80);
        assert_eq!(input.view(80), prompt("", 0, true));
        input.feed(b"\x1bOA", now, true, 80);
        assert_eq!(input.view(80), prompt("1.5", 3, true));
        input.feed(b"\x1bOB", now, true, 80);
        assert_eq!(input.view(80), prompt("", 0, true));
    }

    #[rstest]
    #[case::disabled(None, b"\x01", "12")]
    #[case::replaced(Some(0x1d), b"\x01", "123")]
    #[case::first_binding(Some(0x1d), b"\x1d", "12")]
    #[case::nul(Some(0), b"\0", "12")]
    #[case::aliases(Some(0x1d), b"\x08\x7f", "1")]
    fn iokey_substitutes_the_original_erase_byte(
        #[case] erase: Option<u8>,
        #[case] keys: &[u8],
        #[case] expected: &str,
    ) {
        let now = Instant::now();
        let mut input = Input::new(&Options::default());
        input.keys = vec![(Key::Backspace, vec![1]), (Key::Delete, vec![0x1d])];
        input.set_erase_byte(erase);
        input.feed(b"d", now, true, 80);
        input.feed(b"123", now, true, 80);
        assert_eq!(input.feed(keys, now, true, 80), Action::Redraw);
        assert_eq!(input.view(80), prompt(expected, expected.len(), false));
    }

    #[test]
    fn iokey_binds_printable_erase_before_commands_but_not_in_ioline() {
        let now = Instant::now();
        let mut input = Input::new(&Options::default());
        input.set_erase_byte(Some(b'q'));
        assert_eq!(input.feed(b"q", now, true, 80), Action::Redraw);
        assert_matches!(input.view(80), View::Message { .. });
        input.feed(b"d", now, true, 80);
        input.feed(b"1q", now, true, 80);
        assert_eq!(input.view(80), prompt("1q", 2, false));
    }

    #[test]
    fn ioline_moves_and_deletes_without_splitting_wide_characters() {
        let now = Instant::now();
        let mut input = Input::new(&Options::default());
        input.feed(b"d", now, true, 80);
        input.feed("12界45".as_bytes(), now, true, 80);
        assert_eq!(input.view(80), prompt("12界45", 6, false));
        for key in [
            b"\x1bOH".as_slice(),
            b"\x1b[3~",
            b"\x1bOC",
            b"\x1b[3~",
            b"\x1bOF",
            b"\x08",
            b"\x7f",
        ] {
            input.feed(key, now, true, 80);
        }
        assert_eq!(input.view(80), prompt("2", 1, false));
    }

    #[test]
    fn ioline_shows_the_whole_recalled_delay_after_a_resize() {
        let now = Instant::now();
        let mut input = Input::new(&Options::default());
        input.feed(b"d", now, true, 80);
        input.feed(b"0.125\n", now, true, 80);
        input.feed(b"d", now, true, 80);
        input.feed(b"2\n", now, true, 80);
        input.resize();
        input.feed(b"d", now, true, 28);
        input.feed(b"\x1b[A\x1b[A", now, true, 28);
        let recalled = |cursor| View::Prompt {
            label: "Delay: ".into(),
            text: "0.125".into(),
            cursor,
            overwrite: false,
        };
        assert_eq!(input.view(28), recalled(12));
        input.feed(b"\x1b[H", now, true, 28);
        assert_eq!(input.view(28), recalled(7));
        input.feed(b"\x1b[F", now, true, 28);
        assert_eq!(input.view(28), recalled(12));
        assert_eq!(input.feed(b"\n", now, true, 28), Action::Refresh);
        assert_eq!(input.delay(), Duration::from_millis(125));
    }

    #[test]
    fn ioline_scrolls_recalled_text_wider_than_the_screen_by_whole_characters() {
        let now = Instant::now();
        let mut input = Input::new(&Options::default());
        input.feed(b"d", now, true, 80);
        input.feed("12界34\n".as_bytes(), now, true, 80);
        input.feed(b"d", now, true, 4);
        input.feed(b"\x1b[A", now, true, 4);
        let recalled = |text: &str, cursor| View::Prompt {
            label: String::new(),
            text: text.into(),
            cursor,
            overwrite: false,
        };
        assert_eq!(input.view(4), recalled("34", 2));
        input.feed(b"\x1b[D\x1b[D", now, true, 4);
        assert_eq!(input.view(4), recalled("2界34", 3));
        input.feed(b"\x1b[H", now, true, 4);
        assert_eq!(input.view(4), recalled("12界34", 0));
    }

    #[test]
    fn ioline_limits_input_by_screen_width_and_resize_cancels_it() {
        let now = Instant::now();
        let mut input = Input::new(&Options::default());
        input.feed(b"s", now, true, 29);
        input.feed(b"1234", now, true, 29);
        assert_eq!(input.view(29), prompt("12", 2, false));
        assert_eq!(input.resize(), Action::Refresh);
        assert_eq!(
            (input.view(80), input.delay()),
            (View::Monitor, Duration::from_millis(1500))
        );
        input.feed(b"s", now, true, 8);
        input.feed(b"2", now, true, 8);
        assert_eq!(
            input.view(8),
            View::Prompt {
                label: "Change ".into(),
                text: String::new(),
                cursor: 7,
                overwrite: false
            }
        );
    }
}
