// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Runs procps-ng reference scenarios and compares the output of the tools
//! with golden files.
//!
//! A scenario starts fixture processes with known names in a new session, runs
//! one command in that session, and records its exit status, standard output
//! and standard error, and what happened to each fixture. The pids differ on
//! every run, so the harness replaces each one with its name in braces before
//! the output is compared or stored. A scenario can also mask the parts of
//! `top`'s output that differ between runs or between Linux and macOS.

mod credentials;
mod error;
mod fixture;
mod host;
mod mask;
mod outcome;
mod pids;
mod programs;
mod runner;
mod scenario;
mod screen;
mod session;
mod signal;
mod spawn;
mod terminal;
mod thread_states;

pub use credentials::Credentials;
pub use error::Error;
pub use fixture::FixtureState;
pub use host::host;
pub use outcome::{FixtureEnd, Outcome, Stream};
pub use runner::{Expiry, Generation, Runner};
pub use scenario::{Scenario, ScenarioFile};
