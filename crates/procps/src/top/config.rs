// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.8 src/top/top.h and src/top/top.c.

mod decode;
#[cfg(test)]
mod tests;

use std::{io::Write, time::Duration};

use crate::top::{
    fields::Field,
    filters::Filters,
    options::{CpuMode, Graph, Options, Scale, Window, WindowFlags},
};

const DARWIN: &[u8] = b"top's Config File (Darwin v1)";
const LINUX_FIELDS: usize = Field::Architecture as usize;
const OFFSET: u8 = b'%';
const FILTERS_BEGIN: &[u8] = b"begin: saved other filter data -------------------\n";
const FILTERS_END: &[u8] = b"end  : saved other filter data -------------------\n";

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub(super) enum Invalid {
    #[error("incompatible rcfile")]
    File,
    /// One-based, for procps-ng's diagnostic.
    #[error("window entry #{0} corrupt")]
    Window(usize),
}

/// The persistent part of a run (`RCF_t`), before the command line.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Config {
    pub(super) windows: [SavedWindow; 4],
    pub(super) current: usize,
    pub(super) alternate: bool,
    pub(super) cpu_mode: CpuMode,
    pub(super) delay: Duration,
    pub(super) summary_scale: Scale,
    pub(super) task_scale: Scale,
    pub(super) fixed_widest: i32,
    pub(super) zero_suppress: bool,
    pub(super) tics_scaled: u8,
    /// Inspection entries and unrecognised records, including their separators.
    pub(super) trailing: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SavedWindow {
    pub(super) name: Vec<u8>,
    pub(super) window: Window,
    /// Summary, messages, headings, tasks and highlighted tasks.
    pub(super) colours: [i16; 5],
    pub(super) core_types: u8,
    pub(super) cores_vs_cpus: bool,
    /// Linux `fieldscur` entries beyond `EU_MAXPFLGS`, not Darwin fields.
    pub(super) reserved: Vec<i32>,
}

impl SavedWindow {
    fn new(name: [u8; 3], window: Window, colour: i16, heading: i16) -> Self {
        Self {
            name: name.to_vec(),
            window,
            colours: [colour, colour, heading, -1, colour],
            core_types: 0,
            cores_vs_cpus: false,
            reserved: (236..=272).step_by(2).collect(),
        }
    }
}

fn alternate(sort: Field, first: &[(Field, bool)]) -> Window {
    let rest = Field::ALL
        .into_iter()
        .filter(|field| !first.iter().any(|(listed, _)| listed == field))
        .map(|field| (field, false));
    Window {
        fields: first.iter().copied().chain(rest).collect(),
        filters: Filters::default(),
        flags: WindowFlags::DEFAULT - WindowFlags::SHOW_FOREST,
        sort,
        max_tasks: 0,
        graph_cpus: Graph::Bars,
        graph_memory: Graph::Bars,
        swap_off: 0,
        double_up: 1,
        combine_cpus: 0,
    }
}

impl Default for Config {
    /// `DEF_RCFILE` with the modern defaults.
    fn default() -> Self {
        use Field::{
            Code, Command, Cpu, Data, DirtyPages, Euid, Euser, MajorFaults, Memory, MinorFaults,
            Nice, Pid, Ppid, Priority, Resident, Ruser, Shared, State, Swap, TimeHundredths, Tty,
            Virtual,
        };

        let defaults = Options::default();
        let job = alternate(
            Pid,
            &[
                (Pid, true),
                (Ppid, true),
                (TimeHundredths, true),
                (Cpu, true),
                (Memory, true),
                (Euser, false),
                (Priority, true),
                (Nice, true),
                (State, true),
                (Virtual, true),
                (Resident, true),
                (Shared, false),
                (Swap, false),
                (Euid, true),
                (Command, true),
            ],
        );
        let mem = alternate(
            Memory,
            &[
                (Pid, true),
                (Memory, true),
                (Virtual, true),
                (Swap, false),
                (Resident, true),
                (Code, true),
                (Data, true),
                (Shared, true),
                (MajorFaults, true),
                (Field::OomScore, false),
                (MinorFaults, false),
                (Field::Environment, false),
                (DirtyPages, true),
                (State, false),
                (Priority, false),
                (Nice, false),
                (Cpu, true),
                (Command, true),
            ],
        );
        let usr = alternate(
            Euser,
            &[
                (Pid, true),
                (Ppid, true),
                (Euid, true),
                (Euser, true),
                (Ruser, true),
                (Tty, true),
                (TimeHundredths, true),
                (Cpu, true),
                (Memory, true),
                (State, true),
                (Command, true),
            ],
        );
        Self {
            windows: [
                SavedWindow::new(*b"Def", defaults.window, 1, 3),
                SavedWindow::new(*b"Job", job, 6, 7),
                SavedWindow::new(*b"Mem", mem, 5, 4),
                SavedWindow::new(*b"Usr", usr, 3, 2),
            ],
            current: 0,
            alternate: false,
            cpu_mode: defaults.cpu_mode,
            delay: defaults.delay,
            summary_scale: defaults.summary_scale,
            task_scale: defaults.task_scale,
            fixed_widest: 0,
            zero_suppress: false,
            tics_scaled: 0,
            trailing: Vec::new(),
        }
    }
}

impl Config {
    pub(super) fn for_save(options: &Options, delay: Duration) -> Self {
        let mut config = options.saved.as_deref().cloned().unwrap_or_default();
        config.windows[config.current]
            .window
            .clone_from(&options.window);
        config.delay = delay;
        config.cpu_mode = options.cpu_mode;
        config.summary_scale = options.summary_scale;
        config.task_scale = options.task_scale;
        config.fixed_widest = options.fixed_widest;
        config.zero_suppress = options.zero_suppress;
        config.tics_scaled = options.tics_scaled;
        config
    }

    pub(super) fn decode(bytes: &[u8]) -> Result<Self, Invalid> {
        decode::config(bytes)
    }

    /// Darwin v1 has a separate list of Linux reserves and exactly nine
    /// fractional digits. The upper-case ID makes Linux reject it.
    pub(super) fn encode(&self) -> Vec<u8> {
        let mut bytes = DARWIN.to_vec();
        writeln!(
            bytes,
            "\nId:D, Mode_altscr={}, Mode_irixps={}, Delay_time={}.{:09}, Curwin={}",
            u8::from(self.alternate),
            u8::from(self.cpu_mode == CpuMode::Irix),
            self.delay.as_secs(),
            self.delay.subsec_nanos(),
            self.current
        )
        .expect("write to Vec");
        for saved in &self.windows {
            let window = &saved.window;
            bytes.extend_from_slice(&saved.name);
            bytes.extend_from_slice(b"\tfieldscur=");
            for &(field, shown) in &window.fields {
                let entry = 2 * (field as i32 + i32::from(OFFSET)) + i32::from(shown);
                write!(bytes, " {entry}").expect("write to Vec");
            }
            bytes.extend_from_slice(b"\n\treserved=");
            for entry in &saved.reserved {
                write!(bytes, " {entry}").expect("write to Vec");
            }
            writeln!(bytes, "\n\twinflags={}, sortindx={}, maxtasks={}, graph_cpus={}, graph_mems={}, double_up={}, combine_cpus={}",
                window.flags.bits().cast_signed(), window.sort as usize, window.max_tasks, window.graph_cpus as u8,
                window.graph_memory as u8, window.double_up, window.combine_cpus).expect("write to Vec");
            let [summary, messages, header, task, xy] = saved.colours;
            writeln!(bytes, "\tsummclr={summary}, msgsclr={messages}, headclr={header}, taskclr={task}, task_xy={xy}, core_types={}, cores_vs_cpus={}, swap_off={}",
                saved.core_types, u8::from(saved.cores_vs_cpus), window.swap_off).expect("write to Vec");
        }
        writeln!(
            bytes,
            "Fixed_widest={}, Summ_mscale={}, Task_mscale={}, Zero_suppress={}, Tics_scaled={}",
            self.fixed_widest,
            self.summary_scale as u8,
            self.task_scale as u8,
            u8::from(self.zero_suppress),
            self.tics_scaled
        )
        .expect("write to Vec");
        self.write_filters(&mut bytes);
        bytes.extend_from_slice(&self.trailing);
        bytes
    }

    fn write_filters(&self, bytes: &mut Vec<u8>) {
        let mut begun = false;
        for (index, saved) in self.windows.iter().enumerate() {
            let entries = saved.window.filters.entries();
            if entries.len() == 0 {
                continue;
            }
            if !begun {
                bytes.push(b'\n');
                bytes.extend_from_slice(FILTERS_BEGIN);
                begun = true;
            }
            writeln!(bytes, "window #{index}, osel_tot={}", entries.len()).expect("write to Vec");
            for (case_sensitive, raw) in entries {
                let key = if case_sensitive { b'O' } else { b'o' };
                write!(bytes, "\ttype={key},\tfilter=").expect("write to Vec");
                bytes.extend_from_slice(raw);
                bytes.push(b'\n');
            }
        }
        if begun {
            bytes.extend_from_slice(FILTERS_END);
        }
    }
}
