// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The process model, process data sources and output formatting that `ps`,
//! `top`, `pgrep` and `pkill` share.

mod budget;
mod choice;
mod escape;
mod field;
pub mod helper;
mod linux;
mod path_field;
mod report;
mod request;
mod snapshot;
mod source;
mod summary;
mod task;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use budget::Budget;
pub use choice::{ChoiceError, HelperOrLocal, SOURCE_VARIABLE, Source, SourceChoice};
pub use escape::{Charset, PrintableBytes};
pub use field::Field;
pub use linux::{
    COMMAND_NAME_LENGTH, LinuxPolicy, LinuxPriority, LinuxSizes, LinuxState, TaskState,
};
pub use report::ErrorChain;
pub use request::{FieldGroup, SnapshotRequest};
pub use snapshot::{
    DescriptorRead, Process, ProcessIdentity, Processes, RegionRead, RegionTotals, Snapshot,
    System, Usage,
};
pub use source::{FixtureSource, LocalSource, ProcessSource, SourceError};
pub use summary::{LinuxCpu, LinuxMemory, LinuxSwap};
pub use task::LinuxTask;
