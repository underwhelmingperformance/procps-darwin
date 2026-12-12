// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2011-2026 Jim Warner <james.warner@comcast.net>
// SPDX-FileCopyrightText: 2004-2024 Craig Small <csmall@dropbear.xyz>
// SPDX-FileCopyrightText: 2012-2014 Jaromir Capik <jcapik@redhat.com>
// SPDX-FileCopyrightText: 1998-2003 Albert Cahalan
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated from procps-ng v4.0.7 library/pids.c.

use std::cmp::Ordering;

use crate::version_order;

/// A value to sort by, with procps-ng's comparison for its type.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Value {
    /// A value that the source could not read, or that macOS lacks. It
    /// sorts as a value lower than every other value: first in ascending
    /// order and last in descending order.
    Missing,
    /// A signed integer.
    Signed(i64),
    /// An unsigned integer.
    Unsigned(u64),
    /// A real number.
    Real(f64),
    /// Text, which procps-ng compares with `strcoll`. Both tools compare the
    /// bytes, as `strcoll` does in the C locale.
    Text(Vec<u8>),
    /// Text with numbers in it, which procps-ng compares with `strverscmp`.
    Version(Vec<u8>),
    /// A value that procps-ng has no data for, so every process has the same
    /// value.
    Same,
}

impl Value {
    /// The order of `self` and `other`, which come from the same item.
    pub(crate) fn compare(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Missing, Self::Missing) | (Self::Same, Self::Same) => Ordering::Equal,
            (Self::Missing, _) => Ordering::Less,
            (_, Self::Missing) => Ordering::Greater,
            (Self::Signed(left), Self::Signed(right)) => left.cmp(right),
            (Self::Unsigned(left), Self::Unsigned(right)) => left.cmp(right),
            (Self::Real(left), Self::Real(right)) => left.total_cmp(right),
            (Self::Text(left), Self::Text(right)) => left.cmp(right),
            (Self::Version(left), Self::Version(right)) => version_order::compare(left, right),
            (
                Self::Signed(_)
                | Self::Unsigned(_)
                | Self::Real(_)
                | Self::Text(_)
                | Self::Version(_)
                | Self::Same,
                _,
            ) => {
                unreachable!("mixed sort key families")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cmp::Ordering;

    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::Value;

    #[test]
    #[should_panic(expected = "mixed sort key families")]
    fn different_key_families_cannot_compare_equal() {
        let _ = Value::Text(Vec::new()).compare(&Value::Signed(0));
    }

    #[rstest]
    #[case::signed(vec![Value::Signed(-1), Value::Signed(-1), Value::Signed(0)])]
    #[case::unsigned(vec![Value::Unsigned(0), Value::Unsigned(1 << 63), Value::Unsigned(u64::MAX)])]
    #[case::real(vec![Value::Real(-0.0), Value::Real(0.0), Value::Real(f64::INFINITY), Value::Real(f64::NAN)])]
    #[case::text(vec![Value::Text(b"a".to_vec()), Value::Text(b"b".to_vec())])]
    #[case::version(vec![Value::Version(b"tty2".to_vec()), Value::Version(b"tty10".to_vec())])]
    #[case::same(vec![Value::Same, Value::Same])]
    fn each_key_family_gives_a_total_order(#[case] mut values: Vec<Value>) {
        values.insert(0, Value::Missing);
        for a in &values {
            for b in &values {
                assert_eq!(a.compare(b), b.compare(a).reverse());
                for c in &values {
                    if a.compare(b).is_le() && b.compare(c).is_le() {
                        assert!(a.compare(c).is_le());
                    }
                }
            }
        }
    }

    #[rstest]
    #[case::missing_first(Value::Missing, Value::Signed(-5), Ordering::Less)]
    #[case::both_missing(Value::Missing, Value::Missing, Ordering::Equal)]
    #[case::signed(Value::Signed(-1), Value::Signed(1), Ordering::Less)]
    #[case::unsigned(Value::Unsigned(10), Value::Unsigned(9), Ordering::Greater)]
    #[case::real(Value::Real(0.5), Value::Real(0.25), Ordering::Greater)]
    #[case::text(Value::Text(b"B".to_vec()), Value::Text(b"a".to_vec()), Ordering::Less)]
    #[case::version(
        Value::Version(b"ttys2".to_vec()),
        Value::Version(b"ttys10".to_vec()),
        Ordering::Less
    )]
    #[case::same(Value::Same, Value::Same, Ordering::Equal)]
    fn values_compare_as_procps_ng_compares_them(
        #[case] left: Value,
        #[case] right: Value,
        #[case] expected: Ordering,
    ) {
        assert_eq!(left.compare(&right), expected);
    }
}
