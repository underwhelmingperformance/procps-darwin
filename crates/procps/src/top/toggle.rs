// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.8 src/top/top.c (`keys_summary`,
// `keys_task` and `keys_global`) and src/top/top.h.

use darwin_proc::ClusterType;

use super::options::{Graph, Options, Tasks, WindowFlags};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Toggle {
    Command,
    Threads,
    Forest,
    Column,
    Rows,
    Colours,
    Processors,
    CoreTypes,
    States,
    Memory,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum CoreView {
    #[default]
    All,
    Labelled,
    Performance,
    Efficiency,
}

impl CoreView {
    pub(super) fn from_options(options: &Options) -> Self {
        match options
            .saved
            .as_ref()
            .map(|config| config.windows[config.current].core_types)
        {
            Some(1) => Self::Labelled,
            Some(2) => Self::Performance,
            Some(3) => Self::Efficiency,
            _ => Self::All,
        }
    }

    pub(super) fn label(self, cluster: Option<ClusterType>) -> Option<char> {
        let kind = match cluster {
            Some(ClusterType::E) => 'E',
            Some(ClusterType::M | ClusterType::P) => 'P',
            _ => 'u',
        };
        match self {
            Self::All => Some('u'),
            Self::Performance if kind != 'P' => None,
            Self::Efficiency if kind != 'E' => None,
            _ => Some(kind),
        }
    }
}

impl Toggle {
    pub(super) fn apply(
        self,
        options: &mut Options,
        types: &[Option<ClusterType>],
    ) -> Option<&'static str> {
        let window = &mut options.window;
        let flags = &mut window.flags;
        match self {
            Self::Command => flags.toggle(WindowFlags::SHOW_CMDLIN),
            Self::Threads => {
                options.tasks = match options.tasks {
                    Tasks::Processes => Tasks::Threads,
                    Tasks::Threads => Tasks::Processes,
                };
                if !flags.contains(WindowFlags::VIEW_STATES) {
                    return Some(match options.tasks {
                        Tasks::Threads => "Show threads On",
                        Tasks::Processes => "Show threads Off",
                    });
                }
            }
            Self::Forest => {
                flags.toggle(WindowFlags::SHOW_FOREST);
                if !window
                    .fields
                    .contains(&(super::fields::Field::Command, true))
                {
                    return Some(if flags.contains(WindowFlags::SHOW_FOREST) {
                        "Forest mode On"
                    } else {
                        "Forest mode Off"
                    });
                }
            }
            Self::Column => {
                if window.fields.contains(&(window.sort, true)) {
                    flags.toggle(WindowFlags::SHOW_HICOLS);
                }
            }
            Self::Rows => flags.toggle(WindowFlags::SHOW_HIROWS),
            Self::Colours => flags.toggle(WindowFlags::SHOW_COLORS),
            Self::Processors | Self::CoreTypes => {
                let config = options.saved.get_or_insert_with(Default::default);
                let saved = &mut config.windows[config.current];
                if self == Self::CoreTypes {
                    if !types.contains(&Some(ClusterType::E)) {
                        saved.core_types = 0;
                        return Some("sorry, distinct cpu core types do not exist");
                    }
                    flags.remove(WindowFlags::VIEW_CPUSUM);
                    saved.core_types = (saved.core_types + 1) % 4;
                } else {
                    flags.toggle(WindowFlags::VIEW_CPUSUM);
                    if flags.contains(WindowFlags::VIEW_CPUSUM) {
                        window.double_up = 0;
                    }
                    saved.core_types = 0;
                }
                flags.insert(WindowFlags::VIEW_STATES);
                flags.remove(WindowFlags::VIEW_CPUNOD);
                window.combine_cpus = 0;
                saved.cores_vs_cpus = false;
            }
            Self::States => {
                if flags.contains(WindowFlags::VIEW_STATES) {
                    window.graph_cpus = match window.graph_cpus {
                        Graph::Numbers => Graph::Bars,
                        Graph::Bars => Graph::Blocks,
                        Graph::Blocks => {
                            flags.remove(WindowFlags::VIEW_STATES);
                            Graph::Numbers
                        }
                    };
                } else {
                    flags.insert(WindowFlags::VIEW_STATES);
                }
                if window.double_up > 1 && window.graph_cpus == Graph::Numbers {
                    window.double_up = 0;
                }
            }
            Self::Memory => {
                if !flags.contains(WindowFlags::VIEW_MEMORY) {
                    flags.insert(WindowFlags::VIEW_MEMORY);
                    return None;
                }
                window.graph_memory = match window.graph_memory {
                    Graph::Numbers => Graph::Bars,
                    Graph::Bars => Graph::Blocks,
                    Graph::Blocks if window.swap_off == 0 => {
                        window.swap_off = 1;
                        Graph::Blocks
                    }
                    Graph::Blocks => {
                        flags.remove(WindowFlags::VIEW_MEMORY);
                        window.swap_off = if window.swap_off == 1 { 2 } else { 0 };
                        Graph::Numbers
                    }
                };
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use darwin_proc::ClusterType::{E, M, Other, P};
    use pretty_assertions::assert_eq;

    use super::{CoreView, Toggle};
    use crate::top::options::{Graph, Options, WindowFlags};

    #[test]
    fn memory_cycles_through_both_swap_settings() {
        let mut options = Options::default();
        let sequence: [_; 9] = std::array::from_fn(|_| {
            Toggle::Memory.apply(&mut options, &[]);
            let window = &options.window;
            (
                window.flags.contains(WindowFlags::VIEW_MEMORY),
                window.graph_memory,
                window.swap_off,
            )
        });
        assert_eq!(
            sequence,
            [
                (true, Graph::Blocks, 1),
                (false, Graph::Numbers, 2),
                (true, Graph::Numbers, 2),
                (true, Graph::Bars, 2),
                (true, Graph::Blocks, 2),
                (false, Graph::Numbers, 0),
                (true, Graph::Numbers, 0),
                (true, Graph::Bars, 0),
                (true, Graph::Blocks, 0),
            ]
        );
    }

    #[test]
    fn core_views_keep_unknown_processors_only_in_the_combined_view() {
        let mut options = Options::default();
        let types = [Some(P), Some(M), Some(E), Some(Other(b'?')), None];
        let sequence: [_; 4] = std::array::from_fn(|_| {
            assert_eq!(Toggle::CoreTypes.apply(&mut options, &types), None);
            let view = CoreView::from_options(&options);
            types.map(|cluster| view.label(cluster))
        });
        assert_eq!(
            sequence,
            [
                [Some('P'), Some('P'), Some('E'), Some('u'), Some('u')],
                [Some('P'), Some('P'), None, None, None],
                [None, None, Some('E'), None, None],
                [Some('u'); 5],
            ]
        );
    }
}
