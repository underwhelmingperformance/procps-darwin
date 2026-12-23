// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Terminal events and frame timing follow procps-ng v4.0.8 src/top/top.c.

use std::{
    io::{self, Write},
    time::{Duration, Instant},
};

use darwin_proc::{SignalResponse, TerminalEvent, TerminalGuard, TerminalSignal};
use procps_core::SourceChoice;
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::Errno,
};

use super::{
    colour::ColourEditor,
    config::Config,
    config_file::ConfigFile,
    error::TopError,
    fields::Field,
    filters::Filters,
    frame::{Frames, Invocation, LastSample, PRIMING, Plan, Reading, selection},
    input::{Action, FilterPrompt, Groups, Input, Key, Sort, View},
    inspection::{Inspections, Response},
    options::{Filter, Options, Tasks, Window, WindowFlags},
    parser::user_filter,
    process_action::{Operation, ProcessPrompt, Target},
    sample::Sampler,
    screen::{Cursor, Line, Renderer, Style},
    summary::Screen,
    terminfo::Capabilities,
    toggle::Toggle,
    window::Scroll,
    worker::Worker,
};
use crate::output::InteractiveOutput;

fn signals(responses: Vec<(i32, SignalResponse)>) -> impl Iterator<Item = (i32, TerminalSignal)> {
    use TerminalEvent::{Continue, Quit, Resize, Suspend};
    use TerminalSignal::Notify;
    responses
        .into_iter()
        .map(|(signal, response)| {
            let action = match response {
                SignalResponse::Exit { .. } if signal == libc::SIGINT => {
                    Notify(TerminalEvent::Interrupt)
                }
                SignalResponse::Exit { .. } => Notify(Quit),
                SignalResponse::Default { message } => TerminalSignal::Default { message },
            };
            (signal, action)
        })
        .chain([
            (libc::SIGHUP, Notify(Quit)),
            (libc::SIGWINCH, Notify(Resize)),
            (libc::SIGCONT, Notify(Continue)),
            (libc::SIGTSTP, Notify(Suspend)),
            (libc::SIGTTIN, Notify(Suspend)),
            (libc::SIGTTOU, Notify(Suspend)),
        ])
}

fn after_restore(pending: &[TerminalEvent]) -> TerminalEvent {
    if pending.contains(&TerminalEvent::Quit) || pending.contains(&TerminalEvent::Interrupt) {
        return TerminalEvent::Quit;
    }
    if pending.contains(&TerminalEvent::Continue) {
        return TerminalEvent::Continue;
    }
    TerminalEvent::Suspend
}

#[derive(Default)]
struct Search {
    queries: [String; 4],
    found: bool,
    pending: bool,
}

impl Search {
    fn miss(&self, current: usize) -> String {
        let query = &self.queries[current];
        let prefix = if self.found { "another " } else { "" };
        format!("{prefix}\"{query}\" not found")
    }
}

#[derive(Default)]
struct Display {
    last: Option<LastSample>,
    search: Search,
    terminal_log_writes: u64,
    repaint_on_refresh: bool,
    lines: Vec<Line>,
    message: usize,
    has_tasks: bool,
    targets: Vec<Target>,
    columns: Vec<Field>,
    scroll: [Scroll; 4],
}

impl Sort {
    fn apply(self, window: &mut Window, columns: &[Field]) {
        match self {
            Self::Reverse => window.flags.toggle(WindowFlags::QSRT_NORMAL),
            Self::By(field) => window.sort = field,
            Self::Previous | Self::Next => {
                let Some(index) = columns.iter().rposition(|field| *field == window.sort) else {
                    return;
                };
                let offset = if self == Self::Previous { -1 } else { 1 };
                let Some(&field) = index
                    .checked_add_signed(offset)
                    .and_then(|i| columns.get(i))
                else {
                    return;
                };
                window.sort = field;
            }
        }
        window.flags.remove(WindowFlags::SHOW_FOREST);
    }
}

impl Display {
    fn invalidate_fields(&mut self, current: usize) {
        self.lines.truncate(self.message + 1);
        self.columns.clear();
        self.scroll[current].reset_fields();
        self.scroll[current].rescan();
    }

    fn overlay(&mut self, view: View, screen: Screen, options: &Options) -> Cursor {
        let row = self.message;
        let Some(line) = self.lines.get_mut(row) else {
            return Cursor::Monitor;
        };
        match view {
            View::Monitor
                if options.visible() && options.window.flags.contains(WindowFlags::VIEW_SCROLL) =>
            {
                *line = self.scroll[options.current()].coordinates(screen.columns);
                Cursor::Hidden {
                    row,
                    column: line.as_bytes().len(),
                }
            }
            View::Monitor => {
                *line = Line::default();
                Cursor::Monitor
            }
            View::Message { text } => {
                *line = Line::clipped(Style::Message, text.as_bytes(), screen.columns);
                Cursor::Hidden {
                    row,
                    column: line.as_bytes().len(),
                }
            }
            View::Prompt {
                label,
                text,
                cursor: column,
                overwrite,
            } => {
                *line = Line::new(Style::Prompt, label);
                line.push(Style::Normal, text);
                if overwrite {
                    return Cursor::Visible { row, column };
                }
                Cursor::Normal { row, column }
            }
            View::Inspection | View::Help { .. } | View::Fields { .. } | View::Colours { .. } => {
                unreachable!("full-screen page")
            }
        }
    }

    fn update(
        &mut self,
        frames: &mut Frames<'_>,
        sampler: &mut Sampler,
        options: &Options,
        reading: Reading,
    ) -> Option<String> {
        let sample = sampler.sample(&reading.snapshot, &selection(options), options.cpu_mode);
        self.has_tasks = !sample.tasks.is_empty();
        self.targets.clear();
        if options.tasks == Tasks::Processes && !options.secure {
            self.targets.extend(
                sample
                    .tasks
                    .iter()
                    .filter_map(|(task, _)| Target::new(&task.process().info)),
            );
        }
        let current = options.current();
        let missed = std::mem::take(&mut self.search.pending)
            && !frames.find_in(
                &sample,
                reading.peers.as_ref(),
                self.search.queries[current].as_bytes(),
                &mut self.search.found,
            );
        (self.lines, self.message) = frames.styled(&sample, reading.peers.as_ref());
        self.columns.clear();
        self.columns.extend(frames.columns());
        self.scroll = frames.scroll;
        for line in &mut self.lines[self.message + 1..] {
            line.highlight_matches(&self.search.queries, options.current());
        }
        let deltas = sample.tasks.iter().map(|(_, delta)| *delta).collect();
        let scale = sample.scale;
        let memory = sample.memory;
        self.last = Some(LastSample::new(reading, deltas, scale, memory));
        missed.then(|| self.search.miss(current))
    }
}

struct Monitor<'a> {
    options: Options,
    invocation: &'a Invocation<'a>,
    caps: &'a Capabilities,
    renderer: Renderer<'a>,
    screen: Screen,
    display: Display,
    input: Input,
    inspections: Inspections,
    file: ConfigFile,
    startup_message: Option<String>,
    redraw: bool,
    sampler: Sampler,
    processors: Option<usize>,
    generation: u64,
    due: Option<Instant>,
    count: u64,
}

impl<'a> Monitor<'a> {
    fn new(
        options: Options,
        invocation: &'a Invocation<'a>,
        caps: &'a Capabilities,
        file: ConfigFile,
    ) -> Self {
        Self {
            invocation,
            caps,
            renderer: Renderer::new(caps, &options),
            screen: caps.screen(options.width, invocation.system),
            display: Display::default(),
            input: Input::with_terminal(&options, caps),
            inspections: Inspections::new(
                options
                    .saved
                    .as_ref()
                    .map(|config| config.trailing.as_slice()),
            ),
            options,
            file,
            startup_message: None,
            redraw: false,
            sampler: Sampler::default(),
            processors: None,
            generation: 0,
            due: Some(Instant::now()),
            count: 0,
        }
    }

    fn rows(&self) -> usize {
        usize::try_from(self.screen.rows).unwrap_or(0)
    }

    fn paint(&mut self, stdout: &mut impl Write) -> io::Result<()> {
        self.redraw = false;
        self.input.start_message_timer(Instant::now());
        // The snapshot worker can log to the same terminal. Read the count
        // first so the next paint notices writes during this one.
        let writes = crate::observability::terminal_log_writes();
        if writes != self.display.terminal_log_writes {
            self.renderer.invalidate();
            self.display.terminal_log_writes = writes;
        }
        let view = self.input.view(self.screen.columns);
        self.display.repaint_on_refresh = matches!(
            view,
            View::Help { .. } | View::Message { .. } | View::Prompt { .. }
        );
        if let Some((mut lines, mut cursor)) = self.inspections.render(self.screen) {
            if let View::Prompt {
                label,
                text,
                cursor: column,
                overwrite,
            } = view
            {
                let mut prompt = Line::new(Style::Prompt, label);
                prompt.push(Style::Normal, text);
                lines[3] = prompt;
                cursor = if overwrite {
                    Cursor::Visible { row: 3, column }
                } else {
                    Cursor::Normal { row: 3, column }
                };
            }
            return self.renderer.render(stdout, self.screen, &lines, cursor);
        }
        if let View::Help { lines } = view {
            let row = lines.len().saturating_sub(1);
            let column = lines.last().map_or(0, |line| line.as_bytes().len());
            return self.renderer.render(
                stdout,
                self.screen,
                &lines,
                Cursor::Normal { row, column },
            );
        }
        if let View::Colours { editor, group } = view {
            let (lines, cursor) = editor.render(&group, self.screen);
            return self.renderer.render(stdout, self.screen, &lines, cursor);
        }
        if let View::Fields { editor, group } = view {
            let (lines, cursor) = editor.render(&self.options.window, &group, self.screen);
            return self.renderer.render(stdout, self.screen, &lines, cursor);
        }
        let cursor = self.display.overlay(view, self.screen, &self.options);
        self.renderer
            .render(stdout, self.screen, &self.display.lines, cursor)
    }

    fn feed(&mut self, bytes: &[u8], now: Instant) -> Action {
        let expired = self.input.expire(now);
        if expired == Action::Refresh {
            self.inspections.close();
        }
        if let Action::Palette(editor, done) = expired {
            self.palette(editor, done);
        }
        match self
            .input
            .feed(bytes, now, self.display.has_tasks, self.screen.columns)
        {
            Action::None if expired == Action::Refresh => Action::Refresh,
            action => action,
        }
    }

    fn replan(&mut self) {
        self.invalidate_request();
        self.due = Some(Instant::now());
    }

    fn reset(&mut self) {
        let window = &mut self.options.window;
        window
            .flags
            .insert(WindowFlags::SHOW_IDLEPS | WindowFlags::SHOW_TASKON);
        window.filters = Filters::default();
        window.max_tasks = 0;
        window.combine_cpus = 0;
        window.swap_off = 0;
        if let Some(saved) = &mut self.options.saved {
            let current = &mut saved.windows[saved.current];
            current.core_types = 0;
            current.cores_vs_cpus = false;
        }
        self.options.tics_scaled = 0;
        self.options.filter = Filter::All;
        self.display.invalidate_fields(self.options.current());
        self.display.scroll[self.options.current()] = Scroll::default();
        self.display.search.queries[self.options.current()].clear();
        self.replan();
    }

    fn apply_filter(&mut self, prompt: FilterPrompt, line: &str) {
        let error = match prompt {
            FilterPrompt::User(matching) => {
                self.options.filter = Filter::All;
                if line.is_empty() {
                    None
                } else {
                    match user_filter(line.as_bytes(), matching, self.invocation.system) {
                        Ok(user) => {
                            self.options.filter = Filter::User(user);
                            None
                        }
                        Err(error) => Some(error.to_string()),
                    }
                }
            }
            FilterPrompt::Column { case_sensitive } => self
                .options
                .window
                .filters
                .add(case_sensitive, line.as_bytes())
                .err()
                .map(|error| error.to_string()),
            FilterPrompt::Summary => None,
        };
        self.display.scroll[self.options.current()].rescan();
        self.replan();
        if let Some(message) = error {
            self.input.defer_message(message);
            self.due = None;
            self.redraw = true;
        }
    }

    fn toggle(&mut self, command: Toggle) {
        let types = if command == Toggle::CoreTypes {
            darwin_proc::Host::processor_types()
        } else {
            &[]
        };
        let message = command.apply(&mut self.options, types);
        if command == Toggle::Threads {
            self.processors = None;
            for scroll in &mut self.display.scroll {
                scroll.reset_tasks();
            }
        }
        if command == Toggle::Colours {
            self.renderer.set_palette(&self.options);
        }
        self.display.scroll[self.options.current()].rescan();
        self.replan();
        if let Some(message) = message {
            self.input.defer_message(message.to_owned());
            self.redraw = true;
            self.due = None;
        }
    }

    fn open_colours(&mut self) {
        let saved = self.options.saved.get_or_insert_with(Default::default);
        let colours = saved.windows[saved.current].colours;
        if let Some(editor) =
            ColourEditor::new(self.options.window.flags, colours, self.caps.colours())
        {
            self.input.open_colours(editor);
            self.palette(editor, false);
        } else {
            self.input.defer_message("No colors to map!".to_owned());
            self.redraw = true;
            self.due = None;
        }
    }

    fn palette(&mut self, editor: ColourEditor, done: bool) {
        let saved = self.options.saved.get_or_insert_with(Default::default);
        saved.windows[saved.current].colours = editor.colours;
        self.options.window.flags = editor.flags;
        self.renderer.set_palette(&self.options);
        self.redraw = true;
        self.due = None;
        if done {
            self.replan();
        }
    }

    fn invalidate_request(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.display.targets.clear();
        self.display.last = None;
        self.display.search.pending = false;
    }

    fn start_process(&self, operation: Operation) -> Result<Option<ProcessPrompt>, String> {
        if self.options.secure {
            return Err("Unavailable in secure mode".to_owned());
        }
        if self.options.tasks == Tasks::Threads {
            return Err("Switch to process mode first".to_owned());
        }
        let pid = self.display.scroll[self.options.current()]
            .first_pid
            .filter(|pid| {
                self.display
                    .targets
                    .iter()
                    .any(|target| target.pid() == *pid)
            })
            .ok_or_else(|| "No process selected".to_owned())?;
        Ok(Some(ProcessPrompt::Choose(operation, pid)))
    }

    fn process_prompt(&mut self, result: Result<Option<ProcessPrompt>, String>) {
        self.due = None;
        self.redraw = true;
        match result {
            Ok(Some(prompt)) => self.input.open_process(prompt),
            Ok(None) => self.replan(),
            Err(message) => self.input.defer_message(message),
        }
    }

    fn inspect(&mut self) {
        self.due = None;
        self.redraw = true;
        if !self.inspections.enabled() {
            self.input.inspect_prompt(None);
            return;
        }
        let pid = self.display.scroll[self.options.current()].first_pid;
        if let Some(pid) = pid
            && self.display.last.is_some()
        {
            self.input.inspect_prompt(Some(pid.as_raw()));
        } else {
            self.input.defer_message("No process selected".into());
        }
    }

    fn select_inspection(&mut self, default: i32, line: &str) {
        self.redraw = true;
        let pid = if line.is_empty() {
            Ok(default)
        } else {
            line.parse::<i32>()
        };
        let Ok(pid) = pid else {
            self.input.defer_message("Unacceptable integer".into());
            return;
        };
        if pid == 0 {
            self.due = Some(Instant::now());
            return;
        }
        let Some(command) =
            self.display.last.as_ref().and_then(|last| {
                last.inspection_command(&self.options, pid, self.invocation.charset)
            })
        else {
            self.input
                .defer_message(format!("unable to inspect, pid {pid} not found"));
            return;
        };
        self.inspections.open(pid, command);
        self.input.inspect();
    }

    fn locate(&mut self, query: Option<String>) {
        let current = self.options.current();
        let search = &mut self.display.search;
        if let Some(query) = query {
            search.queries[current] = query;
            search.found = false;
            if search.queries[current].is_empty() {
                self.replan();
                return;
            }
        }
        let query = &search.queries[current];
        let message = if query.is_empty() {
            "Locate next inactive, use \"L\"".to_owned()
        } else {
            let (Some(last), Some(processors)) = (&self.display.last, self.processors) else {
                search.pending = true;
                self.due = Some(Instant::now());
                return;
            };
            let mut frames = Frames::with_scroll(
                &self.options,
                self.invocation,
                self.screen,
                processors,
                self.display.scroll,
            );
            if frames.find(last, query.as_bytes(), &mut search.found) {
                self.display.scroll[current] = frames.scroll[current];
                self.display.targets.clear();
                self.due = Some(Instant::now());
                return;
            }
            search.miss(current)
        };
        self.input.defer_message(message);
        self.redraw = true;
        self.due = None;
    }

    fn save(&mut self) {
        let settings = Config::for_save(&self.options, self.input.delay());
        let path = self.file.destination.display();
        let message = match self.file.save(&settings.encode()) {
            Ok(()) => format!("Wrote configuration to '{path}'"),
            Err(error) => format!(
                "Failed '{path}' open: {}",
                crate::strerror::describe(&error)
            ),
        };
        if self.count == 0 {
            self.startup_message = Some(message);
            return;
        }
        self.input.defer_message(message);
        self.due = None;
        self.redraw = true;
    }

    fn groups(&mut self, command: Groups) -> Action {
        let current = self.options.current();
        let config = self.options.saved.get_or_insert_with(Default::default);
        match command {
            Groups::Alternate => config.alternate = !config.alternate,
            Groups::Select(index) => self.options.select_group(index),
            Groups::Cycle(forward) => self
                .options
                .select_group((current + if forward { 1 } else { 3 }) % 4),
            _ if !config.alternate => {
                self.input
                    .defer_message("Command disabled, 'A' mode required".to_owned());
                return Action::Redraw;
            }
            Groups::Next => self.options.select_group((current + 1) % 4),
            Groups::Previous => self.options.select_group((current + 3) % 4),
            Groups::Toggle => self.options.window.flags.toggle(WindowFlags::SHOW_TASKON),
            Groups::Invert => {
                self.options.window.flags.toggle(WindowFlags::SHOW_TASKON);
                for (index, saved) in config.windows.iter_mut().enumerate() {
                    if index != current {
                        saved.window.flags.toggle(WindowFlags::SHOW_TASKON);
                    }
                }
            }
            Groups::ResetAll => {
                for index in 0..4 {
                    self.options.select_group(index);
                    self.reset();
                }
                self.options.select_group(current);
            }
        }
        self.renderer.set_palette(&self.options);
        self.display.columns.clear();
        self.display.lines.clear();
        self.display.lines.push(Line::default());
        self.display.message = 0;
        self.display.repaint_on_refresh = false;
        self.invalidate_request();
        self.input.change_group(&self.options)
    }

    fn refresh(&mut self, stdout: &mut impl Write) -> io::Result<()> {
        self.inspections.close();
        self.redraw = false;
        if self.display.repaint_on_refresh {
            self.paint(stdout)?;
        }
        if self.count != 0 {
            self.due = Some(Instant::now());
        }
        Ok(())
    }

    fn inspection_key(&mut self, key: Key, stdout: &mut impl Write) -> io::Result<()> {
        match self.inspections.key(key, self.screen) {
            Response::Return => {
                self.input.resume();
                return self.refresh(stdout);
            }
            Response::Search => self.input.inspect_search(),
            Response::Redraw => (),
        }
        self.redraw = true;
        Ok(())
    }

    fn action(&mut self, action: Action, stdout: &mut impl Write) -> io::Result<bool> {
        if !self.options.visible() && action.needs_visible_window() {
            let label = self.options.group_label();
            self.input.defer_message(format!(
                "Command disabled, activate {} with '-' or '_'",
                String::from_utf8_lossy(&label)
            ));
            self.due = None;
            self.redraw = true;
            return Ok(false);
        }
        match action {
            Action::Groups(command) => {
                let next = self.groups(command);
                return self.action(next, stdout);
            }
            Action::WindowHelp => {
                let config = self.options.saved.get_or_insert_with(Default::default);
                self.input
                    .windows(std::array::from_fn(|i| config.windows[i].name.clone()));
                self.due = None;
                self.redraw = true;
            }
            Action::Quit => return Ok(true),
            Action::None => (),
            Action::Reset => self.reset(),
            Action::Toggle(command) => self.toggle(command),
            Action::Colours => self.open_colours(),
            Action::Palette(editor, done) => self.palette(editor, done),
            Action::Idle => {
                self.display.scroll[self.options.current()]
                    .toggle_idle(&mut self.options.window.flags);
                self.replan();
            }
            Action::OpenFilter(prompt) => {
                self.input.open_filter(prompt, &self.options.window);
                self.due = None;
                self.redraw = true;
            }
            Action::ApplyFilter(prompt, line) => self.apply_filter(prompt, &line),
            Action::Sort(sort) => {
                sort.apply(&mut self.options.window, &self.display.columns);
                self.display.scroll[self.options.current()].rescan();
                self.replan();
            }
            Action::Scroll(movement) => {
                self.display.scroll[self.options.current()]
                    .apply(movement, self.options.window.flags);
                self.replan();
            }
            Action::Coordinates => {
                self.options.window.flags.toggle(WindowFlags::VIEW_SCROLL);
                self.replan();
            }
            Action::Fields => {
                self.input.open_fields(&self.options.window);
                self.due = None;
                self.redraw = true;
            }
            Action::Edit(key) => {
                if self.input.edit_field(key, &mut self.options.window) {
                    self.display.invalidate_fields(self.options.current());
                    self.invalidate_request();
                }
                self.redraw = true;
            }
            Action::Process(operation) => {
                self.process_prompt(self.start_process(operation));
            }
            Action::SubmitProcess(prompt, text) => {
                self.process_prompt(prompt.submit(
                    &self.display.targets,
                    &text,
                    self.options.secure,
                ));
            }
            Action::OpenInspection => self.inspect(),
            Action::SelectInspection(pid, text) => self.select_inspection(pid, &text),
            Action::Inspect(key) => self.inspection_key(key, stdout)?,
            Action::FindInspection(query) => {
                self.inspections.locate(Some(query));
                self.redraw = true;
            }
            Action::OpenLocate => {
                self.input.open_locate();
                self.due = None;
                self.redraw = true;
            }
            Action::Locate(query) => self.locate(query),
            Action::Save => self.save(),
            Action::Redraw => {
                self.due = None;
                self.paint(stdout)?;
            }
            Action::Refresh => self.refresh(stdout)?,
        }
        Ok(false)
    }

    fn resize(&mut self, stdout: &mut impl Write, busy: bool) -> io::Result<()> {
        self.invalidate_request();
        self.screen = self.caps.screen(self.options.width, self.invocation.system);
        self.renderer.invalidate();
        let action = self.input.resize();
        if action == Action::Refresh && busy && self.count != 0 {
            self.paint(stdout)?;
        }
        self.action(action, stdout)?;
        Ok(())
    }

    fn request(&mut self, worker: &mut Worker) -> io::Result<()> {
        if worker.busy() || self.due.is_none_or(|due| Instant::now() < due) {
            return Ok(());
        }
        let plan = self.processors.map_or_else(
            || Plan::prime(&self.options),
            |processors| {
                Frames::with_scroll(
                    &self.options,
                    self.invocation,
                    self.screen,
                    processors,
                    self.display.scroll,
                )
                .plan()
            },
        );
        self.due = None;
        worker.request(plan, self.generation)
    }

    fn complete(&mut self, worker: &mut Worker, stdout: &mut impl Write) -> Result<bool, TopError> {
        let (generation, result) = worker.receive()?;
        let monitoring = matches!(self.input.view(self.screen.columns), View::Monitor);
        if !monitoring
            && self.display.terminal_log_writes != crate::observability::terminal_log_writes()
        {
            self.paint(stdout)?;
        }
        // A resize invalidates a frame request, but not the priming read.
        if (self.processors.is_some() || self.count != 0) && generation != self.generation {
            if monitoring {
                self.due = Some(Instant::now());
            }
            return Ok(false);
        }
        let reading = result?;
        let Some(processors) = self.processors else {
            self.processors = Some(
                reading
                    .snapshot
                    .system
                    .as_ref()
                    .map_or(1, |system| system.processors.len()),
            );
            self.sampler.prime(
                &reading.snapshot,
                &selection(&self.options),
                self.options.cpu_mode,
            );
            self.due = Some(Instant::now() + PRIMING);
            return Ok(false);
        };
        if !monitoring {
            return Ok(false);
        }
        let mut frames = Frames::with_scroll(
            &self.options,
            self.invocation,
            self.screen,
            processors,
            self.display.scroll,
        );
        let miss = self
            .display
            .update(&mut frames, &mut self.sampler, &self.options, reading);
        if let Some(message) = self.startup_message.take().or(miss) {
            self.input.defer_message(message);
            self.due = None;
        }
        self.paint(stdout)?;
        self.count += 1;
        if !self.display.repaint_on_refresh && self.due.is_none() {
            self.due = Instant::now().checked_add(self.input.delay());
        }
        Ok(self
            .options
            .iterations
            .is_some_and(|limit| self.count >= u64::from(limit.get())))
    }

    fn timeout(&self, busy: bool) -> Option<Timespec> {
        self.due
            .filter(|_| !busy)
            .into_iter()
            .chain(self.input.deadline())
            .chain(self.inspections.deadline())
            .min()
            .map(|until| until.saturating_duration_since(Instant::now()))
            .and_then(|duration| Timespec::try_from(duration.min(Duration::from_hours(24))).ok())
    }

    fn event(
        &mut self,
        event: TerminalEvent,
        guard: &mut TerminalGuard,
        stdout: &mut impl Write,
        busy: bool,
    ) -> io::Result<bool> {
        let event = if event == TerminalEvent::Suspend {
            guard.restore()?;
            emit(stdout, &self.caps.suspend(self.rows()))?;
            after_restore(&guard.drain()?)
        } else {
            event
        };
        match event {
            TerminalEvent::Interrupt if self.inspections.interrupt() => (),
            TerminalEvent::Quit | TerminalEvent::Interrupt => return Ok(true),
            TerminalEvent::Suspend => guard.stop_unless_continued()?,
            TerminalEvent::Continue => {
                guard.enter()?;
                emit(stdout, &self.caps.setup())?;
                self.resize(stdout, busy)?;
            }
            TerminalEvent::Resize => self.resize(stdout, busy)?,
        }
        Ok(false)
    }

    fn monitor(
        &mut self,
        guard: &mut TerminalGuard,
        stdout: &mut InteractiveOutput<'_>,
    ) -> Result<(), TopError> {
        let mut worker = TerminalGuard::with_continue_blocked(|| {
            Worker::start(|| SourceChoice::current().choose_interactive())
        })?;
        let stdin = io::stdin();
        let mut finished = false;
        loop {
            // Do not collect more frames while a pipe is full. Keep polling
            // input and signals, even during setup and the last frame of -n.
            if self.inspections.poll() {
                self.renderer.invalidate();
                self.redraw = true;
            }
            let pending = stdout.pending();
            if pending.is_none() {
                if self.redraw {
                    self.paint(stdout)?;
                    continue;
                }
                if finished {
                    return Ok(());
                }
                self.request(&mut worker)?;
            }
            let writing = pending.is_some();
            let mut fds = [
                PollFd::new(guard, PollFlags::IN),
                PollFd::new(&stdin, PollFlags::IN),
                pending.unwrap_or_else(|| PollFd::new(&worker, PollFlags::IN)),
            ];
            match poll(&mut fds, self.timeout(writing || worker.busy()).as_ref()) {
                Err(Errno::INTR) => continue,
                Err(error) => return Err(io::Error::from(error).into()),
                Ok(_) => (),
            }
            let [signals, input, ready] = fds.map(|fd| !fd.revents().is_empty());
            if signals {
                for event in guard.drain()? {
                    if self.event(event, guard, stdout, worker.busy())? {
                        return Ok(());
                    }
                }
                continue;
            }
            let now = Instant::now();
            let action = if input {
                let mut bytes = [0; 256];
                let count = match rustix::io::read(&stdin, &mut bytes[..]) {
                    Ok(count) => count,
                    Err(Errno::INTR | Errno::AGAIN) => continue,
                    Err(error) => return Err(io::Error::from(error).into()),
                };
                self.feed(&bytes[..count], now)
            } else {
                self.input.expire(now)
            };
            if writing && action == Action::Redraw {
                self.due = None;
                self.redraw = true;
            } else if self.action(action, stdout)? {
                return Ok(());
            }
            if ready {
                if writing {
                    stdout.flush()?;
                } else {
                    finished = self.complete(&mut worker, stdout)?;
                }
            }
        }
    }
}

fn emit(output: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    output.write_all(bytes)?;
    output.flush()
}

pub(super) fn run(
    options: Options,
    invocation: &Invocation<'_>,
    caps: &Capabilities,
    responses: Vec<(i32, SignalResponse)>,
    file: ConfigFile,
    stdout: &mut InteractiveOutput<'_>,
) -> Result<(), TopError> {
    let mut monitor = Monitor::new(options, invocation, caps, file);
    let mut guard = TerminalGuard::install(signals(responses), caps.teardown(monitor.rows()))?;
    monitor.input.set_erase_byte(guard.erase_byte());
    guard.enter()?;
    let result = emit(stdout, &caps.setup())
        .map_err(TopError::from)
        .and_then(|()| monitor.monitor(&mut guard, stdout));
    let restore = guard.restore();
    let reset = emit(stdout, &caps.teardown(monitor.rows()));
    restore?;
    result?;
    reset?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use assert_matches::assert_matches;
    use darwin_proc::CalendarTime;
    use pretty_assertions::assert_eq;
    use procps_core::{Charset, SourceError};
    use rustix::event::{PollFd, PollFlags, Timespec, poll};

    use super::{Line, Monitor, Style, TerminalEvent, TopError, Worker, after_restore};

    #[rstest::rstest]
    #[case::resume(&[TerminalEvent::Continue], TerminalEvent::Continue)]
    #[case::quit(&[TerminalEvent::Quit, TerminalEvent::Continue], TerminalEvent::Quit)]
    #[case::resize(&[TerminalEvent::Resize], TerminalEvent::Suspend)]
    #[case::stop(&[], TerminalEvent::Suspend)]
    fn a_signal_during_terminal_restoration_can_cancel_the_stop(
        #[case] pending: &[TerminalEvent],
        #[case] expected: TerminalEvent,
    ) {
        assert_eq!(after_restore(pending), expected);
    }
    use crate::{
        system::testing::{FakeSystem, system},
        top::{
            fields::Field,
            frame::{Invocation, Plan},
            input::Sort,
            options::{Filter, Options, UserFilter, UserMatch, Window, WindowFlags},
            terminfo,
        },
    };

    #[test]
    fn a_terminal_log_from_the_worker_forces_one_full_repaint() -> std::io::Result<()> {
        let mut system = system();
        system.variables.insert("TERM", "test");
        // A compiled entry with clear (5) and cursor addressing (10).
        let strings = b"clear\0<%p1%d,%p2%d>\0";
        let length = i16::try_from(strings.len()).expect("short string table");
        let mut entry: Vec<_> = [0o432, 2, 0, 0, 11, length]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        entry.extend(b"t\0");
        entry.extend(
            [-1, -1, -1, -1, -1, 0, -1, -1, -1, -1, 6]
                .into_iter()
                .flat_map(i16::to_le_bytes),
        );
        entry.extend(strings);
        let caps = terminfo::load(&system, &|_, _| Some(entry.clone())).expect("test terminal");
        let invocation = Invocation {
            program: "top".as_ref(),
            euid: 501,
            egid: 20,
            charset: Charset::Utf8,
            calendar: CalendarTime::utc,
            system: &system,
        };
        let options = Options::default();
        let mut monitor = Monitor::new(options, &invocation, &caps, super::ConfigFile::default());
        monitor.display.lines = vec![Line::default(), Line::new(Style::Header, "PID")];
        let mut output = Vec::new();
        monitor.paint(&mut output)?;
        assert_eq!(std::mem::take(&mut output), b"clear<1,0>PID<2,0>");
        monitor.paint(&mut output)?;
        assert_eq!(std::mem::take(&mut output), b"<2,0>");

        std::thread::spawn(crate::observability::tests::helper_warning)
            .join()
            .expect("the worker logged its warning");
        monitor.paint(&mut output)?;
        assert_eq!(std::mem::take(&mut output), b"clear<1,0>PID<2,0>");
        monitor.paint(&mut output)?;
        assert_eq!(output, b"<2,0>");
        Ok(())
    }

    #[rstest::rstest]
    #[case::return_to_monitor(false)]
    #[case::warning_over_help(true)]
    fn help_during_collection(#[case] warning: bool) -> Result<(), Box<dyn std::error::Error>> {
        let mut system = system();
        let (invocation, caps) = dumb_terminal(&mut system);
        let options = Options::default();
        let mut monitor = Monitor::new(options, &invocation, &caps, super::ConfigFile::default());
        let (mut worker, waiting, resume) = crate::top::worker::tests::delayed()?;
        let mut output = Vec::new();
        let timeout = Duration::from_secs(3);
        monitor.count = 1;
        monitor.processors = Some(1);
        monitor.display.lines = vec![Line::default(), Line::new(Style::Header, "PID")];
        monitor.paint(&mut output)?;
        let cached = std::mem::take(&mut output);
        monitor.request(&mut worker)?;
        waiting.recv_timeout(timeout)?;

        let help = monitor.input.feed(b"h", Instant::now(), true, 80);
        monitor.action(help, &mut output)?;
        let page = std::mem::take(&mut output);
        assert_ne!(page, cached);
        let separated = |bytes: &[u8]| [b"\n".as_slice(), bytes].concat();
        if warning {
            monitor.display.terminal_log_writes =
                crate::observability::terminal_log_writes().wrapping_sub(1);
            resume.send(Ok(()))?;
            wait_for_reply(&worker)?;
            assert!(!monitor.complete(&mut worker, &mut output)?);
            assert_eq!(
                (output, monitor.count, monitor.due),
                (separated(&page), 1, None)
            );
            return Ok(());
        }

        let quit = monitor.input.feed(b"q", Instant::now(), true, 80);
        assert!(!monitor.action(quit, &mut output)?);
        resume.send(Ok(()))?;
        assert_eq!(
            (output, monitor.count, monitor.due.is_some()),
            (separated(&cached), 1, true)
        );
        Ok(())
    }

    fn dumb_terminal(system: &mut FakeSystem) -> (Invocation<'_>, terminfo::Capabilities) {
        system.variables.insert("TERM", "dumb");
        let caps = terminfo::load(system, &|_, _| Some(terminfo::tests::legacy(&[0, 1])))
            .expect("test terminal");
        let invocation = Invocation {
            program: "top".as_ref(),
            euid: 501,
            egid: 20,
            charset: Charset::Utf8,
            calendar: CalendarTime::utc,
            system,
        };
        (invocation, caps)
    }

    #[rstest::rstest]
    #[case::first(Sort::Previous, Field::Pid)]
    #[case::last(Sort::Next, Field::Cpu)]
    #[case::hidden(Sort::Next, Field::Ppid)]
    #[case::offscreen(Sort::Previous, Field::Memory)]
    fn sorting_stops_at_the_edges_of_the_display(#[case] action: Sort, #[case] sort: Field) {
        let mut window = Window {
            sort,
            ..Window::default()
        };
        let expected = window.clone();
        action.apply(&mut window, &[Field::Pid, Field::Cpu]);
        assert_eq!(window, expected);
    }

    #[rstest::rstest]
    #[case::previous(b'<', Field::Resident)]
    #[case::next(b'>', Field::Memory)]
    #[case::memory(b'M', Field::Memory)]
    #[case::numeric(b'N', Field::Pid)]
    #[case::processor(b'P', Field::Cpu)]
    #[case::time(b'T', Field::TimeHundredths)]
    #[case::reverse(b'R', Field::Cpu)]
    fn sorting_replaces_the_forest_and_invalidates_pending_reads(
        #[case] key: u8,
        #[case] sort: Field,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut system = system();
        let (invocation, caps) = dumb_terminal(&mut system);
        let options = Options::default();
        let mut expected = options.window.clone();
        expected.sort = sort;
        expected.flags.remove(WindowFlags::SHOW_FOREST);
        expected.flags.set(WindowFlags::QSRT_NORMAL, key != b'R');
        let mut monitor = Monitor::new(options, &invocation, &caps, super::ConfigFile::default());
        monitor.screen.columns = 100;
        monitor.processors = Some(1);
        let (mut worker, waiting, resume) = crate::top::worker::tests::delayed()?;
        let mut output = Vec::new();
        monitor.request(&mut worker)?;
        waiting.recv_timeout(Duration::from_secs(3))?;
        resume.send(Ok(()))?;
        wait_for_reply(&worker)?;
        assert!(!monitor.complete(&mut worker, &mut output)?);
        let action = monitor.input.feed(&[key], Instant::now(), true, 100);
        assert!(!monitor.action(action, &mut output)?);
        assert_eq!(
            (&monitor.options.window, monitor.generation),
            (&expected, 1)
        );
        assert!(monitor.due.is_some_and(|due| due <= Instant::now()));
        Ok(())
    }

    #[rstest::rstest]
    #[case::quit(b"q")]
    #[case::escape(b"\x1b")]
    fn leaving_the_field_editor_waits_for_the_new_columns(
        #[case] leave: &[u8],
    ) -> std::io::Result<()> {
        let mut system = system();
        let (invocation, caps) = dumb_terminal(&mut system);
        let mut monitor = Monitor::new(
            Options::default(),
            &invocation,
            &caps,
            super::ConfigFile::default(),
        );
        monitor.count = 1;
        monitor.processors = Some(1);
        monitor.display.lines = vec![Line::default(), Line::new(Style::Header, "PID")];
        let mut output = Vec::new();
        let now = Instant::now();
        for key in [b"f".as_slice(), b"\x1b[H", b"d", b"\x1b[6~", b"s"] {
            let action = monitor.input.feed(key, now, true, 100);
            assert!(!monitor.action(action, &mut output)?);
            monitor.paint(&mut output)?;
        }
        let mut expected = Window::default();
        expected.fields[0].1 = false;
        expected.sort = Field::MaxFootprint;
        expected.flags.remove(WindowFlags::SHOW_FOREST);
        let saved = super::Config::for_save(&monitor.options, monitor.input.delay());
        assert_eq!(&saved.windows[0].window, &expected);
        output.clear();
        let mut action = monitor.input.feed(leave, now, true, 100);
        if let Some(deadline) = monitor.input.deadline() {
            action = monitor.input.expire(deadline);
        }
        assert!(!monitor.action(action, &mut output)?);
        assert_eq!(
            (output.as_slice(), monitor.count, monitor.due.is_some()),
            (&[][..], 1, true)
        );
        monitor.resize(&mut output, true)?;
        let save = monitor.input.feed(b"W", now, true, 100);
        assert!(!monitor.action(save, &mut output)?);
        monitor.paint(&mut output)?;
        let text = String::from_utf8_lossy(&output);
        assert!(text.contains("Failed"));
        assert!(!text.contains("PID"), "{text}");
        Ok(())
    }

    #[rstest::rstest]
    #[case::effective(b"u", b"16\r", Filter::User(UserFilter { uid: 16, matching: UserMatch::Effective, include: true }))]
    #[case::exclude(b"U", b"!0\r", Filter::User(UserFilter { uid: 0, matching: UserMatch::Any, include: false }))]
    #[case::empty(b"U", b"\r", Filter::All)]
    #[case::invalid(b"u", b"nosuchuser\r", Filter::All)]
    fn submitting_a_user_replaces_the_pid_selection(
        #[case] key: &[u8],
        #[case] line: &[u8],
        #[case] expected: Filter,
    ) -> std::io::Result<()> {
        let mut system = system();
        let (invocation, caps) = dumb_terminal(&mut system);
        let options = Options {
            filter: Filter::Pids(vec![darwin_proc::Pid::from(123)]),
            ..Options::default()
        };
        let mut monitor = Monitor::new(options, &invocation, &caps, super::ConfigFile::default());
        for input in [key, line] {
            let action = monitor.input.feed(input, Instant::now(), true, 80);
            assert!(!monitor.action(action, &mut Vec::new())?);
        }
        assert_eq!((monitor.options.filter, monitor.generation), (expected, 1));
        Ok(())
    }

    #[rstest::rstest]
    #[case::effective(b"u")]
    #[case::any(b"U")]
    fn resizing_during_user_input_clears_pid_selection(#[case] key: &[u8]) -> std::io::Result<()> {
        let mut system = system();
        let (invocation, caps) = dumb_terminal(&mut system);
        let options = Options {
            filter: Filter::Pids(vec![darwin_proc::Pid::from(123)]),
            ..Options::default()
        };
        let mut monitor = Monitor::new(options, &invocation, &caps, super::ConfigFile::default());
        let mut output = Vec::new();
        for input in [key, b"123"] {
            let action = monitor.input.feed(input, Instant::now(), true, 80);
            assert!(!monitor.action(action, &mut output)?);
        }
        monitor.resize(&mut output, false)?;
        assert_eq!(monitor.options.filter, Filter::All);
        Ok(())
    }

    #[rstest::rstest]
    #[case::signal(b"k", "Send pid 42 signal [15/sigterm] ")]
    #[case::nice(b"r", "Renice PID 42 to value ")]
    fn process_prompts_use_the_sampled_identity_and_cancel_on_resize(
        #[case] key: &[u8],
        #[case] expected: &str,
    ) -> std::io::Result<()> {
        let mut system = system();
        let (invocation, caps) = dumb_terminal(&mut system);
        let mut monitor = Monitor::new(
            Options::default(),
            &invocation,
            &caps,
            super::ConfigFile::default(),
        );
        let mut info = procps_core::testing::process(42, "sample").info;
        info.start_time += Duration::from_secs(1);
        monitor.count = 1;
        monitor.display.has_tasks = true;
        monitor
            .display
            .targets
            .push(super::Target::new(&info).expect("positive PID"));
        monitor.display.scroll[0].first_pid = Some(info.pid);
        let mut output = Vec::new();
        for input in [key, b"\r"] {
            let action = monitor.feed(input, Instant::now());
            assert!(!monitor.action(action, &mut output)?);
        }
        let super::View::Prompt { label, .. } = monitor.input.view(80) else {
            panic!("expected the second prompt");
        };
        assert_eq!(label, expected);
        monitor.resize(&mut output, false)?;
        assert_eq!(monitor.input.view(80), super::View::Monitor);
        assert_matches!(monitor.start_process(super::Operation::Signal), Err(_));
        monitor.options.tasks = super::Tasks::Threads;
        assert_eq!(
            monitor.start_process(super::Operation::Renice),
            Err("Switch to process mode first".to_owned())
        );
        Ok(())
    }

    #[rstest::rstest]
    #[case::same_sample(false)]
    #[case::new_request(true)]
    fn repeating_locate_does_not_report_an_unsearched_miss(#[case] replan: bool) {
        use procps_core::testing::process;

        use crate::top::sample::tests::{snapshot, system as host};
        let mut system = system();
        let (invocation, caps) = dumb_terminal(&mut system);
        let mut options = Options::default();
        options.window.fields = vec![(Field::Pid, true), (Field::Command, true)];
        options
            .window
            .flags
            .remove(WindowFlags::SHOW_FOREST | WindowFlags::SHOW_CMDLIN | WindowFlags::QSRT_NORMAL);
        options.window.sort = Field::Pid;
        let mut monitor = Monitor::new(options, &invocation, &caps, super::ConfigFile::default());
        monitor.processors = Some(1);
        let refresh = |monitor: &mut Monitor<'_>| {
            let reading = super::Reading {
                snapshot: snapshot(
                    100.0,
                    vec![process(10, "A"), process(20, "B"), process(30, "B")],
                    host(&[]),
                ),
                peers: None,
            };
            let mut frames = super::Frames::with_scroll(
                &monitor.options,
                monitor.invocation,
                monitor.screen,
                1,
                monitor.display.scroll,
            );
            monitor
                .display
                .update(&mut frames, &mut monitor.sampler, &monitor.options, reading);
        };
        refresh(&mut monitor);
        monitor.locate(Some("B".into()));
        if replan {
            monitor.replan();
        }
        monitor.locate(None);
        assert_eq!(monitor.input.view(80), super::View::Monitor);
        refresh(&mut monitor);
        assert_eq!(
            monitor.display.scroll[0].first_pid,
            Some(darwin_proc::Pid::from(30))
        );
    }

    #[test]
    fn a_key_after_escape_uses_the_restored_palette() {
        let mut system = system();
        let (invocation, caps) = dumb_terminal(&mut system);
        let mut monitor = Monitor::new(
            Options::default(),
            &invocation,
            &caps,
            super::ConfigFile::default(),
        );
        monitor.display.has_tasks = true;
        let now = Instant::now();
        let mut editor =
            super::ColourEditor::new(monitor.options.window.flags, [1, 1, 3, -1, 1], 8)
                .expect("colour terminal");
        editor.apply(crate::top::colour::ColourKey::Character('2'));
        monitor.input.open_colours(editor);
        monitor.palette(editor, false);
        assert_eq!(monitor.feed(b"\x1b", now), super::Action::None);
        let expiry = monitor.input.deadline().expect("pending Escape");
        assert_eq!(monitor.feed(b"W", expiry), super::Action::Save);
        let config = super::Config::for_save(&monitor.options, monitor.input.delay());
        assert_eq!(config, super::Config::default());
    }

    #[test]
    fn group_changes_keep_user_selection_local_and_save_field_edits() -> std::io::Result<()> {
        let mut system = system();
        let (invocation, caps) = dumb_terminal(&mut system);
        let user = UserFilter {
            uid: 16,
            matching: UserMatch::Effective,
            include: true,
        };
        let options = Options {
            filter: Filter::User(user),
            ..Options::default()
        };
        let mut monitor = Monitor::new(options, &invocation, &caps, super::ConfigFile::default());
        monitor.count = 1;
        monitor.display.has_tasks = true;
        let mut output = Vec::new();
        // The test terminfo entry defines BackTab as "ab".
        monitor.input = super::Input::new(&monitor.options);
        let mut press = |monitor: &mut Monitor<'_>, key: u8| -> std::io::Result<()> {
            let action = monitor.feed(&[key], Instant::now());
            assert!(!monitor.action(action, &mut output)?);
            Ok(())
        };
        for key in b"fa" {
            press(&mut monitor, *key)?;
        }
        assert_eq!(monitor.options.filter, Filter::All);
        for key in b"dqhH1\r" {
            press(&mut monitor, *key)?;
        }
        let saved = super::Config::for_save(&monitor.options, monitor.input.delay());
        let mut expected = super::Config::default();
        expected.windows[1].window.fields[0].1 = false;
        assert_eq!(
            (saved, monitor.options.filter),
            (expected, Filter::User(user))
        );
        Ok(())
    }

    #[test]
    fn the_group_prompt_works_while_an_alternate_frame_is_pending() -> std::io::Result<()> {
        let mut system = system();
        let (invocation, caps) = dumb_terminal(&mut system);
        let mut monitor = Monitor::new(
            Options::default(),
            &invocation,
            &caps,
            super::ConfigFile::default(),
        );
        monitor.count = 1;
        monitor.display.has_tasks = true;
        monitor.display.lines = vec![Line::default(), Line::new(Style::Header, "PID")];
        let mut output = Vec::new();
        for key in b"Ag" {
            let action = monitor.feed(&[*key], Instant::now());
            assert!(!monitor.action(action, &mut output)?);
        }
        let text = String::from_utf8_lossy(&output);
        assert!(text.contains("Choose field group"), "{text}");
        assert!(!text.contains("PID"), "{text}");
        Ok(())
    }

    #[test]
    fn reset_clears_the_selection_even_without_tasks() -> std::io::Result<()> {
        let mut system = system();
        let (invocation, caps) = dumb_terminal(&mut system);
        let mut options = Options {
            filter: Filter::Pids(vec![darwin_proc::Pid::from(123)]),
            tics_scaled: 2,
            ..Options::default()
        };
        options.window.max_tasks = 3;
        options.window.swap_off = 1;
        options.window.combine_cpus = 2;
        options.window.flags.remove(WindowFlags::SHOW_IDLEPS);
        options
            .window
            .filters
            .add(false, b"PID=123")
            .expect("valid filter");
        let mut monitor = Monitor::new(options, &invocation, &caps, super::ConfigFile::default());
        let action = monitor.input.feed(b"=", Instant::now(), false, 80);
        assert!(!monitor.action(action, &mut Vec::new())?);
        assert_eq!(monitor.options, Options::default());
        Ok(())
    }

    #[test]
    fn a_write_before_the_first_frame_does_not_cancel_priming()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut system = system();
        let (invocation, caps) = dumb_terminal(&mut system);
        let options = Options::default();
        let home = tempfile::tempdir()?;
        let file = super::ConfigFile {
            destination: home.path().join(".toprc"),
            ..super::ConfigFile::default()
        };
        let path = file.destination.clone();
        let mut monitor = Monitor::new(options, &invocation, &caps, file);
        let (mut worker, waiting, resume) = crate::top::worker::tests::delayed()?;
        let mut output = Vec::new();
        let due = monitor.due;
        let key = monitor.input.feed(b"W", Instant::now(), false, 80);
        assert!(!monitor.action(key, &mut output)?);
        assert_eq!((monitor.due, output.as_slice()), (due, &[][..]));
        assert_eq!(std::fs::read(path)?, super::Config::default().encode());

        for _ in 0..2 {
            monitor.request(&mut worker)?;
            waiting.recv_timeout(Duration::from_secs(3))?;
            resume.send(Ok(()))?;
            wait_for_reply(&worker)?;
            assert!(!monitor.complete(&mut worker, &mut output)?);
            if monitor.count == 0 {
                assert_eq!(output, Vec::<u8>::new());
                monitor.due = Some(Instant::now());
            }
        }
        assert_eq!((monitor.count, monitor.due), (1, None));
        assert!(String::from_utf8(output)?.contains("Wrote configuration"));
        Ok(())
    }

    #[test]
    fn repeated_writes_need_only_one_paint_after_the_pipe_drains() -> std::io::Result<()> {
        let mut system = system();
        let (invocation, caps) = dumb_terminal(&mut system);
        let options = Options::default();
        let mut monitor = Monitor::new(options, &invocation, &caps, super::ConfigFile::default());
        monitor.count = 1;
        monitor.display.lines = vec![Line::default()];
        let mut output = Vec::new();
        for _ in 0..3 {
            assert!(!monitor.action(super::Action::Save, &mut output)?);
        }
        assert_eq!((monitor.redraw, output.as_slice()), (true, &[][..]));
        let later = Instant::now() + Duration::from_secs(5);
        assert_eq!(monitor.input.expire(later), super::Action::None);
        monitor.paint(&mut output)?;
        assert!(!monitor.redraw);
        assert!(monitor.input.deadline().is_some());
        assert!(output.windows(6).any(|bytes| bytes == b"Failed"));
        Ok(())
    }

    fn wait_for_reply(worker: &Worker) -> Result<(), Box<dyn std::error::Error>> {
        let limit = Timespec::try_from(Duration::from_secs(3))?;
        assert_eq!(
            poll(&mut [PollFd::new(worker, PollFlags::IN)], Some(&limit))?,
            1
        );
        Ok(())
    }

    #[rstest::rstest]
    #[case::priming_after_resize(None, false)]
    #[case::current_frame(Some(1), false)]
    #[case::current_frame_during_help(Some(1), true)]
    fn priming_and_current_frame_errors_reach_the_monitor(
        #[case] processors: Option<usize>,
        #[case] help: bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut system = system();
        let (invocation, caps) = dumb_terminal(&mut system);
        let options = Options::default();
        let mut monitor = Monitor::new(options, &invocation, &caps, super::ConfigFile::default());
        monitor.processors = processors;
        let (mut worker, waiting, resume) = crate::top::worker::tests::delayed()?;
        let mut output = Vec::new();
        monitor.request(&mut worker)?;
        waiting.recv_timeout(Duration::from_secs(3))?;
        if processors.is_none() {
            monitor.resize(&mut output, worker.busy())?;
        }
        if help {
            let action = monitor
                .input
                .feed(b"h", Instant::now(), true, monitor.screen.columns);
            monitor.action(action, &mut output)?;
        }
        resume.send(Err(SourceError::TimedOut))?;
        wait_for_reply(&worker)?;
        assert_matches!(
            monitor.complete(&mut worker, &mut output),
            Err(TopError::Source(SourceError::TimedOut))
        );
        Ok(())
    }

    #[rstest::rstest]
    #[case::success(Ok(()))]
    #[case::timeout(Err(SourceError::TimedOut))]
    fn resize_during_collection_repaints_and_discards_the_old_request(
        #[case] obsolete: Result<(), SourceError>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut system = system();
        let (invocation, caps) = dumb_terminal(&mut system);
        let options = Options {
            delay: Duration::MAX,
            ..Options::default()
        };
        let mut monitor = Monitor::new(options, &invocation, &caps, super::ConfigFile::default());
        let (mut worker, waiting, resume) = crate::top::worker::tests::delayed()?;
        let mut output = Vec::new();
        let timeout = Duration::from_secs(3);
        let finish = |monitor: &mut Monitor<'_>,
                      worker: &mut Worker,
                      output: &mut Vec<u8>,
                      result|
         -> Result<(), Box<dyn std::error::Error>> {
            resume.send(result)?;
            wait_for_reply(worker)?;
            assert!(!monitor.complete(worker, output)?);
            Ok(())
        };

        worker.request(Plan::prime(&monitor.options), 0)?;
        waiting.recv_timeout(timeout)?;
        finish(&mut monitor, &mut worker, &mut output, Ok(()))?;
        assert_eq!(output, Vec::<u8>::new());
        monitor.due = Some(Instant::now());
        monitor.request(&mut worker)?;
        waiting.recv_timeout(timeout)?;
        finish(&mut monitor, &mut worker, &mut output, Ok(()))?;
        let first = std::mem::take(&mut output);
        assert!(first.windows(3).any(|bytes| bytes == b"PID"));

        monitor.due = Some(Instant::now());
        monitor.request(&mut worker)?;
        waiting.recv_timeout(timeout)?;
        for _ in 0..2 {
            monitor.resize(&mut output, worker.busy())?;
            monitor.request(&mut worker)?;
            assert_eq!(std::mem::take(&mut output), first);
        }
        finish(&mut monitor, &mut worker, &mut output, obsolete)?;
        assert_eq!(
            (monitor.count, output, monitor.due.is_some()),
            (1, vec![], true)
        );

        let mut replacement = Vec::new();
        monitor.request(&mut worker)?;
        waiting.recv_timeout(timeout)?;
        finish(&mut monitor, &mut worker, &mut replacement, Ok(()))?;
        assert_eq!((monitor.count, replacement), (2, first));
        Ok(())
    }
}
