// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Implementations of `ps`, `top`, `pgrep` and `pkill`. The binaries `pgrep`
//! and `pkill` call [`pgrep::entry`], `ps` calls [`ps::entry`], and `top`
//! calls [`top::entry`].

mod c_number;
mod ctype;
mod linux;
mod names;
pub mod observability;
pub mod output;
pub mod pgrep;
mod program;
pub mod ps;
mod signal;
mod sort_value;
mod strerror;
mod system;
pub mod top;
mod values;
mod version_order;

pub use program::program_name;
