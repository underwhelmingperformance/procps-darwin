// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
// SPDX-FileCopyrightText: 2011-2025 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.8 src/top/top.c (`fields_utility` and
// `display_fields`) and src/top/top_nls.c (`FIELD_header_fmt`).

use crate::top::{
    fields::Field,
    options::{Window, WindowFlags},
    screen::{Cursor, Line, Style},
    summary::Screen,
};

/// `fields_utility`'s `unSCRL` clears the saved sort-column highlight.
const SHOW_HICOLS: WindowFlags = WindowFlags::from_bits_retain(0x0000_0200);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum EditKey {
    Up,
    Down,
    Left,
    Right,
    First,
    Last,
    Toggle,
    Sort,
}

/// A move swaps the focused field immediately, not when the user commits it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct FieldEditor {
    focus: usize,
    moving: bool,
}

impl FieldEditor {
    pub(super) fn new(window: &Window) -> Self {
        let focus = window
            .fields
            .iter()
            .position(|&(field, _)| field == window.sort)
            .unwrap_or(0);
        Self {
            focus,
            moving: false,
        }
    }

    /// Whether `fields_utility` changed the window, not just the focus.
    pub(super) fn apply(&mut self, key: EditKey, window: &mut Window) -> bool {
        let previous = self.focus;
        match key {
            EditKey::Up if self.focus > 0 => self.focus -= 1,
            EditKey::Down if self.focus + 1 < window.fields.len() => self.focus += 1,
            EditKey::Left => self.moving = false,
            EditKey::Right => self.moving = true,
            EditKey::First if !self.moving => self.focus = 0,
            EditKey::Last if !self.moving => self.focus = window.fields.len().saturating_sub(1),
            EditKey::Toggle if !self.moving => {
                window.fields[self.focus].1 ^= true;
                window.flags.remove(SHOW_HICOLS);
                return true;
            }
            EditKey::Sort if !self.moving => {
                let field = window.fields[self.focus].0;
                let clear = SHOW_HICOLS | WindowFlags::SHOW_FOREST;
                let changed = window.sort != field || window.flags.intersects(clear);
                window.sort = field;
                window.flags.remove(clear);
                return changed;
            }
            _ => (),
        }
        if self.moving && self.focus != previous {
            window.fields.swap(previous, self.focus);
            window.flags.remove(SHOW_HICOLS);
            return true;
        }
        false
    }

    /// `display_fields` fills the available rows before starting a new column.
    pub(super) fn render(
        &self,
        window: &Window,
        group: &[u8],
        screen: Screen,
    ) -> (Vec<Line>, Cursor) {
        let mut lines = header(window, group);
        let reserved = lines.len();
        let height = usize::try_from(screen.rows).unwrap_or(0);
        let rows = height.saturating_sub(reserved).min(window.fields.len());
        let columns = window.fields.len().div_ceil(rows.max(1)).max(1);
        // xPRFX includes the inter-column space only for multiple columns.
        let prefix = 10 + usize::from(columns > 1);
        let width = screen.columns / columns;
        let row = if rows == 0 || width < prefix {
            // `mkERR` writes the whole message, even when it wraps or scrolls.
            let message = b"even using field names only, window is now too small";
            for part in message.chunks(screen.columns.max(1)) {
                lines.push(Line::new(Style::Normal, part));
            }
            lines.drain(..lines.len().saturating_sub(height));
            lines.len().saturating_sub(1)
        } else {
            let suffix = (width - prefix).min(22);
            lines.resize_with(reserved + rows, Line::default);
            for (i, &(field, shown)) in window.fields.iter().enumerate() {
                let line = &mut lines[reserved + i % rows];
                self.append(line, i, field, shown, suffix);
            }
            reserved + (window.fields.len() - 1) % rows
        };
        // The hidden cursor follows the last field, not the focused one.
        let column = lines.get(row).map_or(0, |line| line.as_bytes().len());
        (lines, Cursor::Hidden { row, column })
    }

    fn append(&self, line: &mut Line, index: usize, field: Field, shown: bool, suffix: usize) {
        let focused = index == self.focus;
        let plain = if shown { Style::Bold } else { Style::Normal };
        let selected = if shown {
            Style::BoldHeader
        } else {
            Style::Header
        };
        let surround = if focused && self.moving {
            selected
        } else {
            plain
        };
        line.push(Style::Normal, if shown { "*" } else { " " });
        line.push(surround, " ");
        line.push(
            if focused { selected } else { plain },
            format!("{:<8.8}", field.spec().name),
        );
        let text = format!("= {}", field.description());
        line.push(surround, format!(" {text:<suffix$.suffix$}"));
    }
}

fn header(window: &Window, group: &[u8]) -> Vec<Line> {
    let sort = if window.flags.contains(WindowFlags::SHOW_FOREST) {
        "forest view"
    } else {
        window.sort.spec().name
    };
    let mut title = Line::new(Style::Bold, "Fields Management");
    title.push(Style::Normal, " for window ");
    title.push(Style::Header, group);
    title.push(Style::Normal, ", whose current sort field is ");
    title.push(Style::Bold, sort);
    vec![
        title,
        Line::new(
            Style::Normal,
            "   Navigate with Up/Dn, Right selects for move then <Enter> or Left commits,",
        ),
        Line::new(
            Style::Normal,
            "   'd' or <Space> toggles display, 's' sets sort.  Use 'q' or <Esc> to end!",
        ),
        Line::default(),
    ]
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{EditKey::*, FieldEditor};
    use crate::top::{
        fields::Field,
        options::{Window, WindowFlags},
        screen::{Cursor, Line, Style},
        summary::Screen,
    };

    const WIDE: Screen = Screen {
        columns: 100,
        rows: 92,
    };

    #[test]
    fn fields_utility_starts_on_a_hidden_sort_field_and_moves_it_with_its_visibility() {
        let mut window = Window {
            sort: Field::Ppid,
            flags: WindowFlags::DEFAULT | WindowFlags::from_bits_retain(0x200),
            ..Window::default()
        };
        let mut expected = window.clone();
        let mut editor = FieldEditor::new(&window);
        assert_eq!(
            [
                Right, Toggle, Sort, First, Last, Up, Up, Down, Down, Left, Toggle
            ]
            .map(|key| editor.apply(key, &mut window)),
            [
                false, false, false, false, false, true, false, true, true, false, true
            ]
        );
        expected.flags = WindowFlags::DEFAULT;
        expected.fields.swap(1, 2);
        expected.fields[2].1 = true;
        assert_eq!(window, expected);
    }

    #[test]
    fn fields_utility_sorts_without_showing_the_field_or_changing_direction() {
        let mut window = Window {
            flags: WindowFlags::DEFAULT - WindowFlags::QSRT_NORMAL,
            ..Window::default()
        };
        let mut expected = window.clone();
        let mut editor = FieldEditor::new(&window);
        assert_eq!(
            [First, Up, Last, Down, Sort, Sort].map(|key| editor.apply(key, &mut window)),
            [false, false, false, false, true, false]
        );
        expected.sort = Field::MaxFootprint;
        expected.flags.remove(WindowFlags::SHOW_FOREST);
        assert_eq!(window, expected);
    }

    #[test]
    fn fields_utility_sort_on_the_same_field_exits_forest_view_and_clears_column_highlight() {
        let mut window = Window::default();
        window.flags.insert(WindowFlags::from_bits_retain(0x200));
        let mut editor = FieldEditor::new(&window);
        assert!(editor.apply(Sort, &mut window));
        assert_eq!(
            window.flags,
            WindowFlags::DEFAULT - WindowFlags::SHOW_FOREST
        );
    }

    #[test]
    fn display_fields_header_and_focus_follow_the_window() {
        let mut window = Window::default();
        let mut editor = FieldEditor::new(&window);
        let (lines, cursor) = editor.render(&window, b"2:~6a", WIDE);
        let mut title = Line::new(Style::Bold, "Fields Management");
        title.push(Style::Normal, " for window ");
        title.push(Style::Header, "2:~6a");
        title.push(Style::Normal, ", whose current sort field is ");
        title.push(Style::Bold, "forest view");
        assert_eq!(
            &lines[..4],
            &[
                title,
                Line::new(
                    Style::Normal,
                    "   Navigate with Up/Dn, Right selects for move then <Enter> or Left commits,"
                ),
                Line::new(
                    Style::Normal,
                    "   'd' or <Space> toggles display, 's' sets sort.  Use 'q' or <Esc> to end!"
                ),
                Line::default(),
            ]
        );
        assert_eq!(
            cursor,
            Cursor::Hidden {
                row: 91,
                column: 33
            }
        );
        let mut focus = Line::new(Style::Normal, "*");
        focus.push(Style::Bold, " ");
        focus.push(Style::BoldHeader, "%CPU    ");
        focus.push(Style::Bold, " = CPU Usage           ");
        assert_eq!(lines[13], focus);

        editor.apply(Down, &mut window);
        editor.apply(Sort, &mut window);
        editor.apply(Toggle, &mut window);
        editor.apply(Right, &mut window);
        let (lines, _) = editor.render(&window, b"1:Def", WIDE);
        assert_eq!(
            lines[0].as_bytes(),
            b"Fields Management for window 1:Def, whose current sort field is %MEM"
        );
        let mut moving = Line::new(Style::Normal, " ");
        moving.push(Style::Header, " ");
        moving.push(Style::Header, "%MEM    ");
        moving.push(Style::Header, " = Memory Usage (RES)  ");
        assert_eq!(lines[14], moving);
    }

    #[rstest]
    #[case::names_only(55, "  TGID     ")]
    #[case::equals_only(60, "  TGID     =")]
    #[case::partial(80, "  TGID     = Thr")]
    #[case::full(200, "  TGID     = Thread Group Id     ")]
    fn display_fields_fills_columns_downwards_and_sacrifices_the_description(
        #[case] columns: usize,
        #[case] tgid: &str,
    ) {
        let window = Window::default();
        let (lines, cursor) =
            FieldEditor::new(&window).render(&window, b"1:Def", Screen { columns, rows: 24 });
        assert_eq!(lines.len(), 24);
        assert_eq!(&lines[6].as_bytes()[..tgid.len()], tgid.as_bytes());
        assert_eq!(lines[11].as_bytes().len(), tgid.len() * 5);
        assert_eq!(lines[12].as_bytes().len(), tgid.len() * 4);
        assert_eq!(
            cursor,
            Cursor::Hidden {
                row: 11,
                column: tgid.len() * 5
            }
        );
    }

    #[test]
    fn display_fields_reports_when_even_names_do_not_fit_and_recovers_after_resize() {
        let window = Window::default();
        let editor = FieldEditor::new(&window);
        let (lines, cursor) = editor.render(
            &window,
            b"1:Def",
            Screen {
                columns: 54,
                rows: 24,
            },
        );
        assert_eq!(
            &lines[4..],
            &[Line::new(
                Style::Normal,
                "even using field names only, window is now too small"
            )]
        );
        assert_eq!(cursor, Cursor::Hidden { row: 4, column: 52 });
        let (lines, _) = editor.render(&window, b"1:Def", WIDE);
        let names: Vec<_> = lines[4..]
            .iter()
            .map(|line| &line.as_bytes()[2..10])
            .collect();
        let expected: Vec<_> = window
            .fields
            .iter()
            .map(|(field, _)| format!("{:<8}", field.spec().name).into_bytes())
            .collect();
        assert_eq!(names, expected);
    }
}
