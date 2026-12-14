// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.7 src/top/top.h and src/top/top.c.

use std::{num::NonZeroU32, time::Duration};

use darwin_proc::Pid;

use crate::top::{
    config::Config,
    fields::{Field, default_fields},
    filters::Filters,
};

bitflags::bitflags! {
    /// A window's mode flags, with procps-ng's values, which `toprc` stores.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) struct WindowFlags: u32 {
        /// `1`: show the processors together, on one line (`View_CPUSUM`).
        const VIEW_CPUSUM = 0x0000_8000;
        /// `2`: show NUMA nodes (`View_CPUNOD`).
        const VIEW_CPUNOD = 0x0040_0000;
        /// `l`: show the uptime and load averages (`View_LOADAV`).
        const VIEW_LOADAV = 0x0000_4000;
        /// `t`: show the task and processor states (`View_STATES`).
        const VIEW_STATES = 0x0000_2000;
        /// `m`: show the memory (`View_MEMORY`).
        const VIEW_MEMORY = 0x0000_1000;
        /// `C`: show the scroll coordinates (`View_SCROLL`).
        const VIEW_SCROLL = 0x0008_0000;
        /// `z`: colours (`Show_COLORS`).
        const SHOW_COLORS = 0x0000_0800;
        /// `b`: bold highlighting (`Show_HIBOLD`).
        const SHOW_HIBOLD = 0x0000_0400;
        const SHOW_HICOLS = 0x0000_0200;
        /// `B`: disable bold text (`View_NOBOLD`).
        const VIEW_NOBOLD = 0x0000_0008;
        /// `y`: highlight running tasks (`Show_HIROWS`).
        const SHOW_HIROWS = 0x0000_0100;
        /// `c`: show command lines, not names (`Show_CMDLIN`).
        const SHOW_CMDLIN = 0x0000_0080;
        /// `S`: cumulative times (`Show_CTIMES`).
        const SHOW_CTIMES = 0x0000_0040;
        /// `i`: show idle tasks (`Show_IDLEPS`).
        const SHOW_IDLEPS = 0x0000_0020;
        /// The window shows tasks (`Show_TASKON`).
        const SHOW_TASKON = 0x0000_0010;
        /// `V`: forest view (`Show_FOREST`).
        const SHOW_FOREST = 0x0000_0002;
        /// `R`: sort from high to low (`Qsrt_NORMAL`).
        const QSRT_NORMAL = 0x0000_0004;
        /// `j`: justify text to the right (`Show_JRSTRS`).
        const SHOW_JRSTRS = 0x0004_0000;
        /// `J`: justify numbers to the right (`Show_JRNUMS`).
        const SHOW_JRNUMS = 0x0002_0000;
    }
}

impl WindowFlags {
    /// The flags of procps-ng's first window without a `toprc`
    /// (`DEF_WINFLGS`).
    pub(crate) const DEFAULT: Self = Self::VIEW_LOADAV
        .union(Self::VIEW_STATES)
        .union(Self::VIEW_MEMORY)
        .union(Self::SHOW_CMDLIN)
        .union(Self::SHOW_COLORS)
        .union(Self::SHOW_FOREST)
        .union(Self::SHOW_HIROWS)
        .union(Self::SHOW_IDLEPS)
        .union(Self::SHOW_JRNUMS)
        .union(Self::SHOW_TASKON)
        .union(Self::SHOW_HIBOLD)
        .union(Self::QSRT_NORMAL);
}

/// How a graph of the summary area draws its parts (`graph_cpus` and
/// `graph_mems`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Graph {
    /// Numbers, without a graph.
    Numbers,
    /// Bars of `|`.
    Bars,
    /// Blocks, which are spaces in reverse video on a terminal.
    Blocks,
}

/// The unit of a memory size (`enum scale_enum`).
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Scale {
    Kibibytes,
    Mebibytes,
    Gibibytes,
    Tebibytes,
    Pebibytes,
    Exbibytes,
}

/// Which of a task's users `-u` or `-U` compares with the selected user.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UserMatch {
    /// `-u`: the effective user.
    Effective,
    /// `-U`: the real, effective, saved or file system user.
    Any,
}

/// The user that `-u` or `-U` selects.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct UserFilter {
    /// The user ID.
    pub(crate) uid: u32,
    /// Which of a task's users must be the user.
    pub(crate) matching: UserMatch,
    /// Whether the filter selects the tasks that match, or with `!` the tasks
    /// that do not.
    pub(crate) include: bool,
}

/// `-p` restricts the snapshot; `-u` and `-U` filter the window only.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Filter {
    All,
    Pids(Vec<Pid>),
    User(UserFilter),
}

impl Filter {
    pub(crate) fn pids(&self) -> Option<&[Pid]> {
        match self {
            Self::Pids(pids) => Some(pids),
            Self::All | Self::User(_) => None,
        }
    }

    pub(crate) const fn user(&self) -> Option<&UserFilter> {
        match self {
            Self::User(user) => Some(user),
            Self::All | Self::Pids(_) => None,
        }
    }
}

/// What a window shows, and how (`RCW_t`, in part).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Window {
    /// The fields in their order, and for each field whether the window shows
    /// it (`fieldscur`).
    pub(crate) fields: Vec<(Field, bool)>,
    pub(super) filters: Filters,
    /// The mode flags (`winflags`).
    pub(crate) flags: WindowFlags,
    /// The field to sort by (`sortindx`).
    pub(crate) sort: Field,
    /// The most tasks to show, or 0 for no limit (`maxtasks`).
    pub(crate) max_tasks: usize,
    /// How the processor lines draw their graphs (`graph_cpus`).
    pub(crate) graph_cpus: Graph,
    /// How the memory lines draw their graphs (`graph_mems`).
    pub(crate) graph_memory: Graph,
    pub(crate) swap_off: u8,
    /// How many more summary lines share a line with each one (`double_up`).
    pub(crate) double_up: usize,
    /// The number of processors whose statistics each summary entry adds
    /// together, or 0 for an entry for each processor (`combine_cpus`).
    pub(crate) combine_cpus: usize,
}

impl Default for Window {
    /// procps-ng's first window without a `toprc`.
    fn default() -> Self {
        Self {
            fields: default_fields(),
            filters: Filters::default(),
            flags: WindowFlags::DEFAULT,
            sort: Field::Cpu,
            max_tasks: 0,
            graph_cpus: Graph::Blocks,
            graph_memory: Graph::Blocks,
            swap_off: 0,
            double_up: 1,
            combine_cpus: 0,
        }
    }
}

/// How wide `-w` makes the output (`Width_mode`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Width {
    /// Without `-w`: the terminal's width, or otherwise a positive `COLUMNS`,
    /// or otherwise 80 columns.
    Terminal,
    /// `-w` without a number: `COLUMNS` and `LINES`, or 512 columns.
    Environment,
    /// `-w` with a number of columns.
    Columns(usize),
}

/// What `top` does after it has read its command line.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Command {
    /// `-h`: print the usage text.
    Help,
    /// `-V`: print the version.
    Version,
    /// `-O`: list the field names.
    ListFields,
    /// Show tasks.
    Run(Options),
}

/// Whether `top` shows its frames on a terminal or writes them in batch mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mode {
    /// On a terminal, with commands from the keyboard.
    Interactive,
    /// `-b`: frames written one after another (`Batch`).
    Batch,
}

/// What each row of the task area shows (`Thread_mode`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Tasks {
    /// A process.
    Processes,
    /// `-H`: a thread.
    Threads,
}

/// What `%CPU` is relative to (`mode_irixps`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CpuMode {
    /// Irix mode: one processor, so a task that keeps two processors busy
    /// uses 200%.
    Irix,
    /// Solaris mode: all the processors together.
    Solaris,
}

/// The options of a run, after `toprc` and the command line (the parts of
/// `Rc`, `Curwin` and procps-ng's globals that they set).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Options {
    /// `-b`: batch mode.
    pub(crate) mode: Mode,
    /// `-n`: the number of frames, or `None` for no limit (`Loops`).
    pub(crate) iterations: Option<NonZeroU32>,
    /// `-d`: the seconds between frames (`delay_time`).
    pub(crate) delay: Duration,
    /// `-s`: secure mode.
    pub(crate) secure: bool,
    /// `-H`: show threads.
    pub(crate) tasks: Tasks,
    /// `-w`.
    pub(crate) width: Width,
    /// `-p`, `-u` or `-U`.
    pub(crate) filter: Filter,
    pub(super) inactive_users: [Option<UserFilter>; 4],
    /// The window.
    pub(crate) window: Window,
    /// `-E`: the unit of the summary's memory sizes (`summ_mscale`).
    pub(crate) summary_scale: Scale,
    /// `-e`: the unit of the tasks' memory sizes (`task_mscale`).
    pub(crate) task_scale: Scale,
    /// `I`: what `%CPU` is relative to.
    pub(crate) cpu_mode: CpuMode,
    pub(crate) fixed_widest: i32,
    pub(crate) zero_suppress: bool,
    pub(crate) tics_scaled: u8,
    pub(super) saved: Option<Box<Config>>,
}

impl Options {
    pub(super) fn current(&self) -> usize {
        self.saved.as_ref().map_or(0, |config| config.current)
    }

    pub(super) fn alternate(&self) -> bool {
        self.saved.as_ref().is_some_and(|config| config.alternate)
    }

    pub(super) fn visible(&self) -> bool {
        !self.alternate() || self.window.flags.contains(WindowFlags::SHOW_TASKON)
    }

    pub(super) fn window_group(&self, index: usize) -> &Window {
        if let Some(config) = &self.saved
            && config.current != index
        {
            return &config.windows[index].window;
        }
        &self.window
    }

    pub(super) fn group_user(&self, index: usize) -> Option<&UserFilter> {
        if self.current() == index {
            return self.filter.user();
        }
        self.inactive_users[index].as_ref()
    }

    pub(super) fn group_label(&self) -> Vec<u8> {
        let Some(config) = &self.saved else {
            return b"1:Def".to_vec();
        };
        let mut label = format!("{}:", config.current + 1).into_bytes();
        label.extend(&config.windows[config.current].name);
        label
    }

    pub(super) fn select_group(&mut self, index: usize) {
        let config = self.saved.get_or_insert_with(Default::default);
        let previous = config.current;
        if previous == index {
            return;
        }
        config.windows[previous].window.clone_from(&self.window);
        config.current = index;
        self.window.clone_from(&config.windows[index].window);
        if !matches!(self.filter, Filter::Pids(_)) {
            self.inactive_users[previous] = self.filter.user().copied();
            self.filter = self.inactive_users[index]
                .take()
                .map_or(Filter::All, Filter::User);
        }
    }
}

impl From<Config> for Options {
    fn from(config: Config) -> Self {
        Self {
            window: config.windows[config.current].window.clone(),
            delay: config.delay,
            cpu_mode: config.cpu_mode,
            summary_scale: config.summary_scale,
            task_scale: config.task_scale,
            fixed_widest: config.fixed_widest,
            zero_suppress: config.zero_suppress,
            tics_scaled: config.tics_scaled,
            saved: Some(Box::new(config)),
            ..Self::default()
        }
    }
}

impl Default for Options {
    /// procps-ng's options without a `toprc` or command-line options
    /// (`DEF_RCFILE`).
    fn default() -> Self {
        Self {
            mode: Mode::Interactive,
            iterations: None,
            delay: Duration::from_millis(1_500),
            secure: false,
            tasks: Tasks::Processes,
            width: Width::Terminal,
            filter: Filter::All,
            inactive_users: [None; 4],
            window: Window::default(),
            summary_scale: Scale::Gibibytes,
            task_scale: Scale::Mebibytes,
            cpu_mode: CpuMode::Irix,
            fixed_widest: 0,
            zero_suppress: false,
            tics_scaled: 0,
            saved: None,
        }
    }
}
