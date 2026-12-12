// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2015-2023 Jim Warner <james.warner@comcast.net>
// SPDX-FileCopyrightText: 2004-2024 Craig Small <csmall@dropbear.xyz>
// SPDX-FileCopyrightText: 2011 Lukas Nykryn <lnykryn@redhat.com>
// SPDX-FileCopyrightText: 1999-2004 Albert Cahalan
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.7 src/ps/output.c.

use std::cmp::Ordering;

use glibc_ctype::{PRINTABLE, WIDTHS};

#[path = "ps/glibc_ctype.rs"]
mod glibc_ctype;

/// The screen cells of `character`, as glibc's `wcwidth` gives them in a
/// UTF-8 locale, or `None` if glibc's `iswprint` rejects the character.
pub(crate) fn width(character: char) -> Option<usize> {
    let code = u32::from(character);
    let contains = |first: u32, last: u32| {
        if code < first {
            Ordering::Greater
        } else if code > last {
            Ordering::Less
        } else {
            Ordering::Equal
        }
    };

    PRINTABLE
        .binary_search_by(|&(first, last)| contains(first, last))
        .ok()?;

    let width = WIDTHS
        .binary_search_by(|&(first, last, _)| contains(first, last))
        .map_or(1, |index| WIDTHS[index].2);

    Some(usize::from(width))
}
