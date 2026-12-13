// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
// SPDX-FileCopyrightText: 2015-2024 Craig Small <csmall@dropbear.xyz>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.7 src/top/top.c (`task_show`), and from the
// parts of library/pids.c that give the values and their sort types.
// Zero suppression follows procps-ng v4.0.8 src/top/top.c (`task_show`,
// `make_num`, `scale_mem`, `scale_num`, `scale_pcnt` and `scale_tics`).

use std::{
    collections::HashMap,
    ffi::OsString,
    os::unix::ffi::{OsStrExt, OsStringExt},
    rc::Rc,
};

use darwin_proc::{Pid, Status, TaskMemory};
use procps_core::{Charset, LinuxTask, Process};

use crate::{
    sort_value::Value,
    top::{
        fields::Field,
        options::{Scale, WindowFlags},
        sample::Delta,
        text::{self, TimeUnit},
    },
    values::{
        self, Frame, architecture, counters, cpu_ticks, cpu_ticks_with_children,
        energy_millijoules, executable, major_faults, minor_faults, open_files, resources, sizes,
        supplementary_gids, supplementary_groups, task_info, terminal, unique_size, utilization,
        utilization_with_children,
    },
};

/// What the values of a frame's rows depend on, apart from the task.
pub(crate) struct Settings {
    /// The window's flags.
    pub(crate) flags: WindowFlags,
    /// The unit of the memory sizes (`task_mscale`).
    pub(crate) scale: Scale,
    /// Leave zero scaled values and a zero nice value blank.
    pub(crate) zero_suppress: bool,
    /// The minimum unit of the time fields (`Tics_scaled`).
    pub(crate) time_unit: TimeUnit,
    /// The factor that turns ticks into `%CPU` (`Frame_etscale`).
    pub(crate) cpu_scale: f32,
    /// The highest `%CPU` (`Cpu_pmax`).
    pub(crate) cpu_maximum: f32,
    /// The installed memory in KiB, for `%MEM`.
    pub(crate) memory_total: Option<u64>,
}

/// A task of the frame with its deltas and its level in the forest view.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Row<'a> {
    /// The task.
    pub(crate) task: LinuxTask<'a>,
    /// What the task used since the previous frame.
    pub(crate) delta: Delta,
    /// The depth of the task in the forest view (`eu_TREE_LVL`).
    pub(crate) level: usize,
}

/// The ticks that the time fields show, with `-S` the cumulative ones.
fn shown_ticks(task: &LinuxTask<'_>, flags: WindowFlags) -> Option<u64> {
    if flags.contains(WindowFlags::SHOW_CTIMES) {
        cpu_ticks_with_children(task)
    } else {
        cpu_ticks(task)
    }
}

/// The virtual and resident sizes of `process` in KiB.
fn sizes_kib(process: &Process) -> Option<(u64, u64)> {
    sizes(process).map(|(virtual_size, resident)| (virtual_size >> 10, resident >> 10))
}

/// Whether `process` has no memory, as a zombie has none.
fn has_no_memory(process: &Process) -> bool {
    process.info.status == Status::Zombie
}

/// The code size of `process` in KiB (`MEM_CODE`): the executable regions
/// outside the submaps.
fn code_kib(process: &Process) -> Option<u64> {
    if has_no_memory(process) {
        return Some(0);
    }

    process
        .linux_sizes()
        .text
        .and_then(|size| size.available().copied())
        .map(|size| size >> 10)
}

/// The data and stack size of `process` in KiB (`MEM_DATA`): the private
/// writable regions outside the submaps.
fn data_kib(process: &Process) -> Option<u64> {
    if has_no_memory(process) {
        return Some(0);
    }

    process
        .linux_sizes()
        .data_and_stack
        .and_then(|size| size.available().copied())
        .map(|size| size >> 10)
}

/// The resident anonymous memory of `memory` (`RssAnon`). Linux counts the
/// pages after `MADV_FREE` in `RssAnon` until it reclaims them, so the
/// reusable pages count too.
const fn resident_anonymous(memory: &TaskMemory) -> u64 {
    memory.internal + memory.reusable
}

/// A size in KiB from the memory kinds of `process`: `SWAP`, `RSan` or
/// `RSfd` (`VM_SWAP`, `VM_RSS_ANON` or `VM_RSS_FILE`). A zombie has no memory.
fn task_memory_kib(process: &Process, size: fn(&TaskMemory) -> u64) -> Option<u64> {
    if has_no_memory(process) {
        return Some(0);
    }

    process
        .task_memory
        .as_ref()
        .and_then(procps_core::Field::available)
        .map(|memory| size(memory) >> 10)
}

/// The resident and the compressed memory of `process` in KiB (`VM_USED`).
fn used_kib(process: &Process) -> Option<u64> {
    if has_no_memory(process) {
        return Some(0);
    }

    let (_, resident) = sizes_kib(process)?;

    Some(resident + task_memory_kib(process, |memory| memory.compressed)?)
}

/// Escaped arguments, shared by the sort keys and cells of one frame.
#[derive(Default)]
pub(crate) struct CommandLines(HashMap<Pid, Rc<OsString>>);

impl CommandLines {
    pub(crate) fn get(&mut self, task: &LinuxTask<'_>, charset: Charset) -> Rc<OsString> {
        let process = task.process();
        if let Some(procps_core::Field::Available(arguments)) = &process.arguments
            && !arguments.is_empty()
        {
            return Rc::clone(
                self.0
                    .entry(process.info.pid)
                    .or_insert_with(|| Rc::new(process.linux_command_line(charset))),
            );
        }
        // The fallback includes the thread's own name, so threads of the
        // same process cannot share a cached fallback.
        Rc::new(task.command_line(charset))
    }

    fn for_cell(&mut self, task: &LinuxTask<'_>, charset: Charset) -> Rc<OsString> {
        if task.thread().is_some() {
            return self.get(task, charset);
        }
        // No other row needs a process cell's arguments. Consume its sort
        // key, or escape on demand without retaining every process's line.
        self.0
            .remove(&task.process().info.pid)
            .unwrap_or_else(|| Rc::new(task.command_line(charset)))
    }
}

/// The command name or command line of `row`, with the forest view's
/// indentation (`forest_display`). Only the unindented line is shared.
fn command(
    context: &Frame<'_>,
    row: &Row<'_>,
    flags: WindowFlags,
    lines: &mut CommandLines,
) -> Rc<OsString> {
    let charset = context.charset;
    let which = if flags.contains(WindowFlags::SHOW_CMDLIN) {
        lines.for_cell(&row.task, charset)
    } else {
        Rc::new(row.task.command(charset))
    };
    if !flags.contains(WindowFlags::SHOW_FOREST) || row.level == 0 {
        return which;
    }
    let prefix = if row.level > 100 {
        format!("{:>400}", " +  ")
    } else {
        format!("{:>width$}", " `- ", width = 4 * row.level)
    };
    let mut indented = OsString::from(prefix);
    indented.push(which.as_os_str());
    Rc::new(indented)
}

/// The `%CPU` of `row`, which procps-ng limits to 100% for each thread and to
/// [`Settings::cpu_maximum`].
fn cpu(row: &Row<'_>, settings: &Settings) -> Option<f32> {
    #[expect(
        clippy::cast_precision_loss,
        reason = "procps-ng converts the ticks to a float"
    )]
    let mut cpu = row.delta.ticks? as f32 * settings.cpu_scale;

    if let Some(threads) = row.task.process().thread_count().filter(|&count| count > 0) {
        #[expect(
            clippy::cast_precision_loss,
            reason = "procps-ng compares with a double"
        )]
        let limit = 100.0 * threads as f64;

        if f64::from(cpu) > limit {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "procps-ng stores the limit in a float"
            )]
            let limited = limit as f32;

            cpu = limited;
        }
    }

    Some(cpu.min(settings.cpu_maximum))
}

/// A value that macOS lacks, or that the source could not read, in a column.
fn dash(width: usize, right: bool) -> Vec<u8> {
    text::text(b"-", width, right)
}

/// `value` in a column, or a dash.
fn or_dash(value: Option<Vec<u8>>, width: usize, right: bool) -> Vec<u8> {
    value.unwrap_or_else(|| dash(width, right))
}

/// The cell of `field` for `row` in a column of `width`, with the space that
/// follows it, as procps-ng's `task_show` makes it.
#[expect(
    clippy::too_many_lines,
    reason = "one arm for each of procps-ng's cases keeps the table readable"
)]
pub(crate) fn cell(
    field: Field,
    row: &Row<'_>,
    width: usize,
    context: &mut Frame<'_>,
    settings: &Settings,
    lines: &mut CommandLines,
) -> Vec<u8> {
    let task = &row.task;
    let process = task.process();
    let info = &process.info;
    let credentials = &info.credentials;
    let numbers = settings.flags.contains(WindowFlags::SHOW_JRNUMS);
    let strings = settings.flags.contains(WindowFlags::SHOW_JRSTRS);
    let blank = || text::justify(b"", width, numbers);
    let percentage = |value: f32, extra| {
        if settings.zero_suppress && value <= 0.0 {
            blank()
        } else {
            text::percentage(value, width, numbers, extra)
        }
    };
    let number = |value: Option<i64>| {
        or_dash(
            value.map(|value| text::number(value, width, numbers)),
            width,
            numbers,
        )
    };
    // procps-ng scales only some memory fields with `-e`, and shows the
    // others, such as `nDRT`, in KiB.
    let scale = if field.spec().scaled {
        settings.scale
    } else {
        Scale::Kibibytes
    };
    #[expect(
        clippy::cast_precision_loss,
        reason = "procps-ng converts the KiB to a float"
    )]
    let memory = |kibibytes: Option<u64>| {
        if settings.zero_suppress && kibibytes == Some(0) {
            return blank();
        }
        or_dash(
            kibibytes.map(|kibibytes| text::memory(scale, kibibytes as f32, width, numbers)),
            width,
            numbers,
        )
    };
    let count = |value: Option<f64>| {
        or_dash(
            value.map(|value| {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "procps-ng passes the count as a float"
                )]
                let value = value as f32;

                if settings.zero_suppress && value <= 0.0 {
                    blank()
                } else {
                    text::count(value, width, numbers)
                }
            }),
            width,
            numbers,
        )
    };
    let unsigned = |value: Option<u64>| {
        #[expect(
            clippy::cast_precision_loss,
            reason = "procps-ng converts the count to a float"
        )]
        let value = value.map(|value| value as f64);

        value
    };
    let time = |ticks: Option<u64>, unit: TimeUnit| {
        if settings.zero_suppress && ticks == Some(0) {
            return blank();
        }
        or_dash(
            ticks.map(|ticks| text::time(ticks, width, numbers, unit.max(settings.time_unit))),
            width,
            numbers,
        )
    };
    let id = |id: u32| text::number(i64::from(id), width, numbers);

    match field {
        Field::State => text::character(
            u8::try_from(task.state_letter().unwrap_or('-')).unwrap_or(b'-'),
            width,
            strings,
        ),
        Field::Pid => text::number(task.id(), width, numbers),
        Field::Ppid => text::number(i64::from(info.ppid.as_raw()), width, numbers),
        Field::Pgrp => text::number(i64::from(info.pgid.as_raw()), width, numbers),
        Field::Tgid => text::number(i64::from(info.pid.as_raw()), width, numbers),
        Field::Sid => number(
            context
                .session(process)
                .map(|session| i64::from(session.as_raw())),
        ),
        Field::Tpgid => text::number(
            i64::from(
                info.terminal
                    .map_or(-1, |terminal| terminal.foreground_group.as_raw()),
            ),
            width,
            numbers,
        ),
        Field::Threads => number(
            process
                .thread_count()
                .map(|count| i64::try_from(count).unwrap_or(i64::MAX)),
        ),
        Field::Nice if settings.zero_suppress && info.nice == 0 => blank(),
        Field::Nice => text::number(i64::from(info.nice), width, numbers),
        Field::Priority => {
            let priority = task.linux_priority().priority;

            if (-99..=999).contains(&priority) {
                text::number(i64::from(priority), width, numbers)
            } else {
                text::text(b"rt", width, numbers)
            }
        }
        Field::Cpu => or_dash(
            cpu(row, settings).map(|cpu| percentage(cpu, false)),
            width,
            numbers,
        ),
        Field::Utilization | Field::UtilizationWithChildren => {
            let utilization = if field == Field::Utilization {
                utilization(context, task)
            } else {
                utilization_with_children(context, task)
            };

            or_dash(
                utilization.map(|utilization| {
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "procps-ng passes the double as a float"
                    )]
                    let utilization = utilization as f32;

                    percentage(utilization, true)
                }),
                width,
                numbers,
            )
        }
        Field::Euid => id(credentials.euid.as_raw()),
        Field::Ruid => id(credentials.ruid.as_raw()),
        Field::Suid => id(credentials.svuid.as_raw()),
        Field::Egid => id(credentials.egid.as_raw()),
        Field::Virtual => memory(sizes_kib(process).map(|(virtual_size, _)| virtual_size)),
        Field::Resident | Field::SmapsResident => {
            memory(sizes_kib(process).map(|(_, resident)| resident))
        }
        Field::Code => memory(code_kib(process)),
        Field::Data => memory(data_kib(process)),
        Field::DirtyPages => memory(Some(0)),
        Field::Swap => memory(task_memory_kib(process, |memory| memory.compressed)),
        Field::Used => memory(used_kib(process)),
        Field::ResidentAnonymous => memory(task_memory_kib(process, resident_anonymous)),
        Field::ResidentFile => memory(task_memory_kib(process, |memory| memory.external)),
        Field::Unique => memory(unique_size(process)),
        Field::ResidentLocked => {
            memory(resources(process).map(|resources| resources.wired_size >> 10))
        }
        Field::Footprint => {
            memory(resources(process).map(|resources| resources.physical_footprint >> 10))
        }
        Field::MaxFootprint => {
            memory(resources(process).map(|resources| resources.peak_physical_footprint >> 10))
        }
        Field::MajorFaults => count(unsigned(major_faults(task))),
        Field::MinorFaults => count(unsigned(minor_faults(task))),
        Field::MajorFaultsDelta => count(row.delta.major_faults.map(f64::from)),
        Field::MinorFaultsDelta => count(row.delta.minor_faults.map(f64::from)),
        Field::OpenFiles => count(unsigned(
            open_files(process).map(|count| u64::try_from(count).unwrap_or(u64::MAX)),
        )),
        Field::ReadBytes => count(unsigned(
            counters(process).map(|counters| counters.disk_bytes_read),
        )),
        Field::WriteBytes => count(unsigned(
            counters(process).map(|counters| counters.disk_bytes_written),
        )),
        Field::ContextSwitches => count(unsigned(
            task_info(process).map(|task| u64::from(task.context_switches)),
        )),
        Field::Cycles => count(unsigned(counters(process).map(|counters| counters.cycles))),
        Field::Instructions => count(unsigned(
            counters(process).map(|counters| counters.instructions),
        )),
        Field::Energy => count(unsigned(energy_millijoules(process))),
        Field::Memory => {
            let resident = sizes_kib(process).map(|(_, resident)| resident);

            match (resident, settings.memory_total) {
                (Some(resident), Some(total)) => {
                    #[expect(
                        clippy::cast_precision_loss,
                        reason = "procps-ng computes the percentage as a float"
                    )]
                    let percent = resident as f32 * 100.0 / total as f32;

                    percentage(percent, false)
                }
                _ => dash(width, numbers),
            }
        }
        Field::Flags => text::text(
            &text::hexadecimal(process.linux_flags(), true),
            width,
            strings,
        ),
        Field::TimeHundredths | Field::Time => {
            time(shown_ticks(task, settings.flags), TimeUnit::Seconds)
        }
        Field::Started => time(Some(context.clock.tick(info.start_time)), TimeUnit::Minutes),
        Field::Elapsed => {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "procps-ng converts the ticks to an unsigned long long"
            )]
            let ticks = (values::elapsed(context, process) * 100.0) as u64;

            time(Some(ticks), TimeUnit::Hours)
        }
        Field::Class => text::text(task.linux_priority().class().as_bytes(), width, strings),
        Field::Tty => text::text(&terminal(process, false), width, strings),
        Field::Architecture => text::text(architecture(process), width, strings),
        Field::Euser => {
            let name = context.names.user(credentials.euid.as_raw()).to_vec();

            text::wide_text(&name, width, strings)
        }
        Field::Ruser => {
            let name = context.names.user(credentials.ruid.as_raw()).to_vec();

            text::wide_text(&name, width, strings)
        }
        Field::Suser => {
            let name = context.names.user(credentials.svuid.as_raw()).to_vec();

            text::wide_text(&name, width, strings)
        }
        Field::Egroup => {
            let name = context.names.group(credentials.egid.as_raw()).to_vec();

            text::wide_text(&name, width, strings)
        }
        Field::Environment => text::wide_text(
            process.linux_environment_line(context.charset).as_bytes(),
            width,
            strings,
        ),
        Field::Executable => text::wide_text(&executable(context, process), width, strings),
        Field::SupplementaryGroups => {
            let groups = supplementary_groups(context, process);

            text::wide_text(&groups, width, strings)
        }
        Field::SupplementaryGids => text::text(&supplementary_gids(process), width, strings),
        Field::Command => text::wide_text(
            command(context, row, settings.flags, lines).as_bytes(),
            width,
            strings,
        ),
        Field::Wchan | Field::Lxc | Field::Docker => dash(width, strings),
        Field::Cgroups | Field::CgroupName => text::wide_text(b"-", width, strings),
        // These show Linux concepts that macOS lacks: the processor and NUMA
        // node that the task last ran on, autogroups, the OOM killer, the
        // login user ID, namespaces and proportional sizes. The others are
        // Linux's shared memory sizes and its counts of read and write calls,
        // for which the tools have no Darwin source.
        Field::LastCpu
        | Field::NumaNode
        | Field::AutogroupId
        | Field::AutogroupNice
        | Field::OomAdjustment
        | Field::OomScore
        | Field::LoginId
        | Field::NamespaceIpc
        | Field::NamespaceMount
        | Field::NamespaceNet
        | Field::NamespacePid
        | Field::NamespaceUser
        | Field::NamespaceUts
        | Field::NamespaceCgroup
        | Field::NamespaceTime
        | Field::Shared
        | Field::ResidentShared
        | Field::Proportional
        | Field::ProportionalAnonymous
        | Field::ProportionalFile
        | Field::ProportionalShared
        | Field::ReadOperations
        | Field::WriteOperations => dash(width, numbers),
    }
}

/// The value that procps-ng sorts `row` by for `field`: the value of the
/// field's item in procps-ng's library (`Fieldstab[].item`), with the
/// comparison for its type.
#[expect(
    clippy::too_many_lines,
    reason = "one arm for each of procps-ng's items keeps the table readable"
)]
pub(crate) fn sort_value(
    field: Field,
    row: &Row<'_>,
    context: &mut Frame<'_>,
    flags: WindowFlags,
) -> Value {
    let task = &row.task;
    let process = task.process();
    let info = &process.info;
    let credentials = &info.credentials;
    let signed = |value: Option<i64>| value.map_or(Value::Missing, Value::Signed);
    let unsigned = |value: Option<u64>| value.map_or(Value::Missing, Value::Unsigned);
    let name = |name: &[u8]| Value::Text(name.to_vec());

    match field {
        Field::Pid => Value::Unsigned(task.id()),
        Field::Ppid => Value::Signed(i64::from(info.ppid.as_raw())),
        Field::Pgrp => Value::Signed(i64::from(info.pgid.as_raw())),
        Field::Tgid => Value::Signed(i64::from(info.pid.as_raw())),
        Field::Sid => signed(
            context
                .session(process)
                .map(|session| i64::from(session.as_raw())),
        ),
        Field::Tpgid => Value::Signed(i64::from(
            info.terminal
                .map_or(-1, |terminal| terminal.foreground_group.as_raw()),
        )),
        Field::Threads => signed(
            process
                .thread_count()
                .and_then(|count| i64::try_from(count).ok()),
        ),
        Field::Nice => Value::Signed(i64::from(info.nice)),
        Field::Priority => Value::Signed(i64::from(task.linux_priority().priority)),
        Field::State => Value::Signed(i64::from(u32::from(task.state_letter().unwrap_or('-')))),
        Field::Euid => Value::Unsigned(u64::from(credentials.euid.as_raw())),
        Field::Ruid => Value::Unsigned(u64::from(credentials.ruid.as_raw())),
        Field::Suid => Value::Unsigned(u64::from(credentials.svuid.as_raw())),
        Field::Egid => Value::Unsigned(u64::from(credentials.egid.as_raw())),
        Field::Euser => name(context.names.user(credentials.euid.as_raw())),
        Field::Ruser => name(context.names.user(credentials.ruid.as_raw())),
        Field::Suser => name(context.names.user(credentials.svuid.as_raw())),
        Field::Egroup => name(context.names.group(credentials.egid.as_raw())),
        Field::Tty => Value::Version(terminal(process, false)),
        Field::Cpu => unsigned(row.delta.ticks.map(u64::from)),
        Field::Time | Field::TimeHundredths => unsigned(shown_ticks(task, flags)),
        Field::Memory | Field::Resident | Field::SmapsResident => {
            unsigned(sizes_kib(process).map(|(_, resident)| resident))
        }
        Field::Virtual => unsigned(sizes_kib(process).map(|(virtual_size, _)| virtual_size)),
        Field::Code => unsigned(code_kib(process)),
        Field::Data => unsigned(data_kib(process)),
        Field::Unique => unsigned(unique_size(process)),
        Field::Swap => unsigned(task_memory_kib(process, |memory| memory.compressed)),
        Field::Used => unsigned(used_kib(process)),
        Field::ResidentAnonymous => unsigned(task_memory_kib(process, resident_anonymous)),
        Field::ResidentFile => unsigned(task_memory_kib(process, |memory| memory.external)),
        Field::ResidentLocked => {
            unsigned(resources(process).map(|resources| resources.wired_size >> 10))
        }
        Field::Footprint => {
            unsigned(resources(process).map(|resources| resources.physical_footprint >> 10))
        }
        Field::MaxFootprint => {
            unsigned(resources(process).map(|resources| resources.peak_physical_footprint >> 10))
        }
        Field::MajorFaults => unsigned(major_faults(task)),
        Field::MinorFaults => unsigned(minor_faults(task)),
        Field::MajorFaultsDelta => signed(row.delta.major_faults.map(i64::from)),
        Field::MinorFaultsDelta => signed(row.delta.minor_faults.map(i64::from)),
        Field::OpenFiles => signed(open_files(process).and_then(|count| i64::try_from(count).ok())),
        Field::ReadBytes => unsigned(counters(process).map(|counters| counters.disk_bytes_read)),
        Field::WriteBytes => {
            unsigned(counters(process).map(|counters| counters.disk_bytes_written))
        }
        Field::ContextSwitches => {
            unsigned(task_info(process).map(|task| u64::from(task.context_switches)))
        }
        Field::Cycles => unsigned(counters(process).map(|counters| counters.cycles)),
        Field::Instructions => unsigned(counters(process).map(|counters| counters.instructions)),
        Field::Energy => unsigned(energy_millijoules(process)),
        Field::Flags => Value::Unsigned(process.linux_flags()),
        // `window` sorts full command lines by their shared strings.
        Field::Command => Value::Text(task.command(context.charset).into_vec()),
        Field::Environment => Value::Text(
            process
                .linux_environment_line(context.charset)
                .as_bytes()
                .to_vec(),
        ),
        Field::Executable => Value::Text(executable(context, process)),
        Field::SupplementaryGids => Value::Text(supplementary_gids(process)),
        Field::SupplementaryGroups => Value::Text(supplementary_groups(context, process)),
        Field::Started => Value::Unsigned(context.clock.tick(info.start_time)),
        Field::Elapsed => Value::Real(values::elapsed(context, process)),
        Field::Utilization => utilization(context, task).map_or(Value::Missing, Value::Real),
        Field::UtilizationWithChildren => {
            utilization_with_children(context, task).map_or(Value::Missing, Value::Real)
        }
        Field::Class => Value::Text(task.linux_priority().class().as_bytes().to_vec()),
        Field::Architecture => Value::Text(architecture(process).to_vec()),
        // procps-ng's item for `nDRT` is `PIDS_noop`, which every task has
        // in common.
        Field::DirtyPages => Value::Same,
        Field::Wchan
        | Field::Cgroups
        | Field::CgroupName
        | Field::Lxc
        | Field::Docker
        | Field::LastCpu
        | Field::NumaNode
        | Field::AutogroupId
        | Field::AutogroupNice
        | Field::OomAdjustment
        | Field::OomScore
        | Field::LoginId
        | Field::NamespaceIpc
        | Field::NamespaceMount
        | Field::NamespaceNet
        | Field::NamespacePid
        | Field::NamespaceUser
        | Field::NamespaceUts
        | Field::NamespaceCgroup
        | Field::NamespaceTime
        | Field::Shared
        | Field::ResidentShared
        | Field::Proportional
        | Field::ProportionalAnonymous
        | Field::ProportionalFile
        | Field::ProportionalShared
        | Field::ReadOperations
        | Field::WriteOperations => Value::Missing,
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use procps_core::Process;
    use rstest::rstest;

    use super::{CommandLines, Row, Settings, command, sort_value};
    use crate::{
        sort_value::Value,
        system::testing::system,
        top::{
            fields::{Field, PID_WIDTH, Width},
            options::{Scale, WindowFlags},
            sample::{
                Delta,
                tests::{busy, snapshot, system as host},
            },
            text::TimeUnit,
        },
        values::{Frame, tests::frame},
    };

    /// One isolated cell, with no other rows sharing its command line.
    fn cell(
        field: Field,
        row: &Row<'_>,
        width: usize,
        context: &mut Frame<'_>,
        settings: &Settings,
    ) -> Vec<u8> {
        super::cell(
            field,
            row,
            width,
            context,
            settings,
            &mut CommandLines::default(),
        )
    }

    #[rstest]
    #[case::pid(Field::Pid, "   10 ")]
    #[case::parent(Field::Ppid, "    1 ")]
    #[case::user_id(Field::Euid, "  501 ")]
    #[case::user(Field::Euser, "laney    ")]
    #[case::group(Field::Egroup, "staff    ")]
    #[case::priority(Field::Priority, " 20 ")]
    #[case::nice(Field::Nice, "  0 ")]
    #[case::threads(Field::Threads, "  1 ")]
    #[case::last_processor(Field::LastCpu, " - ")]
    #[case::cpu(Field::Cpu, " 15.0 ")]
    #[case::time(Field::Time, "  0:00 ")]
    #[case::time_hundredths(Field::TimeHundredths, "  0:00.50 ")]
    #[case::memory(Field::Memory, "  0.1 ")]
    #[case::virtual_size(Field::Virtual, " 400.0g ")]
    #[case::swap(Field::Swap, "  2.0m ")]
    #[case::used(Field::Used, " 14.0m ")]
    #[case::resident_anonymous(Field::ResidentAnonymous, "  8.0m ")]
    #[case::resident_file(Field::ResidentFile, "  4.0m ")]
    #[case::resident_shared(Field::ResidentShared, "     - ")]
    #[case::shared(Field::Shared, "     - ")]
    #[case::resident(Field::Resident, " 12.0m ")]
    #[case::code_without_regions(Field::Code, "     - ")]
    #[case::major_faults(Field::MajorFaults, "  10 ")]
    #[case::minor_faults(Field::MinorFaults, "  90 ")]
    #[case::major_delta(Field::MajorFaultsDelta, "  2 ")]
    #[case::minor_delta(Field::MinorFaultsDelta, " 28 ")]
    #[case::dirty_pages(Field::DirtyPages, "   0 ")]
    #[case::state(Field::State, "S ")]
    #[case::flags(Field::Flags, "........ ")]
    #[case::class(Field::Class, "TS  ")]
    #[case::terminal(Field::Tty, "?        ")]
    #[case::foreground_group(Field::Tpgid, "   -1 ")]
    #[case::session(Field::Sid, "    - ")]
    #[case::thread_group(Field::Tgid, "   10 ")]
    #[case::started(Field::Started, "   0:00 ")]
    #[case::elapsed(Field::Elapsed, "   0,00 ")]
    #[case::utilization(Field::Utilization, "50.000 ")]
    #[case::architecture(Field::Architecture, "arm64  ")]
    #[case::footprint(Field::Footprint, "  8.0m ")]
    #[case::maximum_footprint(Field::MaxFootprint, "   9.0m ")]
    #[case::context_switches(Field::ContextSwitches, "     0 ")]
    #[case::read_bytes(Field::ReadBytes, "     - ")]
    #[case::open_files(Field::OpenFiles, "  - ")]
    #[case::command(Field::Command, "[busy]            ")]
    #[case::environment(Field::Environment, "-                 ")]
    fn a_field_shows_procps_ng_s_text(#[case] field: Field, #[case] expected: &str) {
        let snapshot = snapshot(1.0, vec![busy(10, 50, 100, 10)], host(&[]));
        let system = system();
        let mut context = frame(&snapshot, &system);
        let settings = Settings {
            flags: WindowFlags::DEFAULT,
            scale: Scale::Mebibytes,
            zero_suppress: false,
            time_unit: TimeUnit::Seconds,
            cpu_scale: 0.5,
            cpu_maximum: 999.9,
            memory_total: Some(16 << 20),
        };
        let row = Row {
            task: snapshot.processes[0].linux_task(),
            delta: Delta {
                ticks: Some(30),
                major_faults: Some(2),
                minor_faults: Some(28),
            },
            level: 0,
        };
        let width = match field.spec().width {
            Width::Fixed(width) | Width::Widenable(width) => width,
            Width::Pid => PID_WIDTH,
            Width::Processor => 2,
            Width::Variable => 17,
        };

        assert_eq!(
            String::from_utf8_lossy(&cell(field, &row, width, &mut context, &settings)),
            expected
        );
    }

    /// The cell of `field` for `busy(10, 50, ...)` with 2 seconds of reaped
    /// children and a thread with 0.2 seconds, as a process or as the
    /// thread, with `flags`.
    fn cumulative(field: Field, thread: bool, flags: WindowFlags) -> String {
        let mut process = busy(10, 50, 0, 0);
        let mut first = procps_core::testing::thread(7, b"", darwin_proc::RunState::Waiting);
        first.user_time = std::time::Duration::from_millis(200);
        process.threads = Some(procps_core::Field::Available(vec![first]));

        if let Some(usage) = &mut process.usage
            && let procps_core::Field::Available(resources) = &mut usage.resources
        {
            resources.children_user_time = std::time::Duration::from_millis(1_500);
            resources.children_system_time = std::time::Duration::from_millis(500);
        }

        let snapshot = snapshot(1.0, vec![process], host(&[]));
        let system = system();
        let mut context = frame(&snapshot, &system);
        let settings = Settings {
            flags,
            scale: Scale::Mebibytes,
            zero_suppress: false,
            time_unit: TimeUnit::Seconds,
            cpu_scale: 1.0,
            cpu_maximum: 99.9,
            memory_total: None,
        };
        let task = if thread {
            snapshot.processes[0].linux_tasks()[0]
        } else {
            snapshot.processes[0].linux_task()
        };
        let row = Row {
            task,
            delta: Delta::default(),
            level: 0,
        };

        String::from_utf8_lossy(&cell(field, &row, 9, &mut context, &settings)).into_owned()
    }

    #[rstest]
    #[case::process(false, WindowFlags::DEFAULT, "  0:00.50 ")]
    #[case::process_with_children(false, WindowFlags::DEFAULT | WindowFlags::SHOW_CTIMES, "  0:02.50 ")]
    #[case::thread(true, WindowFlags::DEFAULT, "  0:00.20 ")]
    #[case::thread_with_children(true, WindowFlags::DEFAULT | WindowFlags::SHOW_CTIMES, "  0:02.20 ")]
    fn cumulative_times_add_the_process_s_reaped_children(
        #[case] thread: bool,
        #[case] flags: WindowFlags,
        #[case] expected: &str,
    ) {
        assert_eq!(cumulative(Field::TimeHundredths, thread, flags), expected);
    }

    #[test]
    fn a_process_cell_releases_its_command_line_after_sorting() {
        let mut process = busy(10, 0, 0, 0);
        process.arguments = Some(procps_core::Field::Available(vec!["example".into()]));
        let snapshot = snapshot(1.0, vec![process], host(&[]));
        let system = system();
        let context = frame(&snapshot, &system);
        let row = Row {
            task: snapshot.processes[0].linux_task(),
            delta: Delta::default(),
            level: 0,
        };
        let mut lines = CommandLines::default();
        let sorted = lines.get(&row.task, context.charset);
        let shown = command(&context, &row, WindowFlags::DEFAULT, &mut lines);
        assert!(std::rc::Rc::ptr_eq(&sorted, &shown));
        assert!(lines.0.is_empty());
    }

    #[test]
    fn the_sort_and_thread_cells_share_one_escaped_command_line() {
        let mut process = busy(10, 0, 0, 0);
        process.arguments = Some(procps_core::Field::Available(vec![
            "example".into(),
            "one".into(),
        ]));
        process.threads = Some(procps_core::Field::Available(vec![
            procps_core::testing::thread(7, b"", darwin_proc::RunState::Waiting),
            procps_core::testing::thread(8, b"second", darwin_proc::RunState::Waiting),
        ]));
        let tasks = process.linux_tasks();
        let mut lines = CommandLines::default();
        let first = lines.get(&tasks[0], procps_core::Charset::Utf8);
        let second = lines.get(&tasks[1], procps_core::Charset::Utf8);
        assert!(std::rc::Rc::ptr_eq(&first, &second));
        assert_eq!(first.as_os_str(), "example one");
    }

    #[rstest]
    #[case::top(0, "busy")]
    #[case::child(1, " `- busy")]
    #[case::deepest_indented(100, &format!("{:>400}busy", " `- "))]
    #[case::too_deep(101, &format!("{:>400}busy", " +  "))]
    fn the_forest_view_indents_a_command_by_its_level(
        #[case] level: usize,
        #[case] expected: &str,
    ) {
        let snapshot = snapshot(1.0, vec![busy(10, 0, 0, 0)], host(&[]));
        let system = system();
        let context = frame(&snapshot, &system);
        let flags = WindowFlags::DEFAULT - WindowFlags::SHOW_CMDLIN;
        let row = Row {
            task: snapshot.processes[0].linux_task(),
            delta: Delta::default(),
            level,
        };

        assert_eq!(
            command(&context, &row, flags, &mut CommandLines::default()).to_string_lossy(),
            expected
        );
    }

    #[rstest]
    #[case::priority(Field::Priority, 3, "-51 ")]
    #[case::nice(Field::Nice, 3, "  0 ")]
    #[case::class(Field::Class, 3, "RR  ")]
    #[case::major_faults(Field::MajorFaults, 4, "   - ")]
    #[case::minor_faults(Field::MinorFaults, 4, "   - ")]
    fn a_thread_row_shows_the_thread_s_priority_and_no_faults(
        #[case] field: Field,
        #[case] width: usize,
        #[case] expected: &str,
    ) {
        let snapshot = snapshot(1.0, vec![threaded(false)], host(&[]));
        let system = system();
        let mut context = frame(&snapshot, &system);
        let settings = Settings {
            flags: WindowFlags::DEFAULT,
            scale: Scale::Mebibytes,
            zero_suppress: false,
            time_unit: TimeUnit::Seconds,
            cpu_scale: 1.0,
            cpu_maximum: 99.9,
            memory_total: None,
        };
        let row = Row {
            task: snapshot.processes[0].linux_tasks()[0],
            delta: Delta::default(),
            level: 0,
        };

        assert_eq!(
            String::from_utf8_lossy(&cell(field, &row, width, &mut context, &settings)),
            expected
        );
    }

    /// `busy(10, ...)` with one thread, which has the round-robin policy and
    /// the base priority 50, as a zombie if `zombie` is set.
    fn threaded(zombie: bool) -> Process {
        let mut process = busy(10, 0, 100, 10);
        let mut first = procps_core::testing::thread(7, b"", darwin_proc::RunState::Waiting);
        first.policy = darwin_proc::SchedulingPolicy::RoundRobin;
        first.base_priority = 50;
        process.threads = Some(procps_core::Field::Available(vec![first]));

        if zombie {
            process.info.status = darwin_proc::Status::Zombie;
        }

        process
    }

    #[rstest]
    #[case::swap(Field::Swap, "  0.0m ")]
    #[case::used(Field::Used, "  0.0m ")]
    #[case::resident_anonymous(Field::ResidentAnonymous, "  0.0m ")]
    #[case::resident_file(Field::ResidentFile, "  0.0m ")]
    fn a_zombie_has_no_memory_of_any_kind(#[case] field: Field, #[case] expected: &str) {
        let snapshot = snapshot(1.0, vec![threaded(true)], host(&[]));
        let system = system();
        let mut context = frame(&snapshot, &system);
        let settings = Settings {
            flags: WindowFlags::DEFAULT,
            scale: Scale::Mebibytes,
            zero_suppress: false,
            time_unit: TimeUnit::Seconds,
            cpu_scale: 1.0,
            cpu_maximum: 99.9,
            memory_total: None,
        };
        let row = Row {
            task: snapshot.processes[0].linux_task(),
            delta: Delta::default(),
            level: 0,
        };

        assert_eq!(
            String::from_utf8_lossy(&cell(field, &row, 6, &mut context, &settings)),
            expected
        );
    }

    #[rstest]
    #[case::resident_anonymous(Field::ResidentAnonymous, false, Value::Unsigned(8 << 10))]
    #[case::resident_file(Field::ResidentFile, false, Value::Unsigned(4 << 10))]
    #[case::swap(Field::Swap, false, Value::Unsigned(2 << 10))]
    #[case::used(Field::Used, false, Value::Unsigned(14 << 10))]
    #[case::process_priority(Field::Priority, false, Value::Signed(20))]
    #[case::thread_priority(Field::Priority, true, Value::Signed(-51))]
    fn a_row_sorts_by_procps_ng_s_item(
        #[case] field: Field,
        #[case] thread: bool,
        #[case] expected: Value,
    ) {
        let snapshot = snapshot(1.0, vec![threaded(false)], host(&[]));
        let system = system();
        let mut context = frame(&snapshot, &system);
        let task = if thread {
            snapshot.processes[0].linux_tasks()[0]
        } else {
            snapshot.processes[0].linux_task()
        };
        let row = Row {
            task,
            delta: Delta::default(),
            level: 0,
        };

        assert_eq!(
            sort_value(field, &row, &mut context, WindowFlags::DEFAULT),
            expected
        );
    }

    #[rstest]
    #[case::highest_shown(98, "-99 ")]
    #[case::beyond_the_column(99, " rt ")]
    fn a_real_time_priority_beyond_the_column_is_rt(
        #[case] darwin_priority: i32,
        #[case] expected: &str,
    ) {
        let mut process = busy(10, 0, 0, 0);

        if let Some(procps_core::Field::Available(task)) =
            process.usage.as_mut().map(|usage| &mut usage.task)
        {
            task.policy = darwin_proc::SchedulingPolicy::Fifo;
            task.priority = darwin_priority;
        }

        let snapshot = snapshot(1.0, vec![process], host(&[]));
        let system = system();
        let mut context = frame(&snapshot, &system);
        let settings = Settings {
            flags: WindowFlags::DEFAULT,
            scale: Scale::Mebibytes,
            zero_suppress: false,
            time_unit: TimeUnit::Seconds,
            cpu_scale: 1.0,
            cpu_maximum: 99.9,
            memory_total: None,
        };
        let row = Row {
            task: snapshot.processes[0].linux_task(),
            delta: Delta::default(),
            level: 0,
        };

        assert_eq!(
            String::from_utf8_lossy(&cell(Field::Priority, &row, 3, &mut context, &settings)),
            expected
        );
    }

    #[test]
    fn an_empty_thread_list_does_not_cap_cpu_at_zero() {
        let mut process = busy(10, 0, 0, 0);
        process.threads = Some(procps_core::Field::Available(Vec::new()));
        let row = Row {
            task: process.linux_task(),
            delta: Delta {
                ticks: Some(30),
                ..Delta::default()
            },
            level: 0,
        };
        let settings = Settings {
            flags: WindowFlags::DEFAULT,
            scale: Scale::Mebibytes,
            zero_suppress: false,
            time_unit: TimeUnit::Seconds,
            cpu_scale: 1.0,
            cpu_maximum: 999.9,
            memory_total: None,
        };

        assert_eq!(super::cpu(&row, &settings), Some(30.0));
    }

    #[test]
    fn a_large_thread_id_is_unsigned_for_both_sorting_and_display() {
        let mut process = busy(10, 0, 0, 0);
        process.threads = Some(procps_core::Field::Available(vec![
            procps_core::testing::thread(u64::MAX, b"", darwin_proc::RunState::Waiting),
        ]));
        let snapshot = snapshot(1.0, vec![process], host(&[]));
        let system = system();
        let mut context = frame(&snapshot, &system);
        let settings = Settings {
            flags: WindowFlags::DEFAULT,
            scale: Scale::Mebibytes,
            zero_suppress: false,
            time_unit: TimeUnit::Seconds,
            cpu_scale: 1.0,
            cpu_maximum: 99.9,
            memory_total: None,
        };
        let row = Row {
            task: snapshot.processes[0].linux_tasks()[0],
            delta: Delta::default(),
            level: 0,
        };
        assert_eq!(
            (
                sort_value(Field::Pid, &row, &mut context, settings.flags),
                cell(Field::Pid, &row, PID_WIDTH, &mut context, &settings),
                cell(Field::Pid, &row, 20, &mut context, &settings),
            ),
            (
                Value::Unsigned(u64::MAX),
                b"1844+ ".to_vec(),
                b"18446744073709551615 ".to_vec()
            )
        );
    }

    #[rstest]
    #[case::limited_to_the_threads(400, 1.0, 999.9, "100.0 ")]
    #[case::just_above_the_threads(150, 1.0, 999.9, "100.0 ")]
    #[case::limited_to_the_maximum(90, 1.0, 50.0, " 50.0 ")]
    fn cpu_use_has_procps_ng_s_limits(
        #[case] ticks: u32,
        #[case] scale: f32,
        #[case] maximum: f32,
        #[case] expected: &str,
    ) {
        let snapshot = snapshot(1.0, vec![busy(10, 0, 0, 0)], host(&[]));
        let system = system();
        let mut context = frame(&snapshot, &system);
        let settings = Settings {
            flags: WindowFlags::DEFAULT,
            scale: Scale::Mebibytes,
            zero_suppress: false,
            time_unit: TimeUnit::Seconds,
            cpu_scale: scale,
            cpu_maximum: maximum,
            memory_total: None,
        };
        let row = Row {
            task: snapshot.processes[0].linux_task(),
            delta: Delta {
                ticks: Some(ticks),
                ..Delta::default()
            },
            level: 0,
        };

        assert_eq!(
            String::from_utf8_lossy(&cell(Field::Cpu, &row, 5, &mut context, &settings)),
            expected
        );
    }
}
