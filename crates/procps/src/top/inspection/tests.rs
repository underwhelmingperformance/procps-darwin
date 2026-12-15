// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    fs,
    time::{Duration, Instant},
};

use pretty_assertions::assert_eq;
use rstest::rstest;

use super::{Inspections, source::Source, viewer::Viewer};
use crate::top::{input::Key, summary::Screen};

#[test]
fn only_an_opened_configuration_supplies_demos() {
    assert!(Inspections::new(None).entries.is_empty());
    let demos = Inspections::new(Some(b"# comment\n\nbad\n"));
    assert_eq!(
        demos
            .entries
            .iter()
            .map(|entry| entry.name.as_slice())
            .collect::<Vec<_>>(),
        [b"Open Files".as_slice(), b"NUMA Info", b"Log"]
    );
}

#[test]
fn reading_the_menu_does_not_execute_any_entry() -> std::io::Result<()> {
    let home = tempfile::tempdir()?;
    let path = home.path().join("marker");
    let records = format!(
        "pipe\tTest\tprintf ok > '{}'\nfile\tEmpty\t/dev/null\n",
        path.display()
    );
    let mut menu = Inspections::new(Some(records.as_bytes()));
    menu.open(42, b"test".to_vec());
    menu.key(Key::Right, SCREEN);
    menu.key(Key::Left, SCREEN);
    assert!(!path.exists());
    menu.key(Key::Enter, SCREEN);
    let until = Instant::now() + Duration::from_secs(5);
    while menu.busy() {
        assert!(Instant::now() < until);
        menu.poll();
        std::thread::yield_now();
    }
    assert_eq!(fs::read(path)?, b"ok");
    Ok(())
}

#[rstest]
#[case(b"file\tList\t/tmp/%d/%%", Source::File, b"/tmp/42/%")]
#[case(b"P\tList\tprintf %%s %d", Source::Pipe, b"printf %s 42")]
#[case(b"File\tList\t/tmp/data", Source::File, b"/tmp/data")]
fn templates(#[case] line: &[u8], #[case] source: Source, #[case] expected: &[u8]) {
    let menu = Inspections::new(Some(line));
    let entry = &menu.entries[0];
    assert_eq!(
        (entry.source, entry.expand(42).expect("valid template")),
        (source, expected.to_vec())
    );
}

const SCREEN: Screen = Screen {
    rows: 8,
    columns: 80,
};

#[test]
fn searches_skip_the_anchor_but_include_later_matches_on_the_same_line() {
    let mut viewer = Viewer::new(b"ab ab\n\0ab\n".to_vec());
    let mut found = false;
    assert!(viewer.find(b"ab", &mut found));
    assert_eq!(viewer.position(), (0, 3));
    assert!(viewer.find(b"ab", &mut found));
    assert_eq!(viewer.position(), (1, 1));
    assert!(!viewer.find(b"ab", &mut found));
    assert_eq!(viewer.position(), (1, 1));
}

#[test]
fn control_characters_and_binary_data_are_not_terminal_commands() {
    let viewer = Viewer::new(b"a\x1b[H\x00\xff\n".to_vec());
    let rows = viewer.lines(SCREEN, b"");
    assert_eq!(rows[0].as_bytes(), b"a^[[H^@<FF>");
}

#[test]
fn only_visible_text_is_formatted_on_a_long_line() {
    let mut viewer = Viewer::new(vec![b'x'; 100_000]);
    viewer.navigate(Key::Right, SCREEN);
    let (rows, _) = viewer.render(42, b"test", &super::source::Entry::demo("List"), SCREEN);
    assert_eq!(rows[4].as_bytes(), [b'x'; 80]);
}

#[test]
fn a_nul_cannot_turn_a_line_into_a_different_command() {
    assert!(super::source::Entry::parse(b"pipe\tLabel\techo prefix\0 suffix").is_none());
}

#[test]
fn pages_keep_a_context_line_and_home_and_end_reset_the_column() {
    let mut viewer = Viewer::new(b"0\n1\n2\n3\n4\n5\n6\n7\n8".to_vec());
    let positions = [Key::Right, Key::PageDown, Key::End, Key::PageUp, Key::Home].map(|key| {
        viewer.navigate(key, SCREEN);
        viewer.position()
    });
    assert_eq!(positions, [(0, 8), (3, 8), (5, 0), (2, 0), (0, 0)]);
}
