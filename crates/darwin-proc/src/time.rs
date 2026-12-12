// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{io, num::NonZeroU32, sync::OnceLock, time::Duration};

use crate::ffi;

/// The ratio that converts Mach absolute time to nanoseconds.
///
/// `proc_taskinfo` and `rusage_info` report CPU time in Mach absolute time.
/// On Apple silicon one unit is 125/3 nanoseconds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Timebase {
    numer: u32,
    denom: NonZeroU32,
}

impl Timebase {
    pub(crate) fn new(numer: u32, denom: u32) -> Option<Self> {
        Some(Self {
            numer,
            denom: NonZeroU32::new(denom)?,
        })
    }

    /// This machine's timebase. It does not change, so it is read once and
    /// cached.
    pub(crate) fn current() -> io::Result<Self> {
        static CURRENT: OnceLock<Option<Timebase>> = OnceLock::new();

        let current = CURRENT.get_or_init(|| {
            let mut info = ffi::MachTimebaseInfo { numer: 0, denom: 0 };

            // SAFETY: `info` is a valid `mach_timebase_info` for the call to
            // fill.
            let result = unsafe { ffi::mach_timebase_info(&raw mut info) };

            if result != libc::KERN_SUCCESS {
                return None;
            }

            Self::new(info.numer, info.denom)
        });

        current.ok_or_else(|| io::Error::other("mach_timebase_info failed"))
    }

    /// The duration of `ticks` units of Mach absolute time.
    pub(crate) fn duration(self, ticks: u64) -> Duration {
        let nanoseconds = u128::from(ticks) * u128::from(self.numer) / u128::from(self.denom.get());

        Duration::from_nanos(u64::try_from(nanoseconds).unwrap_or(u64::MAX))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use assert_matches::assert_matches;
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::Timebase;

    #[test]
    fn a_zero_denominator_is_rejected() {
        assert_matches!(Timebase::new(125, 0), None);
    }

    #[rstest]
    #[case::apple_silicon(24_000_000, Duration::from_secs(1))]
    #[case::overflow_saturates(u64::MAX, Duration::from_nanos(u64::MAX))]
    fn ticks_become_a_duration(#[case] ticks: u64, #[case] expected: Duration) {
        let timebase = Timebase::new(125, 3).expect("non-zero denominator");
        assert_eq!(timebase.duration(ticks), expected);
    }
}
