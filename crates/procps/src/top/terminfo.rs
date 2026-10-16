// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::Read,
    os::unix::ffi::{OsStrExt, OsStringExt},
};

use crate::ps::system::System;

/// The terminfo database that macOS's curses library reads by default.
const SYSTEM_DATABASE: &[u8] = b"/usr/share/terminfo";

/// `directory` without tabs and newlines, and without a backslash before a
/// newline, as ncurses' `trim_formatting` removes them from each directory of
/// its search list.
fn trimmed(directory: &[u8]) -> Vec<u8> {
    let mut trimmed = Vec::with_capacity(directory.len());

    for (index, &byte) in directory.iter().enumerate() {
        let before_newline = byte == b'\\' && directory.get(index + 1) == Some(&b'\n');

        if !before_newline && byte != b'\n' && byte != b'\t' {
            trimmed.push(byte);
        }
    }

    trimmed
}

/// The directories that ncurses searches for a terminfo entry, in its order:
/// `TERMINFO`, `.terminfo` in the home directory, each directory of
/// `TERMINFO_DIRS`, and the system's database. ncurses reads an empty entry of
/// `TERMINFO_DIRS` as the system's database.
fn directories(system: &dyn System) -> Vec<Vec<u8>> {
    let mut directories = Vec::new();

    if let Some(terminfo) = system
        .variable("TERMINFO")
        .filter(|value| !value.is_empty())
    {
        directories.push(terminfo.into_vec());
    }

    if let Some(home) = system.variable("HOME").filter(|value| !value.is_empty()) {
        directories.push([home.as_bytes(), b"/.terminfo"].concat());
    }

    if let Some(list) = system.variable("TERMINFO_DIRS") {
        for directory in list.as_bytes().split(|&byte| byte == b':') {
            let directory = if directory.is_empty() {
                SYSTEM_DATABASE
            } else {
                directory
            };

            directories.push(directory.to_vec());
        }
    }

    directories.push(SYSTEM_DATABASE.to_vec());
    directories
        .iter()
        .map(|directory| trimmed(directory))
        .collect()
}

/// The capabilities of a compiled terminfo entry that decide whether
/// `setupterm` accepts the terminal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Entry {
    /// `gn`: the entry describes a generic line type, not a terminal.
    generic: bool,
    /// `hc`: the terminal prints on paper.
    hard_copy: bool,
}

/// The largest numbers of standard boolean, numeric and string capabilities
/// (`BOOLCOUNT`, `NUMCOUNT` and `STRCOUNT`).
const CAPABILITIES: (usize, usize, usize) = (44, 39, 414);

/// The most bytes of the name field that ncurses reads (`MAX_NAME_SIZE`).
const NAME_LIMIT: usize = 512;

/// A cursor over the bytes of an entry, which reads as ncurses' `fake_read`
/// does: a read past the end returns the bytes that remain.
struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    /// Up to `count` bytes, fewer at the end of the entry.
    fn take(&mut self, count: usize) -> &'a [u8] {
        let end = self.bytes.len().min(self.offset.saturating_add(count));
        let taken = &self.bytes[self.offset.min(end)..end];

        self.offset = end;
        taken
    }

    /// Exactly `count` bytes, or `None` if the entry ends first.
    fn exactly(&mut self, count: usize) -> Option<&'a [u8]> {
        let taken = self.take(count);

        (taken.len() == count).then_some(taken)
    }
}

/// The index of `gn` among the boolean capabilities.
const GENERIC: usize = 6;

/// The index of `hc` among the boolean capabilities.
const HARD_COPY: usize = 7;

impl Entry {
    /// The entry in `bytes`, the start of a file in terminfo's compiled
    /// format with 16-bit or 32-bit numbers, or `None` if ncurses'
    /// `_nc_read_termtype` would reject it. This reads each part as
    /// `_nc_read_termtype` does: the header, at most 512 bytes of names, which
    /// may be cut short, the booleans, a padding byte if there is one, the
    /// numbers, and with strings, their offsets and the string table. It does
    /// not read the extended capabilities that can follow, which ncurses also
    /// checks. A boolean is set only if its byte is 1, as `_nc_setup_tinfo`
    /// clears any other value.
    fn parse(bytes: &[u8]) -> Option<Self> {
        let mut cursor = Cursor { bytes, offset: 0 };
        let header: Vec<i16> = cursor
            .exactly(12)?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| i16::from_le_bytes(pair))
            .collect();
        let (number_size, entry_limit) = match header[0] {
            0o432 => (2, 4096),
            0o1036 => (4, 32768),
            _ => return None,
        };
        let count = |index: usize| usize::try_from(header[index]).ok();
        let names = count(1)?;
        let booleans = count(2)?;
        let numbers = count(3)?;
        let strings = count(4)?;
        let table = count(5)?;

        if booleans > CAPABILITIES.0
            || numbers > CAPABILITIES.1
            || strings > CAPABILITIES.2
            || 2 * strings >= entry_limit
        {
            return None;
        }

        cursor.take(names.min(NAME_LIMIT));

        let flags = cursor.exactly(booleans)?;

        // ncurses decides the padding from the declared size of the names,
        // and does not check that the padding byte is there.
        if (names + booleans) % 2 == 1 {
            cursor.take(1);
        }

        cursor.exactly(numbers * number_size)?;

        if strings > 0 {
            let offsets = cursor.exactly(2 * strings)?;
            let string_table = cursor.exactly(table)?;

            // An offset of -1 or -2 marks an absent or cancelled string, and
            // one beyond the table is absent too, but ncurses'
            // `convert_strings` rejects an offset at the table's end and any
            // other negative one.
            let invalid = offsets
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&pair| i16::from_le_bytes(pair))
                .any(|offset| {
                    offset < -2
                        || usize::try_from(offset).is_ok_and(|offset| offset == string_table.len())
                });

            if invalid {
                return None;
            }
        }

        let flag = |index: usize| flags.get(index) == Some(&1);

        Some(Self {
            generic: flag(GENERIC),
            hard_copy: flag(HARD_COPY),
        })
    }
}

/// The most bytes of a candidate file that ncurses reads
/// (`MAX_ENTRY_SIZE + 1`). It parses those bytes as the whole entry.
pub(crate) const READ_LIMIT: u64 = 32769;

/// The first `limit` bytes of the file at `path`, or fewer if the file is
/// shorter, or `None` if the file cannot be read.
pub(crate) fn read_prefix(path: &OsStr, limit: u64) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();

    File::open(path)
        .ok()?
        .take(limit)
        .read_to_end(&mut bytes)
        .ok()?;

    Some(bytes)
}

/// Whether ncurses' `setupterm` accepts the terminal that `TERM` names.
///
/// ncurses rejects an empty name, `.`, `..`, and a name with a `/` or a `:`.
/// For any other name, the check looks in each terminfo directory, in
/// ncurses' order, for a file named after the terminal in a subdirectory
/// named after the terminal's first character or after that character's code
/// in hexadecimal. `read` returns at most the given number of bytes of a
/// file, or `None` if it cannot read the file, and the check asks for the
/// [`READ_LIMIT`] bytes that ncurses reads. The first file that
/// [`Entry::parse`] accepts decides, and ncurses rejects a generic or
/// hard-copy terminal (`gn` or `hc`).
///
/// The check differs from ncurses 6.6 in three ways. It does not read hashed
/// databases, which macOS does not use, or a `TERMINFO` value that encodes a
/// description itself. It does not check an entry's extended capabilities.
/// It tries both subdirectories in each directory. ncurses tries the letter
/// subdirectory on a case-sensitive file system and the hexadecimal one
/// otherwise, so the results differ for a directory that has a rejected entry
/// in one subdirectory and an accepted entry in the other.
pub(crate) fn terminal_is_known(
    system: &dyn System,
    read: &dyn Fn(&OsStr, u64) -> Option<Vec<u8>>,
) -> bool {
    let Some(name) = system.variable("TERM") else {
        return false;
    };
    let name = name.as_bytes();
    let Some(&first) = name.first() else {
        return false;
    };

    if name == b"." || name == b".." || name.contains(&b'/') || name.contains(&b':') {
        return false;
    }

    let entry = directories(system).iter().find_map(|directory| {
        [vec![first], format!("{first:02x}").into_bytes()]
            .iter()
            .find_map(|subdirectory| {
                let path = [directory.as_slice(), b"/", subdirectory, b"/", name].concat();

                Entry::parse(&read(&OsString::from_vec(path), READ_LIMIT)?)
            })
    });

    entry.is_some_and(|entry| !entry.generic && !entry.hard_copy)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{collections::HashMap, ffi::OsStr};

    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{Entry, READ_LIMIT, read_prefix, terminal_is_known};
    use crate::ps::system::testing::FakeSystem;

    /// A compiled entry with `magic`, the names `x|test`, the boolean
    /// capabilities `booleans`, one number of `number_size` bytes, and two
    /// strings at the offsets `offsets` in a table of 4 bytes. A 32-bit
    /// number's upper half is 4, so reading it as 16-bit numbers would give a
    /// string offset at the end of the table.
    fn compiled(magic: u16, booleans: &[u8], number_size: usize, offsets: [i16; 2]) -> Vec<u8> {
        let names = b"x|test\0";
        let header = [
            magic,
            7,
            u16::try_from(booleans.len()).unwrap_or(0),
            1,
            2,
            4,
        ];
        let mut bytes: Vec<u8> = header
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect();

        bytes.extend_from_slice(names);
        bytes.extend_from_slice(booleans);

        if bytes.len() % 2 == 1 {
            bytes.push(0);
        }

        let mut number = vec![0; number_size];

        if number_size == 4 {
            number[2] = 4;
        }

        bytes.extend(number);
        bytes.extend(offsets.iter().flat_map(|offset| offset.to_le_bytes()));
        bytes.extend_from_slice(b"ab\0\0");
        bytes
    }

    /// An entry with 16-bit numbers and the boolean capabilities `booleans`.
    pub(crate) fn legacy(booleans: &[u8]) -> Vec<u8> {
        compiled(0o432, booleans, 2, [0, -1])
    }

    /// A file with 16-bit numbers whose header declares `counts`: the sizes
    /// of the names and of the string table, and the numbers of booleans,
    /// numbers and strings, in the header's order. `body` follows the header,
    /// and need not contain what the header declares.
    fn declared(counts: [u16; 5], body: &[u8]) -> Vec<u8> {
        [0o432]
            .iter()
            .chain(&counts)
            .flat_map(|value| value.to_le_bytes())
            .chain(body.iter().copied())
            .collect()
    }

    /// A file with a name field of 600 bytes, whose bytes from 512 to 519
    /// set only `gn`, followed by 8 booleans that set nothing.
    fn long_names() -> Vec<u8> {
        let mut names = vec![b'n'; 600];
        names[512..520].copy_from_slice(&[0, 0, 0, 0, 0, 0, 1, 0]);
        names[599] = 0;

        declared([600, 8, 0, 0, 0], &[names, vec![0; 8]].concat())
    }

    /// A generic entry with one string in a table of 32767 bytes, which ends
    /// after the 32769 bytes that ncurses reads.
    fn large_generic() -> Vec<u8> {
        let mut body = b"x|test\0".to_vec();
        body.extend_from_slice(&[0, 0, 0, 0, 0, 0, 1, 0, 0]);
        body.extend_from_slice(&0_i16.to_le_bytes());
        body.extend(std::iter::repeat_n(0, 32767));

        declared([7, 8, 0, 1, 32767], &body)
    }

    #[rstest]
    #[case::terminal(legacy(&[0, 1, 0, 0, 0, 0, 0, 0]), Some((false, false)))]
    #[case::generic(legacy(&[0, 1, 0, 0, 0, 0, 1, 0]), Some((true, false)))]
    #[case::hard_copy(legacy(&[0, 0, 0, 0, 0, 0, 0, 1]), Some((false, true)))]
    #[case::few_booleans(legacy(&[0, 1]), Some((false, false)))]
    #[case::wide_numbers(compiled(0o1036, &[0; 8], 4, [0, -2]), Some((false, false)))]
    #[case::string_beyond_the_table(compiled(0o432, &[0; 8], 2, [9, 0]), Some((false, false)))]
    #[case::string_at_the_end_of_the_table(compiled(0o432, &[0; 8], 2, [4, 0]), None)]
    #[case::negative_string(compiled(0o432, &[0; 8], 2, [-3, 0]), None)]
    #[case::wrong_magic(compiled(0o433, &[0; 8], 2, [0, 0]), None)]
    #[case::too_many_booleans(legacy(&[0; 45]), None)]
    #[case::cut_short(legacy(&[0; 8])[..20].to_vec(), None)]
    #[case::boolean_two(legacy(&[0, 1, 0, 0, 0, 0, 2, 0]), Some((false, false)))]
    #[case::boolean_cancelled(legacy(&[0, 1, 0, 0, 0, 0, 0, 0xfe]), Some((false, false)))]
    #[case::header_only(declared([100, 0, 0, 0, 0], b""), Some((false, false)))]
    #[case::no_strings_and_no_table(declared([7, 0, 0, 0, 100], b"x|test\0"), Some((false, false)))]
    #[case::no_padding(declared([7, 0, 0, 0, 0], b"x|test\0"), Some((false, false)))]
    #[case::long_names(long_names(), Some((true, false)))]
    #[case::too_many_numbers(declared([7, 0, 40, 0, 0], &[0; 88]), None)]
    #[case::too_many_strings(declared([7, 0, 0, 415, 0], &[&[0; 8][..], &[0xff; 830]].concat()), None)]
    #[case::most_strings(declared([7, 0, 0, 414, 0], &[&[0; 8][..], &[0xff; 828]].concat()), Some((false, false)))]
    #[case::table_cut_short(legacy(&[0; 8])[..legacy(&[0; 8]).len() - 1].to_vec(), None)]
    #[case::large_table(large_generic(), Some((true, false)))]
    #[case::large_table_as_ncurses_reads_it(large_generic()[..32769].to_vec(), None)]
    #[case::empty(Vec::new(), None)]
    fn an_entry_is_read_as_ncurses_reads_it(
        #[case] bytes: Vec<u8>,
        #[case] expected: Option<(bool, bool)>,
    ) {
        assert_eq!(
            Entry::parse(&bytes).map(|entry| (entry.generic, entry.hard_copy)),
            expected
        );
    }

    #[rstest]
    #[case::unset(&[], &[], false)]
    #[case::empty(&[("TERM", "")], &[], false)]
    #[case::system(&[("TERM", "xterm")], &[("/usr/share/terminfo/78/xterm", "terminal")], true)]
    #[case::unknown(
        &[("TERM", "nosuchterm")],
        &[("/usr/share/terminfo/78/xterm", "terminal")],
        false
    )]
    #[case::generic(&[("TERM", "unknown")], &[("/usr/share/terminfo/75/unknown", "generic")], false)]
    #[case::hard_copy(&[("TERM", "lpr")], &[("/usr/share/terminfo/6c/lpr", "hard copy")], false)]
    #[case::directory(&[("TERM", "xterm")], &[("/usr/share/terminfo/78/xterm", "unreadable")], false)]
    #[case::malformed(
        &[("TERM", "mine"), ("TERMINFO", "/opt/terminfo")],
        &[("/opt/terminfo/m/mine", "malformed")],
        false
    )]
    #[case::malformed_then_valid(
        &[("TERM", "mine"), ("TERMINFO", "/opt/terminfo")],
        &[("/opt/terminfo/m/mine", "malformed"), ("/usr/share/terminfo/6d/mine", "terminal")],
        true
    )]
    #[case::variable(
        &[("TERM", "mine"), ("TERMINFO", "/opt/terminfo")],
        &[("/opt/terminfo/m/mine", "terminal")],
        true
    )]
    #[case::home(
        &[("TERM", "mine"), ("HOME", "/Users/me")],
        &[("/Users/me/.terminfo/6d/mine", "terminal")],
        true
    )]
    #[case::list(
        &[("TERM", "mine"), ("TERMINFO_DIRS", "/a::/b")],
        &[("/b/m/mine", "terminal")],
        true
    )]
    #[case::colon(&[("TERM", "a:b")], &[("/usr/share/terminfo/61/a:b", "terminal")], false)]
    #[case::user_before_system(
        &[("TERM", "unknown"), ("TERMINFO", "/opt/terminfo")],
        &[("/opt/terminfo/u/unknown", "terminal"), ("/usr/share/terminfo/75/unknown", "generic")],
        true
    )]
    #[case::formatting_removed(
        &[("TERM", "mine"), ("TERMINFO", "/opt/ter\tmi\\\nnfo\n")],
        &[("/opt/terminfo/m/mine", "terminal")],
        true
    )]
    #[case::dot(&[("TERM", ".")], &[("/usr/share/terminfo/./.", "terminal")], false)]
    #[case::dot_dot(&[("TERM", "..")], &[("/usr/share/terminfo/./..", "terminal")], false)]
    #[case::path(
        &[("TERM", "../terminfo/78/xterm")],
        &[("/usr/share/terminfo/./../terminfo/78/xterm", "terminal")],
        false
    )]
    fn a_terminal_is_known_if_curses_accepts_its_entry(
        #[case] variables: &[(&'static str, &'static str)],
        #[case] files: &[(&'static str, &'static str)],
        #[case] expected: bool,
    ) {
        let system = FakeSystem {
            variables: variables.iter().copied().collect(),
            ..FakeSystem::default()
        };
        let files: HashMap<&str, Option<Vec<u8>>> = files
            .iter()
            .map(|&(path, kind)| {
                let contents = match kind {
                    "terminal" => Some(legacy(&[0, 1])),
                    "generic" => Some(legacy(&[0, 1, 0, 0, 0, 0, 1])),
                    "hard copy" => Some(legacy(&[0, 0, 0, 0, 0, 0, 0, 1])),
                    "malformed" => Some(b"not an entry".to_vec()),
                    _ => None,
                };

                (path, contents)
            })
            .collect();
        let read = |path: &OsStr, _: u64| files.get(path.to_str()?)?.clone();

        assert_eq!(terminal_is_known(&system, &read), expected);
    }

    #[test]
    fn a_candidate_is_read_only_as_far_as_ncurses_reads_it() -> std::io::Result<()> {
        let user = tempfile::tempdir()?;
        let system_like = tempfile::tempdir()?;

        std::fs::create_dir(user.path().join("p"))?;
        std::fs::write(user.path().join("p/procps-test-term"), large_generic())?;
        std::fs::create_dir(system_like.path().join("p"))?;
        std::fs::write(
            system_like.path().join("p/procps-test-term"),
            legacy(&[0, 1]),
        )?;

        let path = |directory: &tempfile::TempDir| directory.path().to_string_lossy().into_owned();
        let terminfo = String::leak(path(&user));
        let directories = String::leak(path(&system_like));
        let system = FakeSystem {
            variables: [
                ("TERM", "procps-test-term"),
                ("TERMINFO", &*terminfo),
                ("TERMINFO_DIRS", &*directories),
            ]
            .into_iter()
            .collect(),
            ..FakeSystem::default()
        };

        assert_eq!(
            (
                read_prefix(
                    &user.path().join("p/procps-test-term").into_os_string(),
                    READ_LIMIT
                )
                .map(|bytes| bytes.len()),
                terminal_is_known(&system, &read_prefix),
            ),
            (Some(32769), true)
        );

        Ok(())
    }
}
