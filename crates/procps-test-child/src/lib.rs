// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! A controlled child and its parent-side readiness and lifetime checks.

mod child;
mod parent;
mod report;

pub use child::entry;
pub use parent::{Failure, ReadyChild, StartError, start_fixture};
pub use report::{FixtureReport, Report};
