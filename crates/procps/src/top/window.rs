// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.7 src/top/top.c (`calibrate_fields`,
// `build_headers`, `window_show`, `window_hlp`, `wins_usrselect` and the
// forest view). Row highlighting follows procps-ng v4.0.8 src/top/top.c
// (`task_show`), as do wider columns (`zap_fieldstab`). Scrolling follows
// procps-ng v4.0.8 src/top/top.c (`keys_window`, `window_hlp`, `show_scroll`,
// `calibrate_fields`), src/top/top.h and src/top/top_nls.c. Alternate
// windows follow v4.0.8 `build_headers`, `task_show` and `frame_hlp`.

use std::{cmp::Reverse, collections::HashMap, fmt::Write};

use procps_core::TaskState;

use crate::{
    top::{
        fields::{Alignment, Field, PID_WIDTH, Width},
        options::{UserFilter, UserMatch, Window, WindowFlags},
        row::{CommandLines, Row, Settings, cell, sort_value},
        screen::{Line, Style},
        text::justify_header,
    },
    values::Frame,
};

/// The columns of a window on a screen of a given width.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Columns {
    /// The fields that fit, with their widths (`procflgs` and `maxpflgs`).
    pub(crate) fields: Vec<(Field, usize)>,
    /// The zero-based group index when the window has a number prefix.
    group: Option<usize>,
    /// The column header (`columnhdr`).
    pub(crate) header: Vec<u8>,
}

impl Columns {
    /// The columns of `window` on a screen of `columns`, with `processors`
    /// processors, as procps-ng's `calibrate_fields` and `build_headers`
    /// choose them.
    #[cfg(test)]
    pub(crate) fn new(window: &Window, columns: usize, processors: usize) -> Self {
        Self::with_fixed_widest(window, columns, processors, 0, None, &mut Scroll::default())
    }

    pub(super) fn with_fixed_widest(
        window: &Window,
        columns: usize,
        processors: usize,
        fixed_widest: i32,
        group: Option<usize>,
        scroll: &mut Scroll,
    ) -> Self {
        let columns = columns.saturating_sub(usize::from(group.is_some()));
        // -1 starts at the base widths. procps-ng's subsequent automatic
        // growth needs truncation history across interactive refreshes and
        // a new batch snapshot plan after each change of widths.
        let extra = usize::try_from(fixed_widest).unwrap_or(0);
        let processor_width = processors.to_string().len().max(2);
        let fixed = |field: Field| match field.spec().width {
            Width::Fixed(width) => Some(width),
            Width::Widenable(width) => Some(width + extra),
            Width::Pid => Some(PID_WIDTH),
            Width::Processor => Some(processor_width),
            Width::Variable => None,
        };
        let mut shown: Vec<Field> = window
            .fields
            .iter()
            .filter(|(_, shown)| *shown)
            .map(|&(field, _)| field)
            .collect();

        if shown.is_empty() {
            shown.push(Field::Pid);
        }

        // End fits a suffix from the right. Right can move past that
        // starting point, all the way to the last enabled field.
        let minimum = |field: Field| fixed(field).unwrap_or(field.spec().name.len()) + 1;
        scroll.fields = shown.len();
        scroll.field = scroll.field.min(shown.len() - 1);
        scroll.end = 0;
        let mut remaining = columns;
        for (index, &field) in shown.iter().enumerate().rev() {
            let Some(room) = remaining.checked_sub(minimum(field)) else {
                break;
            };
            remaining = room;
            scroll.end = index;
        }

        let mut used = 0;
        let mut variable_cells = 0;
        let mut variable_count = 0;
        let mut fitting = Vec::new();

        for field in shown.into_iter().skip(scroll.field) {
            let length = minimum(field);

            if columns < used + length {
                break;
            }

            if fixed(field).is_none() {
                variable_count += 1;
                variable_cells += field.spec().name.len();
            }

            used += length;
            fitting.push(field);
        }

        scroll.variable = fitting.len() == 1 && variable_count == 1;
        let room = variable_cells + columns - used;
        let variable_width = room.checked_div(variable_count).unwrap_or(room);

        let fields: Vec<(Field, usize)> = fitting
            .into_iter()
            .map(|field| (field, fixed(field).unwrap_or(variable_width)))
            .collect();
        let mut header = Vec::with_capacity(columns + 1);
        if let Some(index) = group {
            header.push(b"1234"[index]);
        }
        header.extend(fields.iter().flat_map(|&(field, width)| {
            let spec = field.spec();
            let right = match spec.alignment {
                Alignment::Text => window.flags.contains(WindowFlags::SHOW_JRSTRS),
                Alignment::Number => window.flags.contains(WindowFlags::SHOW_JRNUMS),
            };

            justify_header(spec.name.as_bytes(), width, right)
        }));

        Self {
            fields,
            group,
            header,
        }
    }
}

/// Whether `row` passes the user filter (`wins_usrselect`). `-U` compares
/// the real, saved, file system and effective users. Darwin has no file
/// system user, which is the effective user on Linux unless a process
/// changes it.
fn selected_user(filter: Option<&UserFilter>, row: &Row<'_>) -> bool {
    let Some(filter) = filter else {
        return true;
    };
    let credentials = &row.task.process().info.credentials;
    let matches = match filter.matching {
        UserMatch::Any => [credentials.ruid, credentials.svuid, credentials.euid]
            .iter()
            .any(|uid| uid.as_raw() == filter.uid),
        UserMatch::Effective => credentials.euid.as_raw() == filter.uid,
    };

    matches == filter.include
}

/// The rows in the order of procps-ng's forest view (`forest_begin`). Only
/// an earlier leader in the stable start-time order can be a parent.
fn forest(rows: &mut Vec<Row<'_>>, context: &mut Frame<'_>) {
    sort(rows, Field::Started, false, context, WindowFlags::empty());

    let mut leaders = HashMap::<_, usize>::new();
    let mut children = vec![Vec::new(); rows.len()];
    let mut pending = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let info = &row.task.process().info;
        // A Darwin thread's ID need not equal the process ID, even for
        // the leader. Attach the other threads to their own leader.
        let parent = if row.task.is_leader() {
            info.ppid
        } else {
            info.pid
        };
        if let Some(&earlier) = leaders.get(&parent) {
            children[earlier].push(index);
        } else {
            pending.push((index, 0));
        }
        if row.task.is_leader() {
            leaders.insert(info.pid, index);
        }
    }

    // Visit each tree depth first without putting its depth on the call
    // stack. Only the command column caps the displayed indentation.
    pending.reverse();
    let mut arranged = Vec::with_capacity(rows.len());
    while let Some((index, level)) = pending.pop() {
        arranged.push(Row {
            level,
            ..rows[index]
        });
        pending.extend(
            children[index]
                .iter()
                .rev()
                .map(|&child| (child, level + 1)),
        );
    }
    *rows = arranged;
}

/// Sorts `rows` by `field`, from high to low if `descending`, with a stable
/// sort, as procps-ng's `procps_pids_sort` does.
fn sort(
    rows: &mut Vec<Row<'_>>,
    field: Field,
    descending: bool,
    context: &mut Frame<'_>,
    flags: WindowFlags,
) {
    let mut valued: Vec<_> = rows
        .drain(..)
        .map(|row| (sort_value(field, &row, context, flags), row))
        .collect();

    valued.sort_by(|(left, _), (right, _)| {
        let order = left.compare(right);

        if descending { order.reverse() } else { order }
    });
    rows.extend(valued.into_iter().map(|(_, row)| row));
}

/// Task-window motions in procps-ng's `keys_window`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Movement {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
}

/// Transient position and the geometry of the last frame. A key uses that
/// frame's dimensions but scans the next frame's sorted, unfiltered tasks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Scroll {
    pub(super) first_pid: Option<darwin_proc::Pid>,
    /// The index of the first task that the window shows (`begtask`).
    first: i64,
    /// The scan to make for a visible first task, or 0 (`begnext`).
    scan: i64,
    before_idle: (i64, i64),
    tasks: i64,
    /// The window's task limit, before clipping to the screen (`winlines`).
    lines: i64,
    /// Page movement allows for the header only in single-window mode.
    page: i64,
    /// Index among all enabled fields, including those off screen (`begpflg`).
    field: usize,
    fields: usize,
    /// Leftmost field of the suffix that fits (`endpflg`).
    end: usize,
    /// The only field on screen is variable-width (`VARright`).
    variable: bool,
    /// Cells skipped within variable-width fields (`varcolbeg`).
    offset: usize,
}

impl Default for Scroll {
    /// The state that procps-ng's `wins_stage_2` leaves (`mkVIZrow1`).
    fn default() -> Self {
        Self {
            first_pid: None,
            first: -1,
            scan: 1,
            before_idle: (0, 0),
            tasks: 0,
            lines: 0,
            page: 0,
            field: 0,
            fields: 0,
            end: 0,
            variable: false,
            offset: 0,
        }
    }
}

impl Scroll {
    pub(super) fn toggle_idle(&mut self, flags: &mut WindowFlags) {
        if flags.contains(WindowFlags::SHOW_IDLEPS) {
            self.before_idle = (self.first, self.scan);
            self.first = 0;
            self.scan = 0;
        } else {
            (self.first, self.scan) = std::mem::take(&mut self.before_idle);
        }
        flags.toggle(WindowFlags::SHOW_IDLEPS);
        self.rescan();
    }

    pub(super) fn reset_tasks(&mut self) {
        self.first = -1;
        self.scan = 1;
        self.before_idle = (0, 0);
    }

    pub(super) fn reset_fields(&mut self) {
        self.field = 0;
        self.offset = 0;
    }

    /// `do_key` requests a forward scan from the current row unless the
    /// command already requested a move (`mkVIZrow1`).
    pub(super) fn rescan(&mut self) {
        if self.scan == 0 {
            self.first -= 1;
            self.scan = 1;
        }
    }

    pub(super) fn apply(&mut self, movement: Movement, flags: WindowFlags) {
        const STEP: usize = 8;
        if self.tasks == 0 {
            return;
        }
        match movement {
            Movement::Left if self.variable && self.offset > 0 => {
                self.offset = self.offset.saturating_sub(STEP);
            }
            Movement::Left => self.field = self.field.saturating_sub(1),
            Movement::Right if self.variable => self.offset = self.offset.saturating_add(STEP),
            Movement::Right => self.field = (self.field + 1).min(self.fields.saturating_sub(1)),
            _ if !flags.contains(WindowFlags::SHOW_IDLEPS) => (),
            Movement::Up => self.scan = -1,
            Movement::Down => self.scan = 1,
            Movement::PageUp if self.first > 0 => self.scan = -self.page,
            Movement::PageDown if self.first < self.tasks - 1 => self.scan = self.page,
            Movement::PageUp | Movement::PageDown => (),
            Movement::Home => {
                self.first = 0;
                self.reset_fields();
            }
            Movement::End => {
                // This is a delta, even when the current row is not the first.
                self.scan = self.tasks - self.lines + 1;
                self.field = self.end;
                self.offset = 0;
            }
        }
        if flags.contains(WindowFlags::SHOW_TASKON) {
            self.rescan();
        }
    }

    pub(super) fn coordinates(&self, columns: usize) -> Line {
        let mut message = format!(
            "  scroll coordinates: y = {}/{} (tasks), x = {}/{} (fields)",
            self.first + 1,
            self.tasks,
            self.field + 1,
            self.fields.max(1)
        );
        if self.offset != 0 {
            write!(message, " + {}", self.offset).expect("writing to a string succeeds");
        }
        message.truncate(columns.saturating_sub(1));
        Line::new(Style::Normal, message)
    }

    /// `window_hlp` scans in the direction of the move and reverses at the
    /// edge if necessary. Ordinary refreshes, including batch frames after
    /// the first, leave the index alone even if the task there changes.
    fn locate(&mut self, rows: &[Row<'_>], mut visible: impl FnMut(&Row<'_>) -> bool) {
        if self.scan == 0 {
            return;
        }
        let target = self.first.saturating_add(self.scan);
        let start = usize::try_from(target).unwrap_or(0).min(rows.len() - 1);
        let found = if self.scan > 0 || target <= 0 {
            rows[start..]
                .iter()
                .position(&mut visible)
                .map(|i| start + i)
                .or_else(|| rows[..=start].iter().rposition(visible))
        } else {
            rows[..=start]
                .iter()
                .rposition(&mut visible)
                .or_else(|| rows[start..].iter().position(visible).map(|i| start + i))
        };
        self.first = found.and_then(|i| i64::try_from(i).ok()).unwrap_or(0);
        self.scan = 0;
    }
}

/// The task area of one frame: what a window shows, and what it needs to
/// show it.
pub(crate) struct TaskArea<'a> {
    /// The window.
    pub(crate) window: &'a Window,
    /// The columns.
    pub(crate) columns: &'a Columns,
    /// The user filter of `-u` or `-U`.
    pub(crate) user: Option<&'a UserFilter>,
    /// Lines still available, including headers.
    pub(super) remaining: i64,
    /// Visible windows still to draw, including this one.
    pub(super) windows: i64,
    /// What the values depend on.
    pub(crate) settings: &'a Settings,
}

impl TaskArea<'_> {
    /// The lines of the task area, each after a newline, as procps-ng's
    /// `window_show` writes them in batch mode: the column header, then a
    /// row for each task that fits. Return the number of lines written.
    pub(crate) fn write(
        &self,
        rows: Vec<Row<'_>>,
        scroll: &mut Scroll,
        context: &mut Frame<'_>,
        output: &mut Vec<u8>,
    ) -> i64 {
        self.show(rows, scroll, context, |_, bytes, _| {
            let end = bytes
                .iter()
                .rposition(|&byte| byte != b' ')
                .map_or(0, |last| last + 1);

            output.push(b'\n');
            output.extend_from_slice(&bytes[..end]);
        })
    }

    /// The header and task rows, including the padding in their last cells.
    pub(crate) fn styled(
        &self,
        rows: Vec<Row<'_>>,
        scroll: &mut Scroll,
        context: &mut Frame<'_>,
        output: &mut Vec<Line>,
    ) -> i64 {
        self.show(rows, scroll, context, |style, bytes, highlight| {
            let mut line = if let Some(range) = highlight
                && style == Style::Task
            {
                let mut line = Line::new(style, &bytes[..range.start]);
                line.push(Style::Highlight, &bytes[range.clone()]);
                line.push(style, &bytes[range.end..]);
                line
            } else {
                Line::new(style, bytes)
            };
            if let Some(index) = self.columns.group {
                line.set_group(index);
            }
            output.push(line);
        })
    }

    fn order(&self, rows: &mut Vec<Row<'_>>, context: &mut Frame<'_>) -> CommandLines {
        let flags = self.window.flags;
        let mut commands = CommandLines::default();
        if flags.contains(WindowFlags::SHOW_FOREST) {
            forest(rows, context);
        } else if self.window.sort == Field::Command && flags.contains(WindowFlags::SHOW_CMDLIN) {
            let mut key = |row: &Row<'_>| commands.get(&row.task, context.charset);
            if flags.contains(WindowFlags::QSRT_NORMAL) {
                rows.sort_by_cached_key(|row| Reverse(key(row)));
            } else {
                rows.sort_by_cached_key(key);
            }
        } else {
            sort(
                rows,
                self.window.sort,
                flags.contains(WindowFlags::QSRT_NORMAL),
                context,
                flags,
            );
        }

        commands
    }

    fn render_row(
        &self,
        row: &Row<'_>,
        offset: usize,
        context: &mut Frame<'_>,
        commands: &mut CommandLines,
    ) -> Option<(Vec<u8>, Option<std::ops::Range<usize>>)> {
        let mut highlight = None;
        let mut cells = Vec::with_capacity(self.columns.header.len());
        if self.columns.group.is_some() {
            cells.push(b' ');
        }
        for &(field, width) in &self.columns.fields {
            let value = cell(field, row, width, context, self.settings, commands, offset);
            if !self.window.filters.matches(field, &value) {
                return None;
            }
            if field == self.window.sort && self.window.flags.contains(WindowFlags::SHOW_HICOLS) {
                highlight = Some(cells.len()..cells.len() + value.len());
            }
            cells.extend(value);
        }
        Some((cells, highlight))
    }

    pub(super) fn find(
        &self,
        mut rows: Vec<Row<'_>>,
        scroll: &mut Scroll,
        context: &mut Frame<'_>,
        query: &[u8],
        found: &mut bool,
    ) -> bool {
        let mut commands = self.order(&mut rows, context);
        let start = usize::try_from(scroll.first).unwrap_or(0);
        for (index, row) in rows.iter().enumerate().skip(start) {
            let Some((cells, _)) = self.render_row(row, scroll.offset, context, &mut commands)
            else {
                continue;
            };
            if !cells.windows(query.len()).any(|part| part == query) {
                continue;
            }
            *found = true;
            if index != start {
                scroll.first = i64::try_from(index).expect("task index fits i64");
                scroll.scan = 0;
                return true;
            }
        }
        false
    }

    fn show(
        &self,
        mut rows: Vec<Row<'_>>,
        scroll: &mut Scroll,
        context: &mut Frame<'_>,
        mut line: impl FnMut(Style, &[u8], Option<std::ops::Range<usize>>),
    ) -> i64 {
        line(Style::Header, &self.columns.header, None);
        scroll.tasks = i64::try_from(rows.len()).unwrap_or(i64::MAX);
        scroll.lines = if self.window.max_tasks > 0 {
            i64::try_from(self.window.max_tasks).unwrap_or(i64::MAX)
        } else if self.columns.group.is_some() {
            (self.remaining - self.windows) / self.windows
        } else {
            self.remaining
        };
        scroll.page = scroll.lines - if self.columns.group.is_some() { 1 } else { 2 };
        if rows.is_empty() {
            return 1;
        }

        let flags = self.window.flags;
        let mut commands = self.order(&mut rows, context);
        let offset = scroll.offset;
        let mut render = |row: &Row<'_>| self.render_row(row, offset, context, &mut commands);
        scroll.locate(&rows, |row| {
            selected_user(self.user, row)
                && (self.window.filters.entries().len() == 0 || render(row).is_some())
        });
        let most = self.remaining.min(scroll.lines.saturating_add(1));
        let idle = flags.contains(WindowFlags::SHOW_IDLEPS);
        let mut shown = 1;

        for row in rows.iter().skip(usize::try_from(scroll.first).unwrap_or(0)) {
            if shown >= most {
                break;
            }

            let busy = row.delta.ticks.is_some_and(|ticks| ticks > 0);

            if (!idle && !busy) || !selected_user(self.user, row) {
                continue;
            }

            let Some((cells, column)) = render(row) else {
                continue;
            };

            if shown == 1 {
                scroll.first_pid = Some(row.task.process().info.pid);
            }
            let highlight = flags.contains(WindowFlags::SHOW_HIROWS)
                && row.task.state() == Some(TaskState::Running);
            line(
                if highlight {
                    Style::Highlight
                } else {
                    Style::Task
                },
                &cells,
                column,
            );
            shown += 1;
        }
        shown
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use darwin_proc::{Pid, RunState, Uid};
    use pretty_assertions::assert_eq;
    use procps_core::{Field as Value, Process, Snapshot, testing::thread};
    use rstest::rstest;

    use super::{Columns, Movement, Scroll, TaskArea};
    use crate::{
        system::testing::system,
        top::{
            fields::Field,
            options::{Scale, UserFilter, UserMatch, Window, WindowFlags},
            row::{Row, Settings},
            sample::{
                Delta,
                tests::{BOOT, busy, snapshot, system as host},
            },
            screen::{Line, Style},
            text::TimeUnit,
        },
        values::tests::frame,
    };

    #[test]
    fn the_default_columns_fill_the_screen() {
        let columns = Columns::new(&Window::default(), 80, 10);

        assert_eq!(
            (
                columns.fields,
                String::from_utf8_lossy(&columns.header).into_owned()
            ),
            (
                vec![
                    (Field::Pid, 5),
                    (Field::Euser, 8),
                    (Field::Priority, 3),
                    (Field::Nice, 3),
                    (Field::Virtual, 7),
                    (Field::Resident, 6),
                    (Field::Cpu, 5),
                    (Field::Memory, 5),
                    (Field::TimeHundredths, 9),
                    (Field::State, 1),
                    (Field::Command, 17),
                ],
                "  PID USER      PR  NI    VIRT    RES  %CPU  %MEM     TIME+ S COMMAND           "
                    .to_owned()
            )
        );
    }

    #[test]
    fn a_narrow_screen_leaves_out_the_fields_that_do_not_fit() {
        let mut window = Window::default();
        window
            .flags
            .toggle(WindowFlags::SHOW_JRNUMS | WindowFlags::SHOW_JRSTRS);

        let columns = Columns::new(&window, 40, 10);

        assert_eq!(
            String::from_utf8_lossy(&columns.header).into_owned(),
            "PID       USER PR  NI  VIRT    RES    "
        );
    }

    /// A process with `pid`, `parent` and `comm` that started `started`
    /// seconds after boot, owned by `uid`.
    fn process(pid: i32, parent: i32, comm: &str, started: u64, uid: u32) -> Process {
        let mut process = busy(pid, 0, 0, 0);

        process.info.ppid = Pid::from(parent);
        process.info.comm = comm.into();
        process.info.start_time = SystemTime::UNIX_EPOCH + Duration::from_secs(BOOT + started);
        process.info.credentials.euid = Uid::from(uid);
        process.info.credentials.ruid = Uid::from(uid);
        process.info.credentials.svuid = Uid::from(uid);

        process
    }

    /// A window that shows only the pid and the command name.
    fn narrow(flags: WindowFlags) -> Window {
        Window {
            fields: vec![(Field::Pid, true), (Field::Command, true)],
            flags,
            ..Window::default()
        }
    }

    /// The task area of `snapshot` for `window`, with `ticks` for each
    /// process, `user`, and `lines` lines.
    fn written(
        snapshot: &Snapshot,
        window: &Window,
        ticks: &[u32],
        user: Option<&UserFilter>,
        lines: i64,
        scroll: &mut Scroll,
    ) -> String {
        let system = system();
        let mut context = frame(snapshot, &system);
        let columns = Columns::with_fixed_widest(window, 20, 1, 0, None, scroll);
        let settings = Settings {
            flags: window.flags,
            scale: Scale::Mebibytes,
            zero_suppress: false,
            time_unit: TimeUnit::Seconds,
            cpu_scale: 1.0,
            cpu_maximum: 99.9,
            memory_total: Some(16 << 20),
        };
        let area = TaskArea {
            window,
            columns: &columns,
            user,
            remaining: lines,
            windows: 1,
            settings: &settings,
        };
        let rows = snapshot
            .processes
            .iter()
            .zip(ticks)
            .map(|(process, &ticks)| Row {
                task: process.linux_task(),
                delta: Delta {
                    ticks: Some(ticks),
                    ..Delta::default()
                },
                level: 0,
            })
            .collect();

        let mut output = Vec::new();
        area.write(rows, scroll, &mut context, &mut output);
        String::from_utf8_lossy(&output).into_owned()
    }

    #[rstest]
    #[case::resting(0)]
    #[case::moving_up(-1)]
    #[case::moving_down(1)]
    fn idle_toggles_preserve_the_pending_scroll(#[case] scan: i64) {
        let mut scroll = Scroll {
            first: 1,
            scan,
            tasks: 3,
            ..Scroll::default()
        };
        let mut expected = scroll;
        expected.rescan();
        let mut flags = WindowFlags::DEFAULT;
        for _ in 0..4 {
            scroll.toggle_idle(&mut flags);
        }
        assert_eq!((scroll, flags), (expected, WindowFlags::DEFAULT));
    }

    #[test]
    fn column_filters_skip_hidden_rows_in_both_directions() {
        let snapshot = snapshot(
            1.0,
            vec![
                process(10, 1, "keep", 1, 501),
                process(20, 1, "drop", 2, 501),
                process(30, 1, "keep", 3, 501),
            ],
            host(&[]),
        );
        let mut window =
            narrow(WindowFlags::DEFAULT - NAMES_WITHOUT_FOREST - WindowFlags::QSRT_NORMAL);
        window.sort = Field::Pid;
        window
            .filters
            .add(false, b"COMMAND=keep")
            .expect("valid filter");
        let mut scroll = Scroll::default();
        let render = |scroll: &mut Scroll| written(&snapshot, &window, &[0; 3], None, 2, scroll);
        let first = "\n  PID COMMAND\n   10 keep";
        let last = "\n  PID COMMAND\n   30 keep";
        assert_eq!(render(&mut scroll), first);
        for (movement, expected) in [
            (Movement::Down, last),
            (Movement::Down, last),
            (Movement::Up, first),
        ] {
            scroll.apply(movement, window.flags);
            assert_eq!(render(&mut scroll), expected);
        }
    }

    #[test]
    fn only_visible_columns_filter_rows_and_rejected_rows_do_not_use_space() {
        let snapshot = snapshot(
            1.0,
            vec![
                process(10, 1, "ten", 1, 501),
                process(20, 1, "twenty", 2, 501),
            ],
            host(&[]),
        );
        let mut window = narrow(WindowFlags::DEFAULT - NAMES_WITHOUT_FOREST);
        window.sort = Field::Pid;
        for raw in [b"COMMAND=TEN".as_slice(), b"PPID=999"] {
            window.filters.add(false, raw).expect("valid column filter");
        }
        assert_eq!(
            written(&snapshot, &window, &[0, 0], None, 2, &mut Scroll::default()),
            "\n  PID COMMAND\n   10 ten"
        );
    }

    #[test]
    fn rows_are_sorted_from_high_to_low() {
        let snapshot = snapshot(
            1.0,
            vec![
                process(10, 1, "ten", 1, 501),
                process(30, 1, "thirty", 2, 501),
                process(20, 1, "twenty", 3, 501),
            ],
            host(&[]),
        );
        let mut window = narrow(WindowFlags::DEFAULT - NAMES_WITHOUT_FOREST);
        window.sort = Field::Pid;

        assert_eq!(
            written(
                &snapshot,
                &window,
                &[0, 0, 0],
                None,
                100,
                &mut Scroll::default()
            ),
            "\n  PID COMMAND\n   30 thirty\n   20 twenty\n   10 ten"
        );
    }

    /// The flags to remove from the default ones for command names without
    /// the forest view.
    const NAMES_WITHOUT_FOREST: WindowFlags =
        WindowFlags::SHOW_CMDLIN.union(WindowFlags::SHOW_FOREST);

    #[test]
    fn idle_tasks_other_users_and_rows_beyond_the_screen_are_left_out() {
        let snapshot = snapshot(
            1.0,
            vec![
                process(10, 1, "idle", 1, 501),
                process(20, 1, "busy", 2, 501),
                process(30, 1, "other", 3, 502),
                process(40, 1, "also", 4, 501),
                process(50, 1, "hidden", 5, 501),
            ],
            host(&[]),
        );
        let mut window = narrow(WindowFlags::DEFAULT - NAMES_WITHOUT_FOREST);
        window
            .flags
            .remove(WindowFlags::SHOW_IDLEPS | WindowFlags::QSRT_NORMAL);
        window.sort = Field::Pid;
        let user = UserFilter {
            uid: 501,
            matching: UserMatch::Effective,
            include: true,
        };

        assert_eq!(
            written(
                &snapshot,
                &window,
                &[0, 3, 4, 5, 6],
                Some(&user),
                3,
                &mut Scroll::default()
            ),
            "\n  PID COMMAND\n   20 busy\n   40 also"
        );
    }

    #[rstest]
    #[case::effective(UserMatch::Effective, true, "\n  PID COMMAND\n   20 effective")]
    #[case::any(
        UserMatch::Any,
        true,
        "\n  PID COMMAND\n   20 effective\n   30 saved\n   40 real"
    )]
    #[case::not_effective(
        UserMatch::Effective,
        false,
        "\n  PID COMMAND\n   10 other\n   30 saved\n   40 real"
    )]
    #[case::none(UserMatch::Any, false, "\n  PID COMMAND\n   10 other")]
    fn the_user_filter_compares_the_users_that_its_option_names(
        #[case] matching: UserMatch,
        #[case] include: bool,
        #[case] expected: &str,
    ) {
        let user = |pid, comm, [ruid, euid, svuid]: [u32; 3]| {
            let mut process = process(pid, 1, comm, 1, 0);
            let credentials = &mut process.info.credentials;
            credentials.ruid = Uid::from(ruid);
            credentials.euid = Uid::from(euid);
            credentials.svuid = Uid::from(svuid);

            process
        };
        let snapshot = snapshot(
            1.0,
            vec![
                user(10, "other", [502, 502, 502]),
                user(20, "effective", [502, 501, 502]),
                user(30, "saved", [502, 502, 501]),
                user(40, "real", [501, 502, 502]),
            ],
            host(&[]),
        );
        let mut window = narrow(WindowFlags::DEFAULT - NAMES_WITHOUT_FOREST);
        window.flags.remove(WindowFlags::QSRT_NORMAL);
        window.sort = Field::Pid;
        let filter = UserFilter {
            uid: 501,
            matching,
            include,
        };

        assert_eq!(
            written(
                &snapshot,
                &window,
                &[0, 0, 0, 0],
                Some(&filter),
                100,
                &mut Scroll::default()
            ),
            expected
        );
    }

    #[test]
    fn a_window_shows_at_most_its_maximum_of_tasks() {
        let snapshot = snapshot(
            1.0,
            vec![
                process(10, 1, "first", 1, 501),
                process(20, 1, "second", 2, 501),
                process(30, 1, "third", 3, 501),
            ],
            host(&[]),
        );
        let mut window = narrow(WindowFlags::DEFAULT - NAMES_WITHOUT_FOREST);
        window.flags.remove(WindowFlags::QSRT_NORMAL);
        window.sort = Field::Pid;
        window.max_tasks = 2;

        assert_eq!(
            written(
                &snapshot,
                &window,
                &[0, 0, 0],
                None,
                100,
                &mut Scroll::default()
            ),
            "\n  PID COMMAND\n   10 first\n   20 second"
        );
    }

    #[test]
    fn the_first_frame_starts_at_the_first_task_of_the_user_filter() {
        let first = snapshot(
            1.0,
            vec![
                process(10, 1, "other", 1, 502),
                process(20, 1, "mine", 2, 501),
            ],
            host(&[]),
        );
        let second = snapshot(
            2.0,
            vec![
                process(5, 1, "early", 0, 501),
                process(10, 1, "other", 1, 502),
                process(20, 1, "mine", 2, 501),
            ],
            host(&[]),
        );
        let mut window = narrow(WindowFlags::DEFAULT - NAMES_WITHOUT_FOREST);
        window.flags.remove(WindowFlags::QSRT_NORMAL);
        window.sort = Field::Pid;
        let user = UserFilter {
            uid: 501,
            matching: UserMatch::Any,
            include: true,
        };
        let mut scroll = Scroll::default();

        assert_eq!(
            (
                written(&first, &window, &[0, 0], Some(&user), 100, &mut scroll),
                written(&second, &window, &[0, 0, 0], Some(&user), 100, &mut scroll),
            ),
            (
                "\n  PID COMMAND\n   20 mine".to_owned(),
                "\n  PID COMMAND\n   20 mine".to_owned(),
            )
        );
    }

    #[test]
    fn scrolling_skips_other_users_in_both_directions_but_counts_their_rows() {
        let snapshot = snapshot(
            1.0,
            (1..=5)
                .map(|pid| process(pid, 0, "task", 1, if pid % 2 == 0 { 501 } else { 502 }))
                .collect(),
            host(&[]),
        );
        let mut window =
            narrow(WindowFlags::DEFAULT - NAMES_WITHOUT_FOREST - WindowFlags::QSRT_NORMAL);
        window.sort = Field::Pid;
        let user = UserFilter {
            uid: 501,
            matching: UserMatch::Effective,
            include: true,
        };
        let mut scroll = Scroll::default();
        let draw =
            |scroll: &mut Scroll| written(&snapshot, &window, &[0; 5], Some(&user), 2, scroll);
        let first = "\n  PID COMMAND\n    2 task";
        let last = "\n  PID COMMAND\n    4 task";
        assert_eq!(draw(&mut scroll), first);
        for (movement, expected) in [
            (Movement::Down, last),
            (Movement::Down, last),
            (Movement::Up, first),
            (Movement::Up, first),
        ] {
            scroll.apply(movement, window.flags);
            assert_eq!(draw(&mut scroll), expected);
        }
        assert_eq!(
            scroll.coordinates(80),
            Line::new(
                Style::Normal,
                "  scroll coordinates: y = 2/5 (tasks), x = 1/2 (fields)"
            )
        );
        assert_eq!(
            scroll.coordinates(12),
            Line::new(Style::Normal, "  scroll co")
        );
    }

    #[test]
    fn pages_overlap_and_end_adds_the_last_page_offset_to_the_current_row() {
        let snapshot = snapshot(
            1.0,
            (1..=8).map(|pid| process(pid, 0, "task", 1, 501)).collect(),
            host(&[]),
        );
        let mut window =
            narrow(WindowFlags::DEFAULT - NAMES_WITHOUT_FOREST - WindowFlags::QSRT_NORMAL);
        window.sort = Field::Pid;
        let mut scroll = Scroll::default();
        let draw = |scroll: &mut Scroll| written(&snapshot, &window, &[0; 8], None, 4, scroll);
        let first = "\n  PID COMMAND\n    1 task\n    2 task\n    3 task";
        assert_eq!(draw(&mut scroll), first);
        for (movement, expected) in [
            (
                Movement::PageDown,
                "\n  PID COMMAND\n    3 task\n    4 task\n    5 task",
            ),
            (Movement::End, "\n  PID COMMAND\n    8 task"),
            (
                Movement::PageUp,
                "\n  PID COMMAND\n    6 task\n    7 task\n    8 task",
            ),
            (Movement::Home, first),
        ] {
            scroll.apply(movement, window.flags);
            assert_eq!(draw(&mut scroll), expected);
        }
    }

    #[test]
    fn end_fits_the_rightmost_fields_and_hiding_idle_tasks_disables_home_and_end() {
        let snapshot = snapshot(1.0, vec![process(1, 0, "task", 1, 501)], host(&[]));
        let mut window = narrow(WindowFlags::DEFAULT - NAMES_WITHOUT_FOREST);
        window.fields = vec![
            (Field::Pid, true),
            (Field::Euser, true),
            (Field::Nice, false),
            (Field::Priority, true),
            (Field::Command, true),
        ];
        let mut scroll = Scroll::default();
        let draw = |scroll: &mut Scroll| written(&snapshot, &window, &[1], None, 4, scroll);
        let first = draw(&mut scroll);
        scroll.apply(Movement::End, window.flags - WindowFlags::SHOW_IDLEPS);
        assert_eq!(draw(&mut scroll), first);
        scroll.apply(Movement::End, window.flags);
        assert_eq!(draw(&mut scroll), "\n PR COMMAND\n 20 task");
        scroll.apply(Movement::Home, window.flags - WindowFlags::SHOW_IDLEPS);
        assert_eq!(draw(&mut scroll), "\n PR COMMAND\n 20 task");
        scroll.reset_fields();
        assert_eq!(draw(&mut scroll), first);
    }

    #[test]
    fn the_forest_view_puts_children_under_their_parents() {
        let snapshot = snapshot(
            1.0,
            vec![
                process(1, 0, "launchd", 1, 0),
                process(10, 1, "shell", 2, 501),
                process(20, 10, "child", 3, 501),
                process(30, 1, "daemon", 4, 501),
            ],
            host(&[]),
        );
        let mut window = narrow(WindowFlags::DEFAULT - WindowFlags::SHOW_CMDLIN);
        window.sort = Field::Pid;

        assert_eq!(
            written(
                &snapshot,
                &window,
                &[0, 0, 0, 0],
                None,
                100,
                &mut Scroll::default()
            ),
            "\n  PID COMMAND\n    1 launchd\n   10  `- shell\n   20      `- child\n   30  `- daemon"
        );
    }

    #[test]
    fn the_forest_view_orders_the_trees_by_start_time() {
        let snapshot = snapshot(
            1.0,
            vec![
                process(5, 0, "late", 9, 501),
                process(10, 0, "early", 2, 501),
                process(20, 10, "second", 7, 501),
                process(30, 10, "first", 3, 501),
            ],
            host(&[]),
        );
        let mut window = narrow(WindowFlags::DEFAULT - WindowFlags::SHOW_CMDLIN);
        window.sort = Field::Pid;

        assert_eq!(
            written(
                &snapshot,
                &window,
                &[0, 0, 0, 0],
                None,
                100,
                &mut Scroll::default()
            ),
            "\n  PID COMMAND\n   10 early\n   30  `- first\n   20  `- second\n    5 late"
        );
    }

    #[test]
    fn only_an_earlier_leader_can_be_a_parent_even_for_start_time_ties() {
        let snapshot = snapshot(
            5.0,
            vec![
                process(10, 30, "early", 1, 501),
                process(20, 99, "detached", 1, 501),
                process(30, 0, "late", 1, 501),
                process(40, 10, "first", 1, 501),
                process(50, 10, "second", 1, 501),
            ],
            host(&[]),
        );
        let window = narrow(WindowFlags::DEFAULT - WindowFlags::SHOW_CMDLIN);
        assert_eq!(
            written(
                &snapshot,
                &window,
                &[0; 5],
                None,
                100,
                &mut Scroll::default()
            ),
            "\n  PID COMMAND\n   10 early\n   40  `- first\n   50  `- second\n   20 detached\n   30 late"
        );
    }

    #[test]
    fn the_display_cap_does_not_limit_the_depth_of_the_tree() {
        let snapshot = snapshot(
            5.0,
            (1..=150)
                .map(|pid| process(pid, pid - 1, "child", 1, 501))
                .collect(),
            host(&[]),
        );
        let system = system();
        let mut context = frame(&snapshot, &system);
        let mut rows = snapshot
            .processes
            .iter()
            .map(|process| Row {
                task: process.linux_task(),
                delta: Delta::default(),
                level: 0,
            })
            .collect();
        super::forest(&mut rows, &mut context);
        assert_eq!(
            rows.iter()
                .map(|row| (row.task.id(), row.level))
                .collect::<Vec<_>>(),
            (0..150)
                .map(|level| (u64::try_from(level + 1).expect("small pid"), level))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_process_s_threads_are_its_children_in_the_forest_view() {
        let mut threaded = process(10, 1, "worker", 1, 501);
        threaded.threads = Some(Value::Available(vec![
            thread(8, b"", RunState::Waiting),
            thread(9, b"io~6", RunState::Running),
        ]));
        let snapshot = snapshot(1.0, vec![threaded], host(&[]));
        let system = system();
        let mut context = frame(&snapshot, &system);
        let window = narrow(WindowFlags::DEFAULT - WindowFlags::SHOW_CMDLIN);
        let columns = Columns::new(&window, 20, 1);
        let settings = Settings {
            flags: window.flags,
            scale: Scale::Mebibytes,
            zero_suppress: false,
            time_unit: TimeUnit::Seconds,
            cpu_scale: 1.0,
            cpu_maximum: 99.9,
            memory_total: None,
        };
        let area = TaskArea {
            window: &window,
            columns: &columns,
            user: None,
            remaining: 3,
            windows: 1,
            settings: &settings,
        };
        let rows: Vec<_> = snapshot.processes[0]
            .linux_tasks()
            .into_iter()
            .map(|task| Row {
                task,
                delta: Delta::default(),
                level: 0,
            })
            .collect();

        let mut lines = Vec::new();
        area.styled(
            rows.clone(),
            &mut Scroll::default(),
            &mut context,
            &mut lines,
        );
        assert_eq!(
            lines,
            vec![
                Line::new(Style::Header, "  PID COMMAND       "),
                Line::new(Style::Task, "    8 worker        "),
                Line::new(Style::Highlight, "    9  `- io~6      "),
            ]
        );
        let mut output = Vec::new();
        area.write(rows, &mut Scroll::default(), &mut context, &mut output);
        assert_eq!(
            String::from_utf8_lossy(&output).into_owned(),
            "\n  PID COMMAND\n    8 worker\n    9  `- io~6"
        );
    }
}
