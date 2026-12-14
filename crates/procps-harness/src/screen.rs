// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Checkpoints of the independent terminal emulator. Keep the text separate
//! from the style ranges so that replacing a pid cannot move a style boundary.

use std::fmt::Write;

use vt100::{Cell, Color, Screen};

use crate::mask::{Mask, TopSummary, masked_row};

/// A space and an untouched cell look alike. Their attributes need not.
fn style(cell: &Cell) -> String {
    let mut style = String::new();
    for (set, name) in [
        (cell.bold(), "bold"),
        (cell.dim(), "dim"),
        (cell.italic(), "italic"),
        (cell.underline(), "underline"),
        (cell.inverse(), "inverse"),
    ] {
        if set {
            style.push(',');
            style.push_str(name);
        }
    }
    for (name, colour) in [("fg", cell.fgcolor()), ("bg", cell.bgcolor())] {
        match colour {
            Color::Default => (),
            Color::Idx(index) => write!(style, ",{name}={index}").expect("writing a string"),
            Color::Rgb(r, g, b) => {
                write!(style, ",{name}=#{r:02x}{g:02x}{b:02x}").expect("writing a string");
            }
        }
    }
    style
}

/// With procps-ng 4.0.8's defaults, `-1` combines the per-CPU entries into
/// one `%Cpu(s)` row. Terminal scripts must give `-1` exactly once.
/// Graph blocks encode live measurements in their attributes as well as their
/// text. Keep both brackets, the graph width and the styles outside it.
fn mask_summary(text: &mut String, styles: &mut [String]) {
    if let Some(load) = text.strip_prefix("top - ") {
        *text = format!("top - {}", "*".repeat(load.len()));
        return;
    }
    let Some((label, values)) = text.split_once(':') else {
        return;
    };
    if !matches!(label, "%Cpu(s)" | "GiB Mem " | "GiB Swap") || !values.is_ascii() {
        return;
    }
    let Some((figures, graph)) = values.split_once('[') else {
        return;
    };
    let Some((blocks, tail)) = graph.split_once(']') else {
        return;
    };
    // Do not conceal stray characters in the numeric fields or stale text
    // in a graph whose blocks should consist entirely of styled spaces.
    if !figures
        .bytes()
        .all(|c| c.is_ascii_digit() || b" ./+-".contains(&c))
        || !blocks.bytes().all(|c| c == b' ')
    {
        return;
    }
    let start = label.len() + figures.len() + 2;
    styles[start..start + blocks.len()].fill(String::new());
    let figures: String = figures
        .chars()
        .map(|c| if c == '/' { c } else { '*' })
        .collect();
    *text = format!("{label}:{figures}[{}]{tail}", "*".repeat(blocks.len()));
}

/// Record every cell, including trailing spaces and blank rows. Style
/// ranges are half-open and refer to the original, unmasked screen.
pub(crate) fn record(screen: &Screen, label: &str, mask: &Mask, output: &mut String) {
    let (rows, columns) = screen.size();
    let (y, x) = screen.cursor_position();
    let visibility = if screen.hide_cursor() {
        "hidden"
    } else {
        "visible"
    };
    writeln!(
        output,
        "{label} {columns}x{rows} cursor {y},{x} {visibility}"
    )
    .expect("writing a string");
    let mut ranges = Vec::new();
    let mut scrolled_task = None;
    for row in 0..rows.get() {
        let mut text = String::new();
        let mut styles = Vec::new();
        for column in 0..columns.get() {
            let cell = screen.cell(row, column).expect("within the screen");
            if !cell.has_contents() && !cell.is_wide_continuation() {
                text.push(' ');
            } else {
                text.push_str(cell.contents());
            }
            styles.push(style(cell));
        }
        if label == "columns"
            && text.starts_with("USER ")
            && text.trim_end().ends_with(" S COMMAND")
        {
            // Right scrolls PID off the single sleeping fixture. Only its
            // row uses this header; leave any stale rows untouched.
            scrolled_task = Some(mask.column_ranges(&text));
        } else if let Some(columns) = scrolled_task.take()
            && text.contains(" S ")
        {
            text = masked_row(&text, &columns);
        } else if text.trim_start().starts_with("PID ") {
            ranges = mask.column_ranges(&text);
        } else if !ranges.is_empty() && text.trim_start().starts_with(|c: char| c.is_ascii_digit())
        {
            text = masked_row(&text, &ranges);
        } else if mask.top_summary == TopSummary::Labels {
            mask_summary(&mut text, &mut styles);
        }
        write!(output, "|{text}|").expect("writing a string");
        let mut start = 0;
        for run in styles.chunk_by(String::eq) {
            let end = start + run.len();
            if let Some(attributes) = run[0].strip_prefix(',') {
                write!(output, " {start}..{end}:{attributes}").expect("writing a string");
            }
            start = end;
        }
        output.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::{mask_summary, record};
    use crate::mask::{Mask, TopSummary};

    #[test]
    fn shrinking_then_growing_and_erasing_remove_old_cells_and_styles() {
        let mut parser = vt100::Parser::new(
            3.try_into().expect("nonzero"),
            8.try_into().expect("nonzero"),
            0,
        );
        parser.process(b"\x1b[1;32mold text\r\nold text\r\nold\x1b[H");
        parser.set_size(
            2.try_into().expect("nonzero"),
            4.try_into().expect("nonzero"),
        );
        parser.set_size(
            3.try_into().expect("nonzero"),
            8.try_into().expect("nonzero"),
        );
        parser.process(b"\x1b[m\x1b[2;1H\x1b[J\x1b[4;7;41m \x1b[?25l");
        let mut output = String::new();
        record(parser.screen(), "monitor", &Mask::default(), &mut output);
        assert_eq!(
            output,
            "monitor 8x3 cursor 1,1 hidden\n|old     | 0..4:bold,fg=2\n|        | 0..1:underline,inverse,bg=1\n|        |\n"
        );
    }

    #[test]
    fn masking_live_graphs_does_not_conceal_stale_text() {
        let line = "GiB Mem : 40.0/8.0 [ X ]";
        let mut text = line.to_owned();
        let mut styles = vec![String::from(",inverse"); line.len()];
        mask_summary(&mut text, &mut styles);
        assert_eq!(
            (text, styles),
            (line.to_owned(), vec![String::from(",inverse"); line.len()])
        );
    }

    #[test]
    fn scrolling_past_pid_keeps_the_same_column_masks() {
        let mut parser = vt100::Parser::new(
            3.try_into().expect("nonzero"),
            20.try_into().expect("nonzero"),
            0,
        );
        parser.process(b"USER S COMMAND\r\njane S alpha\r\nleftover");
        let mut output = String::new();
        record(
            parser.screen(),
            "columns",
            &Mask {
                top_summary: TopSummary::Labels,
                top_columns: vec!["USER".to_owned()],
            },
            &mut output,
        );
        assert_eq!(
            output,
            "columns 20x3 cursor 2,8 visible\n|USER S COMMAND      |\n|**** S alpha        |\n|leftover            |\n"
        );
    }

    #[test]
    fn only_the_graph_blocks_lose_their_attributes() {
        let mut parser = vt100::Parser::new(
            4.try_into().expect("nonzero"),
            16.try_into().expect("nonzero"),
            0,
        );
        parser.process(b"%Cpu(s):\x1b[1m2/3\x1b[m[\x1b[7m \x1b[m ]\r\nChange delay\r\n  PID USER S\r\n43210 jane S");
        let mut output = String::new();
        record(
            parser.screen(),
            "prompt",
            &Mask {
                top_summary: TopSummary::Labels,
                top_columns: vec!["USER".to_owned()],
            },
            &mut output,
        );
        assert_eq!(
            output,
            "prompt 16x4 cursor 3,12 visible\n|%Cpu(s):*/*[**] | 8..11:bold\n|Change delay    |\n|  PID USER S    |\n|43210 **** S    |\n"
        );
    }
}
