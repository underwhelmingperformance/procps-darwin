// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
// SPDX-FileCopyrightText: 2011-2025 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated in part from procps-ng v4.0.8 src/top/top.c and src/top/top_nls.c.

use super::source::Entry;
use crate::{
    ctype::width,
    top::{
        input::Key,
        screen::{Cursor, Line, Style},
        summary::Screen,
        text::{delta, justify_header},
    },
};

#[derive(Default)]
pub(super) struct Viewer {
    data: Vec<u8>,
    starts: Vec<usize>,
    row: usize,
    column: usize,
    description: bool,
}

impl Viewer {
    pub(super) fn new(data: Vec<u8>) -> Self {
        let mut starts = Vec::new();
        if !data.is_empty() {
            starts.push(0);
            starts.extend(
                data.iter()
                    .enumerate()
                    .filter_map(|(i, &b)| (b == b'\n' && i + 1 < data.len()).then_some(i + 1)),
            );
        }
        Self {
            data,
            starts,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(super) const fn position(&self) -> (usize, usize) {
        (self.row, self.column)
    }

    fn line(&self, index: usize) -> &[u8] {
        let end = self
            .starts
            .get(index + 1)
            .copied()
            .unwrap_or(self.data.len());
        let bytes = &self.data[self.starts[index]..end];
        bytes.strip_suffix(b"\n").unwrap_or(bytes)
    }

    pub(super) fn find(&mut self, query: &[u8], found: &mut bool) -> bool {
        if query.is_empty() {
            return false;
        }
        for index in self.row..self.starts.len() {
            let bytes = self.line(index);
            let start = if index == self.row {
                offset(bytes, self.column)
            } else {
                0
            };
            for (pos, part) in bytes.windows(query.len()).enumerate().skip(start) {
                if part == query {
                    *found = true;
                    if index != self.row || pos != start {
                        self.column = pos - delta(&bytes[..pos]);
                        self.row = index;
                        return true;
                    }
                }
            }
        }
        false
    }

    fn height(screen: Screen) -> usize {
        usize::try_from(screen.rows).unwrap_or(0).saturating_sub(4)
    }

    pub(super) fn dismiss_description(&mut self) -> bool {
        std::mem::take(&mut self.description)
    }

    pub(super) fn navigate(&mut self, key: Key, screen: Screen) {
        let rows = Self::height(screen);
        let page = rows.saturating_sub(1);
        match key {
            Key::Character('=') => self.description = true,
            Key::Home | Key::Character('g') => {
                self.row = 0;
                self.column = 0;
            }
            Key::End | Key::Character('G') => {
                self.row = self.starts.len().saturating_sub(rows);
                self.column = 0;
            }
            Key::Left => self.column = self.column.saturating_sub(8),
            Key::Right => self.column = self.column.saturating_add(8),
            Key::Up => self.row = self.row.saturating_sub(1),
            Key::Down => self.row += 1,
            Key::PageUp | Key::Character('b') => self.row = self.row.saturating_sub(page),
            Key::PageDown | Key::Character(' ') => self.row = self.row.saturating_add(page),
            _ => (),
        }
        self.row = self.row.min(self.starts.len().saturating_sub(1));
    }

    fn status(&self, entry: &Entry, columns: usize) -> Line {
        let total = self.starts.len();
        let first = if total == 0 { 0 } else { self.row + 1 };
        let last = self.column.saturating_add(columns);
        let r = total.to_string().len();
        let c = last.to_string().len();
        let info = format!(
            ": {first:r$}-{total:<r$} lines, {:c$}-{last:c$} columns, {} bytes read",
            self.column.saturating_add(1),
            self.data.len()
        );
        let mut text = entry.name.clone();
        text.extend_from_slice(info.as_bytes());
        if self.description {
            text = entry.description();
        }
        Line::new(
            Style::Header,
            justify_header(&text, if self.description { columns } else { 80 }, false),
        )
    }

    pub(super) fn render(
        &self,
        pid: i32,
        command: &[u8],
        entry: &Entry,
        screen: Screen,
    ) -> (Vec<Line>, Cursor) {
        let mut title = Line::new(Style::Bold, "Inspection");
        title.push(Style::Normal, " View at pid: ");
        title.push(Style::Summary, pid.to_string());
        title.push(Style::Normal, ", running ");
        title.push(Style::Summary, command);
        title.push(Style::Normal, ".  Locating: ");
        let search = match entry.query.len() {
            0 => " N/A ".to_owned(),
            1..=21 => entry.query.clone(),
            _ => format!("{}...", &entry.query[..entry.query.floor_char_boundary(19)]),
        };
        title.push(Style::Header, search);
        let mut usage = Line::new(Style::Bold, "Use");
        usage.push(Style::Normal, ":  left/right/up/down/etc to ");
        usage.push(Style::Prompt, "navigate");
        usage.push(Style::Normal, " the output; 'L'/'&' to ");
        usage.push(Style::Prompt, "locate");
        usage.push(Style::Normal, "/");
        usage.push(Style::Prompt, "next");
        usage.push(Style::Normal, ".");
        let mut more = Line::new(Style::Bold, "Or");
        more.push(Style::Normal, ":   <Enter> to ");
        more.push(Style::Prompt, "select another");
        more.push(Style::Normal, "; 'q' or <Esc> to ");
        more.push(Style::Prompt, "end");
        more.push(Style::Normal, " !");
        let mut lines = vec![title, usage, more, self.status(entry, screen.columns)];
        lines.extend(self.lines(screen, entry.query.as_bytes()));
        let cursor = if self.description {
            Cursor::Hidden {
                row: 3,
                column: screen.columns,
            }
        } else {
            Cursor::Monitor
        };
        (lines, cursor)
    }

    pub(super) fn lines(&self, screen: Screen, query: &[u8]) -> Vec<Line> {
        (self.row..self.starts.len())
            .take(Self::height(screen))
            .map(|row| {
                let bytes = self.line(row);
                display(&bytes[offset(bytes, self.column)..], query, screen.columns)
            })
            .collect()
    }
}

fn offset(bytes: &[u8], column: usize) -> usize {
    if column == 0 {
        return 0;
    }
    let mut cells = 0;
    let mut start = 0;
    while cells < column && start < bytes.len() {
        let (size, advance) = character(&bytes[start..]).unwrap_or((1, 1));
        start += size;
        cells += advance;
    }
    start
}

fn character(bytes: &[u8]) -> Option<(usize, usize)> {
    let len = match bytes[0] {
        0..=127 => 1,
        194..=223 => 2,
        224..=239 => 3,
        240..=244 => 4,
        _ => return None,
    };
    let ch = std::str::from_utf8(bytes.get(..len)?)
        .ok()?
        .chars()
        .next()?;
    Some((len, width(ch)?))
}

fn display(mut bytes: &[u8], query: &[u8], mut room: usize) -> Line {
    let mut line = Line::default();
    let match_width = query.len() - delta(query);
    while let Some(&byte) = bytes.first() {
        if room == 0 {
            break;
        }
        if !query.is_empty() && bytes.starts_with(query) {
            line.push(Style::Header, query);
            room = room.saturating_sub(match_width);
            bytes = &bytes[query.len()..];
        } else if byte < 32 {
            line.push(Style::Message, [b'^', byte + b'@']);
            room = room.saturating_sub(2);
            bytes = &bytes[1..];
        } else if let Some((len, cells)) = character(bytes) {
            line.push(Style::Normal, &bytes[..len]);
            room = room.saturating_sub(cells);
            bytes = &bytes[len..];
        } else {
            line.push(Style::Message, format!("<{byte:02X}>"));
            room = room.saturating_sub(4);
            bytes = &bytes[1..];
        }
    }
    line
}
