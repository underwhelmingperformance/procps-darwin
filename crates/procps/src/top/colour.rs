// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
// SPDX-FileCopyrightText: 2011-2025 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.8 src/top/top.c (`wins_colors`,
// `wins_clrhlp` and `show_special`), src/top/top.h (window flags) and
// src/top/top_nls.c (`COLOR_custom_fmt`).

use crate::top::{
    options::WindowFlags,
    screen::{Cursor, Line, Style},
    summary::Screen,
};

/// In the order of `SavedWindow::colours`.
const TARGETS: [char; 5] = ['S', 'M', 'H', 'T', 'X'];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ColourKey {
    Character(char),
    Up,
    Down,
    Enter,
    Escape,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ColourEditor {
    pub(super) flags: WindowFlags,
    pub(super) colours: [i16; 5],
    saved_flags: WindowFlags,
    saved_colours: [i16; 4],
    target: usize,
    last: i16,
}

impl ColourEditor {
    /// `wins_colors` refuses a terminal without colours, but always starts
    /// the preview in colour, even when the monitor was monochrome.
    pub(super) fn new(flags: WindowFlags, colours: [i16; 5], max_colours: u32) -> Option<Self> {
        // Both `setaf` and the saved configuration use indices 0 to 255.
        let last = u8::try_from(max_colours.checked_sub(1)?).unwrap_or(u8::MAX);
        let [summary, messages, heading, task, _] = colours;
        Some(Self {
            flags: flags | WindowFlags::SHOW_COLORS,
            colours,
            saved_flags: flags,
            saved_colours: [summary, messages, heading, task],
            target: 3,
            last: i16::from(last),
        })
    }

    /// Returns true on exit, after restoring the previous settings on
    /// cancellation.
    pub(super) fn apply(&mut self, key: ColourKey) -> bool {
        let colour = &mut self.colours[self.target];
        match key {
            ColourKey::Enter => return true,
            ColourKey::Escape | ColourKey::Character('q') => {
                // `wins_clrhlp` does not save or restore `task_xy`.
                self.flags = self.saved_flags;
                self.colours[..4].copy_from_slice(&self.saved_colours);
                return true;
            }
            ColourKey::Up => {
                *colour = if *colour >= self.last {
                    -1
                } else {
                    *colour + 1
                }
            }
            ColourKey::Down => {
                *colour = if *colour == -1 {
                    self.last
                } else {
                    *colour - 1
                }
            }
            ColourKey::Character('B') => self.flags.toggle(WindowFlags::VIEW_NOBOLD),
            ColourKey::Character('b') => self.flags.toggle(WindowFlags::SHOW_HIBOLD),
            ColourKey::Character('z') => self.flags.toggle(WindowFlags::SHOW_COLORS),
            ColourKey::Character('@') => *colour = -1,
            ColourKey::Character(ch) => {
                if let Some(index) = TARGETS.iter().position(|&target| target == ch) {
                    self.target = index;
                } else if let Some(digit) = ch.to_digit(8) {
                    *colour = i16::try_from(digit).expect("octal digit");
                }
            }
        }
        false
    }

    pub(super) fn render(&self, group: &[u8], screen: Screen) -> (Vec<Line>, Cursor) {
        use Style::{Bold, Header, Message, Normal};

        let mut title = Line::new(Bold, "Help for color mapping");
        title.push(Normal, " - \"Current Window\" = ");
        title.push(Header, [b" ", group, b" "].concat());
        let mut lines = vec![title, Line::default()];
        lines.extend(preview());
        let on = |flag| {
            if self.flags.contains(flag) {
                "On"
            } else {
                "Off"
            }
        };
        lines.extend([
            line(&[
                (Normal, "   available toggles: "),
                (Bold, "B"),
                (Normal, " =disable bold globally ("),
                (Bold, on(WindowFlags::VIEW_NOBOLD)),
                (Normal, "),"),
            ]),
            line(&[
                (Normal, "       "),
                (Bold, "z"),
                (Normal, " =color/mono ("),
                (Bold, on(WindowFlags::SHOW_COLORS)),
                (Normal, "), "),
                (Bold, "b"),
                (Normal, " =tasks bold/reverse ("),
                (Bold, on(WindowFlags::SHOW_HIBOLD)),
                (Normal, ")"),
            ]),
            Line::default(),
            line(&[
                (Normal, "1) Select a "),
                (Bold, "target"),
                (Normal, " as an upper case letter, "),
                (Bold, "current target"),
                (Normal, " is "),
                (Message, &format!(" {} ", TARGETS[self.target])),
                (Normal, ":"),
            ]),
            line(&[
                (Bold, "   S"),
                (Normal, " = Summary Data,"),
                (Bold, "  M"),
                (Normal, " = Messages/Prompts,"),
                (Bold, "  H"),
                (Normal, " = Column Heads"),
            ]),
            line(&[
                (Bold, "   T"),
                (Normal, " = Task Information,"),
                (Bold, "  X"),
                (Normal, " = Task x/y (col/row) Highlights"),
            ]),
            line(&[
                (Normal, "2) Select a "),
                (Bold, "color"),
                (Normal, " as a number ("),
                (Bold, "none"),
                (Normal, " as @) or use the up/down arrow"),
            ]),
            line(&[
                (
                    Normal,
                    &format!(
                        "   keys to raise/lower the {} colors value, ",
                        self.last + 1
                    ),
                ),
                (Bold, "current color"),
                (Normal, " is "),
                (Message, &format!(" {} ", self.colours[self.target])),
                (Normal, ":"),
            ]),
        ]);
        lines.extend(instructions(group, screen.columns));
        // `show_special` writes all 24 rows, scrolling a shorter screen.
        let height = usize::try_from(screen.rows).unwrap_or(0);
        lines.drain(..lines.len().saturating_sub(height));
        let row = lines.len().saturating_sub(1);
        let column = lines.last().map_or(0, |line| line.as_bytes().len());
        (lines, Cursor::Visible { row, column })
    }
}

fn line(parts: &[(Style, &str)]) -> Line {
    let mut line = Line::default();
    for &(style, text) in parts {
        line.push(style, text);
    }
    line
}

fn preview() -> [Line; 8] {
    use Style::{Bold, Header, Highlight, Message, Normal, Prompt, Summary, Task};

    [
        Line::new(
            Normal,
            "   color - 04:25:44 up 8 days, 50 min,  7 users,  load average:",
        ),
        line(&[
            (Summary, "   Tasks:"),
            (Bold, "  64 "),
            (Summary, "total,   2 running,"),
            (Bold, "  62 "),
            (Summary, "sleeping,"),
            (Bold, "   0 "),
            (Summary, "stopped,"),
        ]),
        line(&[
            (Summary, "   %Cpu(s):"),
            (Bold, "  76.5 "),
            (Summary, "user,"),
            (Bold, "  11.2 "),
            (Summary, "system,"),
            (Bold, "   0.0 "),
            (Summary, "nice,"),
            (Bold, "  12.3 "),
            (Summary, "idle"),
        ]),
        line(&[
            (Normal, "   "),
            (Message, " Nasty Message! "),
            (Normal, "  -or-  "),
            (Prompt, "Input Prompt"),
        ]),
        line(&[
            (Normal, "   "),
            (
                Header,
                "  PID TTY     PR  NI %CPU    TIME+   VIRT SWAP S COMMAND    ",
            ),
        ]),
        line(&[
            (Task, "   17284 "),
            (Highlight, "pts/2  "),
            (Task, "  8   0  0.0   0:00.75  1380    0 S /bin/bash   "),
        ]),
        line(&[
            (Normal, "   "),
            (
                Highlight,
                " 8601 pts/1    7 -10  0.4   0:00.03   916    0 R color -b -z",
            ),
        ]),
        line(&[
            (Task, "   11005 "),
            (Highlight, "?      "),
            (Task, "  9   0  0.0   0:02.50  2852 1008 S amor -sessi"),
        ]),
    ]
}

fn instructions(group: &[u8], columns: usize) -> [Line; 6] {
    use Style::{Bold, Normal};

    let mut abort = Line::new(Normal, "   'q' or <Esc> to abort changes to window '");
    abort.push(Bold, group);
    abort.push(Normal, "'");
    [
        line(&[
            (Bold, "   0"),
            (Normal, " = black,"),
            (Bold, "  1"),
            (Normal, " = red,    "),
            (Bold, "  2"),
            (Normal, " = green,"),
            (Bold, "  3"),
            (Normal, " = yellow,"),
        ]),
        line(&[
            (Bold, "   4"),
            (Normal, " = blue, "),
            (Bold, "  5"),
            (Normal, " = magenta,"),
            (Bold, "  6"),
            (Normal, " = cyan, "),
            (Bold, "  7"),
            (Normal, " = white,"),
            (Bold, "  @"),
            (Normal, " = none (-1)"),
        ]),
        Line::default(),
        Line::new(Normal, "3) Then use these keys when finished:"),
        abort,
        Line::clipped(
            Normal,
            b"   'a' or 'w' to commit & change another, <Enter> to commit and end ",
            columns.saturating_sub(1),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{
        ColourEditor,
        ColourKey::{Character, Down, Enter, Escape, Up},
    };
    use crate::top::{
        options::WindowFlags,
        screen::{Cursor, Line, Style},
        summary::Screen,
    };

    const SCREEN: Screen = Screen {
        columns: 80,
        rows: 24,
    };
    const COLOURS: [i16; 5] = [1, 1, 3, -1, 1];

    #[test]
    fn wins_colors_requires_a_palette_and_enables_it_even_from_mono() {
        let mono = WindowFlags::DEFAULT - WindowFlags::SHOW_COLORS;
        assert_eq!(ColourEditor::new(mono, COLOURS, 0), None);
        let mut editor = ColourEditor::new(mono, COLOURS, 8).expect("eight colours");
        assert!(editor.apply(Enter));
        assert_eq!(
            (editor.flags, editor.colours),
            (WindowFlags::DEFAULT, COLOURS)
        );
    }

    #[test]
    fn wins_colors_starts_on_tasks_and_edits_each_target_independently() {
        let mut editor =
            ColourEditor::new(WindowFlags::DEFAULT, COLOURS, 8).expect("eight colours");
        for key in "7S0M@H4X59azBb".chars() {
            assert!(!editor.apply(Character(key)));
        }
        assert!(editor.apply(Enter));
        assert_eq!(editor.colours, [0, -1, 4, 7, 5]);
        assert_eq!(
            editor.flags,
            WindowFlags::DEFAULT
                ^ (WindowFlags::SHOW_COLORS | WindowFlags::VIEW_NOBOLD | WindowFlags::SHOW_HIBOLD)
        );
    }

    #[rstest]
    #[case::quit(Character('q'))]
    #[case::escape(Escape)]
    fn wins_clrhlp_does_not_restore_task_xy(#[case] abort: super::ColourKey) {
        let mono = WindowFlags::DEFAULT - WindowFlags::SHOW_COLORS;
        let mut editor = ColourEditor::new(mono, COLOURS, 8).expect("eight colours");
        for key in "S2M3H4T5X6Bb".chars() {
            assert!(!editor.apply(Character(key)));
        }
        assert!(editor.apply(abort));
        assert_eq!((editor.flags, editor.colours), (mono, [1, 1, 3, -1, 6]));
    }

    #[rstest]
    #[case::basic(8, 7)]
    #[case::extended(256, 255)]
    fn wins_colors_cycles_through_none_in_both_directions(#[case] count: u32, #[case] last: i16) {
        let mut editor =
            ColourEditor::new(WindowFlags::DEFAULT, COLOURS, count).expect("colour terminal");
        assert_eq!(
            [Down, Down, Up, Up, Up, Down].map(|key| {
                assert!(!editor.apply(key));
                editor.colours[3]
            }),
            [last, last - 1, last, -1, 0, -1]
        );
    }

    #[test]
    fn color_custom_fmt_draws_the_preview_and_tracks_the_selected_target() {
        let mut editor =
            ColourEditor::new(WindowFlags::DEFAULT, COLOURS, 256).expect("colour terminal");
        let (lines, cursor) = editor.render(b"1:Def", SCREEN);
        let text: Vec<_> = lines
            .iter()
            .map(|line| std::str::from_utf8(line.as_bytes()).expect("ASCII"))
            .collect();
        assert_eq!(
            text,
            [
                "Help for color mapping - \"Current Window\" =  1:Def ",
                "",
                "   color - 04:25:44 up 8 days, 50 min,  7 users,  load average:",
                "   Tasks:  64 total,   2 running,  62 sleeping,   0 stopped,",
                "   %Cpu(s):  76.5 user,  11.2 system,   0.0 nice,  12.3 idle",
                "    Nasty Message!   -or-  Input Prompt",
                "     PID TTY     PR  NI %CPU    TIME+   VIRT SWAP S COMMAND    ",
                "   17284 pts/2    8   0  0.0   0:00.75  1380    0 S /bin/bash   ",
                "    8601 pts/1    7 -10  0.4   0:00.03   916    0 R color -b -z",
                "   11005 ?        9   0  0.0   0:02.50  2852 1008 S amor -sessi",
                "   available toggles: B =disable bold globally (Off),",
                "       z =color/mono (On), b =tasks bold/reverse (On)",
                "",
                "1) Select a target as an upper case letter, current target is  T :",
                "   S = Summary Data,  M = Messages/Prompts,  H = Column Heads",
                "   T = Task Information,  X = Task x/y (col/row) Highlights",
                "2) Select a color as a number (none as @) or use the up/down arrow",
                "   keys to raise/lower the 256 colors value, current color is  -1 :",
                "   0 = black,  1 = red,      2 = green,  3 = yellow,",
                "   4 = blue,   5 = magenta,  6 = cyan,   7 = white,  @ = none (-1)",
                "",
                "3) Then use these keys when finished:",
                "   'q' or <Esc> to abort changes to window '1:Def'",
                "   'a' or 'w' to commit & change another, <Enter> to commit and end ",
            ]
        );
        assert_eq!(
            cursor,
            Cursor::Visible {
                row: 23,
                column: 68
            }
        );
        let mut task = Line::new(Style::Task, "   17284 ");
        task.push(Style::Highlight, "pts/2  ");
        task.push(
            Style::Task,
            "  8   0  0.0   0:00.75  1380    0 S /bin/bash   ",
        );
        assert_eq!(lines[7], task);
        for key in "BzbX".chars() {
            editor.apply(Character(key));
        }
        let (lines, _) = editor.render(b"2:~6a", SCREEN);
        assert_eq!(
            lines[0].as_bytes(),
            b"Help for color mapping - \"Current Window\" =  2:~6a "
        );
        assert_eq!(
            lines[10].as_bytes(),
            b"   available toggles: B =disable bold globally (On),"
        );
        assert_eq!(
            lines[11].as_bytes(),
            b"       z =color/mono (Off), b =tasks bold/reverse (Off)"
        );
        assert_eq!(
            lines[13].as_bytes(),
            b"1) Select a target as an upper case letter, current target is  X :"
        );
        assert_eq!(
            lines[17].as_bytes(),
            b"   keys to raise/lower the 256 colors value, current color is  1 :"
        );
    }

    #[test]
    fn show_special_scrolls_short_screens_and_leaves_room_for_the_cursor() {
        let editor = ColourEditor::new(WindowFlags::DEFAULT, COLOURS, 8).expect("eight colours");
        let (lines, cursor) = editor.render(
            b"1:Def",
            Screen {
                columns: 48,
                rows: 2,
            },
        );
        let mut abort = Line::new(
            Style::Normal,
            "   'q' or <Esc> to abort changes to window '",
        );
        abort.push(Style::Bold, "1:Def");
        abort.push(Style::Normal, "'");
        assert_eq!(
            lines,
            [
                abort,
                Line::new(
                    Style::Normal,
                    "   'a' or 'w' to commit & change another, <Ente"
                )
            ]
        );
        assert_eq!(cursor, Cursor::Visible { row: 1, column: 47 });
    }
}
