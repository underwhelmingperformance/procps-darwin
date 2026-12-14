// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
// SPDX-FileCopyrightText: 2015-2023 Craig Small <csmall@dropbear.xyz>
// SPDX-FileCopyrightText: 1998-2003 Albert Cahalan
// SPDX-FileCopyrightText: 1992-1998 Michael K. Johnson <johnsonm@redhat.com>
// SPDX-FileCopyrightText: 1993 J. Cowley
// SPDX-FileCopyrightText: Larry Greenfield <greenfie@gauss.rutgers.edu>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.7 src/top/top.c (`summary_show` and its
// helpers, `show_special`, and the graph sizes of `adj_geometry`), from
// src/top/top_nls.c, and from library/uptime.c. The signed counts in
// `sum_tics` and the numeric memory lines follow procps-ng v4.0.8
// src/top/top.c and src/top/top_nls.c.
// The styles and alternate load line follow `wins_stage_1`, `show_special`
// and `summary_show` in the same release.

use darwin_proc::{CalendarTime, Host, LoadAverage};
use procps_core::{LinuxCpu, LinuxMemory, LinuxSwap, TaskState};

use super::toggle::CoreView;
use crate::top::{
    options::{Graph, Mode, Scale, Tasks, Window, WindowFlags},
    sample::Processors,
    screen::{Line, Style},
    text::{delta, embody},
};

/// The widest graph (`GRAPH_length_max`).
const GRAPH_MAXIMUM: i64 = 100;

/// The narrowest graph (`GRAPH_length_min`).
const GRAPH_MINIMUM: i64 = 10;

/// The text before a graph on a line of its own (`GRAPH_prefix_std`).
const GRAPH_PREFIX: i64 = 25;

/// The text before a graph that shares its line with two or more others
/// (`GRAPH_prefix_abv`).
const GRAPH_PREFIX_SHORT: i64 = 12;

/// The text after a graph (`GRAPH_suffix`).
const GRAPH_SUFFIX: i64 = 2;

/// The text between two summary lines that share a line (`Adjoin_sp`).
const ADJOIN: &[u8] = b" ~6 ~1";

/// The screen cells of [`ADJOIN`] (`ADJOIN_space`).
const ADJOIN_CELLS: i64 = 2;

/// The bars of a bar graph (`Graph_bars`).
const BARS: [u8; 100] = [b'|'; 100];

/// The blocks of a block graph, which are spaces in reverse video on a
/// terminal (`Graph_blks`).
const BLOCKS: [u8; 100] = [b' '; 100];

/// The size of the terminal or the batch output that the frames fill.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Screen {
    /// The number of columns (`Screen_cols`).
    pub(crate) columns: usize,
    /// The number of rows (`Screen_rows`), which is `INT_MAX` in batch mode
    /// without `LINES`.
    pub(crate) rows: i64,
}

/// The tasks in each state, for the line of task or thread counts
/// (`struct pids_counts`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Counts {
    /// Every task.
    pub(crate) total: usize,
    /// `R`.
    pub(crate) running: usize,
    /// `S`, together with the states that Linux counts as other, such as a
    /// state that the source could not read.
    pub(crate) sleeping: usize,
    /// `D`.
    pub(crate) disk_sleep: usize,
    /// `T` and `t`.
    pub(crate) stopped: usize,
    /// `Z`.
    pub(crate) zombie: usize,
}

impl Counts {
    /// Counts a task in `state`, or in no known state for `None`,
    /// as procps-ng's `pids_proc_tally` does.
    pub(crate) const fn add(&mut self, state: Option<TaskState>) {
        self.total += 1;

        match state {
            Some(TaskState::Running) => self.running += 1,
            Some(TaskState::Uninterruptible) => self.disk_sleep += 1,
            Some(TaskState::Stopped | TaskState::Traced) => self.stopped += 1,
            Some(TaskState::Zombie) => self.zombie += 1,
            Some(TaskState::Sleeping) | None => self.sleeping += 1,
        }
    }
}

/// What the summary area shows.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Facts<'a> {
    /// The name that `top` was run as, without its directory (`Myname`).
    pub(crate) program: &'a [u8],
    /// In alternate mode, the current group's label and whether its tasks are
    /// visible.
    pub(super) group: Option<(&'a [u8], bool)>,
    /// The local time of the frame.
    pub(crate) time: Option<&'a CalendarTime>,
    /// The seconds since boot.
    pub(crate) uptime: f64,
    /// The number of login sessions.
    pub(crate) users: usize,
    /// The load averages.
    pub(crate) load: LoadAverage,
    /// Whether the counts are of processes or of threads.
    pub(crate) tasks: Tasks,
    /// The tasks in each state.
    pub(crate) counts: Counts,
    /// The processor time since the previous frame.
    pub(crate) processors: Option<&'a Processors>,
    pub(super) core_view: CoreView,
    /// The memory figures.
    pub(crate) memory: Option<(LinuxMemory, LinuxSwap)>,
    /// The unit of the memory figures.
    pub(crate) scale: Scale,
}

/// How long a graph is, and how it draws its parts (`struct graph_parms`).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Geometry {
    /// The factor from a percentage to a length (`adjust`).
    adjust: f32,
    /// The length in screen cells (`length`).
    length: i64,
    /// How the graph draws its parts (`style`).
    style: Graph,
}

/// The geometry of the processor graphs and of the memory graphs, in that
/// order, on a screen that is `columns` cells wide, as procps-ng's
/// `adj_geometry` computes it.
fn geometry(columns: i64, window: &Window) -> (Geometry, Geometry) {
    let clamp = |length: i64| length.clamp(GRAPH_MINIMUM, GRAPH_MAXIMUM);
    let double_up = i64::try_from(window.double_up).unwrap_or(i64::MAX);

    let (cpus, memory) = if double_up > 0 {
        let count = double_up + 1;
        let prefix = if double_up < 2 {
            GRAPH_PREFIX
        } else {
            GRAPH_PREFIX_SHORT
        };
        let cpus =
            clamp((columns - ADJOIN_CELLS * double_up - count * (prefix + GRAPH_SUFFIX)) / count);
        let mut memory = clamp((columns - ADJOIN_CELLS - 2 * (prefix + GRAPH_SUFFIX)) / 2);

        if count > 2 {
            let graph = GRAPH_PREFIX_SHORT + cpus + GRAPH_SUFFIX;
            let next = graph + ADJOIN_CELLS;
            let mut length = graph;

            while length + next <= GRAPH_MAXIMUM {
                length += next;
            }

            memory = length - (GRAPH_PREFIX_SHORT + ADJOIN_CELLS);
        }

        (cpus, memory)
    } else {
        let cpus = if columns - (GRAPH_PREFIX + GRAPH_MAXIMUM + GRAPH_SUFFIX) >= 0 {
            GRAPH_MAXIMUM
        } else {
            (columns - GRAPH_PREFIX - GRAPH_SUFFIX).max(GRAPH_MINIMUM)
        };

        (cpus, cpus)
    };

    #[expect(
        clippy::cast_precision_loss,
        reason = "procps-ng converts the length to a float"
    )]
    let adjust = |length: i64| length as f32 / 100.0;

    (
        Geometry {
            adjust: adjust(cpus),
            length: cpus,
            style: window.graph_cpus,
        },
        Geometry {
            adjust: adjust(memory),
            length: memory,
            style: window.graph_memory,
        },
    )
}

/// The bytes of `text` that C's `%-.*s` writes: the first `precision` bytes,
/// or all of them for a negative precision.
fn precise(text: &[u8], precision: i64) -> &[u8] {
    usize::try_from(precision).map_or(text, |precision| &text[..precision.min(text.len())])
}

/// The bytes of `text` justified to the left in `width`, and cut to
/// `width`, as C's `%-*.*s` writes them.
fn left(text: &[u8], width: i64) -> Vec<u8> {
    let width = usize::try_from(width).unwrap_or(0);
    let mut written = text[..text.len().min(width)].to_vec();

    written.resize(width, b' ');
    written
}

/// A graph and its percentages (`struct rx_st`).
struct Drawn {
    first: f32,
    second: f32,
    total: f32,
    graph: Vec<u8>,
}

/// A graph of `first` and `second` out of `total` (`sum_rx`).
fn draw(geometry: &Geometry, total: i64, first: i64, second: i64) -> Drawn {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        reason = "procps-ng divides as a double, and keeps the percentages as floats"
    )]
    let (scale, first, second) = (
        if total > 0 {
            (100.0 / total as f64) as f32
        } else {
            0.0
        },
        first as f32,
        second as f32,
    );
    let one = scale * first;
    let mut two = scale * second;

    if one + two > 100.0 || two < 0.0 {
        two = 0.0;
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "procps-ng converts the rounded length to an int"
    )]
    let length = |percentage: f32| (f64::from(percentage * geometry.adjust) + 0.5) as i64;
    let mut parts = (length(one), length(two));

    if parts.0 + parts.1 > geometry.length {
        parts.0 = parts.0.min(geometry.length);
        parts.1 = geometry.length - parts.0;
    }

    let (style, directives): (&[u8], [&[u8]; 2]) = match geometry.style {
        Graph::Bars | Graph::Numbers => (&BARS, [b"~7", b"~8"]),
        Graph::Blocks => (&BLOCKS, [b"~4", b"~6"]),
    };
    let mut width = geometry.length;
    let mut inner = Vec::new();

    for (part, directive) in [parts.0, parts.1].into_iter().zip(directives) {
        if part != 0 {
            inner.extend_from_slice(precise(style, part));
            inner.extend_from_slice(directive);
            width += 2;
        }
    }

    Drawn {
        first: one,
        second: two,
        total: one + two,
        graph: [b"[~1".as_slice(), &left(&inner, width), b"] ~1"].concat(),
    }
}

/// `value` with C's `%#5.1f`.
fn percent(value: f32) -> String {
    format!("{:5.1}", f64::from(value))
}

/// `value` with C's `%-#5.1f`.
fn percent_left(value: f32) -> String {
    format!("{:<5.1}", f64::from(value))
}

/// The prefix of the line of one processor (`WORD_eachcpu_fmt`).
fn processor_prefix(number: usize, kind: char) -> Vec<u8> {
    format!("%Cp{kind}{number:<3}:").into_bytes()
}

/// The prefix of the line of every processor together (`WORD_allcpus_txt`).
const ALL_PROCESSORS: &[u8] = b"%Cpu(s):";

/// The summary area as procps-ng's `summary_show` writes it,
/// and the number of lines that it takes (`Msg_row`).
pub(crate) struct Summary {
    /// The screen's size.
    screen: Screen,
    /// The window.
    window: Window,
    /// The geometry of the processor graphs and of the memory graphs.
    graphs: (Geometry, Geometry),
    /// The lines written so far.
    output: Vec<Line>,
    /// The summary lines that wait to share a line (`row` in `sum_see`).
    pending: Vec<u8>,
    /// How many lines wait in `pending` (`tog` in `sum_see`).
    waiting: usize,
    /// The number of lines written (`Msg_row`).
    rows: i64,
}

impl Summary {
    /// The summary area of `facts` on `screen` for `window`, and the number
    /// of lines that it takes.
    pub(crate) fn write(facts: &Facts<'_>, screen: Screen, window: &Window) -> (Vec<u8>, i64) {
        let (lines, rows) = Self::build(facts, screen, window, Mode::Batch);
        let mut output = Vec::new();
        for line in lines {
            output.extend_from_slice(line.as_bytes());
            output.push(b'\n');
        }
        (output, rows)
    }

    /// The visible summary lines and the zero-based message row below them.
    pub(crate) fn styled(facts: &Facts<'_>, screen: Screen, window: &Window) -> (Vec<Line>, i64) {
        Self::build(facts, screen, window, Mode::Interactive)
    }

    fn build(facts: &Facts<'_>, screen: Screen, window: &Window, mode: Mode) -> (Vec<Line>, i64) {
        let columns = i64::try_from(screen.columns).unwrap_or(i64::MAX);
        let mut summary = Self {
            screen,
            window: window.clone(),
            graphs: geometry(columns, window),
            output: Vec::new(),
            pending: Vec::new(),
            waiting: 0,
            rows: 0,
        };

        summary.show(facts, mode);

        (summary.output, summary.rows)
    }

    /// Whether `flag` is on and the screen has room for `lines` more lines
    /// (`isROOM`).
    fn has_room(&self, flag: WindowFlags, lines: i64) -> bool {
        self.window.flags.contains(flag) && self.rows + lines < self.screen.rows - 1
    }

    /// `LOADAV_line` and `LOADAV_line_alt`. Only the invocation name in
    /// batch mode goes through `show_special`; group names are literal bytes.
    fn load(&mut self, facts: &Facts<'_>, mode: Mode) {
        let (name, visible) = facts.group.unwrap_or((facts.program, false));
        let uptime = uptime_line(facts.time, facts.uptime, facts.users, facts.load);
        let mut text = [name, b" -", &uptime].concat();
        let columns = self.screen.columns;
        match mode {
            Mode::Batch if facts.group.is_none() => {
                text.push(b'\n');
                self.special(&text);
            }
            Mode::Batch => {
                text.truncate(embody(
                    &text,
                    isize::try_from(columns).unwrap_or(isize::MAX),
                ));
                self.output.push(Line::new(Style::Normal, text));
            }
            Mode::Interactive if visible => {
                let mut line = Line::clipped(Style::Header, name, columns);
                let room = columns.saturating_sub(name.len() - delta(name));
                let rest = &text[name.len()..];
                line.push(Style::Normal, &rest[..room.min(rest.len())]);
                self.output.push(line);
            }
            Mode::Interactive => self
                .output
                .push(Line::clipped(Style::Normal, &text, columns)),
        }
    }

    /// `summary_show`.
    fn show(&mut self, facts: &Facts<'_>, mode: Mode) {
        if self.has_room(WindowFlags::VIEW_LOADAV, 1) {
            self.load(facts, mode);
            self.rows += 1;
        }

        if self.has_room(WindowFlags::VIEW_STATES, 2) {
            let counts = facts.counts;
            let line = format!(
                "{}:~3 {} ~2total,~3 {} ~2running,~3 {} ~2sleep,~3 {} ~2d-sleep,~3 {} \
                 ~2stopped,~3 {} ~2zombie~3\n",
                match facts.tasks {
                    Tasks::Processes => "Tasks",
                    Tasks::Threads => "Threads",
                },
                counts.total,
                counts.running,
                counts.sleeping,
                counts.disk_sleep,
                counts.stopped,
                counts.zombie
            );

            self.special(line.as_bytes());
            self.rows += 1;

            if let Some(processors) = facts.processors {
                self.processors(processors, facts.core_view);
            }
        }

        if self.has_room(WindowFlags::VIEW_MEMORY, 2)
            && let Some((memory, swap)) = facts.memory
        {
            self.memory(&memory, &swap, facts.scale);
        }
    }

    /// Splits a summary template into lines, as `show_special` does.
    fn special(&mut self, glob: &[u8]) {
        for line in glob.split_inclusive(|&byte| byte == b'\n') {
            let Some(line) = line.strip_suffix(b"\n") else {
                break;
            };

            self.output.push(special_line(line, self.screen.columns));
        }
    }

    /// Adds `text` to the line that waits, and writes the line once it has
    /// all the summary lines that share it, or at once with `alone`. Returns
    /// the number of lines written (`sum_see`).
    fn see(&mut self, text: &[u8], alone: bool) -> i64 {
        self.pending.extend_from_slice(text);

        if !text.is_empty() && self.window.double_up > 0 && !alone {
            self.waiting += 1;

            if self.waiting <= self.window.double_up {
                self.pending.extend_from_slice(ADJOIN);
                return 0;
            }
        }

        if self.pending.is_empty() {
            return 0;
        }

        let mut line = std::mem::take(&mut self.pending);
        line.push(b'\n');
        self.special(&line);
        self.waiting = 0;

        1
    }

    /// The line of one processor, or of every processor together (`sum_tics`).
    fn ticks(&mut self, cpu: &LinuxCpu, prefix: &[u8], alone: bool) -> i64 {
        let mut idle = cpu.idle;
        let mut total = cpu.total().cast_signed();

        if total < 1 {
            idle = 1;
            total = 1;
        }

        let graphs = self.graphs.0;

        if self.window.graph_cpus != Graph::Numbers {
            let drawn = draw(
                &graphs,
                total,
                (cpu.user + cpu.nice).cast_signed(),
                (cpu.system + cpu.irq + cpu.softirq).cast_signed(),
            );
            let line = if self.window.double_up > 1 {
                [
                    prefix,
                    format!("~3{:3.0}", f64::from(drawn.total)).as_bytes(),
                    &drawn.graph,
                ]
                .concat()
            } else {
                [
                    prefix,
                    format!(
                        " ~3{}~2/{}~3 {:3.0}",
                        percent(drawn.first),
                        percent_left(drawn.second),
                        f64::from(drawn.total)
                    )
                    .as_bytes(),
                    &drawn.graph,
                ]
                .concat()
            };

            return self.see(&line, alone);
        }

        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_precision_loss,
            reason = "procps-ng computes the percentages as floats"
        )]
        let share = {
            let scale = (100.0 / f64::from(total as f32)) as f32;

            move |ticks: u64| ticks.cast_signed() as f32 * scale
        };
        let line = [
            prefix,
            format!(
                "~3{} ~2us,~3{} ~2sy,~3{} ~2ni,~3{} ~2id,~3{} ~2wa,~3{} ~2hi,~3{} ~2si,~3{} \
                 ~2st~3 ~1",
                percent(share(cpu.user)),
                percent(share(cpu.system)),
                percent(share(cpu.nice)),
                percent(share(idle)),
                percent(share(cpu.iowait)),
                percent(share(cpu.irq)),
                percent(share(cpu.softirq)),
                percent(share(cpu.steal)),
            )
            .as_bytes(),
        ]
        .concat();

        self.see(&line, alone)
    }

    /// Whether the screen has no room for another processor line (`noMAS`).
    const fn no_room(&self) -> bool {
        self.rows + 1 >= self.screen.rows - 1
    }

    /// The processor lines (`do_cpus`).
    fn processors(&mut self, processors: &Processors, view: CoreView) {
        if self.window.flags.contains(WindowFlags::VIEW_CPUSUM) {
            self.rows += self.ticks(&processors.summary, ALL_PROCESSORS, true);
        } else if self.window.combine_cpus > 0 {
            self.combined(processors);
        } else {
            let count = processors.each.len();
            let types = if view == CoreView::All {
                &[][..]
            } else {
                Host::processor_types()
            };

            for (number, cpu) in processors.each.iter().enumerate() {
                let Some(kind) = view.label(types.get(number).copied().flatten()) else {
                    continue;
                };
                self.rows += self.ticks(cpu, &processor_prefix(number, kind), number + 1 >= count);

                if self.no_room() {
                    break;
                }
            }
        }

        self.rows += self.see(b"", true);
    }

    /// The processor entries when each entry adds together the statistics of
    /// several processors (`sum_unify`).
    fn combined(&mut self, processors: &Processors) {
        let count = processors.each.len();
        let group = self.window.combine_cpus;
        let mut sum = LinuxCpu::default();
        let mut first = 0;

        for (number, cpu) in processors.each.iter().enumerate() {
            if number % group == 0 {
                first = number;
            }

            sum = sum + *cpu;

            if number + 1 >= count || (number + 1 - first) >= group {
                let label = format!("{first}-{number}");
                let prefix = format!("{label:<7.7}:");

                self.rows += self.ticks(&sum, prefix.as_bytes(), number + 1 >= count);
                sum = LinuxCpu::default();
            }

            if self.no_room() {
                break;
            }
        }
    }

    /// The memory and swap lines (`do_memory`).
    fn memory(&mut self, memory: &LinuxMemory, swap: &LinuxSwap, scale: Scale) {
        let unit = MemoryUnit::new(scale);

        if self.window.graph_memory != Graph::Numbers {
            self.memory_graphs(memory, swap, &unit);
            return;
        }

        let nine = |bytes: u64| {
            let text = unit.amount(bytes);
            let padding = vec![b' '; 9usize.saturating_sub(text.len())];

            [padding, text].concat()
        };
        let memory_line = [
            unit.label,
            b" Mem :~3 ",
            &nine(memory.total),
            b"~2total,~3 ",
            &nine(memory.used),
            b"~2used,~3 ",
            &nine(memory.available),
            b"~2avail,~3 ",
            &nine(memory.buff_cache),
            b"~2buff/cache~3 ~1    ",
        ]
        .concat();
        let swap_line = [
            unit.label,
            b" Swap:~3 ",
            &nine(swap.total),
            b"~2total,~3 ",
            &nine(swap.used),
            b"~2used,~3 ",
            &nine(swap.free),
            b"~2free.~3  ",
            &nine(memory.free),
            b"~2free Mem ~3",
        ]
        .concat();

        self.memory_lines(&memory_line, &swap_line);
    }

    fn memory_lines(&mut self, memory: &[u8], swap: &[u8]) {
        self.rows += self.see(memory, self.window.swap_off != 0);
        if self.window.swap_off == 0 {
            self.rows += self.see(swap, true);
        }
    }

    /// The memory and swap lines with graphs.
    fn memory_graphs(&mut self, memory: &LinuxMemory, swap: &LinuxSwap, unit: &MemoryUnit) {
        let kib = |bytes: u64| i64::try_from(bytes / 1024).unwrap_or(i64::MAX);
        let cached = kib(memory.buff_cache);
        let used = kib(memory.total) - kib(memory.free) - cached;
        let other = kib(memory.total) - kib(memory.available) - used;
        let memory_graph = draw(&self.graphs.1, kib(memory.total), used, other);
        let swap_graph = draw(&self.graphs.1, kib(swap.total), 0, kib(swap.used));
        let line = |name: &[u8], percentage: f32, total: &[u8], graph: &[u8]| {
            if self.window.double_up > 1 {
                return [
                    unit.label,
                    b" ",
                    name,
                    format!("~3{:3.0}", f64::from(percentage)).as_bytes(),
                    graph,
                ]
                .concat();
            }

            [
                unit.label,
                b" ",
                name,
                b":~3",
                percent(percentage).as_bytes(),
                b"~2/",
                &left(total, 9),
                b"~3",
                graph,
            ]
            .concat()
        };
        let memory_line = line(
            b"Mem ",
            memory_graph.total,
            &unit.amount(memory.total),
            &memory_graph.graph,
        );
        let swap_line = line(
            b"Swap",
            swap_graph.second,
            &unit.amount(swap.total),
            &swap_graph.graph,
        );

        self.memory_lines(&memory_line, &swap_line);
    }
}

/// How the memory lines show a size in the unit of `-E`.
struct MemoryUnit {
    /// The number of KiB in the unit.
    divisor: f32,
    /// How a size in the unit is written.
    format: fn(f32) -> String,
    /// The unit's name, at the start of each memory line.
    label: &'static [u8],
}

impl MemoryUnit {
    /// The unit for `scale`.
    fn new(scale: Scale) -> Self {
        let (divisor, format, label): (f32, fn(f32) -> String, &'static [u8]) = match scale {
            Scale::Kibibytes => (1.0, |value| format!("{value:.0} "), b"KiB"),
            Scale::Mebibytes => (1024.0, one_decimal, b"MiB"),
            Scale::Gibibytes => (1024.0 * 1024.0, one_decimal, b"GiB"),
            Scale::Tebibytes => (1024.0 * 1024.0 * 1024.0, one_decimal, b"TiB"),
            Scale::Pebibytes => (1024.0 * 1024.0 * 1024.0 * 1024.0, one_decimal, b"PiB"),
            Scale::Exbibytes => (
                1024.0 * 1024.0 * 1024.0 * 1024.0 * 1024.0,
                one_decimal,
                b"EiB",
            ),
        };

        Self {
            divisor,
            format,
            label,
        }
    }

    /// `bytes` in the unit. Text longer than 9 bytes is cut to 9, and its last
    /// byte becomes `+`.
    fn amount(&self, bytes: u64) -> Vec<u8> {
        #[expect(
            clippy::cast_precision_loss,
            reason = "procps-ng converts the KiB to a float"
        )]
        let mut text = (self.format)((bytes / 1024) as f32 / self.divisor).into_bytes();

        if text.len() > 9 {
            text.truncate(9);
            text[8] = b'+';
        }

        text
    }
}

/// `value` with C's `%#.1f `.
fn one_decimal(value: f32) -> String {
    format!("{:.1} ", f64::from(value))
}

/// Each `~N` in a `show_special` template styles the text *before* it.
/// Cut each piece to the room left on the line, in screen cells.
fn special_line(line: &[u8], columns: usize) -> Line {
    let mut room = isize::try_from(columns).unwrap_or(isize::MAX);
    let mut written = Line::default();
    let mut start = 0;
    let mut end = 0;

    while start < line.len() {
        let style = match &line[end..] {
            [] | [b'~', b'1', ..] => Style::Normal,
            [b'~', b'2', ..] => Style::Bold,
            [b'~', b'3', ..] => Style::Summary,
            [b'~', b'4', ..] => Style::Message,
            [b'~', b'5', ..] => Style::Prompt,
            [b'~', b'6', ..] => Style::Header,
            [b'~', b'7', ..] => Style::Highlight,
            [b'~', b'8', ..] => Style::Task,
            _ => {
                end += 1;
                continue;
            }
        };

        let piece = &line[start..end];
        let fitting = embody(piece, room);

        written.push(style, &piece[..fitting.min(piece.len())]);

        let cells = piece.len() - delta(piece);
        room -= isize::try_from(cells).unwrap_or(isize::MAX);
        end += 2;
        start = end;

        if room <= 0 {
            break;
        }
    }

    written
}

/// The text of procps-ng's `procps_uptime_sprint`: the time, the time since
/// boot, the number of users and the load averages.
fn uptime_line(
    time: Option<&CalendarTime>,
    uptime: f64,
    users: usize,
    load: LoadAverage,
) -> Vec<u8> {
    let (hour, minute, second) = time.map_or((0, 0, 0), |time| {
        (time.hour(), time.minute(), time.second())
    });
    let days_and_time = uptime_only(uptime);
    let users = format!("{users:2} {}", if users == 1 { "user" } else { "users" });

    format!(
        " {hour:02}:{minute:02}:{second:02} up {days_and_time}, {users},  load average: {:.2}, \
         {:.2}, {:.2}",
        load.one_minute, load.five_minutes, load.fifteen_minutes
    )
    .into_bytes()
}

/// The time since boot as `snprint_uptime_only` writes it in its normal
/// format: days, then hours and minutes, or minutes alone.
fn uptime_only(uptime: f64) -> String {
    const DAY: f64 = 86_400.0;

    #[expect(
        clippy::cast_possible_truncation,
        reason = "procps-ng converts the seconds to an int"
    )]
    let whole = |seconds: f64| seconds as i64;
    let mut rest = uptime;
    let days = if rest >= DAY { whole(rest) / 86_400 } else { 0 };

    #[expect(
        clippy::cast_precision_loss,
        reason = "procps-ng subtracts the int from the double"
    )]
    let subtract = |rest: &mut f64, count: i64, unit: i64| *rest -= (count * unit) as f64;

    subtract(&mut rest, days, 86_400);

    let hours = if rest >= 3_600.0 {
        whole(rest) / 3_600
    } else {
        0
    };
    subtract(&mut rest, hours, 3_600);

    let minutes = if rest >= 60.0 { whole(rest) / 60 } else { 0 };
    let mut text = String::new();

    if days > 0 {
        text = format!("{days} {}", if days == 1 { "day" } else { "days" });
    }

    let comma = if text.is_empty() { "" } else { ", " };

    if hours > 0 {
        format!("{text}{comma}{hours:2}:{minutes:02}")
    } else {
        format!("{text}{comma}{minutes} min")
    }
}

#[cfg(test)]
mod tests {
    use darwin_proc::{CalendarTime, LoadAverage};
    use pretty_assertions::assert_eq;
    use procps_core::{LinuxCpu, LinuxMemory, LinuxSwap};
    use rstest::rstest;

    use super::{Counts, Facts, Screen, Summary, special_line, uptime_only};
    use crate::top::{
        options::{Graph, Scale, Tasks, Window, WindowFlags},
        sample::Processors,
        screen::{Line, Style},
    };

    #[rstest]
    #[case::minutes(300.0, "5 min")]
    #[case::hours(3.0 * 3_600.0 + 120.0, " 3:02")]
    #[case::one_day(86_400.0 + 59.0, "1 day, 0 min")]
    #[case::days(3.0 * 86_400.0 + 7.0 * 3_600.0 + 27.0 * 60.0, "3 days,  7:27")]
    fn the_uptime_has_procps_ng_s_format(#[case] uptime: f64, #[case] expected: &str) {
        assert_eq!(uptime_only(uptime), expected);
    }

    #[test]
    fn directives_are_removed_and_lines_cut_to_the_screen() {
        assert_eq!(
            (
                special_line(b"Tasks:~3 1 ~2total,~3 0 ~2running", 80).as_bytes(),
                special_line(b"Tasks:~3 1 ~2total,~3 0 ~2running", 12).as_bytes(),
                special_line(b"a~x b", 80).as_bytes(),
            ),
            (
                b"Tasks: 1 total, 0 running".as_slice(),
                b"Tasks: 1 tot".as_slice(),
                b"a~x b".as_slice(),
            )
        );
    }

    /// Two processors, the first busy for 30% of the time in user mode and
    /// 10% in system mode.
    fn processors() -> Processors {
        let first = LinuxCpu {
            user: 30,
            system: 10,
            idle: 60,
            ..LinuxCpu::default()
        };
        let second = LinuxCpu {
            idle: 100,
            ..LinuxCpu::default()
        };

        Processors {
            summary: first + second,
            each: vec![first, second],
        }
    }

    /// 16 GiB of memory with 2 GiB free and 4 GiB cached, and 4 GiB of swap
    /// with 1 GiB used.
    fn memory() -> (LinuxMemory, LinuxSwap) {
        (
            LinuxMemory {
                total: 16 << 30,
                free: 2 << 30,
                used: 10 << 30,
                buff_cache: 4 << 30,
                available: 6 << 30,
            },
            LinuxSwap {
                total: 4 << 30,
                free: 3 << 30,
                used: 1 << 30,
            },
        )
    }

    fn written(window: &Window, columns: usize, scale: Scale, processors: &Processors) -> String {
        let time = CalendarTime::utc(3 * 3_600 + 28 * 60 + 49);
        let facts = Facts {
            program: b"top",
            group: None,
            time: time.as_ref(),
            uptime: 3.0 * 86_400.0 + 7.0 * 3_600.0 + 27.0 * 60.0,
            users: 0,
            load: LoadAverage {
                one_minute: 0.72,
                five_minutes: 0.96,
                fifteen_minutes: 0.99,
            },
            tasks: Tasks::Processes,
            counts: Counts {
                total: 3,
                running: 1,
                sleeping: 2,
                ..Counts::default()
            },
            core_view: super::CoreView::All,
            processors: Some(processors),
            memory: Some(memory()),
            scale,
        };
        let screen = Screen {
            columns,
            rows: i64::from(i32::MAX),
        };
        let (text, _) = Summary::write(&facts, screen, window);

        String::from_utf8_lossy(&text).into_owned()
    }

    #[test]
    fn the_default_summary_shows_two_graphs_on_a_line() {
        assert_eq!(
            written(&Window::default(), 80, Scale::Gibibytes, &processors()),
            "top - 03:28:49 up 3 days,  7:27,  0 users,  load average: 0.72, 0.96, 0.99\n\
             Tasks: 3 total, 1 running, 2 sleep, 0 d-sleep, 0 stopped, 0 zombie\n\
             %Cpu0  :  30.0/10.0   40[            ]   %Cpu1  :   0.0/0.0     0[            ] \n\
             GiB Mem : 62.5/16.0     [            ]   GiB Swap: 25.0/4.0      [            ] \n"
        );
    }

    #[test]
    fn one_line_for_every_processor_has_a_long_bar_graph() {
        let mut window = Window::default();
        window.flags.insert(WindowFlags::VIEW_CPUSUM);
        window.double_up = 0;
        window.graph_cpus = Graph::Bars;
        window.graph_memory = Graph::Bars;
        let bars = |count: usize, length: usize| format!("{:<length$}", "|".repeat(count));

        assert_eq!(
            written(&window, 80, Scale::Kibibytes, &processors()),
            format!(
                "top - 03:28:49 up 3 days,  7:27,  0 users,  load average: 0.72, 0.96, 0.99\n\
                 Tasks: 3 total, 1 running, 2 sleep, 0 d-sleep, 0 stopped, 0 zombie\n\
                 %Cpu(s):  15.0/5.0    20[{}] \n\
                 KiB Mem : 62.5/16777216 [{}] \n\
                 KiB Swap: 25.0/4194304  [{}] \n",
                bars(11, 53),
                bars(33, 53),
                bars(13, 53)
            )
        );
    }

    #[test]
    fn numbers_without_graphs_show_each_state() {
        let mut window = Window::default();
        window.flags.insert(WindowFlags::VIEW_CPUSUM);
        window.double_up = 0;
        window.graph_cpus = Graph::Numbers;
        window.graph_memory = Graph::Numbers;

        assert_eq!(
            written(&window, 120, Scale::Mebibytes, &processors()),
            "top - 03:28:49 up 3 days,  7:27,  0 users,  load average: 0.72, 0.96, 0.99\n\
             Tasks: 3 total, 1 running, 2 sleep, 0 d-sleep, 0 stopped, 0 zombie\n\
             %Cpu(s): 15.0 us,  5.0 sy,  0.0 ni, 80.0 id,  0.0 wa,  0.0 hi,  0.0 si,  0.0 st \n\
             MiB Mem :  16384.0 total,  10240.0 used,   6144.0 avail,   4096.0 buff/cache     \n\
             MiB Swap:   4096.0 total,   1024.0 used,   3072.0 free.    2048.0 free Mem \n"
        );
    }

    #[test]
    fn sum_tics_compares_the_total_as_a_signed_count() {
        let window = Window {
            flags: WindowFlags::VIEW_STATES | WindowFlags::VIEW_CPUSUM,
            double_up: 0,
            ..Window::default()
        };
        let mut processors = processors();
        processors.summary = LinuxCpu {
            user: 1,
            idle: (-2_i64).cast_unsigned(),
            ..LinuxCpu::default()
        };
        assert_eq!(
            written(&window, 80, Scale::Gibibytes, &processors),
            "Tasks: 3 total, 1 running, 2 sleep, 0 d-sleep, 0 stopped, 0 zombie\n\
             %Cpu(s): 100.0/0.0   100[                                                     ] \n"
        );
    }

    #[test]
    fn a_narrow_screen_clips_both_lines_after_used_memory() {
        let window = Window {
            flags: WindowFlags::VIEW_MEMORY,
            graph_memory: Graph::Numbers,
            double_up: 0,
            ..Window::default()
        };
        assert_eq!(
            written(&window, 40, Scale::Kibibytes, &processors()),
            "KiB Mem : 16777216 total, 10485760 used,\n\
             KiB Swap:  4194304 total,  1048576 used,\n"
        );
    }

    /// The summary area for `window` with four processors, on a screen of
    /// 80 columns and `rows` rows, in batch mode without its first two lines.
    fn processor_lines(window: &Window, rows: i64) -> String {
        let busy = |user| LinuxCpu {
            user,
            idle: 100 - user,
            ..LinuxCpu::default()
        };
        let each = vec![busy(10), busy(20), busy(30), busy(40)];
        let processors = Processors {
            summary: each.iter().copied().sum(),
            each,
        };
        let mut window = window.clone();
        window.flags.remove(WindowFlags::VIEW_MEMORY);
        let facts = Facts {
            program: b"top",
            group: None,
            time: None,
            uptime: 60.0,
            users: 1,
            load: LoadAverage {
                one_minute: 0.0,
                five_minutes: 0.0,
                fifteen_minutes: 0.0,
            },
            tasks: Tasks::Processes,
            counts: Counts::default(),
            core_view: super::CoreView::All,
            processors: Some(&processors),
            memory: None,
            scale: Scale::Gibibytes,
        };
        let (text, _) = Summary::write(&facts, Screen { columns: 80, rows }, &window);

        String::from_utf8_lossy(&text)
            .split_inclusive('\n')
            .skip(2)
            .collect()
    }

    #[test]
    fn combined_processors_share_a_line() {
        let window = Window {
            combine_cpus: 3,
            double_up: 0,
            ..Window::default()
        };

        assert_eq!(
            processor_lines(&window, i64::from(i32::MAX)),
            "0-2    :  20.0/0.0    20[                                                     ] \n\
             3-3    :  40.0/0.0    40[                                                     ] \n"
        );
    }

    #[test]
    fn three_summary_lines_can_share_a_line() {
        let window = Window {
            double_up: 2,
            ..Window::default()
        };

        assert_eq!(
            processor_lines(&window, i64::from(i32::MAX)),
            "%Cpu0  : 10[           ]   %Cpu1  : 20[           ]   %Cpu2  : 30[           ] \n\
             %Cpu3  : 40[           ] \n"
        );
    }

    #[test]
    fn processor_lines_stop_before_the_last_two_rows() {
        let window = Window {
            double_up: 0,
            ..Window::default()
        };

        assert_eq!(
            processor_lines(&window, 7),
            "%Cpu0  :  10.0/0.0    10[                                                     ] \n\
             %Cpu1  :  20.0/0.0    20[                                                     ] \n\
             %Cpu2  :  30.0/0.0    30[                                                     ] \n"
        );
    }

    #[test]
    fn stopped_and_traced_tasks_are_counted_together() {
        let mut counts = Counts::default();

        for state in [
            Some(super::TaskState::Running),
            Some(super::TaskState::Stopped),
            Some(super::TaskState::Traced),
            Some(super::TaskState::Zombie),
            Some(super::TaskState::Uninterruptible),
            None,
            Some(super::TaskState::Sleeping),
        ] {
            counts.add(state);
        }

        assert_eq!(
            counts,
            Counts {
                total: 7,
                running: 1,
                sleeping: 2,
                disk_sleep: 1,
                stopped: 2,
                zombie: 1,
            }
        );
    }

    fn load_facts() -> Facts<'static> {
        Facts {
            program: b"top~6",
            group: None,
            time: None,
            uptime: 60.0,
            users: 0,
            load: LoadAverage {
                one_minute: 0.0,
                five_minutes: 0.0,
                fifteen_minutes: 0.0,
            },
            tasks: Tasks::Processes,
            counts: Counts::default(),
            core_view: super::CoreView::All,
            processors: None,
            memory: None,
            scale: Scale::Gibibytes,
        }
    }

    #[rstest]
    #[case::visible(true)]
    #[case::hidden(false)]
    fn the_alternate_load_line_uses_a_literal_group_label(#[case] visible: bool) {
        let facts = Facts {
            group: Some((b"3:~6x", visible)),
            ..load_facts()
        };
        let screen = Screen {
            columns: 16,
            rows: 3,
        };
        let window = Window::default();
        let expected = if visible {
            let mut line = Line::new(Style::Header, "3:~6x");
            line.push(Style::Normal, " - 00:00:00");
            line
        } else {
            Line::new(Style::Normal, "3:~6x - 00:00:00")
        };
        assert_eq!(
            Summary::styled(&facts, screen, &window),
            (vec![expected], 1)
        );
        assert_eq!(
            Summary::write(&facts, screen, &window),
            (b"3:~6x - 00:00:00\n".to_vec(), 1)
        );
    }

    #[test]
    fn batch_keeps_group_bytes_but_parses_the_single_window_program_name() {
        let screen = Screen {
            columns: 7,
            rows: 3,
        };
        let window = Window::default();
        assert_eq!(
            Summary::write(&load_facts(), screen, &window),
            (b"top - 0\n".to_vec(), 1)
        );
        let facts = Facts {
            group: Some((b"2:\xff~6", true)),
            ..load_facts()
        };
        assert_eq!(
            Summary::write(&facts, screen, &window),
            (b"2:\xff~6 -\n".to_vec(), 1)
        );
    }

    #[test]
    fn a_narrow_load_line_does_not_split_a_wide_group_name() {
        let facts = Facts {
            group: Some(("1:日".as_bytes(), true)),
            ..load_facts()
        };
        let screen = Screen {
            columns: 3,
            rows: 3,
        };
        let window = Window::default();
        assert_eq!(
            Summary::styled(&facts, screen, &window),
            (vec![Line::new(Style::Header, "1:")], 1)
        );
        assert_eq!(
            Summary::write(&facts, screen, &window),
            (b"1:\n".to_vec(), 1)
        );
    }

    #[test]
    fn only_summary_templates_supply_styles() {
        let facts = Facts {
            processors: Some(&processors()),
            ..load_facts()
        };
        let screen = Screen {
            columns: 30,
            rows: 5,
        };
        let mut counts = Line::new(Style::Summary, "Tasks:");
        counts.push(Style::Bold, " 0 ");
        counts.push(Style::Summary, "total,");
        counts.push(Style::Bold, " 0 ");
        counts.push(Style::Summary, "running,");
        counts.push(Style::Bold, " 0 ");
        counts.push(Style::Summary, "s");
        let mut graph = Line::new(Style::Summary, "%Cpu0  : ");
        graph.push(Style::Bold, " 30.0");
        graph.push(Style::Summary, "/10.0 ");
        graph.push(Style::Normal, "  40[");
        graph.push(Style::Message, "   ");
        graph.push(Style::Header, " ");
        graph.push(Style::Normal, " ");
        assert_eq!(
            Summary::styled(&facts, screen, &Window::default()),
            (
                vec![
                    Line::new(Style::Normal, "top~6 - 00:00:00 up 1 min,  0 "),
                    counts,
                    graph
                ],
                3
            )
        );
        let facts = Facts {
            program: b"\xff\xe6\x97\xa5",
            ..facts
        };
        let screen = Screen {
            columns: 3,
            rows: 3,
        };
        assert_eq!(
            Summary::styled(&facts, screen, &Window::default()),
            (vec![Line::new(Style::Normal, facts.program)], 1)
        );
    }

    #[test]
    fn a_short_screen_leaves_out_lines() {
        let processors = processors();
        let facts = Facts {
            program: b"top",
            group: None,
            time: None,
            uptime: 60.0,
            users: 1,
            load: LoadAverage {
                one_minute: 0.0,
                five_minutes: 0.0,
                fifteen_minutes: 0.0,
            },
            tasks: Tasks::Threads,
            counts: Counts::default(),
            core_view: super::CoreView::All,
            processors: Some(&processors),
            memory: Some(memory()),
            scale: Scale::Gibibytes,
        };
        let screen = Screen {
            columns: 30,
            rows: 5,
        };

        let (text, rows) = Summary::write(&facts, screen, &Window::default());

        assert_eq!(
            (String::from_utf8_lossy(&text).into_owned(), rows),
            (
                "top - 00:00:00 up 1 min,  1 us\n\
                 Threads: 0 total, 0 running, 0\n\
                 %Cpu0  :  30.0/10.0   40[     \n"
                    .to_owned(),
                3
            )
        );
    }
}
