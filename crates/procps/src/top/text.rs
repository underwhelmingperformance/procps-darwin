// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.7 src/top/top.c ("Special UTF-8 Multi-Byte
// support" and "Basic Formatting support"). The time scale and scrolling
// follow procps-ng v4.0.8 src/top/top.c (`scale_tics` and `varUTF8`).

use crate::{ctype::width as glibc_width, top::options::Scale};

/// The size of procps-ng's buffers for a column (`SCREENMAX`). The text in
/// one has at most one byte less.
const SCREENMAX: usize = 512;

/// The size of procps-ng's buffers for a number (`SMLBUFSIZ`).
const SMLBUFSIZ: usize = 128;

/// The character that ends a value that does not fit its column
/// (`COLPLUSCH`).
const PLUS: u8 = b'+';

/// The suffixes of scaled memory sizes and numbers (`Scaled_sfxtab`).
const SUFFIXES: [char; 6] = ['k', 'm', 'g', 't', 'p', 'e'];

/// The length of the UTF-8 sequence that `byte` starts, or `None` for a byte
/// that cannot start one, as procps-ng's `UTF8_tab` gives it.
const fn sequence_length(byte: u8) -> Option<usize> {
    match byte {
        0x00..=0x7f => Some(1),
        0xc2..=0xdf => Some(2),
        0xe0..=0xef => Some(3),
        0xf0..=0xf4 => Some(4),
        _ => None,
    }
}

/// The width in screen cells of the character in `sequence`, as procps-ng's
/// `utf8_cols` computes it with glibc's `wcwidth`. A single byte and a
/// character that `wcwidth` rejects are 1 cell wide.
fn cells(sequence: &[u8]) -> usize {
    if sequence.len() < 2 {
        return sequence.len();
    }

    std::str::from_utf8(sequence)
        .ok()
        .and_then(|text| text.chars().next())
        .and_then(glibc_width)
        .unwrap_or(1)
}

/// The bytes of `text` minus the screen cells that they take, or 0 if `text`
/// has a byte that cannot start a UTF-8 sequence (`utf8_delta`).
pub(crate) fn delta(text: &[u8]) -> usize {
    let mut position = 0;
    let mut columns = 0;

    while position < text.len() {
        let Some(length) = sequence_length(text[position]) else {
            return 0;
        };
        let end = (position + length).min(text.len());

        columns += cells(&text[position..end]);
        position = end;
    }

    text.len().saturating_sub(columns)
}

/// The number of bytes at the start of `text` that fit in `width` screen
/// cells (`utf8_embody`). At a byte that cannot start a UTF-8 sequence,
/// procps-ng gives up and returns `width` itself.
pub(crate) fn embody(text: &[u8], width: isize) -> usize {
    let Ok(width) = usize::try_from(width) else {
        return 0;
    };

    if width == 0 {
        return 0;
    }

    let mut position = 0;
    let mut columns = 0;

    while position < text.len() {
        let Some(length) = sequence_length(text[position]) else {
            return width;
        };
        let end = (position + length).min(text.len());

        columns += cells(&text[position..end]);

        if columns > width {
            break;
        }

        position = end;
    }

    position
}

/// `text` cut to the first `limit - 1` bytes, as `snprintf` writes it into a
/// buffer of `limit` bytes.
fn buffered(text: &[u8], limit: usize) -> &[u8] {
    &text[..text.len().min(limit - 1)]
}

/// `text` justified in `width` bytes, cut to `width` bytes, and followed by a
/// space, as `snprintf` with `%*.*s%s` or `%-*.*s%s` writes it.
fn padded(text: &[u8], width: usize, right: bool) -> Vec<u8> {
    let text = &text[..text.len().min(width)];
    let padding = vec![b' '; width - text.len()];
    let mut line = if right {
        [padding.as_slice(), text].concat()
    } else {
        [text, padding.as_slice()].concat()
    };

    line.push(b' ');
    line
}

/// `text` justified in a column of `width`, with the space that follows
/// each column (`justify_pad`).
pub(crate) fn justify(text: &[u8], width: usize, right: bool) -> Vec<u8> {
    buffered(&padded(text, width, right), SCREENMAX).to_vec()
}

/// A column header justified in `width` screen cells (`utf8_justify`).
pub(crate) fn justify_header(header: &[u8], width: usize, right: bool) -> Vec<u8> {
    let fitting = &header[..embody(header, isize::try_from(width).unwrap_or(isize::MAX))];
    let width = width + delta(fitting);

    buffered(&padded(fitting, width, right), SCREENMAX).to_vec()
}

/// `text`, or if it is longer than `width` bytes, its first `width - 1`
/// bytes followed by `+`. `buffer` is the size of procps-ng's buffer.
fn cut(text: &[u8], width: usize, buffer: usize) -> Vec<u8> {
    let mut kept = buffered(text, buffer).to_vec();

    if width < text.len() {
        let width = if width == 0 || width >= buffer {
            buffer - 1
        } else {
            width
        };

        kept.truncate(width);
        kept[width - 1] = PLUS;
    }

    kept
}

/// A character in a column (`make_chr`).
pub(crate) fn character(value: u8, width: usize, right: bool) -> Vec<u8> {
    justify(&[value], width, right)
}

/// A number in a column, cut with `+` if it is too wide (`make_num`).
pub(crate) fn number(value: impl ToString + Copy, width: usize, right: bool) -> Vec<u8> {
    justify(
        &cut(value.to_string().as_bytes(), width, SMLBUFSIZ),
        width,
        right,
    )
}

/// Text in a column, cut with `+` if it has more bytes than the column
/// (`make_str`).
pub(crate) fn text(value: &[u8], width: usize, right: bool) -> Vec<u8> {
    justify(&cut(value, width, SCREENMAX), width, right)
}

/// Text in a column, cut with `+` if it takes more screen cells than the
/// column (`make_str_utf8`).
pub(crate) fn wide_text(value: &[u8], width: usize, right: bool) -> Vec<u8> {
    let kept = buffered(value, SCREENMAX);
    let mut width_delta = delta(value);

    let kept = if width + width_delta < value.len() {
        let fitting = embody(value, isize::try_from(width).unwrap_or(isize::MAX) - 1);
        let mut shortened = value[..fitting].to_vec();

        shortened.push(PLUS);

        let shortened = buffered(&shortened, SCREENMAX).to_vec();
        width_delta = delta(&shortened);
        shortened
    } else {
        kept.to_vec()
    };

    justify(&kept, width + width_delta, right)
}

/// `varUTF8` skips whole characters before fitting the rest of the cell.
/// An offset inside a double-width character leaves it visible.
pub(super) fn variable_text(value: &[u8], offset: usize, width: usize, right: bool) -> Vec<u8> {
    let visible = if offset == 0 {
        value
    } else if offset < value.len() - delta(value) {
        &value[embody(value, isize::try_from(offset).unwrap_or(isize::MAX))..]
    } else {
        &[]
    };
    wide_text(visible, width, right)
}

/// `value` with C's `%#.Nf`, which always has a decimal point.
fn fixed(value: f32, decimals: usize) -> String {
    format!("{:.decimals$}", f64::from(value))
}

/// The first of `candidates` that fits in `width` bytes.
fn first_fitting(width: usize, candidates: impl IntoIterator<Item = String>) -> Option<String> {
    candidates
        .into_iter()
        .find(|candidate| candidate.len() <= width)
}

/// A memory size in KiB, in the unit `target` or the first larger one that
/// fits in `width`, or `?` (`scale_mem`).
pub(crate) fn memory(target: Scale, kibibytes: f32, width: usize, right: bool) -> Vec<u8> {
    let mut value = kibibytes;
    let mut found = None;

    for (index, suffix) in SUFFIXES.iter().take(5).enumerate() {
        if index >= target as usize {
            let candidate = if index == 0 {
                fixed(value, 0)
            } else {
                format!("{}{suffix}", fixed(value, 1))
            };

            if candidate.len() <= width {
                found = Some(candidate);
                break;
            }
        }

        value /= 1024.0;
    }

    justify(found.as_deref().unwrap_or("?").as_bytes(), width, right)
}

/// A count, divided by 1024 with a suffix until it fits in `width`, or `?`
/// (`scale_num`).
pub(crate) fn count(value: f32, width: usize, right: bool) -> Vec<u8> {
    let mut value = value;
    let mut found = first_fitting(width, [fixed(value, 0)]);

    for suffix in SUFFIXES {
        if found.is_some() {
            break;
        }

        value /= 1024.0;
        found = first_fitting(
            width,
            [
                format!("{}{suffix}", fixed(value, 1)),
                format!("{}{suffix}", fixed(value, 0)),
            ],
        );
    }

    justify(found.as_deref().unwrap_or("?").as_bytes(), width, right)
}

/// A percentage, with fewer decimals until it fits in `width`, or `?`
/// (`scale_pcnt`). With `extra`, it starts with three decimals.
pub(crate) fn percentage(value: f32, width: usize, right: bool, extra: bool) -> Vec<u8> {
    let mut candidates = Vec::new();

    if extra {
        candidates.extend([fixed(value, 3), fixed(value, 2)]);
    }

    candidates.extend([fixed(value, 1), format!("{:>width$}", fixed(value, 0))]);

    let found = first_fitting(width, candidates);

    justify(found.as_deref().unwrap_or("?").as_bytes(), width, right)
}

/// The unit that `scale_tics` starts with (`TICS_AS_*`).
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum TimeUnit {
    /// Minutes, seconds and hundredths.
    Seconds,
    /// Minutes and seconds.
    Minutes,
    /// Hours and minutes.
    Hours,
    /// Days and hours.
    DaysHours,
    /// Whole days.
    Days,
    /// Weeks and days.
    WeeksDays,
    /// Whole weeks.
    Weeks,
}

impl TimeUnit {
    /// The minimum scale for all four time fields (`Tics_scaled`).
    pub(super) const fn from_scale(scale: u8) -> Self {
        match scale {
            1 => Self::Minutes,
            2 => Self::Hours,
            3 => Self::DaysHours,
            4 => Self::Days,
            5 => Self::WeeksDays,
            6 => Self::Weeks,
            _ => Self::Seconds,
        }
    }
}

/// A time in clock ticks, in the unit `target` or a coarser one that fits in
/// `width`, or `?` (`scale_tics`).
pub(crate) fn time(ticks: u64, width: usize, right: bool, target: TimeUnit) -> Vec<u8> {
    // procps-ng converts the ticks to hundredths of a second, which they are
    // already at Linux's 100 ticks a second.
    let hundredths = ticks % 100;
    let seconds = ticks / 100;
    let minutes = seconds / 60;
    let hours = minutes / 60;
    let days = hours / 24;
    let weeks = days / 7;
    let mut candidates = Vec::new();

    if target <= TimeUnit::Seconds && minutes < 361 {
        candidates.push(format!("{minutes}:{:02}.{hundredths:02}", seconds % 60));
    }

    if target <= TimeUnit::Minutes && minutes < 361 {
        candidates.push(format!("{minutes}:{:02}", seconds % 60));
    }

    if target <= TimeUnit::Hours && hours < 97 {
        candidates.push(format!("{hours},{:02}", minutes % 60));
    }

    // The TICS_AS_DAY2 case label is inside the fourteen-day check:
    // choosing whole days explicitly bypasses that limit.
    if target <= TimeUnit::DaysHours && days < 15 {
        candidates.extend([format!("{days}d+{}h", hours % 24), format!("{days}d")]);
    } else if target == TimeUnit::Days {
        candidates.push(format!("{days}d"));
    }

    if target <= TimeUnit::WeeksDays {
        candidates.push(format!("{weeks}w+{}d", days % 7));
    }
    candidates.push(format!("{weeks}w"));

    let found = first_fitting(width, candidates);

    justify(found.as_deref().unwrap_or("?").as_bytes(), width, right)
}

/// A number in hexadecimal with eight digits, and with `.` in place of each
/// zero if `dots` is set (`hex_make`).
pub(crate) fn hexadecimal(value: u64, dots: bool) -> Vec<u8> {
    let digits = format!("{value:08x}");

    if dots {
        return digits.replace('0', ".").into_bytes();
    }

    digits.into_bytes()
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{
        TimeUnit, count, delta, embody, hexadecimal, justify_header, memory, number, percentage,
        text, time, wide_text,
    };
    use crate::top::options::Scale;

    fn shown(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }

    #[rstest]
    #[case::ascii(b"abc".as_slice(), 0)]
    #[case::wide("日本".as_bytes(), 2)]
    #[case::accent("é".as_bytes(), 1)]
    #[case::invalid(b"a\xff", 0)]
    fn delta_is_bytes_minus_cells(#[case] bytes: &[u8], #[case] expected: usize) {
        assert_eq!(delta(bytes), expected);
    }

    #[rstest]
    #[case::fits("日本".as_bytes(), 4, 6)]
    #[case::cut("日本".as_bytes(), 3, 3)]
    #[case::none(b"abc".as_slice(), 0, 0)]
    #[case::invalid(b"a\xffbc".as_slice(), 2, 2)]
    fn embody_counts_the_bytes_that_fit(
        #[case] bytes: &[u8],
        #[case] width: isize,
        #[case] expected: usize,
    ) {
        assert_eq!(embody(bytes, width), expected);
    }

    #[rstest]
    #[case::fits(42, 5, "   42 ")]
    #[case::cut(123_456, 5, "1234+ ")]
    #[case::negative(-1, 5, "   -1 ")]
    fn a_number_is_cut_with_a_plus(
        #[case] value: i64,
        #[case] width: usize,
        #[case] expected: &str,
    ) {
        assert_eq!(shown(&number(value, width, true)), expected);
    }

    #[rstest]
    #[case::boundary("日本語éab", "b    ")]
    #[case::double_width_character("日本語a本b", "本b  ")]
    #[case::end("日本語éa", "     ")]
    fn variable_text_skips_cells_before_truncation(#[case] value: &str, #[case] expected: &str) {
        assert_eq!(
            shown(&super::variable_text(value.as_bytes(), 8, 4, false)),
            expected
        );
    }

    #[test]
    fn text_is_cut_by_bytes_or_by_cells() {
        assert_eq!(
            (
                shown(&text(b"harness-alpha", 8, false)),
                shown(&wide_text("名前名前名前".as_bytes(), 8, false)),
                shown(&wide_text(b"nobody", 8, false)),
                shown(&justify_header(b"COMMAND", 3, false)),
            ),
            (
                "harness+ ".to_owned(),
                "名前名+  ".to_owned(),
                "nobody   ".to_owned(),
                "COM ".to_owned(),
            )
        );
    }

    #[rstest]
    #[case::mebibytes(Scale::Mebibytes, 4_915.0, 7, "   4.8m ")]
    #[case::kibibytes(Scale::Kibibytes, 4_915.0, 7, "   4915 ")]
    #[case::larger_unit(Scale::Mebibytes, 420_000_000.0, 6, "400.5g ")]
    #[case::too_large(Scale::Pebibytes, 1.0e20, 3, "  ? ")]
    fn memory_is_scaled_to_fit(
        #[case] target: Scale,
        #[case] kibibytes: f32,
        #[case] width: usize,
        #[case] expected: &str,
    ) {
        assert_eq!(shown(&memory(target, kibibytes, width, true)), expected);
    }

    #[rstest]
    #[case::fits(999.0, 4, " 999 ")]
    #[case::kilo(123_456.0, 4, "121k ")]
    #[case::one_decimal(10_000.0, 4, "9.8k ")]
    fn a_count_is_scaled_to_fit(#[case] value: f32, #[case] width: usize, #[case] expected: &str) {
        assert_eq!(shown(&count(value, width, true)), expected);
    }

    #[rstest]
    #[case::one_decimal(12.34, 5, false, " 12.3 ")]
    #[case::no_decimals(123.4, 4, false, " 123 ")]
    #[case::extra(1.5, 6, true, " 1.500 ")]
    #[case::extra_two(123.456, 6, true, "123.46 ")]
    #[case::too_wide(99_999.0, 4, false, "   ? ")]
    fn a_percentage_loses_decimals_to_fit(
        #[case] value: f32,
        #[case] width: usize,
        #[case] extra: bool,
        #[case] expected: &str,
    ) {
        assert_eq!(shown(&percentage(value, width, true, extra)), expected);
    }

    #[rstest]
    #[case::hundredths(123, 9, TimeUnit::Seconds, "  0:01.23 ")]
    #[case::minutes(123, 6, TimeUnit::Seconds, "  0:01 ")]
    #[case::hours(360_000 * 7, 6, TimeUnit::Seconds, "  7,00 ")]
    #[case::days(360_000 * 100, 6, TimeUnit::Seconds, " 4d+4h ")]
    #[case::weeks(360_000 * 24 * 20, 6, TimeUnit::Seconds, " 2w+6d ")]
    #[case::started(6_000, 7, TimeUnit::Minutes, "   1:00 ")]
    #[case::elapsed(6_000, 7, TimeUnit::Hours, "   0,01 ")]
    fn a_time_is_scaled_to_fit(
        #[case] ticks: u64,
        #[case] width: usize,
        #[case] target: TimeUnit,
        #[case] expected: &str,
    ) {
        assert_eq!(shown(&time(ticks, width, true, target)), expected);
    }

    #[test]
    fn hexadecimal_flags_show_dots_for_zeros() {
        assert_eq!(
            (hexadecimal(0x0040_0100, true), hexadecimal(0x40, false)),
            (b"..4..1..".to_vec(), b"00000040".to_vec())
        );
    }
}
