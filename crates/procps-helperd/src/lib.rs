// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The helper daemon, which reads process data as root for the procps tools
//! and withholds what each caller may not read.

mod daemon;
mod listener;
mod server;
mod workers;

pub use daemon::{Config, DaemonError};
pub use listener::{ConnectionLimits, ListenError, Listener};
pub use server::{BoundedSource, ServeError, Server, TimeLimits};
