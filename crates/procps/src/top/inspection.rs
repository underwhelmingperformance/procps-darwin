// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
// SPDX-FileCopyrightText: 2011-2025 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated in part from procps-ng v4.0.8 src/top/top.c and src/top/top_nls.c.

mod source;
mod viewer;

#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use source::{DEMO, Entry, Job, Source};
use viewer::Viewer;

use super::{
    input::Key,
    screen::{Cursor, Line, Style},
    summary::Screen,
    text::justify_header,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Response {
    Return,
    Search,
    Redraw,
}

enum Page {
    Menu,
    Reading(Job),
    Output(Viewer),
}

struct Session {
    pid: i32,
    command: Vec<u8>,
    page: Page,
    message: Option<(String, Instant)>,
}

pub(super) struct Inspections {
    entries: Vec<Entry>,
    choice: usize,
    found: bool,
    session: Option<Session>,
}

impl Inspections {
    pub(super) fn new(records: Option<&[u8]>) -> Self {
        let mut entries = Vec::new();
        if let Some(bytes) = records {
            entries.extend(bytes.split(|&b| b == b'\n').filter_map(Entry::parse));
            if entries.is_empty() {
                entries.extend(["Open Files", "NUMA Info", "Log"].map(Entry::demo));
            }
        }
        Self {
            entries,
            choice: 0,
            found: false,
            session: None,
        }
    }

    pub(super) fn enabled(&self) -> bool {
        !self.entries.is_empty()
    }

    pub(super) fn open(&mut self, pid: i32, command: Vec<u8>) {
        self.session = Some(Session {
            pid,
            command,
            page: Page::Menu,
            message: None,
        });
    }

    pub(super) fn close(&mut self) {
        self.session = None;
    }

    pub(super) fn busy(&self) -> bool {
        matches!(
            self.session.as_ref().map(|s| &s.page),
            Some(Page::Reading(_))
        )
    }

    pub(super) fn interrupt(&self) -> bool {
        matches!(self.session.as_ref().map(|s| &s.page), Some(Page::Reading(job)) if job.interrupt())
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        if self.busy() {
            return Some(Instant::now() + Duration::from_millis(20));
        }
        self.session
            .as_ref()?
            .message
            .as_ref()
            .map(|(_, until)| *until)
    }

    pub(super) fn poll(&mut self) -> bool {
        let Some(session) = &mut self.session else {
            return false;
        };
        if session
            .message
            .as_ref()
            .is_some_and(|(_, until)| Instant::now() >= *until)
        {
            session.message = None;
            return true;
        }
        let Page::Reading(job) = &mut session.page else {
            return false;
        };
        session.page = match job.poll() {
            Ok(None) => return false,
            Ok(Some(bytes)) => Page::Output(Viewer::new(bytes)),
            Err(error) => Page::failure(&error),
        };
        true
    }

    pub(super) fn key(&mut self, key: Key, screen: Screen) -> Response {
        let Some(session) = &mut self.session else {
            return Response::Return;
        };
        session.message = None;
        match &mut session.page {
            Page::Reading(_) => return Response::Redraw,
            Page::Menu => match key {
                Key::Character('q') => return Response::Return,
                Key::Home => self.choice = 0,
                Key::End => self.choice = self.entries.len() - 1,
                Key::Left => {
                    self.choice = (self.choice + self.entries.len() - 1) % self.entries.len();
                }
                Key::Right => self.choice = (self.choice + 1) % self.entries.len(),
                Key::Enter => {
                    let entry = &self.entries[self.choice];
                    session.page = if entry.source == Source::Demo {
                        Page::Output(Viewer::new(DEMO.as_bytes().to_vec()))
                    } else {
                        match entry.start(session.pid) {
                            Ok(job) => Page::Reading(job),
                            Err(error) => Page::failure(&error),
                        }
                    };
                }
                _ => (),
            },
            Page::Output(viewer) => {
                if viewer.dismiss_description() {
                    return Response::Redraw;
                }
                match key {
                    Key::Character('q') => return Response::Return,
                    Key::Enter => session.page = Page::Menu,
                    Key::Character('L' | '/') => return Response::Search,
                    Key::Character('&' | 'n') => self.locate(None),
                    _ => viewer.navigate(key, screen),
                }
            }
        }
        Response::Redraw
    }

    pub(super) fn locate(&mut self, query: Option<String>) {
        let Some(session) = &mut self.session else {
            return;
        };
        let Page::Output(viewer) = &mut session.page else {
            return;
        };
        let entry = &mut self.entries[self.choice];
        if let Some(query) = query {
            self.found = false;
            entry.query = query;
            if entry.query.is_empty() {
                return;
            }
        }
        let message = if entry.query.is_empty() {
            "Locate next inactive, use \"L\"".to_owned()
        } else {
            if viewer.find(entry.query.as_bytes(), &mut self.found) {
                return;
            }
            let prefix = if self.found { "another " } else { "" };
            format!("{prefix}\"{}\" not found", entry.query)
        };
        session.message = Some((message, Instant::now() + Duration::from_millis(1250)));
    }

    pub(super) fn render(&self, screen: Screen) -> Option<(Vec<Line>, Cursor)> {
        let session = self.session.as_ref()?;
        let entry = &self.entries[self.choice];
        if let Page::Output(viewer) = &session.page {
            let (mut lines, mut cursor) =
                viewer.render(session.pid, &session.command, entry, screen);
            if let Some((message, _)) = &session.message {
                let text = format!(" {message} ");
                lines[3] = Line::clipped(Style::Message, text.as_bytes(), screen.columns);
                cursor = Cursor::Hidden {
                    row: 3,
                    column: text.len(),
                };
            }
            return Some((lines, cursor));
        }
        let mut title = Line::new(Style::Bold, "Inspection");
        title.push(Style::Normal, " Pause at: pid ");
        title.push(Style::Header, session.pid.to_string());
        title.push(Style::Normal, ", running ");
        title.push(Style::Header, &session.command);
        let mut usage = Line::new(Style::Bold, "Use");
        usage.push(Style::Normal, ":  left/right then <Enter> to ");
        usage.push(Style::Prompt, "select");
        usage.push(Style::Normal, " an option; 'q' or <Esc> to ");
        usage.push(Style::Prompt, "end");
        usage.push(Style::Normal, " !");
        let mut choices = Line::new(Style::Bold, "Options");
        choices.push(Style::Normal, ": ");
        for (i, choice) in self.entries.iter().enumerate() {
            let style = if i == self.choice {
                Style::Message
            } else {
                Style::Normal
            };
            choices.push(style, b" ");
            choices.push(style, &choice.name);
            choices.push(style, b" ");
        }
        let status = if self.busy() {
            if entry.source == Source::File {
                "patience please, working ..."
            } else {
                "working, use Ctrl-C to end ..."
            }
        } else {
            ""
        };
        let bar = Line::new(Style::Header, justify_header(status.as_bytes(), 80, false));
        Some((
            vec![title, usage, choices, bar],
            Cursor::Hidden { row: 3, column: 80 },
        ))
    }
}

impl Page {
    fn failure(error: &std::io::Error) -> Self {
        let detail = crate::strerror::describe(error);
        Self::Output(Viewer::new(
            format!("Selection failed with: {detail}\n").into_bytes(),
        ))
    }
}
