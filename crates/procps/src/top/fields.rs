// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
// SPDX-FileCopyrightText: 2011-2025 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.7 src/top/top.h, src/top/top.c and
// src/top/top_nls.c. Widenable fields follow procps-ng v4.0.8 src/top/top.c
// (`zap_fieldstab` without WIDEN_COLUMN). Field descriptions follow
// procps-ng v4.0.8 src/top/top_nls.c (`Desc_nlstab`).

/// A field of `top`'s task area, in the order of procps-ng's `enum pflag`,
/// followed by the Darwin fields.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) enum Field {
    Pid,
    Ppid,
    Euid,
    Euser,
    Ruid,
    Ruser,
    Suid,
    Suser,
    Egid,
    Egroup,
    Pgrp,
    Tty,
    Tpgid,
    Sid,
    Priority,
    Nice,
    Threads,
    LastCpu,
    Cpu,
    Time,
    TimeHundredths,
    Memory,
    Virtual,
    Swap,
    Resident,
    Code,
    Data,
    Shared,
    MajorFaults,
    MinorFaults,
    DirtyPages,
    State,
    Command,
    Wchan,
    Flags,
    Cgroups,
    SupplementaryGids,
    SupplementaryGroups,
    Tgid,
    OomAdjustment,
    OomScore,
    Environment,
    MajorFaultsDelta,
    MinorFaultsDelta,
    Used,
    NamespaceIpc,
    NamespaceMount,
    NamespaceNet,
    NamespacePid,
    NamespaceUser,
    NamespaceUts,
    Lxc,
    ResidentAnonymous,
    ResidentFile,
    ResidentLocked,
    ResidentShared,
    CgroupName,
    NumaNode,
    LoginId,
    Executable,
    SmapsResident,
    Proportional,
    ProportionalAnonymous,
    ProportionalFile,
    ProportionalShared,
    Unique,
    ReadBytes,
    ReadOperations,
    WriteBytes,
    WriteOperations,
    AutogroupId,
    AutogroupNice,
    Started,
    Elapsed,
    Utilization,
    UtilizationWithChildren,
    NamespaceCgroup,
    NamespaceTime,
    Class,
    Docker,
    OpenFiles,
    Architecture,
    ContextSwitches,
    Cycles,
    Energy,
    Footprint,
    Instructions,
    MaxFootprint,
}

/// The window flag that justifies a field's header. `Show_JRSTRS` justifies
/// text, which is on the left by default, and `Show_JRNUMS` justifies numbers,
/// which are on the right by default. procps-ng calls these `A_left` and
/// `A_right`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Alignment {
    /// `A_left`.
    Text,
    /// `A_right`.
    Number,
}

/// How wide a field's column is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Width {
    /// A fixed number of screen cells.
    Fixed(usize),
    /// A base width to which `Fixed_widest` adds screen cells.
    Widenable(usize),
    /// The width of the process ID fields, which procps-ng sets at start-up
    /// from the number of digits of the largest pid.
    Pid,
    /// The width of the processor field: two cells, or the number of digits
    /// in the number of processors when that is larger.
    Processor,
    /// A share of the screen cells that the fixed columns leave
    /// (`VARcol`).
    Variable,
}

/// What procps-ng's tables say about a field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Spec {
    /// The column header, which is also the field's name for `-o`
    /// (`Head_nlstab`).
    pub(crate) name: &'static str,
    /// The column's width.
    pub(crate) width: Width,
    /// The justification flag that the header follows.
    pub(crate) alignment: Alignment,
    /// Whether the value is a memory size that `-e` scales.
    pub(crate) scaled: bool,
}

/// The largest pid on Darwin has five digits, as `docs/mappings.md`
/// describes.
pub(crate) const PID_WIDTH: usize = 5;

impl Field {
    /// Every field, in procps-ng's order followed by the Darwin fields.
    pub(crate) const ALL: [Self; 88] = [
        Self::Pid,
        Self::Ppid,
        Self::Euid,
        Self::Euser,
        Self::Ruid,
        Self::Ruser,
        Self::Suid,
        Self::Suser,
        Self::Egid,
        Self::Egroup,
        Self::Pgrp,
        Self::Tty,
        Self::Tpgid,
        Self::Sid,
        Self::Priority,
        Self::Nice,
        Self::Threads,
        Self::LastCpu,
        Self::Cpu,
        Self::Time,
        Self::TimeHundredths,
        Self::Memory,
        Self::Virtual,
        Self::Swap,
        Self::Resident,
        Self::Code,
        Self::Data,
        Self::Shared,
        Self::MajorFaults,
        Self::MinorFaults,
        Self::DirtyPages,
        Self::State,
        Self::Command,
        Self::Wchan,
        Self::Flags,
        Self::Cgroups,
        Self::SupplementaryGids,
        Self::SupplementaryGroups,
        Self::Tgid,
        Self::OomAdjustment,
        Self::OomScore,
        Self::Environment,
        Self::MajorFaultsDelta,
        Self::MinorFaultsDelta,
        Self::Used,
        Self::NamespaceIpc,
        Self::NamespaceMount,
        Self::NamespaceNet,
        Self::NamespacePid,
        Self::NamespaceUser,
        Self::NamespaceUts,
        Self::Lxc,
        Self::ResidentAnonymous,
        Self::ResidentFile,
        Self::ResidentLocked,
        Self::ResidentShared,
        Self::CgroupName,
        Self::NumaNode,
        Self::LoginId,
        Self::Executable,
        Self::SmapsResident,
        Self::Proportional,
        Self::ProportionalAnonymous,
        Self::ProportionalFile,
        Self::ProportionalShared,
        Self::Unique,
        Self::ReadBytes,
        Self::ReadOperations,
        Self::WriteBytes,
        Self::WriteOperations,
        Self::AutogroupId,
        Self::AutogroupNice,
        Self::Started,
        Self::Elapsed,
        Self::Utilization,
        Self::UtilizationWithChildren,
        Self::NamespaceCgroup,
        Self::NamespaceTime,
        Self::Class,
        Self::Docker,
        Self::OpenFiles,
        Self::Architecture,
        Self::ContextSwitches,
        Self::Cycles,
        Self::Energy,
        Self::Footprint,
        Self::Instructions,
        Self::MaxFootprint,
    ];

    /// The field whose name is `name`, compared byte for byte as procps-ng's
    /// `strcmp` compares them.
    pub(crate) fn named(name: &[u8]) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|field| field.spec().name.as_bytes() == name)
    }

    /// The description on the Fields Management screen (at most 20 cells).
    pub(super) const fn description(self) -> &'static str {
        match self {
            Self::Pid => "Process Id",
            Self::Ppid => "Parent Process pid",
            Self::Euid => "Effective User Id",
            Self::Euser => "Effective User Name",
            Self::Ruid => "Real User Id",
            Self::Ruser => "Real User Name",
            Self::Suid => "Saved User Id",
            Self::Suser => "Saved User Name",
            Self::Egid => "Group Id",
            Self::Egroup => "Group Name",
            Self::Pgrp => "Process Group Id",
            Self::Tty => "Controlling Tty",
            Self::Tpgid => "Tty Process Grp Id",
            Self::Sid => "Session Id",
            Self::Priority => "Priority",
            Self::Nice => "Nice Value",
            Self::Threads => "Number of Threads",
            Self::LastCpu => "Last Used Cpu (SMP)",
            Self::Cpu => "CPU Usage",
            Self::Time => "CPU Time",
            Self::TimeHundredths => "CPU Time, hundredths",
            Self::Memory => "Memory Usage (RES)",
            Self::Virtual => "Virtual Image (KiB)",
            Self::Swap => "Swapped Size (KiB)",
            Self::Resident => "Resident Size (KiB)",
            Self::Code => "Code Size (KiB)",
            Self::Data => "Data+Stack (KiB)",
            Self::Shared => "Shared Memory (KiB)",
            Self::MajorFaults => "Major Page Faults",
            Self::MinorFaults => "Minor Page Faults",
            Self::DirtyPages => "Dirty Pages Count",
            Self::State => "Process Status",
            Self::Command => "Command Name/Line",
            Self::Wchan => "Sleeping in Function",
            Self::Flags => "Task Flags <sched.h>",
            Self::Cgroups => "Control Groups",
            Self::SupplementaryGids => "Supp Groups IDs",
            Self::SupplementaryGroups => "Supp Groups Names",
            Self::Tgid => "Thread Group Id",
            Self::OomAdjustment => "OOMEM Adjustment",
            Self::OomScore => "OOMEM Score current",
            Self::Environment => "Environment vars",
            Self::MajorFaultsDelta => "Major Faults delta",
            Self::MinorFaultsDelta => "Minor Faults delta",
            Self::Used => "Res+Swap Size (KiB)",
            Self::NamespaceIpc => "IPC namespace Inode",
            Self::NamespaceMount => "MNT namespace Inode",
            Self::NamespaceNet => "NET namespace Inode",
            Self::NamespacePid => "PID namespace Inode",
            Self::NamespaceUser => "USER namespace Inode",
            Self::NamespaceUts => "UTS namespace Inode",
            Self::Lxc => "LXC container name",
            Self::ResidentAnonymous => "RES Anonymous (KiB)",
            Self::ResidentFile => "RES File-based (KiB)",
            Self::ResidentLocked => "RES Locked (KiB)",
            Self::ResidentShared => "RES Shared (KiB)",
            Self::CgroupName => "Control Group name",
            Self::NumaNode => "Last Used NUMA node",
            Self::LoginId => "Login User Id",
            Self::Executable => "Executable Path",
            Self::SmapsResident => "Res Mem (smaps), KiB",
            Self::Proportional => "Proportion RSS,  KiB",
            Self::ProportionalAnonymous => "Proportion Anon, KiB",
            Self::ProportionalFile => "Proportion File, KiB",
            Self::ProportionalShared => "Proportion Shrd, KiB",
            Self::Unique => "Unique RSS, KiB",
            Self::ReadBytes => "I/O Bytes Read",
            Self::ReadOperations => "I/O Read Operations",
            Self::WriteBytes => "I/O Bytes Written",
            Self::WriteOperations => "I/O Write Operations",
            Self::AutogroupId => "Autogroup Identifier",
            Self::AutogroupNice => "Autogroup Nice Value",
            Self::Started => "Start Time from boot",
            Self::Elapsed => "Elapsed Running Time",
            Self::Utilization => "CPU Utilization",
            Self::UtilizationWithChildren => "Utilization + child",
            Self::NamespaceCgroup => "CGRP namespace Inode",
            Self::NamespaceTime => "TIME namespace Inode",
            Self::Class => "Schedule Class",
            Self::Docker => "Docker container id",
            Self::OpenFiles => "Number of Open Files",
            Self::Architecture => "Architecture",
            Self::ContextSwitches => "Context Switches",
            Self::Cycles => "CPU Cycles",
            Self::Energy => "Energy Used (mJ)",
            Self::Footprint => "Footprint (KiB)",
            Self::Instructions => "Instructions Retired",
            Self::MaxFootprint => "Max Footprint (KiB)",
        }
    }

    /// procps-ng's table entry for the field (`Fieldstab` and
    /// `Head_nlstab`), or this project's for a Darwin field.
    pub(crate) const fn spec(self) -> Spec {
        use Alignment::{Number, Text};
        use Width::{Fixed, Pid, Processor, Variable, Widenable};

        let (name, width, alignment, scaled) = match self {
            Self::Pid => ("PID", Pid, Number, false),
            Self::Ppid => ("PPID", Pid, Number, false),
            Self::Euid => ("UID", Widenable(5), Number, false),
            Self::Euser => ("USER", Widenable(8), Text, false),
            Self::Ruid => ("RUID", Widenable(5), Number, false),
            Self::Ruser => ("RUSER", Widenable(8), Text, false),
            Self::Suid => ("SUID", Widenable(5), Number, false),
            Self::Suser => ("SUSER", Widenable(8), Text, false),
            Self::Egid => ("GID", Widenable(5), Number, false),
            Self::Egroup => ("GROUP", Widenable(8), Text, false),
            Self::Pgrp => ("PGRP", Pid, Number, false),
            Self::Tty => ("TTY", Widenable(8), Text, false),
            Self::Tpgid => ("TPGID", Pid, Number, false),
            Self::Sid => ("SID", Pid, Number, false),
            Self::Priority => ("PR", Fixed(3), Number, false),
            Self::Nice => ("NI", Fixed(3), Number, false),
            Self::Threads => ("nTH", Fixed(3), Number, false),
            Self::LastCpu => ("P", Processor, Number, false),
            Self::Cpu => ("%CPU", Fixed(5), Number, false),
            Self::Time => ("TIME", Fixed(6), Number, false),
            Self::TimeHundredths => ("TIME+", Fixed(9), Number, false),
            Self::Memory => ("%MEM", Fixed(5), Number, false),
            Self::Virtual => ("VIRT", Fixed(7), Number, true),
            Self::Swap => ("SWAP", Fixed(6), Number, true),
            Self::Resident => ("RES", Fixed(6), Number, true),
            Self::Code => ("CODE", Fixed(6), Number, true),
            Self::Data => ("DATA", Fixed(7), Number, true),
            Self::Shared => ("SHR", Fixed(6), Number, true),
            Self::MajorFaults => ("nMaj", Fixed(4), Number, false),
            Self::MinorFaults => ("nMin", Fixed(4), Number, false),
            Self::DirtyPages => ("nDRT", Fixed(4), Number, false),
            Self::State => ("S", Fixed(1), Number, false),
            Self::Command => ("COMMAND", Variable, Text, false),
            Self::Wchan => ("WCHAN", Widenable(10), Text, false),
            Self::Flags => ("Flags", Fixed(8), Text, false),
            Self::Cgroups => ("CGROUPS", Variable, Text, false),
            Self::SupplementaryGids => ("SUPGIDS", Variable, Text, false),
            Self::SupplementaryGroups => ("SUPGRPS", Variable, Text, false),
            Self::Tgid => ("TGID", Pid, Number, false),
            Self::OomAdjustment => ("OOMa", Fixed(5), Number, false),
            Self::OomScore => ("OOMs", Fixed(4), Number, false),
            Self::Environment => ("ENVIRON", Variable, Text, false),
            Self::MajorFaultsDelta => ("vMj", Fixed(3), Number, false),
            Self::MinorFaultsDelta => ("vMn", Fixed(3), Number, false),
            Self::Used => ("USED", Fixed(6), Number, true),
            Self::NamespaceIpc => ("nsIPC", Widenable(10), Number, false),
            Self::NamespaceMount => ("nsMNT", Widenable(10), Number, false),
            Self::NamespaceNet => ("nsNET", Widenable(10), Number, false),
            Self::NamespacePid => ("nsPID", Widenable(10), Number, false),
            Self::NamespaceUser => ("nsUSER", Widenable(10), Number, false),
            Self::NamespaceUts => ("nsUTS", Widenable(10), Number, false),
            Self::Lxc => ("LXC", Widenable(8), Text, false),
            Self::ResidentAnonymous => ("RSan", Fixed(6), Number, true),
            Self::ResidentFile => ("RSfd", Fixed(6), Number, true),
            Self::ResidentLocked => ("RSlk", Fixed(6), Number, true),
            Self::ResidentShared => ("RSsh", Fixed(6), Number, true),
            Self::CgroupName => ("CGNAME", Variable, Text, false),
            Self::NumaNode => ("NU", Fixed(2), Number, false),
            Self::LoginId => ("LOGID", Fixed(5), Number, false),
            Self::Executable => ("EXE", Variable, Text, false),
            Self::SmapsResident => ("RSS", Fixed(6), Number, true),
            Self::Proportional => ("PSS", Fixed(6), Number, true),
            Self::ProportionalAnonymous => ("PSan", Fixed(6), Number, true),
            Self::ProportionalFile => ("PSfd", Fixed(6), Number, true),
            Self::ProportionalShared => ("PSsh", Fixed(6), Number, true),
            Self::Unique => ("USS", Fixed(6), Number, true),
            Self::ReadBytes => ("ioR", Fixed(6), Number, false),
            Self::ReadOperations => ("ioRop", Fixed(5), Number, false),
            Self::WriteBytes => ("ioW", Fixed(6), Number, false),
            Self::WriteOperations => ("ioWop", Fixed(5), Number, false),
            Self::AutogroupId => ("AGID", Fixed(5), Number, false),
            Self::AutogroupNice => ("AGNI", Fixed(4), Number, false),
            Self::Started => ("STARTED", Fixed(7), Number, false),
            Self::Elapsed => ("ELAPSED", Fixed(7), Number, false),
            Self::Utilization => ("%CUU", Fixed(6), Number, false),
            Self::UtilizationWithChildren => ("%CUC", Fixed(7), Number, false),
            Self::NamespaceCgroup => ("nsCGROUP", Widenable(10), Number, false),
            Self::NamespaceTime => ("nsTIME", Widenable(10), Number, false),
            Self::Class => ("CLS", Fixed(3), Text, false),
            Self::Docker => ("Docker", Widenable(8), Text, false),
            Self::OpenFiles => ("nFD", Fixed(3), Number, false),
            Self::Architecture => ("ARCH", Fixed(6), Text, false),
            Self::ContextSwitches => ("CSW", Fixed(6), Number, false),
            Self::Cycles => ("CYCLES", Fixed(6), Number, false),
            Self::Energy => ("ENERGY", Fixed(6), Number, false),
            Self::Footprint => ("FOOT", Fixed(6), Number, true),
            Self::Instructions => ("INSTRS", Fixed(6), Number, false),
            Self::MaxFootprint => ("MAXFOOT", Fixed(7), Number, true),
        };

        Spec {
            name,
            width,
            alignment,
            scaled,
        }
    }
}

/// The fields of procps-ng's default window in their order, and for each
/// field whether the window shows it (`DEF_FIELDS`). The window shows 11 of
/// the first 17 fields. procps-ng's other fields follow in procps-ng's order,
/// and then the Darwin fields, and the window shows none of them.
pub(crate) fn default_fields() -> Vec<(Field, bool)> {
    use Field::{
        Command, Cpu, Euser, LastCpu, Memory, Nice, Pid, Ppid, Priority, Resident, Shared, State,
        Tgid, Threads, TimeHundredths, Virtual, Wchan,
    };

    let first = [
        (Pid, true),
        (Ppid, false),
        (Tgid, false),
        (Euser, true),
        (Priority, true),
        (Nice, true),
        (Virtual, true),
        (Resident, true),
        (Shared, false),
        (Cpu, true),
        (Memory, true),
        (TimeHundredths, true),
        (Threads, false),
        (LastCpu, false),
        (State, true),
        (Wchan, false),
        (Command, true),
    ];
    let rest = Field::ALL
        .into_iter()
        .filter(|field| !first.iter().any(|(listed, _)| listed == field))
        .map(|field| (field, false));

    first.into_iter().chain(rest).collect()
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::{Field, default_fields};

    #[test]
    fn every_field_has_a_distinct_name() {
        let mut names: Vec<&str> = Field::ALL.iter().map(|field| field.spec().name).collect();
        names.sort_unstable();
        names.dedup();

        assert_eq!(names.len(), Field::ALL.len());
    }

    #[test]
    fn a_field_is_found_by_its_exact_name() {
        assert_eq!(
            [b"%CPU".as_slice(), b"COMMAND", b"FOOT", b"cpu", b"TIME"].map(Field::named),
            [
                Some(Field::Cpu),
                Some(Field::Command),
                Some(Field::Footprint),
                None,
                Some(Field::Time),
            ]
        );
    }

    #[test]
    fn the_default_window_shows_procps_ng_s_fields() {
        let fields = default_fields();
        let shown: Vec<&str> = fields
            .iter()
            .filter(|(_, shown)| *shown)
            .map(|(field, _)| field.spec().name)
            .collect();

        assert_eq!(
            (shown, fields.len()),
            (
                vec![
                    "PID", "USER", "PR", "NI", "VIRT", "RES", "%CPU", "%MEM", "TIME+", "S",
                    "COMMAND"
                ],
                Field::ALL.len()
            )
        );
    }
}
