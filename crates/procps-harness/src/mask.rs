// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use serde::{Deserialize, Serialize};

/// The line that replaces each run of masked summary lines.
pub(crate) const SUMMARY: &str = "[top summary]";

/// The character that replaces each character of a masked column.
const COLUMN_FILL: char = '*';

/// Parts of `top`'s batch output that a scenario replaces on standard output
/// before the harness masks the pids. The summary area shows the time, the
/// load and the system's processors and memory, which differ between runs and
/// between Linux and macOS. Some columns, such as the memory sizes and the
/// user names, also differ between the two systems.
///
/// A frame of `top`'s output starts with a line that begins with `top - `.
/// Its summary area runs until the first empty line, which the column header
/// follows, and the task area runs until the next empty line.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Mask {
    /// What happens to the summary lines. The line that counts the tasks or
    /// the threads always stays. Its counts are the same on every run when
    /// the command selects only the scenario's processes, because the
    /// fixtures stay in the states that the scenario gives them.
    #[serde(default, skip_serializing_if = "TopSummary::is_shown")]
    pub(crate) top_summary: TopSummary,
    /// The headers of the columns whose cells are replaced with `*` in every
    /// row of the task area.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) top_columns: Vec<String>,
}

/// What a mask does with the summary lines of `top`'s frames, apart from the
/// line of task or thread counts.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum TopSummary {
    /// The lines stay as they are.
    #[default]
    Shown,
    /// Each run of lines becomes one [`SUMMARY`] line.
    Collapsed,
    /// Each line keeps only its labels, such as `%Cpu(s):` and `MiB Mem :`,
    /// and the first line keeps only `top -`. The labels show the layout that
    /// options such as `-1` and `-E` choose, and the number of lines. The
    /// number of processor lines differs between systems unless `-1`
    /// combines every processor into one summary entry.
    Labels,
}

impl TopSummary {
    /// Whether the lines stay as they are.
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde's skip_serializing_if passes a reference"
    )]
    const fn is_shown(&self) -> bool {
        matches!(self, Self::Shown)
    }
}

/// The separator between two summary lines that share a line of output
/// (`ADJOIN_space`).
const ADJOIN: &str = "   ";

/// The labels of `line`, a summary line other than the line of counts: `top -`
/// for the first line, and otherwise the text up to each `:` from the start
/// of the line or from the separator before it, separated by spaces.
fn labels(line: &str) -> String {
    if line.starts_with("top - ") {
        return "top -".to_owned();
    }

    let mut labels = Vec::new();
    let mut searched = 0;

    while let Some(colon) = line[searched..].find(':').map(|offset| searched + offset) {
        let start = line[..colon]
            .rfind(ADJOIN)
            .map_or(0, |separator| separator + ADJOIN.len());

        labels.push(line[start.max(searched)..=colon].trim_start());
        searched = colon + 1;
    }

    labels.join(" ")
}

/// Where a line is in a frame of `top`'s output.
enum Place {
    /// Outside a frame.
    Outside,
    /// In the summary area. `masking` is whether the previous line was
    /// replaced with [`SUMMARY`].
    Summary { masking: bool },
    /// At the column header.
    Header,
    /// In the task area, whose rows have these character ranges masked.
    Rows(Vec<(usize, usize)>),
}

impl Mask {
    /// Whether the mask changes nothing.
    pub(crate) const fn is_empty(&self) -> bool {
        self.top_summary.is_shown() && self.top_columns.is_empty()
    }

    /// The column header that is not a valid header, if any: an empty one or
    /// one that contains whitespace.
    pub(crate) fn invalid_column(&self) -> Option<&str> {
        self.top_columns
            .iter()
            .find(|column| column.is_empty() || column.contains(char::is_whitespace))
            .map(String::as_str)
    }

    /// `text` with the masked parts of each frame replaced.
    pub(crate) fn apply(&self, text: &str) -> String {
        if self.is_empty() {
            return text.to_owned();
        }

        let mut place = Place::Outside;
        let mut lines: Vec<String> = Vec::new();

        for line in text.split('\n') {
            place = match place {
                Place::Outside if line.starts_with("top - ") => {
                    self.summary_line(line, false, &mut lines)
                }
                Place::Outside => {
                    lines.push(line.to_owned());
                    Place::Outside
                }
                Place::Summary { .. } if line.is_empty() => {
                    lines.push(String::new());
                    Place::Header
                }
                Place::Summary { masking } => self.summary_line(line, masking, &mut lines),
                Place::Header => {
                    lines.push(line.to_owned());
                    Place::Rows(self.column_ranges(line))
                }
                Place::Rows(_) if line.is_empty() => {
                    lines.push(String::new());
                    Place::Outside
                }
                Place::Rows(ranges) => {
                    lines.push(masked_row(line, &ranges));
                    Place::Rows(ranges)
                }
            };
        }

        lines.join("\n")
    }

    /// Adds `line`, a line of the summary area, to `lines`, or replaces it.
    /// `masking` is whether the previous line was replaced.
    fn summary_line(&self, line: &str, masking: bool, lines: &mut Vec<String>) -> Place {
        let counts = line.starts_with("Tasks:") || line.starts_with("Threads:");

        if counts {
            lines.push(line.to_owned());
            return Place::Summary { masking: false };
        }

        match self.top_summary {
            TopSummary::Shown => {
                lines.push(line.to_owned());
                Place::Summary { masking: false }
            }
            TopSummary::Labels => {
                lines.push(labels(line));
                Place::Summary { masking: false }
            }
            TopSummary::Collapsed => {
                if !masking {
                    lines.push(SUMMARY.to_owned());
                }

                Place::Summary { masking: true }
            }
        }
    }

    /// The ranges of characters to mask in each row, from the column header
    /// `header`. A masked column's range starts one character after the end
    /// of the previous header and ends one character before the start of the
    /// next header, so it leaves the space next to each neighbouring header.
    /// The headers do not mark the edges of the cells, because a header that
    /// is narrower than its cell is justified to the left or to the right of
    /// it. The range therefore covers the column's cell. It also covers the
    /// end of the previous cell when that cell's header is justified to the
    /// left, and the start of the next cell when that cell's header is
    /// justified to the right. The range of the last column runs to the end
    /// of the row.
    pub(crate) fn column_ranges(&self, header: &str) -> Vec<(usize, usize)> {
        let words = words(header);

        words
            .iter()
            .enumerate()
            .filter(|(_, word)| self.top_columns.iter().any(|column| *column == word.text))
            .map(|(index, _)| {
                let start = index
                    .checked_sub(1)
                    .map_or(0, |previous| words[previous].end + 1);
                let end = words
                    .get(index + 1)
                    .map_or(usize::MAX, |next| next.start - 1);

                (start, end)
            })
            .collect()
    }
}

/// A header in the column header line, with its character positions.
struct Word<'a> {
    text: &'a str,
    start: usize,
    end: usize,
}

/// The words of `line`, which spaces separate.
fn words(line: &str) -> Vec<Word<'_>> {
    let mut words = Vec::new();
    let mut start = None;
    let mut byte_start = 0;

    for (position, (byte, character)) in line.char_indices().enumerate() {
        match (character == ' ', start) {
            (false, None) => {
                start = Some(position);
                byte_start = byte;
            }
            (true, Some(first)) => {
                words.push(Word {
                    text: &line[byte_start..byte],
                    start: first,
                    end: position,
                });
                start = None;
            }
            _ => {}
        }
    }

    if let Some(first) = start {
        words.push(Word {
            text: &line[byte_start..],
            start: first,
            end: line.chars().count(),
        });
    }

    words
}

/// `row` with the characters in each of `ranges` replaced by
/// [`COLUMN_FILL`].
pub(crate) fn masked_row(row: &str, ranges: &[(usize, usize)]) -> String {
    row.chars()
        .enumerate()
        .map(|(position, character)| {
            if ranges
                .iter()
                .any(|&(start, end)| (start..end).contains(&position))
            {
                COLUMN_FILL
            } else {
                character
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{Mask, TopSummary};

    /// Two frames of `top -b -n 2` with one process.
    const FRAMES: &str = "\
top - 03:28:49 up 3 days,  7:27,  0 users,  load average: 0.72, 0.96, 0.99
Tasks: 1 total, 0 running, 1 sleep, 0 d-sleep, 0 stopped, 0 zombie
%Cpu0  :   0.0/31.2   31[            ]   %Cpu1  :   0.0/0.0     0[            ]
GiB Mem : 11.8/15.7     [            ]   GiB Swap:  4.2/16.7     [            ]

  PID USER      PR  NI    VIRT    RES  %CPU  %MEM     TIME+ S COMMAND
12345 nobody    20   0    4.8m   3.2m   0.0   0.0   0:00.00 S harness-alpha

top - 03:28:51 up 3 days,  7:27,  0 users,  load average: 0.72, 0.96, 0.99
Threads: 2 total, 0 running, 2 sleep, 0 d-sleep, 0 stopped, 0 zombie
%Cpu(s):   0.0/6.1     6[                                                     ]
GiB Mem : 11.8/15.7     [                                                     ]

  PID USER      PR  NI    VIRT    RES  %CPU  %MEM     TIME+ S COMMAND
12345 laney     20   0  401.2g  12.0m   0.0   0.1   0:00.01 S harness-alpha

";

    fn mask(summary: TopSummary, columns: &[&str]) -> Mask {
        Mask {
            top_summary: summary,
            top_columns: columns.iter().map(|&column| column.to_owned()).collect(),
        }
    }

    #[test]
    fn the_summary_keeps_only_the_counts() {
        let expected = "\
[top summary]
Tasks: 1 total, 0 running, 1 sleep, 0 d-sleep, 0 stopped, 0 zombie
[top summary]

  PID USER      PR  NI    VIRT    RES  %CPU  %MEM     TIME+ S COMMAND
12345 nobody    20   0    4.8m   3.2m   0.0   0.0   0:00.00 S harness-alpha

[top summary]
Threads: 2 total, 0 running, 2 sleep, 0 d-sleep, 0 stopped, 0 zombie
[top summary]

  PID USER      PR  NI    VIRT    RES  %CPU  %MEM     TIME+ S COMMAND
12345 laney     20   0  401.2g  12.0m   0.0   0.1   0:00.01 S harness-alpha

";

        assert_eq!(mask(TopSummary::Collapsed, &[]).apply(FRAMES), expected);
    }

    #[test]
    fn the_summary_can_keep_its_labels() {
        let expected = "\
top -
Tasks: 1 total, 0 running, 1 sleep, 0 d-sleep, 0 stopped, 0 zombie
%Cpu0  : %Cpu1  :
GiB Mem : GiB Swap:

  PID USER      PR  NI    VIRT    RES  %CPU  %MEM     TIME+ S COMMAND
12345 nobody    20   0    4.8m   3.2m   0.0   0.0   0:00.00 S harness-alpha

top -
Threads: 2 total, 0 running, 2 sleep, 0 d-sleep, 0 stopped, 0 zombie
%Cpu(s):
GiB Mem :

  PID USER      PR  NI    VIRT    RES  %CPU  %MEM     TIME+ S COMMAND
12345 laney     20   0  401.2g  12.0m   0.0   0.1   0:00.01 S harness-alpha

";

        assert_eq!(mask(TopSummary::Labels, &[]).apply(FRAMES), expected);
    }

    #[test]
    fn masked_columns_cover_their_cells() {
        let masked = mask(
            TopSummary::Collapsed,
            &["USER", "VIRT", "RES", "%MEM", "TIME+"],
        )
        .apply(FRAMES);
        let rows: Vec<&str> = masked
            .lines()
            .filter(|line| line.starts_with("12345"))
            .collect();

        assert_eq!(
            rows,
            [
                "12345 ********* 20   0 ***************  0.0 *************** S harness-alpha",
                "12345 ********* 20   0 ***************  0.0 *************** S harness-alpha",
            ]
        );
    }

    #[rstest]
    #[case::first(
        "PID",
        "  PID USER      PR\n12345 nobody    20\n",
        "  PID USER      PR\n***** nobody    20\n"
    )]
    #[case::last(
        "COMMAND",
        "  PID COMMAND\n12345 sleep 10\n",
        "  PID COMMAND\n12345 ********\n"
    )]
    #[case::absent("RES", "  PID USER\n12345 nobody\n", "  PID USER\n12345 nobody\n")]
    fn a_column_at_an_edge_is_masked(
        #[case] column: &str,
        #[case] task_area: &str,
        #[case] expected: &str,
    ) {
        let frame = |area: &str| format!("top - 00:00:00 up 1 min\n\n{area}\n");

        assert_eq!(
            mask(TopSummary::Shown, &[column]).apply(&frame(task_area)),
            frame(expected)
        );
    }

    #[test]
    fn output_without_a_frame_is_unchanged() {
        let text = "top: unknown option 'x'\n\nUsage:\n top [options]\n";

        assert_eq!(mask(TopSummary::Collapsed, &["PID"]).apply(text), text);
    }

    #[rstest]
    #[case::empty("", true)]
    #[case::with_space("TIME +", true)]
    #[case::header("TIME+", false)]
    fn a_column_must_be_one_header(#[case] column: &str, #[case] invalid: bool) {
        assert_eq!(
            mask(TopSummary::Shown, &[column])
                .invalid_column()
                .is_some(),
            invalid
        );
    }
}
