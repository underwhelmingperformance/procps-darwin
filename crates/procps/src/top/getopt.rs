// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 1987-2026 Free Software Foundation, Inc.
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from glibc 2.44 posix/getopt.c.

use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
};

/// Whether a long option takes an argument, as `struct option`'s `has_arg`
/// says.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HasArgument {
    /// `no_argument`.
    No,
    /// `required_argument`.
    Required,
    /// `optional_argument`.
    Optional,
}

/// A long option, as `struct option` describes one whose `flag` is null.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LongOption {
    /// The name, without `--`.
    pub(crate) name: &'static str,
    /// Whether it takes an argument.
    pub(crate) has_argument: HasArgument,
    /// The value that `getopt_long` returns for it.
    pub(crate) value: u8,
}

/// What one call of `getopt_long` returns.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Found {
    /// An option, with the argument that `optarg` points to.
    Option {
        /// The option character, or the long option's value.
        character: u8,
        /// The argument, if the option has one.
        argument: Option<OsString>,
    },
    /// An error, which `getopt_long` reports by returning `?`. The message is
    /// what glibc prints after `argv[0]` and `: `.
    Error(Vec<u8>),
    /// The end of the options, where `getopt_long` returns -1.
    End,
}

/// How `getopt_long` treats the arguments that are not options.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Ordering {
    /// Move them to the end, as glibc does by default.
    Permute,
    /// Stop at the first, as glibc does when `POSIXLY_CORRECT` is set.
    RequireOrder,
}

/// The state of glibc's `getopt_long` for one command line: the arguments,
/// which it permutes, `optind`, and its private `struct _getopt_data`.
#[derive(Clone, Debug)]
pub(crate) struct Getopt {
    /// The arguments, starting with `argv[0]`.
    arguments: Vec<OsString>,
    /// The short options, as `getopt_long`'s `optstring`.
    short: &'static [u8],
    /// The long options.
    long: &'static [LongOption],
    /// `optind`: the index of the next argument to read.
    index: usize,
    /// `__nextchar`: the argument and the position in it of the next short
    /// option in a cluster, or `None` between arguments.
    next: Option<(usize, usize)>,
    /// `__first_nonopt`.
    first_operand: usize,
    /// `__last_nonopt`.
    last_operand: usize,
    ordering: Ordering,
}

impl Getopt {
    /// The state before the first call, for `arguments`, which start with
    /// `argv[0]`. `posixly_correct` is whether `POSIXLY_CORRECT` is set.
    pub(crate) fn new(
        arguments: Vec<OsString>,
        short: &'static [u8],
        long: &'static [LongOption],
        posixly_correct: bool,
    ) -> Self {
        Self {
            arguments,
            short,
            long,
            index: 1,
            next: None,
            first_operand: 1,
            last_operand: 1,
            ordering: if posixly_correct {
                Ordering::RequireOrder
            } else {
                Ordering::Permute
            },
        }
    }

    /// `optind`.
    pub(crate) const fn index(&self) -> usize {
        self.index
    }

    /// `argc`.
    pub(crate) const fn count(&self) -> usize {
        self.arguments.len()
    }

    /// `argv[index]`, as the arguments are after the permutations so far, or
    /// `None` for `argv[argc]` and beyond.
    pub(crate) fn argument(&self, index: usize) -> Option<&OsString> {
        self.arguments.get(index)
    }

    /// Reads `argv[optind++]`, as a caller that consumes an argument itself
    /// does, or returns `None` at `argv[argc]`. `optind` advances either way.
    pub(crate) fn take(&mut self) -> Option<OsString> {
        let taken = self.arguments.get(self.index).cloned();
        self.index += 1;

        taken
    }

    /// Exchanges the operands that `getopt_long` has skipped,
    /// `[first_operand, last_operand)`, with the options that it has read
    /// since, `[last_operand, index)`, as glibc's `exchange` does.
    fn exchange(&mut self) {
        let (bottom, middle, top) = (self.first_operand, self.last_operand, self.index);

        self.arguments[bottom..top].rotate_left(middle - bottom);
        self.first_operand += top - middle;
        self.last_operand = top;
    }

    /// Whether `argv[optind]` is an operand: it does not start with `-`, or
    /// is just `-`.
    fn at_operand(&self) -> bool {
        let argument = self.arguments[self.index].as_bytes();

        argument.first() != Some(&b'-') || argument.len() == 1
    }

    /// The next option, as a call of `getopt_long` returns it.
    pub(crate) fn next(&mut self) -> Found {
        let at_end_of_cluster = self.next.is_none_or(|(argument, position)| {
            position >= self.arguments[argument].as_bytes().len()
        });

        if at_end_of_cluster {
            self.next = None;

            if self.last_operand > self.index {
                self.last_operand = self.index;
            }

            if self.first_operand > self.index {
                self.first_operand = self.index;
            }

            let count = self.count();

            if self.ordering == Ordering::Permute {
                if self.first_operand != self.last_operand && self.last_operand != self.index {
                    self.exchange();
                } else if self.last_operand != self.index {
                    self.first_operand = self.index;
                }

                while self.index < count && self.at_operand() {
                    self.index += 1;
                }

                self.last_operand = self.index;
            }

            if self.index != count && self.arguments[self.index] == "--" {
                self.index += 1;

                if self.first_operand != self.last_operand && self.last_operand != self.index {
                    self.exchange();
                } else if self.first_operand == self.last_operand {
                    self.first_operand = self.index;
                }

                self.last_operand = count;
                self.index = count;
            }

            if self.index >= count {
                if self.first_operand != self.last_operand {
                    self.index = self.first_operand;
                }

                return Found::End;
            }

            if self.at_operand() {
                // `getopt_long` returns 1 for an operand only when the short
                // options start with `-`, which top's do not.
                return Found::End;
            }

            if self.arguments[self.index].as_bytes().get(1) == Some(&b'-') {
                return self.long_option();
            }

            self.next = Some((self.index, 1));
        }

        self.short_option()
    }

    /// Reads the next character of a cluster of short options.
    fn short_option(&mut self) -> Found {
        let Some((argument, position)) = self.next else {
            return Found::End;
        };
        let bytes = self.arguments[argument].as_bytes().to_vec();
        let character = bytes[position];
        let rest = position + 1;

        self.next = Some((argument, rest));

        if rest >= bytes.len() {
            self.index += 1;
        }

        let found = self
            .short
            .iter()
            .position(|&option| option == character)
            .filter(|_| character != b':' && character != b';');

        let Some(found) = found else {
            return Found::Error([b"invalid option -- '", &[character][..], b"'"].concat());
        };

        if self.short.get(found + 1) != Some(&b':') {
            return Found::Option {
                character,
                argument: None,
            };
        }

        let attached = (rest < bytes.len()).then(|| os(&bytes[rest..]));
        self.next = None;

        if self.short.get(found + 2) == Some(&b':') {
            if attached.is_some() {
                self.index += 1;
            }

            return Found::Option {
                character,
                argument: attached,
            };
        }

        if attached.is_some() {
            self.index += 1;

            return Found::Option {
                character,
                argument: attached,
            };
        }

        if self.index == self.count() {
            return Found::Error(
                [b"option requires an argument -- '", &[character][..], b"'"].concat(),
            );
        }

        let argument = self.take();

        Found::Option {
            character,
            argument,
        }
    }

    /// The long option that `name` selects, as glibc chooses it. An option
    /// with exactly that name comes first. Otherwise `name` selects the
    /// options whose names start with it, and the first of them if they all
    /// take the same argument and return the same value. Returns glibc's
    /// message if no option matches, or if the matching options differ. The
    /// message contains `text`, the argument without its `--`, and lists the
    /// first matching option and each later one that differs from it.
    fn find_long(&self, name: &[u8], text: &[u8]) -> Result<LongOption, Vec<u8>> {
        if let Some(option) = self
            .long
            .iter()
            .find(|option| option.name.as_bytes() == name)
        {
            return Ok(*option);
        }

        let candidates: Vec<&LongOption> = self
            .long
            .iter()
            .filter(|option| option.name.as_bytes().starts_with(name))
            .collect();

        let [first, rest @ ..] = candidates.as_slice() else {
            return Err([b"unrecognized option '--", text, b"'"].concat());
        };
        let differs = |option: &&&LongOption| {
            option.has_argument != first.has_argument || option.value != first.value
        };

        if !rest.iter().any(|option| differs(&option)) {
            return Ok(**first);
        }

        let mut message = [b"option '--", text, b"' is ambiguous; possibilities:"].concat();

        for option in std::iter::once(first).chain(rest.iter().filter(differs)) {
            message.extend_from_slice(b" '--");
            message.extend_from_slice(option.name.as_bytes());
            message.push(b'\'');
        }

        Err(message)
    }

    /// Reads the long option at `argv[optind]`, which starts with `--`, as
    /// glibc's `process_long_option` does.
    fn long_option(&mut self) -> Found {
        let text = self.arguments[self.index].as_bytes()[2..].to_vec();
        let name_end = text
            .iter()
            .position(|&byte| byte == b'=')
            .unwrap_or(text.len());
        let name = &text[..name_end];

        let found = match self.find_long(name, &text) {
            Ok(found) => found,
            Err(message) => {
                self.index += 1;

                return Found::Error(message);
            }
        };

        self.index += 1;

        if name_end < text.len() {
            if found.has_argument == HasArgument::No {
                return Found::Error(
                    [
                        b"option '--",
                        found.name.as_bytes(),
                        b"' doesn't allow an argument",
                    ]
                    .concat(),
                );
            }

            return Found::Option {
                character: found.value,
                argument: Some(os(&text[name_end + 1..])),
            };
        }

        if found.has_argument != HasArgument::Required {
            return Found::Option {
                character: found.value,
                argument: None,
            };
        }

        if self.index >= self.count() {
            return Found::Error(
                [
                    b"option '--",
                    found.name.as_bytes(),
                    b"' requires an argument",
                ]
                .concat(),
            );
        }

        let argument = self.take();

        Found::Option {
            character: found.value,
            argument,
        }
    }
}

/// The string with the bytes `bytes`.
fn os(bytes: &[u8]) -> OsString {
    OsStr::from_bytes(bytes).to_owned()
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{Found, Getopt, HasArgument, LongOption};

    const SHORT: &[u8] = b"ab:c::";
    const LONG: &[LongOption] = &[
        LongOption {
            name: "alpha",
            has_argument: HasArgument::No,
            value: b'a',
        },
        LongOption {
            name: "bravo",
            has_argument: HasArgument::Required,
            value: b'b',
        },
        LongOption {
            name: "charlie",
            has_argument: HasArgument::Optional,
            value: b'c',
        },
        LongOption {
            name: "charm",
            has_argument: HasArgument::No,
            value: b'm',
        },
    ];

    /// Every result until the end, and `optind` then.
    fn all(arguments: &[&str], posixly_correct: bool) -> (Vec<Found>, usize) {
        let arguments = std::iter::once("prog")
            .chain(arguments.iter().copied())
            .map(OsString::from)
            .collect();
        let mut getopt = Getopt::new(arguments, SHORT, LONG, posixly_correct);
        let mut found = Vec::new();

        loop {
            match getopt.next() {
                Found::End => break,
                next => found.push(next),
            }
        }

        (found, getopt.index())
    }

    fn option(character: u8, argument: Option<&str>) -> Found {
        Found::Option {
            character,
            argument: argument.map(OsString::from),
        }
    }

    fn error(message: &str) -> Found {
        Found::Error(message.as_bytes().to_vec())
    }

    #[rstest]
    #[case::cluster(&["-ab", "x"], vec![option(b'a', None), option(b'b', Some("x"))], 3)]
    #[case::attached(&["-bx"], vec![option(b'b', Some("x"))], 2)]
    #[case::optional_separate(&["-c", "x"], vec![option(b'c', None)], 2)]
    #[case::optional_attached(&["-cx"], vec![option(b'c', Some("x"))], 2)]
    #[case::operands_move_to_the_end(&["x", "-a", "y"], vec![option(b'a', None)], 2)]
    #[case::double_dash(&["-a", "--", "-b"], vec![option(b'a', None)], 3)]
    #[case::invalid(&["-z"], vec![error("invalid option -- 'z'")], 2)]
    #[case::colon(&["-:"], vec![error("invalid option -- ':'")], 2)]
    #[case::missing(&["-b"], vec![error("option requires an argument -- 'b'")], 2)]
    #[case::long_exact(&["--alpha"], vec![option(b'a', None)], 2)]
    #[case::long_abbreviated(&["--br", "x"], vec![option(b'b', Some("x"))], 3)]
    #[case::long_with_equals(&["--bravo=x"], vec![option(b'b', Some("x"))], 2)]
    #[case::long_optional(&["--charlie", "x"], vec![option(b'c', None)], 2)]
    #[case::long_unwanted(&["--alpha=x"], vec![error("option '--alpha' doesn't allow an argument")], 2)]
    #[case::long_missing(&["--bravo"], vec![error("option '--bravo' requires an argument")], 2)]
    #[case::long_unknown(&["--zulu=1"], vec![error("unrecognized option '--zulu=1'")], 2)]
    #[case::long_ambiguous(
        &["--cha"],
        vec![error("option '--cha' is ambiguous; possibilities: '--charlie' '--charm'")],
        2
    )]
    fn options_are_read_as_glibc_reads_them(
        #[case] arguments: &[&str],
        #[case] expected: Vec<Found>,
        #[case] index: usize,
    ) {
        assert_eq!(all(arguments, false), (expected, index));
    }

    #[test]
    fn posixly_correct_stops_at_the_first_operand() {
        assert_eq!(all(&["-a", "x", "-a"], true), (vec![option(b'a', None)], 2));
    }

    #[test]
    fn a_caller_can_take_the_next_argument() {
        let arguments = ["prog", "x", "-a", "y", "-b", "z"]
            .map(OsString::from)
            .to_vec();
        let mut getopt = Getopt::new(arguments, SHORT, LONG, false);

        assert_eq!(getopt.next(), option(b'a', None));
        assert_eq!(getopt.take(), Some(OsString::from("y")));
        assert_eq!(getopt.next(), option(b'b', Some("z")));
        assert_eq!(
            (getopt.next(), getopt.index(), getopt.argument(5).cloned()),
            (Found::End, 5, Some(OsString::from("x")))
        );
    }
}
