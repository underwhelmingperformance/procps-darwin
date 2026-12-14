// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.8 src/top/top.c and src/top/top.h.

use std::time::Duration;

use super::{
    Config, DARWIN, FILTERS_BEGIN, FILTERS_END, Invalid, LINUX_FIELDS, OFFSET, SavedWindow,
};
use crate::{
    c_number::{Base, strtol},
    top::{
        fields::Field,
        filters::Filters,
        options::{CpuMode, Graph, Scale, WindowFlags},
        parser,
    },
};

const PFLAGSSIZ: usize = 128;

pub(super) fn config(bytes: &[u8]) -> Result<Config, Invalid> {
    let mut input = Input(bytes);
    let mut config = Config::default();
    let id = input.header(&mut config).ok_or(Invalid::File)?;
    for (i, saved) in config.windows.iter_mut().enumerate() {
        input.window(id, saved).ok_or(Invalid::Window(i + 1))?;
    }
    // Linux keeps each conversion that succeeded, even when the rest of
    // the optional settings are missing. Darwin always writes all five.
    let globals = input.globals(&mut config);
    if id == b'D' {
        globals.ok_or(Invalid::File)?;
    }
    let trailing = input.trailing();
    config.trailing = Input(trailing)
        .other_filters(&mut config.windows)
        .unwrap_or(trailing)
        .to_vec();
    Ok(config)
}

/// `fscanf` skips white space across line boundaries, including between
/// individual field numbers. The names and older field lists are bytes.
struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn label(&mut self, label: &[u8]) -> Option<()> {
        self.0 = self.0.trim_ascii_start().strip_prefix(label)?;
        Some(())
    }

    fn word(&mut self) -> &'a [u8] {
        let rest = self.0.trim_ascii_start();
        let length = rest
            .iter()
            .position(u8::is_ascii_whitespace)
            .unwrap_or(rest.len());
        self.0 = &rest[length..];
        &rest[..length]
    }

    fn number(&mut self) -> Option<i32> {
        let n = strtol(self.0, Base::Decimal)?;
        let value = i32::try_from(n.value).ok()?;
        self.0 = &self.0[n.length..];
        Some(value)
    }

    fn numbers(&mut self, limit: usize) -> Vec<i32> {
        std::iter::from_fn(|| self.number()).take(limit).collect()
    }

    fn item(&mut self, label: &[u8]) -> Option<i32> {
        self.0 = self.0.strip_prefix(b",")?;
        self.label(label)?;
        self.number()
    }

    fn header(&mut self, config: &mut Config) -> Option<u8> {
        let newline = self.0.iter().position(|&b| b == b'\n')?;
        let eye = &self.0[..newline];
        let (&id, rest) = self.0[newline + 1..].strip_prefix(b"Id:")?.split_first()?;
        match id {
            b'D' if eye == DARWIN => (),
            b'a' | b'f'..=b'o' => (),
            _ => return None,
        }
        self.0 = rest;
        config.alternate = boolean(self.item(b"Mode_altscr=")?)?;
        config.cpu_mode = if boolean(self.item(b"Mode_irixps=")?)? {
            CpuMode::Irix
        } else {
            CpuMode::Solaris
        };
        self.0 = self.0.strip_prefix(b",")?;
        self.label(b"Delay_time=")?;
        config.delay = if id == b'D' {
            let dot = self.0.iter().position(|&b| b == b'.')?;
            let seconds = str::from_utf8(&self.0[..dot]).ok()?.parse().ok()?;
            let (fraction, rest) = self.0[dot + 1..].split_at_checked(9)?;
            if !fraction.iter().all(u8::is_ascii_digit) {
                return None;
            }
            self.0 = rest;
            Duration::new(seconds, str::from_utf8(fraction).ok()?.parse().ok()?)
        } else {
            let whole = self.number()?;
            if whole < 0 {
                return None;
            }
            self.0 = self.0.strip_prefix(b".")?;
            let millis = self.number()?;
            #[expect(
                clippy::cast_precision_loss,
                reason = "configs_file adds the two parts as C floats"
            )]
            let seconds = whole as f32 + millis as f32 / 1000.0;
            parser::delay(seconds)?
        };
        config.current = usize::try_from(self.item(b"Curwin=")?).ok()?;
        (config.current < config.windows.len()).then_some(id)
    }

    fn window(&mut self, id: u8, saved: &mut SavedWindow) -> Option<()> {
        let name = self.word();
        if !(1..=3).contains(&name.len()) || name.contains(&0) {
            return None;
        }
        saved.name = name.to_vec();
        self.label(b"fieldscur=")?;
        let darwin = id == b'D';
        let count = if darwin {
            Field::ALL.len()
        } else {
            LINUX_FIELDS
        };
        let former = (b'a'..=b'j').contains(&id).then(|| self.word());
        let mut entries = if former.is_some() {
            Vec::new()
        } else {
            self.numbers(PFLAGSSIZ)
        };
        if darwin {
            if entries.len() != count {
                return None;
            }
            self.label(b"reserved=")?;
            saved.reserved = self.numbers(PFLAGSSIZ - LINUX_FIELDS);
        }
        self.label(b"winflags=")?;
        let window = &mut saved.window;
        window.flags = WindowFlags::from_bits_retain(self.number()?.cast_unsigned());
        let sort = usize::try_from(self.item(b"sortindx=")?).ok()?;
        window.sort = *Field::ALL[..count].get(sort)?;
        window.max_tasks = usize::try_from(self.item(b"maxtasks=")?).ok()?;
        if let Some(bytes) = former {
            entries = transform(id, bytes, saved)?;
        }
        fields(saved, &entries, count)?;
        self.window_options(id, saved)
    }

    /// From n onwards core settings follow the colours, not the graphs.
    fn window_options(&mut self, id: u8, saved: &mut SavedWindow) -> Option<()> {
        let darwin = id == b'D';
        let modern = darwin || id >= b'n';
        let window = &mut saved.window;
        if modern || self.0.starts_with(b",") {
            window.graph_cpus = graph(self.item(b"graph_cpus=")?)?;
            if modern || self.0.starts_with(b",") {
                window.graph_memory = graph(self.item(b"graph_mems=")?)?;
            }
            if modern || self.0.starts_with(b",") {
                window.double_up = usize::from(bounded(self.item(b"double_up=")?, 7)?);
            }
            if modern || self.0.starts_with(b",") {
                window.combine_cpus = usize::try_from(self.item(b"combine_cpus=")?).ok()?;
            }
            if !modern {
                self.cores(saved, false)?;
            }
        }
        self.label(b"summclr=")?;
        saved.colours[0] = colour(self.number()?)?;
        saved.colours[1] = colour(self.item(b"msgsclr=")?)?;
        saved.colours[2] = colour(self.item(b"headclr=")?)?;
        saved.colours[3] = colour(self.item(b"taskclr=")?)?;
        if modern || self.0.starts_with(b",") {
            saved.colours[4] = colour(self.item(b"task_xy=")?)?;
        }
        if modern {
            self.cores(saved, true)?;
            if darwin || self.0.starts_with(b",") {
                saved.window.swap_off = bounded(self.item(b"swap_off=")?, 2)?;
            }
        }
        Some(())
    }

    fn cores(&mut self, saved: &mut SavedWindow, required: bool) -> Option<()> {
        if required || self.0.starts_with(b",") {
            saved.core_types = bounded(self.item(b"core_types=")?, 3)?;
        }
        if required || self.0.starts_with(b",") {
            saved.cores_vs_cpus = boolean(self.item(b"cores_vs_cpus=")?)?;
        }
        Some(())
    }

    fn globals(&mut self, config: &mut Config) -> Option<()> {
        self.label(b"Fixed_widest=")?;
        let width = self.number()?;
        config.fixed_widest = if (-1..=512).contains(&width) {
            width
        } else {
            0
        };
        config.summary_scale = scale(self.item(b"Summ_mscale=")?, true);
        config.task_scale = scale(self.item(b"Task_mscale=")?, false);
        config.zero_suppress = self.item(b"Zero_suppress=")? == 1;
        config.tics_scaled = bounded(self.item(b"Tics_scaled=")?, 6).unwrap_or(0);
        Some(())
    }

    /// Like `config_osel`, look only before the inspection entries. Commit
    /// the block as a whole so a malformed or newer record survives a save
    /// without also saving a second copy of the filters before it.
    fn other_filters(mut self, windows: &mut [SavedWindow; 4]) -> Option<&'a [u8]> {
        self.0 = self.0.trim_ascii_start().strip_prefix(FILTERS_BEGIN)?;
        let mut filters = <[Filters; 4]>::default();
        loop {
            while let Some(rest) = self.0.strip_prefix(b"\n") {
                self.0 = rest;
            }
            if let Some(rest) = self.0.strip_prefix(FILTERS_END) {
                for (saved, entries) in windows.iter_mut().zip(filters) {
                    saved.window.filters = entries;
                }
                return Some(rest);
            }
            let mut header = self.line()?;
            header.label(b"window #")?;
            let window_filters = filters.get_mut(usize::try_from(header.number()?).ok()?)?;
            let count = usize::try_from(header.item(b"osel_tot=")?).ok()?;
            if !header.0.trim_ascii().is_empty() {
                return None;
            }
            for _ in 0..count {
                self.line()?.filter(window_filters)?;
            }
        }
    }

    fn filter(mut self, filters: &mut Filters) -> Option<()> {
        self.label(b"type=")?;
        let case_sensitive = match u8::try_from(self.number()?).ok()? {
            b'o' => false,
            b'O' => true,
            _ => return None,
        };
        self.0 = self.0.strip_prefix(b",")?;
        self.label(b"filter=")?;
        filters.append(case_sensitive, self.0).ok()?;
        // Preserve the block verbatim if osel_add skipped or truncated a value.
        (filters.entries().last()?.1 == self.0).then_some(())
    }

    fn line(&mut self) -> Option<Self> {
        let newline = self.0.iter().position(|&b| b == b'\n')?;
        let line = &self.0[..newline];
        self.0 = &self.0[newline + 1..];
        Some(Self(line))
    }

    /// Consume only the record's line ending, not any blank lines that
    /// separate the filters and inspection entries.
    fn trailing(&self) -> &'a [u8] {
        let rest = self.0.trim_ascii_start();
        let spaces = &self.0[..self.0.len() - rest.len()];
        spaces
            .iter()
            .position(|&b| b == b'\n')
            .map_or(self.0, |i| &self.0[i + 1..])
    }
}

fn boolean(n: i32) -> Option<bool> {
    Some(bounded(n, 1)? != 0)
}

fn bounded(n: i32, max: u8) -> Option<u8> {
    u8::try_from(n).ok().filter(|&v| v <= max)
}

fn colour(n: i32) -> Option<i16> {
    i16::try_from(n).ok().filter(|v| (-1..=255).contains(v))
}

fn graph(n: i32) -> Option<Graph> {
    match n {
        0 => Some(Graph::Numbers),
        1 => Some(Graph::Bars),
        2 => Some(Graph::Blocks),
        _ => None,
    }
}

fn scale(n: i32, summary: bool) -> Scale {
    match n {
        1 => Scale::Mebibytes,
        2 => Scale::Gibibytes,
        3 => Scale::Tebibytes,
        4 => Scale::Pebibytes,
        5 if summary => Scale::Exbibytes,
        _ => Scale::Kibibytes,
    }
}

/// Linux overwrites the prefix of the default array. Later releases put
/// additional field numbers in the remaining slots, which we retain verbatim.
fn fields(saved: &mut SavedWindow, entries: &[i32], count: usize) -> Option<()> {
    let fields = &mut saved.window.fields[..count];
    for (slot, &entry) in fields.iter_mut().zip(entries) {
        let index = usize::try_from((entry >> 1) - i32::from(OFFSET)).ok()?;
        *slot = (*Field::ALL[..count].get(index)?, entry & 1 != 0);
    }
    for (i, field) in fields.iter().enumerate() {
        if fields[..i].contains(field) {
            return None;
        }
    }
    if entries.len() > count {
        let extra = &entries[count..];
        saved.reserved.splice(
            ..extra.len().min(saved.reserved.len()),
            extra.iter().copied(),
        );
    }
    Some(())
}

/// `cfg_xform`: version a used alphabetic keys; f to j used the high bit
/// for visibility. Version k moved that bit to the bottom of each integer.
fn transform(id: u8, bytes: &[u8], saved: &mut SavedWindow) -> Option<Vec<i32>> {
    const FORMER: &[u8; 86] =
        b"%&*'(-0346789:;<=>?@ACDEFGML)+,./125BHIJKNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz";
    if bytes.len() > FORMER.len() {
        return None;
    }
    let window = &mut saved.window;
    if id <= b'f' {
        window.flags.insert(WindowFlags::SHOW_JRNUMS);
    }
    let mut list;
    if id == b'a' {
        if bytes.len() >= 28 {
            return None;
        }
        let old = window.flags.bits();
        // Old NOBOLD, VISIBLE_tsk and Qsrt_NORMAL moved. Show_THREAD
        // disappeared and Show_HICOLS kept its bit.
        let mut flags = old & !0x1_0019;
        if old & 1 != 0 {
            flags |= 0x08;
        }
        if old & 0x08 != 0 {
            flags |= WindowFlags::SHOW_TASKON.bits();
        }
        if old & 0x10 != 0 {
            flags |= WindowFlags::QSRT_NORMAL.bits();
        }
        window.flags = WindowFlags::from_bits_retain(flags);
        list = FORMER.to_vec();
        let sort = window.sort as usize;
        window.sort = Field::Pid;
        for (i, &c) in bytes.iter().enumerate() {
            let key = match c {
                b'[' | b'{' => 26,
                b'\\' | b'|' => 27,
                b'A'..=b'Z' | b'a'..=b'z' => usize::from(c.to_ascii_lowercase() - b'a'),
                _ => return None,
            };
            let visible = c.is_ascii_uppercase() || matches!(c, b'[' | b'\\');
            list[i] = FORMER[key] | (u8::from(visible) << 7);
            if key == sort && key < 26 {
                window.sort = Field::ALL[usize::from(FORMER[key] - OFFSET)];
            }
        }
    } else {
        list = bytes.to_vec();
        if id <= b'g' {
            list.extend(b'\\'..=b'j');
        }
        if id <= b'i' {
            list.extend(b'k'..=b'z');
        }
    }
    Some(
        list.get(..FORMER.len())?
            .iter()
            .map(|&b| i32::from(b.rotate_left(1)))
            .collect(),
    )
}
