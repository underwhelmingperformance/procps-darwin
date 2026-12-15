// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated in part from procps-ng v4.0.8 src/top/top.c (`capsmk`,
// `wins_stage_1` and `frame_make`) and src/top/top.h (`DEF_RCFILE`, `PUFF`).

use std::io::{self, Write};

use crate::top::{
    config::Config,
    options::{Options, WindowFlags},
    summary::Screen,
    terminfo::Capabilities,
    text::{delta, embody},
};

/// The entries of the window's `captab`, in `~1` to `~8` order, followed by
/// the combined style of an active field in `display_fields`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Style {
    Normal,
    Bold,
    Summary,
    Message,
    Prompt,
    Header,
    Highlight,
    Task,
    BoldHeader,
}

/// A logical row. Byte offsets keep attributes out of both the text and
/// its width calculations. In particular a task name is never markup.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Line {
    text: Vec<u8>,
    spans: Vec<(Style, usize)>,
    group: Option<usize>,
}

impl Line {
    pub(crate) fn new(style: Style, text: impl AsRef<[u8]>) -> Self {
        let mut line = Self::default();
        line.push(style, text);
        line
    }

    /// Clip literal text at a cell boundary.
    pub(crate) fn clipped(style: Style, text: &[u8], columns: usize) -> Self {
        let mut fitting = Vec::new();
        literal(&mut fitting, text, columns);
        Self::new(style, fitting)
    }

    pub(crate) fn push(&mut self, style: Style, text: impl AsRef<[u8]>) {
        let text = text.as_ref();
        if !text.is_empty() {
            self.text.extend_from_slice(text);
            self.spans.push((style, self.text.len()));
        }
    }

    /// Alternate headers and tasks use the palette of their own group.
    pub(super) const fn set_group(&mut self, index: usize) {
        self.group = Some(index);
    }

    pub(super) fn highlight_matches(&mut self, queries: &[String; 4], current: usize) {
        let query = queries[self.group.unwrap_or(current)].as_bytes();
        if query.is_empty()
            || self
                .spans
                .first()
                .is_none_or(|(style, _)| *style == Style::Header)
        {
            return;
        }

        let mut start = 0;
        let mut spans = Vec::new();
        let mut next = 0;
        while let Some(offset) = self.text[start..]
            .windows(query.len())
            .position(|part| part == query)
        {
            let hit = start + offset;
            while start < hit {
                let (style, end) = self.spans[next];
                start = end.min(hit);
                spans.push((style, start));
                next += usize::from(start == end);
            }
            start = hit + query.len();
            spans.push((Style::Header, start));
            while self.spans.get(next).is_some_and(|&(_, end)| end <= start) {
                next += 1;
            }
        }
        if !spans.is_empty() {
            spans.extend_from_slice(&self.spans[next..]);
            self.spans = spans;
        }
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.text
    }
}

/// `Monitor` follows `frame_make` to the first unused row, or the end of
/// the final task on a full screen. Other positions are zero-based.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Cursor {
    Monitor,
    Hidden { row: usize, column: usize },
    Normal { row: usize, column: usize },
    Visible { row: usize, column: usize },
}

/// A window's palette, expanded by `capsmk`.
#[derive(Default, Eq, PartialEq)]
struct Palette {
    summary: Vec<u8>,
    messages: Vec<u8>,
    heading: Vec<u8>,
    task: Vec<u8>,
    highlight: Vec<u8>,
    bold: Vec<u8>,
}

impl Palette {
    fn new(caps: &Capabilities, flags: WindowFlags, colours: [i16; 5]) -> Self {
        let colour = |index| {
            if flags.contains(WindowFlags::SHOW_COLORS)
                && let Ok(index) = u8::try_from(index)
            {
                return caps.foreground(index);
            }
            Vec::new()
        };
        let bold = if flags.contains(WindowFlags::VIEW_NOBOLD) {
            // `capsmk` substitutes `Cap_norm`, which also cancels the
            // foreground just selected for a prompt or a bold highlight.
            caps.reset().to_vec()
        } else {
            caps.bold().to_vec()
        };
        let [summary, messages, heading, task, xy] = colours;
        let mut highlight = colour(xy);
        if flags.contains(WindowFlags::SHOW_HIBOLD) {
            highlight.extend_from_slice(&bold);
        } else {
            highlight.extend_from_slice(caps.reverse());
        }
        Self {
            summary: colour(summary),
            messages: colour(messages),
            heading: colour(heading),
            task: colour(task),
            highlight,
            bold,
        }
    }
}

/// Write literal text and return the number of cells written and whether
/// it all fitted. Isolate invalid bytes so `embody`'s byte fallback cannot
/// split the next character. Task strings already use the platform's
/// escaping, but other spans such as the invocation name need not.
fn literal(out: &mut Vec<u8>, text: &[u8], mut room: usize) -> (usize, bool) {
    let mut cells = 0;
    for chunk in text.utf8_chunks() {
        let valid = chunk.valid();
        let count = embody(
            valid.as_bytes(),
            isize::try_from(room).unwrap_or(isize::MAX),
        );
        let fitting = &valid[..count];
        let width = count - delta(fitting.as_bytes());
        for ch in fitting.chars() {
            if ch.is_control() {
                out.push(b'?');
            } else {
                out.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
            }
        }
        cells += width;
        room -= width;
        if count < valid.len() {
            return (cells, false);
        }
        for &byte in chunk.invalid() {
            if room == 0 {
                return (cells, false);
            }
            out.push(if (0x80..=0x9f).contains(&byte) {
                b'?'
            } else {
                byte
            });
            cells += 1;
            room -= 1;
        }
    }
    (cells, true)
}

/// Only the last successful paint on an addressable terminal is reusable.
pub(crate) struct Renderer<'a> {
    caps: &'a Capabilities,
    palettes: [Palette; 4],
    current: usize,
    screen: Option<Screen>,
    previous: Vec<Line>,
    last_row_width: usize,
    needs_separator: bool,
}

impl<'a> Renderer<'a> {
    pub(crate) fn new(caps: &'a Capabilities, options: &Options) -> Self {
        let mut renderer = Self {
            caps,
            palettes: Default::default(),
            current: 0,
            screen: None,
            previous: Vec::new(),
            last_row_width: 0,
            needs_separator: false,
        };
        renderer.set_palette(options);
        renderer
    }

    /// A palette change can alter the appearance of otherwise identical lines.
    pub(super) fn set_palette(&mut self, options: &Options) {
        let defaults;
        let config = if let Some(config) = options.saved.as_deref() {
            config
        } else {
            defaults = Config::default();
            &defaults
        };
        let palettes = std::array::from_fn(|index| {
            let saved = &config.windows[index];
            let flags = if index == config.current {
                options.window.flags
            } else {
                saved.window.flags
            };
            Palette::new(self.caps, flags, saved.colours)
        });
        if config.current != self.current || palettes != self.palettes {
            self.current = config.current;
            self.palettes = palettes;
            self.invalidate();
        }
    }

    /// Force a repaint after suspension or output outside the renderer.
    pub(crate) fn invalidate(&mut self) {
        // Keep the previous extent: without `ed` we must still erase any
        // rows the next paint no longer covers.
        self.screen = None;
    }

    /// Paint the visible part of `lines`, including the caller's message row.
    /// `screen` already excludes any unsafe last column (`adj_geometry`).
    pub(crate) fn render(
        &mut self,
        output: &mut dyn Write,
        screen: Screen,
        lines: &[Line],
        cursor: Cursor,
    ) -> io::Result<()> {
        let rows = usize::try_from(screen.rows).unwrap_or(0);
        if rows == 0 || screen.columns == 0 {
            self.invalidate();
            return Ok(());
        }
        let lines = &lines[..lines.len().min(rows)];
        let fresh = self.screen != Some(screen);
        let addressed = self.changes(lines, rows, screen.columns, cursor, fresh);
        let reusable = addressed.is_some();
        let (bytes, needs_separator) = addressed.map_or_else(
            || self.sequential(lines, rows, screen.columns, cursor),
            |bytes| (bytes, false),
        );
        let result = output.write_all(&bytes).and_then(|()| output.flush());
        if result.is_ok() {
            self.needs_separator = needs_separator;
        }
        if result.is_ok() && reusable {
            self.screen = Some(screen);
            lines.clone_into(&mut self.previous);
        } else {
            self.invalidate();
        }
        result
    }

    fn changes(
        &mut self,
        lines: &[Line],
        rows: usize,
        columns: usize,
        cursor: Cursor,
        fresh: bool,
    ) -> Option<Vec<u8>> {
        let caps = self.caps;
        let mut out = Vec::new();
        let mut cleared = false;
        if fresh {
            self.last_row_width = 0;
            out.extend(caps.reset());
            if !caps.clear_screen().is_empty() {
                out.extend(caps.clear_screen());
                cleared = true;
            } else if !caps.clear_eos().is_empty() {
                out.extend(caps.address(0, 0)?);
                out.extend(caps.clear_eos());
                cleared = true;
            }
        }

        // Without `ed`, blank only previously painted rows. The height can
        // come from LINES and need not correspond to a physical terminal.
        let stale = self.previous.len().min(rows).saturating_sub(lines.len());
        let blanks = if !cleared && caps.clear_eos().is_empty() {
            stale
        } else {
            0
        };
        let blank = Line::default();
        for (row, line) in lines
            .iter()
            .chain(std::iter::repeat_n(&blank, blanks))
            .enumerate()
        {
            if (cleared && line.text.is_empty()) || (!fresh && self.previous.get(row) == Some(line))
            {
                continue;
            }
            out.extend(caps.address(row, 0)?);
            // Erase before writing: at the right margin `el` could otherwise
            // erase the last cell we just painted.
            if !cleared {
                out.extend(caps.clear_eol());
            }
            let width = self.line(&mut out, line, columns);
            if !cleared && caps.clear_eol().is_empty() {
                out.extend(std::iter::repeat_n(b' ', columns - width));
            }
            if row + 1 == rows {
                self.last_row_width = width;
            }
        }
        if !cleared && stale > 0 && !caps.clear_eos().is_empty() {
            out.extend(caps.address(lines.len(), 0)?);
            out.extend(caps.clear_eos());
        }
        let (row, column) = match cursor {
            Cursor::Monitor if lines.len() < rows => (lines.len(), 0),
            Cursor::Monitor => (rows - 1, self.last_row_width),
            Cursor::Hidden { row, column }
            | Cursor::Normal { row, column }
            | Cursor::Visible { row, column } => (row, column),
        };
        if matches!(cursor, Cursor::Hidden { .. })
            && column == columns
            && let Some(line) = lines.get(row)
        {
            // Addressing the last column loses the terminal's pending wrap.
            out.extend(caps.address(row, 0)?);
            self.line(&mut out, line, columns);
        } else {
            out.extend(caps.address(row.min(rows - 1), column.min(columns - 1))?);
        }
        out.extend(self.visibility(cursor));
        Some(out)
    }

    /// `frame_make` disables the pseudo-screen when it cannot address rows.
    fn sequential(
        &self,
        lines: &[Line],
        rows: usize,
        columns: usize,
        cursor: Cursor,
    ) -> (Vec<u8>, bool) {
        let mut out = self.caps.reset().to_vec();
        if !self.caps.clear_screen().is_empty() {
            out.extend(self.caps.clear_screen());
        } else if !self.caps.home().is_empty() {
            out.extend(self.caps.home());
        } else if self.needs_separator {
            out.push(b'\n');
        }
        let mut ends_in_text = false;
        for (index, line) in lines.iter().enumerate() {
            if index != 0 {
                out.push(b'\n');
            }
            out.extend(self.caps.clear_eol());
            ends_in_text = self.line(&mut out, line, columns) > 0;
        }
        if cursor == Cursor::Monitor && lines.len() < rows {
            out.push(b'\n');
            out.extend(self.caps.clear_eos());
            ends_in_text = false;
        }
        out.extend(self.visibility(cursor));
        (out, ends_in_text)
    }

    fn visibility(&self, cursor: Cursor) -> &[u8] {
        match cursor {
            Cursor::Monitor | Cursor::Hidden { .. } => self.caps.hide_cursor(),
            Cursor::Normal { .. } => self.caps.normal_cursor(),
            Cursor::Visible { .. } if self.caps.visible_cursor().is_empty() => {
                self.caps.normal_cursor()
            }
            Cursor::Visible { .. } => self.caps.visible_cursor(),
        }
    }

    fn line(&self, out: &mut Vec<u8>, line: &Line, columns: usize) -> usize {
        let mut start = 0;
        let mut cells = 0;
        for &(style, end) in &line.spans {
            let before = out.len();
            if !self.caps.reset().is_empty() {
                self.attributes(out, style, line.group);
            }
            let styled = out.len() != before;
            let (width, fits) = literal(out, &line.text[start..end], columns - cells);
            if styled {
                out.extend(self.caps.reset());
            }
            cells += width;
            if !fits || cells == columns {
                break;
            }
            start = end;
        }
        cells
    }

    fn attributes(&self, out: &mut Vec<u8>, style: Style, group: Option<usize>) {
        let palette = &self.palettes[group.unwrap_or(self.current)];
        match style {
            Style::Normal => (),
            Style::Task => out.extend(&palette.task),
            Style::Bold => out.extend(&palette.bold),
            Style::Summary => out.extend(&palette.summary),
            Style::Message => {
                out.extend(&palette.messages);
                out.extend(self.caps.reverse());
            }
            Style::Prompt => {
                out.extend(&palette.messages);
                out.extend(&palette.bold);
            }
            Style::Header | Style::BoldHeader => {
                if style == Style::BoldHeader {
                    out.extend(&palette.bold);
                }
                out.extend(&palette.heading);
                out.extend(self.caps.reverse());
            }
            Style::Highlight => out.extend(&palette.highlight),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use pretty_assertions::assert_eq;

    use super::{Cursor, Line, Renderer, Style};
    use crate::{
        system::testing::FakeSystem,
        top::{
            config::Config,
            options::{Options, WindowFlags},
            summary::Screen,
            terminfo::{self, Capabilities},
        },
    };

    #[test]
    fn locate_matches_cross_styles_and_preserve_group_colours() {
        let mut line = Line::new(Style::Task, "ab");
        line.push(Style::Highlight, "cdc");
        line.push(Style::Task, "dcd");
        line.set_group(1);
        line.highlight_matches(
            &[String::new(), "bcd".into(), String::new(), String::new()],
            0,
        );
        let mut expected = Line::new(Style::Task, "a");
        expected.push(Style::Header, "bcd");
        expected.push(Style::Highlight, "c");
        expected.push(Style::Task, "dcd");
        expected.set_group(1);
        assert_eq!(line, expected);
    }

    const SCREEN: Screen = Screen {
        columns: 6,
        rows: 3,
    };

    /// A compiled entry whose commands are legible in the expected output.
    fn terminal(strings: &[(usize, &[u8])]) -> Capabilities {
        let mut table = Vec::new();
        let mut offsets = [-1_i16; 360];
        for &(index, string) in strings {
            offsets[index] = i16::try_from(table.len()).expect("small test entry");
            table.extend(string);
            table.push(0);
        }
        let length = u16::try_from(table.len()).expect("small test entry");
        let mut entry: Vec<_> = [0o432, 2, 0, 14, 360, length]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        entry.extend(b"t\0");
        entry.extend([0; 26]);
        entry.extend(8_i16.to_le_bytes());
        entry.extend(offsets.into_iter().flat_map(i16::to_le_bytes));
        entry.extend(table);
        let system = FakeSystem {
            variables: [("TERM", "test")].into_iter().collect(),
            ..FakeSystem::default()
        };
        terminfo::load(&system, &|_, _| Some(entry.clone())).expect("test entry")
    }

    fn addressed() -> Capabilities {
        terminal(&[
            (5, b"clear"),
            (6, b"el"),
            (7, b"ed"),
            (10, b"<%p1%d,%p2%d>"),
            (13, b"hide"),
            (16, b"normal"),
            (20, b"visible"),
            (27, b"bold"),
            (34, b"reverse"),
            (39, b"off"),
            (359, b"fg%p1%d"),
        ])
    }

    #[test]
    fn the_current_window_selects_each_colour_independently() {
        let caps = addressed();
        let mut config = Config {
            current: 2,
            ..Config::default()
        };
        config.windows[2].colours = [6, 3, -1, 4, 5];
        let options = Options::from(config);
        let renderer = Renderer::new(&caps, &options);
        let codes = [
            Style::Summary,
            Style::Message,
            Style::Prompt,
            Style::Header,
            Style::BoldHeader,
            Style::Task,
            Style::Highlight,
        ]
        .map(|style| {
            let mut bytes = Vec::new();
            renderer.attributes(&mut bytes, style, None);
            String::from_utf8(bytes).expect("test attribute")
        });
        assert_eq!(
            codes,
            [
                "fg6",
                "fg3reverse",
                "fg3bold",
                "reverse",
                "boldreverse",
                "fg4",
                "fg5bold"
            ]
        );
    }

    #[test]
    fn capsmk_replaces_bold_with_normal_after_the_foreground() {
        let caps = addressed();
        let mut options = Options::default();
        options.window.flags.insert(WindowFlags::VIEW_NOBOLD);
        let mut renderer = Renderer::new(&caps, &options);
        let mut output = Vec::new();
        renderer.attributes(&mut output, Style::Prompt, None);
        renderer.attributes(&mut output, Style::Highlight, None);
        assert_eq!(output, b"fg1offfg1off");
        output.clear();
        options.window.flags.remove(WindowFlags::SHOW_HIBOLD);
        renderer.set_palette(&options);
        renderer.attributes(&mut output, Style::Highlight, None);
        assert_eq!(output, b"fg1reverse");
    }

    #[test]
    fn changing_the_palette_repaints_an_unchanged_preview() -> io::Result<()> {
        let caps = addressed();
        let mut options = Options::from(Config::default());
        let mut renderer = Renderer::new(&caps, &options);
        let lines = [Line::new(Style::Highlight, "pts/2")];
        let mut output = Vec::new();
        renderer.render(&mut output, SCREEN, &lines, Cursor::Monitor)?;
        assert_eq!(output, b"offclear<0,0>fg1boldpts/2off<1,0>hide");
        output.clear();
        options.saved.as_mut().expect("saved window").windows[0].colours[4] = 5;
        renderer.set_palette(&options);
        renderer.render(&mut output, SCREEN, &lines, Cursor::Monitor)?;
        assert_eq!(output, b"offclear<0,0>fg5boldpts/2off<1,0>hide");
        output.clear();
        renderer.set_palette(&options);
        renderer.render(&mut output, SCREEN, &lines, Cursor::Monitor)?;
        assert_eq!(output, b"<1,0>hide");
        Ok(())
    }

    #[test]
    fn alternate_rows_use_their_own_colours_and_highlight_flags() -> io::Result<()> {
        let caps = addressed();
        let mut config = Config {
            alternate: true,
            current: 2,
            ..Config::default()
        };
        config.windows[1].colours = [6, 3, 7, 4, 2];
        config.windows[1]
            .window
            .flags
            .remove(WindowFlags::SHOW_HIBOLD);
        let mut options = Options::from(config);
        options.window.flags.remove(WindowFlags::SHOW_COLORS);
        let mut renderer = Renderer::new(&caps, &options);
        let mut lines = [
            Line::new(Style::Summary, "Tasks:"),
            Line::new(Style::Header, "2 PID"),
            Line::new(Style::Task, "  "),
        ];
        lines[1].set_group(1);
        lines[2].push(Style::Highlight, "123");
        lines[2].set_group(1);
        let mut output = Vec::new();
        renderer.render(&mut output, SCREEN, &lines, Cursor::Monitor)?;
        assert_eq!(
            output,
            b"offclear<0,0>Tasks:<1,0>fg7reverse2 PIDoff<2,0>fg4  offfg2reverse123off<2,5>hide"
        );

        output.clear();
        lines[2].set_group(2);
        renderer.render(&mut output, SCREEN, &lines, Cursor::Monitor)?;
        assert_eq!(output, b"<2,0>el  bold123off<2,5>hide");
        Ok(())
    }

    #[test]
    fn selection_and_other_groups_palette_edits_repaint_identical_lines() -> io::Result<()> {
        let caps = addressed();
        let mut config = Config {
            alternate: true,
            ..Config::default()
        };
        let mut renderer = Renderer::new(&caps, &Options::from(config.clone()));
        let mut lines = [
            Line::new(Style::Message, "!"),
            Line::new(Style::Header, "4"),
        ];
        lines[1].set_group(3);
        let mut output = Vec::new();
        renderer.render(&mut output, SCREEN, &lines, Cursor::Monitor)?;
        assert_eq!(
            output,
            b"offclear<0,0>fg1reverse!off<1,0>fg2reverse4off<2,0>hide"
        );

        output.clear();
        config.current = 1;
        renderer.set_palette(&Options::from(config.clone()));
        renderer.render(&mut output, SCREEN, &lines, Cursor::Monitor)?;
        assert_eq!(
            output,
            b"offclear<0,0>fg6reverse!off<1,0>fg2reverse4off<2,0>hide"
        );

        output.clear();
        config.windows[3].colours[2] = 4;
        renderer.set_palette(&Options::from(config));
        renderer.render(&mut output, SCREEN, &lines, Cursor::Monitor)?;
        assert_eq!(
            output,
            b"offclear<0,0>fg6reverse!off<1,0>fg4reverse4off<2,0>hide"
        );
        Ok(())
    }

    #[test]
    fn styles_change_even_when_the_bytes_do_not() -> io::Result<()> {
        let caps = addressed();
        let mut renderer = Renderer::new(&caps, &Options::default());
        let mut output = Vec::new();
        let mut summary = Line::new(Style::Summary, "T:");
        summary.push(Style::Bold, " 3");
        let mut lines = [summary, Line::default(), Line::new(Style::Header, "PID   ")];
        renderer.render(&mut output, SCREEN, &lines, Cursor::Monitor)?;
        assert_eq!(
            output,
            b"offclear<0,0>fg1T:offbold 3off<2,0>fg3reversePID   off<2,5>hide"
        );
        output.clear();
        lines[2] = Line::new(Style::Highlight, "PID   ");
        renderer.render(&mut output, SCREEN, &lines, Cursor::Monitor)?;
        assert_eq!(output, b"<2,0>elfg1boldPID   off<2,5>hide");
        output.clear();
        renderer.render(&mut output, SCREEN, &lines[..1], Cursor::Monitor)?;
        assert_eq!(output, b"<1,0>ed<1,0>hide");
        Ok(())
    }

    #[test]
    fn the_monitor_cursor_follows_the_cached_final_row() -> io::Result<()> {
        let caps = addressed();
        let mut renderer = Renderer::new(&caps, &Options::default());
        let mut output = Vec::new();
        let mut lines = [
            Line::default(),
            Line::default(),
            Line::new(Style::Task, "A日"),
        ];
        renderer.render(&mut output, SCREEN, &lines, Cursor::Monitor)?;
        assert_eq!(output, "offclear<2,0>A日<2,3>hide".as_bytes());
        output.clear();
        renderer.render(&mut output, SCREEN, &lines, Cursor::Monitor)?;
        assert_eq!(output, b"<2,3>hide");

        lines[2].push(Style::Bold, "本語");
        output.clear();
        renderer.render(&mut output, SCREEN, &lines, Cursor::Monitor)?;
        assert_eq!(output, "<2,0>elA日bold本off<2,5>hide".as_bytes());
        output.clear();
        renderer.render(&mut output, SCREEN, &lines, Cursor::Monitor)?;
        assert_eq!(output, b"<2,5>hide");

        renderer.invalidate();
        lines[2] = Line::default();
        output.clear();
        renderer.render(&mut output, SCREEN, &lines, Cursor::Monitor)?;
        assert_eq!(output, b"offclear<2,0>hide");
        Ok(())
    }

    #[test]
    fn the_prompt_and_help_move_the_cursor_even_on_cached_lines() -> io::Result<()> {
        let caps = addressed();
        let mut renderer = Renderer::new(&caps, &Options::default());
        let mut output = Vec::new();
        let mut prompt = Line::new(Style::Prompt, "d: ");
        prompt.push(Style::Normal, "1.2");
        let lines = [prompt, Line::new(Style::Message, " wait ")];
        let cursor = Cursor::Normal { row: 0, column: 4 };
        renderer.render(&mut output, SCREEN, &lines, cursor)?;
        assert_eq!(
            output,
            b"offclear<0,0>fg1boldd: off1.2<1,0>fg1reverse wait off<0,4>normal"
        );
        output.clear();
        renderer.render(
            &mut output,
            SCREEN,
            &lines,
            Cursor::Visible { row: 5, column: 9 },
        )?;
        renderer.render(
            &mut output,
            SCREEN,
            &lines,
            Cursor::Hidden { row: 1, column: 0 },
        )?;
        assert_eq!(output, b"<2,5>visible<1,0>hide");
        Ok(())
    }

    #[test]
    fn dumb_repeats_whole_frames_and_clips_bytes_and_cells() -> io::Result<()> {
        let caps = terminal(&[]);
        let mut renderer = Renderer::new(&caps, &Options::default());
        let mut output = Vec::new();
        let mut wide = Line::new(Style::Normal, "A");
        wide.push(Style::Bold, "日本語");
        wide.push(Style::Normal, "!");
        let lines = [
            wide,
            Line::new(Style::Normal, b"~6\xff\x1b[H"),
            Line::default(),
            Line::new(Style::Normal, "extra"),
        ];
        for _ in 0..2 {
            renderer.render(&mut output, SCREEN, &lines, Cursor::Monitor)?;
        }
        assert_eq!(output, b"A\xe6\x97\xa5\xe6\x9c\xac\n~6\xff?[H\n".repeat(2));
        Ok(())
    }

    #[test]
    fn dumb_separates_frames_only_after_a_row_of_text() -> io::Result<()> {
        let caps = terminal(&[]);
        let mut renderer = Renderer::new(&caps, &Options::default());
        let mut output = Vec::new();
        let lines = [
            Line::new(Style::Normal, "top"),
            Line::default(),
            Line::new(Style::Task, "task"),
        ];
        for frame in [&lines[..], &lines[..], &lines[..1], &lines[..]] {
            renderer.render(&mut output, SCREEN, frame, Cursor::Monitor)?;
        }
        assert_eq!(output, b"top\n\ntask\ntop\n\ntask\ntop\ntop\n\ntask");
        Ok(())
    }

    #[test]
    fn without_erase_do_not_pad_a_whole_terminal_of_unknown_height() -> io::Result<()> {
        let caps = terminal(&[(10, b"<%p1%d,%p2%d>")]);
        let mut renderer = Renderer::new(&caps, &Options::default());
        let mut output = Vec::new();
        let lines = [
            Line::new(Style::Normal, "first"),
            Line::new(Style::Normal, "second"),
        ];
        let screen = Screen {
            columns: 6,
            rows: 10,
        };
        renderer.render(&mut output, screen, &lines, Cursor::Monitor)?;
        assert_eq!(output, b"<0,0>first <1,0>second<2,0>");
        output.clear();
        renderer.invalidate();
        renderer.render(&mut output, screen, &lines[..1], Cursor::Monitor)?;
        assert_eq!(output, b"<0,0>first <1,0>      <1,0>");
        Ok(())
    }

    #[test]
    fn missing_erase_capabilities_use_spaces_for_stale_cells() -> io::Result<()> {
        let caps = terminal(&[(5, b"clear"), (10, b"<%p1%d,%p2%d>")]);
        let mut renderer = Renderer::new(&caps, &Options::default());
        let mut output = Vec::new();
        let lines = [
            Line::new(Style::Normal, "abcdef"),
            Line::new(Style::Normal, "def"),
        ];
        renderer.render(&mut output, SCREEN, &lines, Cursor::Monitor)?;
        output.clear();
        renderer.render(
            &mut output,
            SCREEN,
            &[Line::new(Style::Normal, "日")],
            Cursor::Monitor,
        )?;
        assert_eq!(output, "<0,0>日    <1,0>      <1,0>".as_bytes());
        Ok(())
    }

    #[test]
    fn a_restricted_terminal_can_clear_but_not_address_rows() -> io::Result<()> {
        let caps = terminal(&[(5, b"clear"), (16, b"normal"), (27, b"bold"), (39, b"off")]);
        let mut renderer = Renderer::new(&caps, &Options::default());
        let mut output = Vec::new();
        let lines = [Line::new(Style::Prompt, "delay")];
        renderer.render(
            &mut output,
            SCREEN,
            &lines,
            Cursor::Visible { row: 0, column: 5 },
        )?;
        assert_eq!(output, b"offclearbolddelayoffnormal");
        Ok(())
    }

    #[test]
    fn c1_controls_are_not_commands_or_parts_of_wide_characters() -> io::Result<()> {
        let caps = terminal(&[]);
        let mut renderer = Renderer::new(&caps, &Options::default());
        let mut output = Vec::new();
        let lines = [Line::new(Style::Normal, b"\x9b\xc2\x9b\xff\xe5\x9b\x9b12")];
        renderer.render(&mut output, SCREEN, &lines, Cursor::Monitor)?;
        assert_eq!(output, b"??\xff\xe5\x9b\x9b1\n");
        Ok(())
    }

    #[test]
    fn resize_invalidation_and_failed_writes_force_a_full_repaint() -> io::Result<()> {
        let caps = addressed();
        let mut renderer = Renderer::new(&caps, &Options::default());
        let mut output = Vec::new();
        let lines = [Line::new(Style::Normal, "abcdef")];
        renderer.render(&mut output, SCREEN, &lines, Cursor::Monitor)?;
        let small = Screen {
            columns: 3,
            rows: 2,
        };
        let mut repaint = |renderer: &mut Renderer<'_>| -> io::Result<()> {
            output.clear();
            renderer.render(&mut output, small, &lines, Cursor::Monitor)?;
            assert_eq!(output, b"offclear<0,0>abc<1,0>hide");
            Ok(())
        };
        repaint(&mut renderer)?;
        renderer.invalidate();
        repaint(&mut renderer)?;
        let mut full = &mut [][..];
        assert!(
            renderer
                .render(&mut full, SCREEN, &lines, Cursor::Monitor)
                .is_err()
        );
        repaint(&mut renderer)
    }
}
