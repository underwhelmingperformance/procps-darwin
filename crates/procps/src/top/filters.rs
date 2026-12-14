// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
// SPDX-FileCopyrightText: 2011-2025 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.8 src/top/top.c (`osel_add`, `osel_matched`
// and `other_filters`), src/top/top.h and src/top/top_nls.c.

use std::{cmp::Ordering, iter};

use super::{
    fields::{Field, PID_WIDTH, Width},
    text,
};

const MEDBUFSIZ: usize = 256;
const SCREENMAX: usize = 512;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct Filters(Vec<Filter>);

#[derive(Clone, Debug, Eq, PartialEq)]
struct Filter {
    raw: Vec<u8>,
    field: Field,
    case_sensitive: bool,
    exclude: bool,
    condition: Condition,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Condition {
    Contains(Vec<u8>),
    Compare {
        order: Ordering,
        value: Vec<u8>,
        /// `None` uses the width of the rendered column.
        width: Option<usize>,
    },
}

#[derive(Clone, Copy)]
enum Source {
    Interactive,
    Configuration,
}

#[derive(Debug, Eq, PartialEq, thiserror::Error)]
#[error("{}", String::from_utf8_lossy(&self.message()))]
pub(super) enum FilterError {
    Duplicate,
    MissingDelimiter(&'static str),
    UnknownField(Vec<u8>),
    MissingValue(&'static str),
}

impl FilterError {
    /// The diagnostic before `show_msg` fits it to the screen.
    pub(super) fn message(&self) -> Vec<u8> {
        match self {
            Self::Duplicate => b"duplicate filter was ignored".to_vec(),
            Self::MissingDelimiter(kind) => {
                format!("'{kind}' filter delimiter is missing").into_bytes()
            }
            Self::UnknownField(name) => {
                [b"unrecognized field name '".as_slice(), name, b"'"].concat()
            }
            Self::MissingValue(kind) => format!("'{kind}' filter value is missing").into_bytes(),
        }
    }
}

impl Filters {
    /// Interactive filters go at the head of the saved list.
    pub(super) fn add(&mut self, case_sensitive: bool, raw: &[u8]) -> Result<(), FilterError> {
        if raw.first() == Some(&0x1b) {
            return Ok(());
        }
        self.insert(Source::Interactive, case_sensitive, raw)
    }

    /// Reading a configuration file preserves the saved order.
    pub(super) fn append(&mut self, case_sensitive: bool, raw: &[u8]) -> Result<(), FilterError> {
        self.insert(Source::Configuration, case_sensitive, raw)
    }

    fn insert(
        &mut self,
        source: Source,
        case_sensitive: bool,
        input: &[u8],
    ) -> Result<(), FilterError> {
        let input = input.split(|&b| b == 0).next().unwrap_or_default();
        if input.is_empty() {
            return Ok(());
        }
        // osel_add parses the original string, not the bounded copy that
        // it uses for duplicate checks, Ctrl-O and the configuration file.
        let raw = &input[..input.len().min(MEDBUFSIZ - 1)];
        if self.0.iter().any(|filter| filter.raw == raw) {
            return Err(FilterError::Duplicate);
        }
        let exclude = input.starts_with(b"!");
        let kind = if exclude { "exclude" } else { "include" };
        let expression = &input[usize::from(exclude)..];
        let delimiter = expression
            .iter()
            .position(|b| b"<=>".contains(b))
            .ok_or(FilterError::MissingDelimiter(kind))?;
        let name = &expression[..delimiter];
        let field = Field::named(name).ok_or_else(|| FilterError::UnknownField(name.to_vec()))?;
        let value = &expression[delimiter + 1..];
        if value.is_empty() {
            return Err(FilterError::MissingValue(kind));
        }
        let condition = match expression[delimiter] {
            b'=' => Condition::Contains(value.to_vec()),
            op => Condition::Compare {
                order: if op == b'<' {
                    Ordering::Less
                } else {
                    Ordering::Greater
                },
                value: value.to_vec(),
                width: operand_width(source, field, value),
            },
        };
        let filter = Filter {
            raw: raw.to_vec(),
            field,
            case_sensitive,
            exclude,
            condition,
        };
        match source {
            Source::Interactive => self.0.insert(0, filter),
            Source::Configuration => self.0.push(filter),
        }
        Ok(())
    }

    /// Pass each visible `row::cell` unchanged, including its padding and
    /// trailing separator. `task_show` never tests a hidden column.
    pub(super) fn matches(&self, field: Field, cell: &[u8]) -> bool {
        self.0
            .iter()
            .filter(|filter| filter.field == field)
            .all(|filter| filter.matches(cell) != filter.exclude)
    }

    pub(super) fn entries(&self) -> impl ExactSizeIterator<Item = (bool, &[u8])> {
        self.0
            .iter()
            .map(|filter| (filter.case_sensitive, filter.raw.as_slice()))
    }

    /// The Ctrl-O prompt before `ioline` fits it to the screen.
    pub(super) fn summary(&self) -> Vec<u8> {
        let mut prompt = b"<Enter> to resume, filters: ".to_vec();
        if self.0.is_empty() {
            prompt.extend_from_slice(b"none");
            return prompt;
        }
        // other_filters fills a SCREENMAX buffer, then skips the first " + ".
        let limit = prompt.len() + SCREENMAX - 1 - 3;
        for (index, filter) in self.0.iter().rev().enumerate() {
            if index != 0 {
                prompt.extend_from_slice(b" + ");
            }
            prompt.push(b'\'');
            prompt.extend_from_slice(&filter.raw);
            prompt.push(b'\'');
            if prompt.len() >= limit {
                prompt.truncate(limit);
                break;
            }
        }
        prompt
    }
}

/// Configuration is read before `zap_fieldstab` sets PID widths and widens
/// columns. For a variable field, printf's negative precision cuts nothing.
fn operand_width(source: Source, field: Field, value: &[u8]) -> Option<usize> {
    match (source, field.spec().width) {
        (_, Width::Variable) => Some(value.len()),
        (_, Width::Fixed(width)) | (Source::Configuration, Width::Widenable(width)) => Some(width),
        (Source::Configuration, Width::Pid) => Some(0),
        (Source::Configuration, Width::Processor) => Some(2),
        (Source::Interactive, Width::Pid) => Some(PID_WIDTH),
        (Source::Interactive, Width::Widenable(_) | Width::Processor) => None,
    }
}

impl Filter {
    fn matches(&self, cell: &[u8]) -> bool {
        match &self.condition {
            Condition::Contains(value) => cell.windows(value.len()).any(|part| {
                if self.case_sensitive {
                    part == value
                } else {
                    part.eq_ignore_ascii_case(value)
                }
            }),
            Condition::Compare {
                order,
                value,
                width,
            } => {
                let width =
                    width.unwrap_or_else(|| cell.len().saturating_sub(1 + text::delta(cell)));
                // osel_add passes the alignment flag itself to justify_pad.
                // Both flags are non-zero, so even text is right-justified.
                let value = &value[..width.min(value.len())];
                let operand = iter::repeat_n(b' ', width - value.len())
                    .chain(value.iter().copied())
                    .chain(iter::once(b' '))
                    .take(SCREENMAX - 1);
                let fold = |b: u8| {
                    if self.case_sensitive {
                        b
                    } else {
                        b.to_ascii_lowercase()
                    }
                };
                cell.iter().copied().map(fold).cmp(operand.map(fold)) == *order
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use assert_matches::assert_matches;
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{Field, FilterError, Filters};

    #[rstest]
    #[case("COMMAND", "'include' filter delimiter is missing")]
    #[case("!", "'exclude' filter delimiter is missing")]
    #[case("PID<", "'include' filter value is missing")]
    #[case("!COMMAND=", "'exclude' filter value is missing")]
    #[case("!pid=", "unrecognized field name 'pid'")]
    #[case("=1", "unrecognized field name ''")]
    #[case("!!PID>0", "unrecognized field name '!PID'")]
    #[case("USER =nobody", "unrecognized field name 'USER '")]
    #[case("S=R", "duplicate filter was ignored")]
    fn rejected_filters_leave_the_list_alone(#[case] raw: &str, #[case] message: &str) {
        let mut filters = Filters::default();
        filters.append(true, b"S=R").expect("valid saved filter");
        let original = filters.clone();
        let error = filters
            .add(false, raw.as_bytes())
            .expect_err("invalid filter");
        assert_eq!(error.to_string(), message);
        assert_eq!(filters, original);
    }

    #[test]
    fn unknown_field_diagnostics_preserve_the_name_bytes() {
        let error = Filters::default()
            .append(false, b"!\xff=foo")
            .expect_err("invalid field");
        assert_eq!(error.message(), b"unrecognized field name '\xff'");
    }

    #[test]
    fn ctrl_o_lists_the_filters_in_reverse_save_order() -> Result<(), FilterError> {
        let mut filters = Filters::default();
        filters.add(false, b"")?;
        filters.add(true, b"\x1b")?;
        filters.append(true, b"")?;
        assert_eq!(filters.summary(), b"<Enter> to resume, filters: none");
        filters.append(false, b"S=s")?;
        filters.append(true, b"S=S")?;
        filters.add(true, b"COMMAND=foo")?;
        filters.add(false, b"!PID=3")?;
        assert_eq!(
            filters.entries().collect::<Vec<_>>(),
            [
                (false, b"!PID=3".as_slice()),
                (true, b"COMMAND=foo"),
                (false, b"S=s"),
                (true, b"S=S"),
            ]
        );
        assert_eq!(
            filters.summary(),
            b"<Enter> to resume, filters: 'S=S' + 'S=s' + 'COMMAND=foo' + '!PID=3'"
        );
        Ok(())
    }

    #[test]
    fn ctrl_o_accounts_for_the_discarded_leading_separator() -> Result<(), FilterError> {
        let mut filters = Filters::default();
        let first = format!("COMMAND={}", "x".repeat(247));
        let second = format!("USER={}", "y".repeat(250));
        filters.add(false, first.as_bytes())?;
        filters.add(true, second.as_bytes())?;
        assert_eq!(
            filters.summary(),
            format!(
                "<Enter> to resume, filters: '{first}' + 'USER={}",
                "y".repeat(242)
            )
            .as_bytes()
        );
        Ok(())
    }

    #[test]
    fn all_filters_for_the_rendered_field_must_pass() -> Result<(), FilterError> {
        let mut filters = Filters::default();
        filters.add(false, b"COMMAND=a=B>")?;
        filters.add(true, b"!COMMAND=bar")?;
        filters.add(true, b"ARCH=arm64")?;
        assert!(filters.matches(Field::Command, b"xA=b>BAR  "));
        assert!(!filters.matches(Field::Command, b"xA=b>bar  "));
        assert!(!filters.matches(Field::Command, b"xA=b  "));
        assert!(filters.matches(Field::Pid, b"  123 "));
        assert!(!filters.matches(Field::Architecture, b"ARM64  "));
        Ok(())
    }

    #[rstest]
    #[case::separator("PID=2 ", Field::Pid, "   12 ", true)]
    #[case::right_justified("PID>9", Field::Pid, "   10 ", true)]
    #[case::strict("PID<9", Field::Pid, "    9 ", false)]
    #[case::inverted("!PID<9", Field::Pid, "    9 ", true)]
    #[case::inverted_greater("!PID>9", Field::Pid, "   10 ", false)]
    #[case::cut_at_width("S<Ra", Field::State, "R ", false)]
    #[case::lexical_not_numeric("NI>-1", Field::Nice, " -2 ", true)]
    #[case::space_is_a_value("S= ", Field::State, "R ", true)]
    #[case::text_operand_also_right_justified("USER>zed", Field::Euser, "amy      ", true)]
    #[case::widened("UID>9", Field::Euid, "     10 ", true)]
    #[case::variable_operand_has_one_space("COMMAND>cat", Field::Command, "cat    ", true)]
    #[case::folded("COMMAND<Zoo", Field::Command, "cat    ", true)]
    #[case::ascii_only("COMMAND=É", Field::Command, "é    ", false)]
    fn comparisons_use_cell_bytes(
        #[case] raw: &str,
        #[case] field: Field,
        #[case] cell: &str,
        #[case] expected: bool,
    ) -> Result<(), FilterError> {
        let mut filters = Filters::default();
        filters.add(false, raw.as_bytes())?;
        assert_eq!(filters.matches(field, cell.as_bytes()), expected);
        Ok(())
    }

    #[test]
    fn saved_filters_precede_field_width_initialisation() -> Result<(), FilterError> {
        let mut filters = Filters::default();
        filters.append(true, b"PID>9")?;
        filters.append(true, b"UID>9")?;
        filters.append(true, b"COMMAND<Zoo")?;
        assert!(filters.matches(Field::Pid, b"    1 "));
        assert!(!filters.matches(Field::Euid, b"     10 "));
        assert!(!filters.matches(Field::Command, b"cat    "));
        Ok(())
    }

    #[test]
    fn only_the_saved_spelling_is_cut_to_the_raw_buffer() -> Result<(), FilterError> {
        let mut filters = Filters::default();
        let value = [0xff; 250];
        let raw = [b"COMMAND=".as_slice(), &value].concat();
        filters.append(true, &raw)?;
        assert_eq!(filters.entries().collect::<Vec<_>>(), [(true, &raw[..255])]);
        assert!(!filters.matches(Field::Command, &value[..249]));
        assert!(filters.matches(Field::Command, &value));
        assert_matches!(
            filters.append(false, &raw[..255]),
            Err(FilterError::Duplicate)
        );
        Ok(())
    }
}
