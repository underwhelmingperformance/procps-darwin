// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated in part from procps-ng v4.0.7 src/top/top.c.

use crate::c_number::{Base, strtol};

/// The size of procps-ng's buffer for the text that `mkfloat` reads
/// (`SMLBUFSIZ`). `mkfloat` copies the text into it, so it reads at most
/// one byte less.
const BUFFER: usize = 128;

/// `INT_MAX` as C converts it to a `float`, which rounds it to 2³¹.
#[expect(
    clippy::cast_precision_loss,
    reason = "C converts INT_MAX to a float in the comparison"
)]
const INT_MAX: f32 = i32::MAX as f32;

/// Whether `byte` is white space to C's `isspace` in the C locale.
const fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// The number of leading bytes of `text` that are ASCII digits in `radix`.
fn digits(text: &[u8], radix: u32) -> usize {
    text.iter()
        .take_while(|&&byte| char::from(byte).is_digit(radix))
        .count()
}

/// The length of the exponent at the start of `text`, which starts after the
/// mantissa: `marker`, an optional sign and decimal digits, or 0 if `text`
/// has no complete exponent.
fn exponent(text: &[u8], markers: [u8; 2]) -> usize {
    if !text.first().is_some_and(|byte| markers.contains(byte)) {
        return 0;
    }

    let sign = usize::from(matches!(text.get(1), Some(b'+' | b'-')));
    let count = digits(&text[1 + sign..], 10);

    if count == 0 { 0 } else { 1 + sign + count }
}

/// The value of the hexadecimal floating-point number `mantissa`, without
/// its `0x`, times 2 to the power of `exponent`.
fn hexadecimal(mantissa: &[u8], exponent: i32) -> f32 {
    let mut value = 0.0_f64;
    let mut scale = 0_i32;
    let mut fraction = false;

    for &byte in mantissa {
        if byte == b'.' {
            fraction = true;
            continue;
        }

        let digit = char::from(byte).to_digit(16).unwrap_or(0);
        value = value.mul_add(16.0, f64::from(digit));

        if fraction {
            scale -= 4;
        }
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "strtof rounds the value to a float"
    )]
    let rounded = (value * 2.0_f64.powi(scale.saturating_add(exponent))) as f32;

    rounded
}

/// Reads `text` as C's `strtof` does in the C locale, and returns the value
/// with the number of bytes that `strtof` reads, or `None` if it reads none.
pub(crate) fn strtof(text: &[u8]) -> Option<(f32, usize)> {
    let start = text.iter().take_while(|&&byte| is_space(byte)).count();
    let signed = &text[start..];
    let sign = usize::from(matches!(signed.first(), Some(b'+' | b'-')));
    let negative = signed.first() == Some(&b'-');
    let body = &signed[sign..];
    let lower: Vec<u8> = body.iter().take(8).map(u8::to_ascii_lowercase).collect();

    let (value, length) = if lower.starts_with(b"infinity") {
        (f32::INFINITY, 8)
    } else if lower.starts_with(b"inf") {
        (f32::INFINITY, 3)
    } else if lower.starts_with(b"nan") {
        let rest = &body[3..];
        let sequence = rest.strip_prefix(b"(").and_then(|inside| {
            let count = inside
                .iter()
                .take_while(|&&byte| byte.is_ascii_alphanumeric() || byte == b'_')
                .count();

            (inside.get(count) == Some(&b')')).then_some(count + 2)
        });

        (f32::NAN, 3 + sequence.unwrap_or(0))
    } else if (lower.starts_with(b"0x"))
        && (digits(&body[2..], 16) > 0
            || (body.get(2) == Some(&b'.') && digits(&body[3..], 16) > 0))
    {
        let whole = digits(&body[2..], 16);
        let mut end = 2 + whole;

        if body.get(end) == Some(&b'.') {
            end += 1 + digits(&body[end + 1..], 16);
        }

        let power = exponent(&body[end..], *b"pP");
        let shift = if power == 0 {
            0
        } else {
            let marker = end + 1;
            let value = strtol(&body[marker..end + power], Base::Decimal).map_or(0, |n| n.value);

            i32::try_from(value).unwrap_or(if value < 0 { i32::MIN } else { i32::MAX })
        };

        (hexadecimal(&body[2..end], shift), end + power)
    } else {
        let whole = digits(body, 10);
        let mut end = whole;
        let mut fraction = 0;

        if body.get(end) == Some(&b'.') {
            fraction = digits(&body[end + 1..], 10);
            end += 1 + fraction;
        }

        if whole == 0 && fraction == 0 {
            return None;
        }

        end += exponent(&body[end..], *b"eE");

        let decimal = std::str::from_utf8(&body[..end]).ok()?;

        (decimal.parse::<f32>().ok()?, end)
    };

    Some((if negative { -value } else { value }, start + sign + length))
}

/// Reads `text` as procps-ng's `mkfloat` does. With `whole`, the text must
/// be an integer that `strtol` reads with base 0. Otherwise it must be a
/// number that `strtof` reads, where procps-ng also accepts a comma for the
/// decimal point, or a full stop in a locale that uses a comma. The number
/// must be less than `INT_MAX`.
pub(crate) fn make_float(text: &[u8], whole: bool) -> Option<f32> {
    if whole {
        let number = strtol(text, Base::Prefixed)?;

        #[expect(
            clippy::cast_precision_loss,
            reason = "procps-ng converts the long to a float"
        )]
        let value = number.value as f32;

        return (number.length == text.len() && value < INT_MAX).then_some(value);
    }

    let mut copy = text[..text.len().min(BUFFER - 1)].to_vec();
    let mut read = strtof(&copy);
    let stop = read.map_or(0, |(_, length)| length);

    if let Some(byte) = copy.get_mut(stop) {
        match *byte {
            b'.' => *byte = b',',
            b',' => *byte = b'.',
            _ => {}
        }

        read = strtof(&copy);
    }

    let (value, length) = read?;

    (length == copy.len() && value < INT_MAX).then_some(value)
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{make_float, strtof};

    #[rstest]
    #[case::integer("3", Some((3.0, 1)))]
    #[case::fraction(" 1.5x", Some((1.5, 4)))]
    #[case::trailing_point("2.", Some((2.0, 2)))]
    #[case::leading_point("-.25", Some((-0.25, 4)))]
    #[case::exponent("1e3", Some((1000.0, 3)))]
    #[case::incomplete_exponent("1e", Some((1.0, 1)))]
    #[case::hexadecimal("0x1p-1", Some((0.5, 6)))]
    #[case::hexadecimal_without_digits("0x", Some((0.0, 1)))]
    #[case::infinity("inf", Some((f32::INFINITY, 3)))]
    #[case::no_number("x", None)]
    #[case::point_only(".", None)]
    fn strtof_reads_as_c_does(#[case] text: &str, #[case] expected: Option<(f32, usize)>) {
        assert_eq!(strtof(text.as_bytes()), expected);
    }

    #[rstest]
    #[case::decimal("1.5", false, Some(1.5))]
    #[case::comma("1,5", false, Some(1.5))]
    #[case::two_points("1.5.2", false, None)]
    #[case::negative("-2", false, Some(-2.0))]
    #[case::empty("", false, None)]
    #[case::not_a_number("nan", false, None)]
    #[case::too_large("3e9", false, None)]
    #[case::whole("12", true, Some(12.0))]
    #[case::whole_hexadecimal("0x10", true, Some(16.0))]
    #[case::whole_fraction("1.5", true, None)]
    #[case::whole_empty("", true, None)]
    #[case::whole_int_max("2147483647", true, None)]
    #[case::whole_below_int_max("2147483520", true, Some(2_147_483_520.0))]
    fn mkfloat_accepts_procps_ng_s_numbers(
        #[case] text: &str,
        #[case] whole: bool,
        #[case] expected: Option<f32>,
    ) {
        assert_eq!(make_float(text.as_bytes(), whole), expected);
    }
}
