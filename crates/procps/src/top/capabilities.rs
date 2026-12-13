// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated in part from procps-ng v4.0.8 src/top/top.c (`capsmk`,
// `iokey`, `at_eoj`, `sig_paused` and `adj_geometry`) and src/top/top.h.

use std::{borrow::Cow, os::unix::ffi::OsStrExt};

use term::terminfo::{
    TermInfo,
    parm::{self, Param, Variables},
};

use super::STRING_LIMIT;
use crate::{
    c_number::{Base, whole_strtol},
    system::System,
    top::{options::Width, summary::Screen},
};

/// `INT_MAX / ROWMAXSIZ`, the limit on the interactive pseudo-screen.
const MAX_ROWS: i64 = i32::MAX as i64 / (512 + 16 * (32 + 64));

/// A terminal's bindings, in `iokey` order. The caller substitutes the tty's
/// erase character for `Backspace` when the character is enabled.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Key {
    Backspace,
    Insert,
    Delete,
    Left,
    Down,
    Up,
    Right,
    Home,
    PageDown,
    PageUp,
    End,
    BackTab,
}

/// Strip `tputs` padding requests from output capabilities only.
fn unpadded(bytes: &[u8]) -> Vec<u8> {
    let mut result = Vec::new();
    let mut rest = bytes;
    while let Some((&byte, tail)) = rest.split_first() {
        rest = tail;
        if byte == b'$'
            && let Some(delay) = rest.strip_prefix(b"<")
        {
            let count = delay
                .iter()
                .take_while(|&&b| b.is_ascii_digit() || matches!(b, b'.' | b'*' | b'/'))
                .count();
            if count > 0 && delay.get(count) == Some(&b'>') {
                rest = &delay[count + 1..];
                continue;
            }
        }
        result.push(byte);
    }
    result
}

/// `term` 1.2.1 assumes valid parameter indices, unchecked i32 arithmetic
/// and trusted printf widths. Check the numeric programs used for `cup` and
/// `setaf` before calling it. Track an upper bound on the magnitude of *any*
/// stack value, including variables and both branches of a conditional.
fn checked_program(program: &[u8], mut magnitude: i32) -> Option<Cow<'_, [u8]>> {
    let mut checked = Cow::Borrowed(program);
    let mut bytes = program.iter().copied().peekable();
    let mut constant: Option<i32> = None;
    let mut depth = 0_usize;
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            // `term` would skip to the next '>' and lose token boundaries.
            if byte == b'$' {
                return None;
            }
            continue;
        }
        let previous = constant.take();
        let operation = bytes.next()?;
        match operation {
            b'p' if matches!(bytes.next()?, b'1'..=b'9') => (),
            b'g' | b'P' if bytes.next()?.is_ascii_alphabetic() => (),
            b'i' | b'~' => magnitude = magnitude.checked_add(1)?,
            b'+' | b'-' | b'&' | b'|' | b'^' => {
                magnitude = magnitude.checked_mul(2)?.checked_add(1)?;
            }
            b'*' => magnitude = magnitude.checked_mul(previous?.max(1))?,
            b'/' | b'm' if previous? > 0 => (),
            b'{' => {
                let mut n = 0_i32;
                while let Some(digit) = bytes.next_if(u8::is_ascii_digit) {
                    n = n.checked_mul(10)?.checked_add(i32::from(digit - b'0'))?;
                }
                if bytes.next()? != b'}' {
                    return None;
                }
                constant = Some(n);
            }
            b'\'' => {
                let value = bytes.next()?;
                if value == b'%' || bytes.next()? != b'\'' {
                    return None;
                }
                constant = Some(i32::from(value));
            }
            b'?' => depth += 1,
            b't' | b'e' if depth > 0 => (),
            b';' => depth = depth.checked_sub(1)?,
            b'%' | b'c' | b'=' | b'<' | b'>' | b'A' | b'O' | b'!' | b'd' | b'o' | b'x' | b'X' => (),
            b'0'..=b'9' | b'.' | b':' | b'#' | b' ' => {
                // `term` space-pads `%03d`. For non-negative coordinates
                // and colour numbers the equivalent `%.3d` pads with zeroes.
                let start = program.len() - bytes.len() - 1;
                if matches!(
                    program[start..],
                    [b'0', b'1'..=b'9', b'd' | b'o' | b'x' | b'X', ..]
                ) {
                    checked.to_mut()[start] = b'.';
                }
                // At most two digits each of width and precision, even on
                // a skipped branch. `term` allocates before returning.
                let mut digits = usize::from(operation.is_ascii_digit());
                loop {
                    match bytes.next()? {
                        b'0'..=b'9' if digits < 2 => digits += 1,
                        b'.' => digits = 0,
                        b'#' | b' ' | b'-' | b'+' => (),
                        b'd' | b'o' | b'x' | b'X' => break,
                        _ => return None,
                    }
                }
            }
            _ => return None,
        }
        magnitude = magnitude.max(constant.unwrap_or(1));
    }
    (depth == 0).then_some(checked)
}

/// Only pass checked numeric parameters and programs to the expander.
fn expand(program: &[u8], first: usize, second: usize) -> Option<Vec<u8>> {
    let first = i32::try_from(first).ok()?;
    let second = i32::try_from(second).ok()?;
    let program = checked_program(program, first.max(second).max(1))?;
    let args = [Param::Number(first), Param::Number(second)];
    let bytes = parm::expand(&program, &args, &mut Variables::new()).ok()?;
    (!bytes.is_empty() && bytes.len() <= STRING_LIMIT).then_some(bytes)
}

/// Output commands and input bindings of the selected standard entry. A
/// missing capability emits nothing; in particular no addressing is assumed.
pub(crate) struct Capabilities {
    info: TermInfo,
    reset: Vec<u8>,
}

impl Capabilities {
    pub(super) fn new(mut info: TermInfo) -> Self {
        for (&name, string) in &mut info.strings {
            if !name.starts_with('k') && name != "cbt" && string.contains(&b'$') {
                *string = unpadded(string);
            }
        }
        let mut caps = Self {
            info,
            reset: Vec::new(),
        };
        caps.reset = [caps.string("sgr0"), caps.string("op")].concat();
        caps
    }

    fn string(&self, name: &str) -> &[u8] {
        self.info.strings.get(name).map_or(&[], Vec::as_slice)
    }

    fn margins(&self) -> (&[u8], &[u8]) {
        let off = self.string("rmam");
        let on = self.string("smam");
        if self.info.bools.contains_key("xenl") || off.is_empty() || on.is_empty() {
            (&[], &[])
        } else {
            (off, on)
        }
    }

    /// Keypad transmit mode, reversible margin control and the monitoring
    /// cursor. The reference build leaves scrollback enabled.
    pub(crate) fn setup(&self) -> Vec<u8> {
        [self.string("smkx"), self.margins().0, self.hide_cursor()].concat()
    }

    fn restore(&self, rows: usize, exiting: bool) -> Vec<u8> {
        let mut bytes = self.string("rmkx").to_vec();
        bytes.extend(self.address(rows, 0).unwrap_or_default());
        if exiting {
            bytes.push(b'\n');
        }
        bytes.extend(self.normal_cursor());
        if exiting {
            bytes.extend(self.clear_eol());
        }
        bytes.extend(self.margins().1);
        bytes
    }

    pub(crate) fn teardown(&self, rows: usize) -> Vec<u8> {
        self.restore(rows, true)
    }

    pub(crate) fn suspend(&self, rows: usize) -> Vec<u8> {
        self.restore(rows, false)
    }

    /// Zero-based coordinates. `None` calls for sequential output instead.
    pub(crate) fn address(&self, row: usize, column: usize) -> Option<Vec<u8>> {
        expand(self.info.strings.get("cup")?, row, column)
    }

    pub(crate) fn clear_screen(&self) -> &[u8] {
        self.string("clear")
    }

    pub(crate) fn clear_eol(&self) -> &[u8] {
        self.string("el")
    }

    pub(crate) fn clear_eos(&self) -> &[u8] {
        self.string("ed")
    }

    pub(crate) fn home(&self) -> &[u8] {
        self.string("home")
    }

    pub(crate) fn hide_cursor(&self) -> &[u8] {
        self.string("civis")
    }

    pub(crate) fn normal_cursor(&self) -> &[u8] {
        self.string("cnorm")
    }

    pub(crate) fn visible_cursor(&self) -> &[u8] {
        self.string("cvvis")
    }

    pub(crate) fn bold(&self) -> &[u8] {
        self.string("bold")
    }

    pub(crate) fn reverse(&self) -> &[u8] {
        self.string("rev")
    }

    pub(crate) fn reset(&self) -> &[u8] {
        &self.reset
    }

    pub(crate) fn colours(&self) -> u32 {
        self.info.numbers.get("colors").copied().unwrap_or_default()
    }

    pub(crate) fn foreground(&self, colour: u8) -> Vec<u8> {
        if u32::from(colour) >= self.colours() {
            return Vec::new();
        }
        expand(self.string("setaf"), usize::from(colour), 0).unwrap_or_default()
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = (Key, &[u8])> {
        [
            (Key::Backspace, "kbs"),
            (Key::Insert, "kich1"),
            (Key::Delete, "kdch1"),
            (Key::Left, "kcub1"),
            (Key::Down, "kcud1"),
            (Key::Up, "kcuu1"),
            (Key::Right, "kcuf1"),
            (Key::Home, "khome"),
            (Key::PageDown, "knp"),
            (Key::PageUp, "kpp"),
            (Key::End, "kend"),
            (Key::BackTab, "cbt"),
        ]
        .into_iter()
        .filter_map(|(key, name)| {
            let bytes = self.string(name);
            (!bytes.is_empty()).then_some((key, bytes))
        })
    }

    /// `adj_geometry`: only a complete stdout size overrides curses. Unlike
    /// batch mode, `-w` limits the interactive size but never enlarges it.
    pub(crate) fn screen(&self, width: Width, system: &dyn System) -> Screen {
        let window = system.stdout_window_size();
        let positive = |name: &str| {
            system
                .variable(name)
                .and_then(|value| whole_strtol(value.as_bytes(), Base::Prefixed))
                .filter(|&value| value > 0 && value <= i64::from(i32::MAX))
        };
        let size = |environment, capability, measured, default| {
            positive(environment)
                .or(measured)
                .or_else(|| {
                    self.info
                        .numbers
                        .get(capability)
                        .copied()
                        .filter(|&n| n > 0)
                        .map(i64::from)
                })
                .unwrap_or(default)
        };
        let (columns, mut rows) = if let Some(size) = window.filter(|s| s.columns > 0 && s.rows > 0)
        {
            (i64::from(size.columns), i64::from(size.rows))
        } else {
            (
                size(
                    "COLUMNS",
                    "cols",
                    window
                        .filter(|w| w.columns > 0)
                        .map(|w| i64::from(w.columns)),
                    80,
                ),
                size(
                    "LINES",
                    "lines",
                    window.filter(|w| w.rows > 0).map(|w| i64::from(w.rows)),
                    24,
                ),
            )
        };
        let avoid_eol = self.info.bools.contains_key("am")
            && !self.info.bools.contains_key("xenl")
            && self.margins().0.is_empty();
        let columns = usize::try_from((columns - i64::from(avoid_eol)).clamp(3, 512)).unwrap_or(3);
        let limit = match width {
            Width::Terminal => columns,
            Width::Columns(limit) => limit,
            Width::Environment => {
                if let Some(limit) = positive("LINES") {
                    rows = rows.min(limit.max(3));
                }
                positive("COLUMNS")
                    .and_then(|n| usize::try_from(n).ok())
                    .unwrap_or(512)
                    .max(3)
            }
        };
        Screen {
            columns: columns.min(limit),
            rows: rows.min(MAX_ROWS),
        }
    }
}
