// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Instant;

use crate::{Snapshot, SourceError, System};

/// Limits on the time and memory that one snapshot may use.
///
/// A source that reaches a limit stops reading and returns
/// [`SourceError::TimedOut`] or [`SourceError::TooLarge`]. The memory limit
/// applies to an estimate of the snapshot's size, which the source updates
/// as it collects processes, memory regions and system statistics. This is
/// separate from the limit on the size of an encoded helper response. A
/// deadline cannot interrupt an individual kernel read.
///
/// ```
/// use std::time::{Duration, Instant};
///
/// use procps_core::Budget;
///
/// let budget = Budget::UNLIMITED
///     .until(Instant::now() + Duration::from_secs(10))
///     .bytes(1 << 20);
///
/// assert_ne!(budget, Budget::UNLIMITED);
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Budget {
    until: Option<Instant>,
    bytes: Option<usize>,
}

impl Budget {
    /// A budget with no limits.
    ///
    /// ```
    /// use procps_core::Budget;
    ///
    /// assert_eq!(Budget::UNLIMITED, Budget::UNLIMITED.clone());
    /// ```
    pub const UNLIMITED: Self = Self {
        until: None,
        bytes: None,
    };

    /// Returns this budget with the deadline `until`.
    ///
    /// ```
    /// use std::time::Instant;
    ///
    /// use procps_core::Budget;
    ///
    /// assert_ne!(Budget::UNLIMITED.until(Instant::now()), Budget::UNLIMITED);
    /// ```
    #[must_use]
    pub const fn until(self, until: Instant) -> Self {
        Self {
            until: Some(until),
            ..self
        }
    }

    /// Returns this budget with a limit of `bytes` on the snapshot's estimated
    /// size.
    ///
    /// ```
    /// use procps_core::Budget;
    ///
    /// assert_ne!(Budget::UNLIMITED.bytes(1), Budget::UNLIMITED);
    /// ```
    #[must_use]
    pub const fn bytes(self, bytes: usize) -> Self {
        Self {
            bytes: Some(bytes),
            ..self
        }
    }

    /// What a further read may use while `snapshot` remains in memory.
    pub(crate) fn remaining_after(self, snapshot: &Snapshot) -> Result<Budget, SourceError> {
        let mut spending = Spending::new(self);
        spending.check()?;
        if self.bytes.is_none() {
            return Ok(self);
        }
        for process in &snapshot.processes {
            spending.spend(process.estimated_size())?;
        }
        if let Some(system) = &snapshot.system {
            spending.spend_system(system)?;
        }
        Ok(Budget {
            bytes: self.bytes.map(|limit| limit - spending.bytes),
            ..self
        })
    }
}

/// A [`Budget`] and the memory spent from it so far.
#[derive(Debug)]
pub(crate) struct Spending {
    budget: Budget,
    bytes: usize,
    #[cfg(test)]
    pub(crate) now: std::cell::Cell<Option<Instant>>,
}

impl Spending {
    /// Starts with nothing spent from `budget`.
    pub(crate) const fn new(budget: Budget) -> Self {
        Self {
            budget,
            bytes: 0,
            #[cfg(test)]
            now: std::cell::Cell::new(None),
        }
    }

    /// A slow read cannot be interrupted. Check on both sides, including when
    /// the result is an error or the end of a walk.
    pub(crate) fn read<T>(&self, read: impl FnOnce() -> T) -> Result<T, SourceError> {
        self.check()?;
        let result = read();
        self.check()?;
        Ok(result)
    }

    pub(crate) fn check(&self) -> Result<(), SourceError> {
        if let Some(until) = self.budget.until {
            #[cfg(test)]
            let now = self.now.get().unwrap_or_else(Instant::now);
            #[cfg(not(test))]
            let now = Instant::now();
            if now >= until {
                return Err(SourceError::TimedOut);
            }
        }
        Ok(())
    }

    /// Check a provisional allocation without charging it. Only retained
    /// regions count towards the size of the completed process.
    pub(crate) fn check_additional(&self, bytes: usize) -> Result<(), SourceError> {
        self.check()?;
        if let Some(limit) = self.budget.bytes
            && bytes > limit - self.bytes
        {
            return Err(SourceError::TooLarge { limit });
        }
        Ok(())
    }

    pub(crate) fn spend(&mut self, bytes: usize) -> Result<(), SourceError> {
        self.check_additional(bytes)?;
        self.bytes = self.bytes.saturating_add(bytes);
        Ok(())
    }

    pub(crate) fn release(&mut self, bytes: usize) {
        self.bytes -= bytes;
    }

    pub(crate) fn spend_system(&mut self, system: &System) -> Result<(), SourceError> {
        self.spend(size_of::<System>() + size_of_val(system.processors.as_slice()))
    }
}
