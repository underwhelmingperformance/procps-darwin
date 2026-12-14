// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
// SPDX-FileCopyrightText: 2011-2025 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated in part from procps-ng v4.0.8 src/top/top.c and src/top/top_nls.c.

use std::{io, time::SystemTime};

use darwin_proc::{Locale, Pid, ProcessInfo};
use procps_core::ProcessIdentity;
use rustix::{io::Errno, process};

use super::number::make_float;
use crate::signal::{self, ActionSignal, DarwinSignal, Form, Lookup};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Operation {
    Signal,
    Renice,
}

/// The PID and full start time come from the same sampled process, never
/// from a displayed task ID (which can be a Darwin thread ID).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Target {
    pid: process::Pid,
    identity: ProcessIdentity,
}

impl Target {
    pub(super) fn new(info: &ProcessInfo) -> Option<Self> {
        if info.pid.as_raw() <= 0 || info.start_time <= SystemTime::UNIX_EPOCH {
            return None;
        }
        Some(Self {
            pid: process::Pid::from_raw(info.pid.as_raw())?,
            identity: ProcessIdentity::from(info),
        })
    }

    pub(super) fn pid(self) -> Pid {
        Pid::from(self.pid.as_raw_pid())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ProcessPrompt {
    Choose(Operation, Pid),
    Value(Operation, Target),
}

impl ProcessPrompt {
    pub(super) fn short_label(self) -> String {
        match self {
            Self::Choose(Operation::Signal, pid) => format!("Signal PID [{}]", pid.as_raw()),
            Self::Choose(Operation::Renice, pid) => format!("Renice PID [{}]", pid.as_raw()),
            Self::Value(Operation::Signal, target) => {
                format!("Signal {} [TERM]", target.pid().as_raw())
            }
            Self::Value(Operation::Renice, target) => {
                format!("Nice value for {}", target.pid().as_raw())
            }
        }
    }

    pub(super) fn label(self) -> String {
        match self {
            Self::Choose(Operation::Signal, pid) => {
                format!("PID to signal/kill [default pid = {}]", pid.as_raw())
            }
            Self::Choose(Operation::Renice, pid) => {
                format!("PID to renice [default pid = {}]", pid.as_raw())
            }
            Self::Value(Operation::Signal, target) => {
                format!("Send pid {} signal [15/sigterm]", target.pid().as_raw())
            }
            Self::Value(Operation::Renice, target) => {
                format!("Renice PID {} to value", target.pid().as_raw())
            }
        }
    }

    pub(super) fn submit(
        self,
        targets: &[Target],
        text: &str,
        secure: bool,
    ) -> Result<Option<Self>, String> {
        if secure {
            return Err(ActionError::Secure.to_string());
        }
        match self {
            Self::Choose(operation, default) => {
                let pid = if text.is_empty() {
                    default
                } else {
                    Pid::from(
                        text.parse::<i32>()
                            .map_err(|_| ActionError::InvalidInteger.to_string())?,
                    )
                };
                let target = targets
                    .iter()
                    .find(|target| target.pid() == pid)
                    .ok_or_else(|| {
                        "Select a positive process ID from the current sample".to_owned()
                    })?;
                Ok(Some(Self::Value(operation, *target)))
            }
            Self::Value(operation, target) => {
                operation.apply(target, text, secure).map_err(|error| {
                    let ActionError::Failed { value, source } = error else {
                        return error.to_string();
                    };
                    let pid = target.pid().as_raw();
                    let reason = crate::strerror::os_message(&source);
                    match operation {
                        Operation::Signal => {
                            format!("Failed signal pid '{pid}' with '{value}': {reason}")
                        }
                        Operation::Renice => {
                            format!("Failed renice of PID {pid} to {value}: {reason}")
                        }
                    }
                })?;
                Ok(None)
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum ActionError {
    #[error("Unavailable in secure mode")]
    Secure,
    #[error("Invalid signal")]
    InvalidSignal,
    #[error("Unacceptable integer")]
    InvalidInteger,
    #[error("{source}")]
    Failed { value: i32, source: io::Error },
}

enum Action {
    Signal(DarwinSignal),
    Renice(i32),
}

impl Operation {
    /// A blank signal means TERM. Signal zero and a blank nice value cancel.
    fn parse(self, text: &str) -> Result<Option<Action>, ActionError> {
        match self {
            Self::Signal => {
                let signal = if text.is_empty() {
                    ActionSignal::TERM
                } else {
                    let folding = Locale::current().case_folding();
                    let Lookup::Signal(number) =
                        signal::lookup(text.as_ref(), Form::Value, folding)
                    else {
                        return Err(ActionError::InvalidSignal);
                    };
                    ActionSignal::new(number).ok_or(ActionError::InvalidSignal)?
                };
                Ok(match signal {
                    ActionSignal::Probe => None,
                    ActionSignal::Deliver(signal) => Some(Action::Signal(signal)),
                })
            }
            Self::Renice if text.is_empty() => Ok(None),
            Self::Renice => {
                let number =
                    make_float(text.as_bytes(), true).ok_or(ActionError::InvalidInteger)?;
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "get_int converts the whole number from float to int"
                )]
                let nice = number as i32;
                // get_int reserves INT_MIN through INT_MIN + 2 for bad,
                // interrupted and empty input. This also rejects underflow.
                if nice <= i32::MIN + 2 {
                    return Err(ActionError::InvalidInteger);
                }
                Ok(Some(Action::Renice(nice)))
            }
        }
    }

    pub(super) fn apply(self, target: Target, text: &str, secure: bool) -> Result<(), ActionError> {
        self.apply_with(target, text, secure, &mut Kernel)
    }

    fn apply_with(
        self,
        target: Target,
        text: &str,
        secure: bool,
        operations: &mut impl Operations,
    ) -> Result<(), ActionError> {
        if secure {
            return Err(ActionError::Secure);
        }
        let Some(action) = self.parse(text)? else {
            return Ok(());
        };
        let value = match action {
            Action::Signal(signal) => ActionSignal::Deliver(signal).number(),
            Action::Renice(nice) => nice,
        };
        let failed = |source| ActionError::Failed { value, source };

        // Darwin has no pidfds. Recheck locally just before acting, even
        // when the helper supplied the sample. A new generation means the
        // sampled process has exited. Never retry against the replacement.
        if operations.identity(target).map_err(failed)? != target.identity {
            return Err(failed(Errno::SRCH.into()));
        }
        match action {
            Action::Signal(signal) => operations.signal(target, signal),
            Action::Renice(nice) => operations.renice(target, nice),
        }
        .map_err(failed)
    }
}

trait Operations {
    fn identity(&mut self, target: Target) -> io::Result<ProcessIdentity>;
    fn signal(&mut self, target: Target, signal: DarwinSignal) -> io::Result<()>;
    fn renice(&mut self, target: Target, nice: i32) -> io::Result<()>;
}

struct Kernel;

impl Operations for Kernel {
    fn identity(&mut self, target: Target) -> io::Result<ProcessIdentity> {
        Ok(ProcessIdentity::from(
            &target.pid().info().map_err(process_error)?,
        ))
    }

    fn signal(&mut self, target: Target, signal: DarwinSignal) -> io::Result<()> {
        target
            .pid()
            .send_signal(ActionSignal::Deliver(signal).number())
            .map_err(process_error)
    }

    fn renice(&mut self, target: Target, nice: i32) -> io::Result<()> {
        Ok(process::setpriority_process(Some(target.pid), nice)?)
    }
}

fn process_error(error: darwin_proc::Error) -> io::Error {
    match error {
        darwin_proc::Error::Exited { .. } => Errno::SRCH.into(),
        darwin_proc::Error::Denied { .. } => Errno::PERM.into(),
        darwin_proc::Error::Os { source, .. } => source,
        other => io::Error::other(other),
    }
}

#[cfg(test)]
mod tests {
    use std::{io, time::Duration};

    use assert_matches::assert_matches;
    use darwin_proc::{Pid, ProcessInfo};
    use pretty_assertions::assert_eq;
    use procps_core::{ProcessIdentity, testing::process};
    use rstest::rstest;
    use rustix::io::Errno;

    use super::{ActionError, Operation, Operations, ProcessPrompt, Target, process_error};
    use crate::signal::{ActionSignal, DarwinSignal};

    fn sampled() -> ProcessInfo {
        let mut info = process(42, "worker").info;
        info.start_time += Duration::from_micros(1_700_000_000_000_123);
        info
    }

    #[rstest]
    #[case::zero("0")]
    #[case::negative("-1")]
    #[case::unselected("41")]
    #[case::fraction("42.9")]
    #[case::overflow("4294967338")]
    fn pid_input_cannot_select_a_different_process(#[case] text: &str) {
        let target = Target::new(&sampled()).expect("sampled process");
        let prompt = ProcessPrompt::Choose(Operation::Signal, target.pid());
        assert_matches!(prompt.submit(&[target], text, false), Err(_));
    }

    #[rstest]
    #[case::kernel_task(0)]
    #[case::broadcast(-1)]
    #[case::group(-42)]
    #[case::minimum(i32::MIN)]
    fn only_positive_process_ids_can_be_targets(#[case] pid: i32) {
        let mut info = sampled();
        info.pid = Pid::from(pid);
        assert_matches!(Target::new(&info), None);
    }

    #[test]
    fn a_missing_start_time_cannot_identify_a_target() {
        assert_matches!(Target::new(&process(42, "worker").info), None);
    }

    #[derive(Debug, Eq, PartialEq)]
    enum Call {
        Identity(Pid),
        Signal(Pid, i32),
        Renice(Pid, i32),
    }

    struct Fake {
        current: Result<ProcessIdentity, Errno>,
        outcome: Result<(), Errno>,
        calls: Vec<Call>,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                current: Ok(ProcessIdentity::from(&sampled())),
                outcome: Ok(()),
                calls: Vec::new(),
            }
        }
    }

    impl Operations for Fake {
        fn identity(&mut self, target: Target) -> io::Result<ProcessIdentity> {
            self.calls.push(Call::Identity(target.pid()));
            self.current.map_err(Into::into)
        }

        fn signal(&mut self, target: Target, signal: DarwinSignal) -> io::Result<()> {
            self.calls.push(Call::Signal(
                target.pid(),
                ActionSignal::Deliver(signal).number(),
            ));
            self.outcome.map_err(Into::into)
        }

        fn renice(&mut self, target: Target, nice: i32) -> io::Result<()> {
            self.calls.push(Call::Renice(target.pid(), nice));
            self.outcome.map_err(Into::into)
        }
    }

    fn target() -> Target {
        Target::new(&sampled()).expect("the sampled process has a positive PID and a start time")
    }

    #[rstest]
    #[case::default(Operation::Signal, "", Call::Signal(Pid::from(42), libc::SIGTERM))]
    #[case::name(
        Operation::Signal,
        "sIgUsR1",
        Call::Signal(Pid::from(42), libc::SIGUSR1)
    )]
    #[case::darwin(Operation::Signal, "INFO", Call::Signal(Pid::from(42), libc::SIGINFO))]
    #[case::number(Operation::Signal, "10", Call::Signal(Pid::from(42), libc::SIGBUS))]
    #[case::last(Operation::Signal, "31", Call::Signal(Pid::from(42), 31))]
    #[case::negative(Operation::Renice, "-20", Call::Renice(Pid::from(42), -20))]
    #[case::zero(Operation::Renice, "0", Call::Renice(Pid::from(42), 0))]
    #[case::positive(Operation::Renice, "+19", Call::Renice(Pid::from(42), 19))]
    #[case::prefixed(Operation::Renice, "0x10", Call::Renice(Pid::from(42), 16))]
    fn the_local_identity_check_immediately_precedes_the_action(
        #[case] operation: Operation,
        #[case] text: &str,
        #[case] action: Call,
    ) {
        let mut fake = Fake::new();
        assert_matches!(
            operation.apply_with(target(), text, false, &mut fake),
            Ok(())
        );
        assert_eq!(fake.calls, [Call::Identity(Pid::from(42)), action]);
    }

    #[rstest]
    #[case::zero(Operation::Signal, "0")]
    #[case::blank(Operation::Renice, "")]
    fn cancellation_does_not_even_probe_the_process(
        #[case] operation: Operation,
        #[case] text: &str,
    ) {
        let mut fake = Fake::new();
        assert_matches!(
            operation.apply_with(target(), text, false, &mut fake),
            Ok(())
        );
        assert_eq!(fake.calls, []);
    }

    #[rstest]
    fn secure_mode_refuses_before_any_kernel_call(
        #[values(Operation::Signal, Operation::Renice)] operation: Operation,
        #[values("9", "invalid")] text: &str,
    ) {
        let mut fake = Fake::new();
        assert_matches!(
            operation.apply_with(target(), text, true, &mut fake),
            Err(ActionError::Secure)
        );
        assert_eq!(fake.calls, []);
    }

    #[rstest]
    fn invalid_signals_never_reach_the_kernel(
        #[values(
            "-1",
            "9x",
            "SIG",
            "SIGPWR",
            "RTMIN",
            "32",
            "65",
            "99999999999999999999"
        )]
        text: &str,
    ) {
        let mut fake = Fake::new();
        assert_matches!(
            Operation::Signal.apply_with(target(), text, false, &mut fake),
            Err(ActionError::InvalidSignal)
        );
        assert_eq!(fake.calls, []);
    }

    #[rstest]
    fn invalid_integers_never_reach_the_kernel(
        #[values(" ", "1.5", "8x", "2147483647", "-2147483648", "-99999999999999999999")]
        text: &str,
    ) {
        let mut fake = Fake::new();
        assert_matches!(
            Operation::Renice.apply_with(target(), text, false, &mut fake),
            Err(ActionError::InvalidInteger)
        );
        assert_eq!(fake.calls, []);
    }

    fn identity(pid: i32, later_micros: u64) -> ProcessIdentity {
        let mut info = sampled();
        info.pid = Pid::from(pid);
        info.start_time += Duration::from_micros(later_micros);
        ProcessIdentity::from(&info)
    }

    #[rstest]
    #[case::reused(Ok(identity(42, 1)), Errno::SRCH)]
    #[case::other_pid(Ok(identity(43, 0)), Errno::SRCH)]
    #[case::unknown(Ok(ProcessIdentity::from(&process(42, "worker").info)), Errno::SRCH)]
    #[case::exited(Err(Errno::SRCH), Errno::SRCH)]
    #[case::denied(Err(Errno::PERM), Errno::PERM)]
    #[case::failed(Err(Errno::IO), Errno::IO)]
    fn a_failed_identity_check_stops_both_actions(
        #[case] current: Result<ProcessIdentity, Errno>,
        #[case] expected: Errno,
        #[values(Operation::Signal, Operation::Renice)] operation: Operation,
    ) {
        let mut fake = Fake {
            current,
            ..Fake::new()
        };
        assert_matches!(
            operation.apply_with(target(), "9", false, &mut fake),
            Err(ActionError::Failed { value: 9, source })
                if source.raw_os_error() == Some(expected.raw_os_error())
        );
        assert_eq!(fake.calls, [Call::Identity(Pid::from(42))]);
    }

    #[rstest]
    #[case::signal(Operation::Signal, "TERM", Call::Signal(Pid::from(42), 15), 15)]
    #[case::renice(Operation::Renice, "-5", Call::Renice(Pid::from(42), -5), -5)]
    fn the_failed_action_reports_its_number_and_errno_without_retrying(
        #[case] operation: Operation,
        #[case] text: &str,
        #[case] call: Call,
        #[case] expected: i32,
    ) {
        let mut fake = Fake {
            outcome: Err(Errno::ACCESS),
            ..Fake::new()
        };
        assert_matches!(
            operation.apply_with(target(), text, false, &mut fake),
            Err(ActionError::Failed { value, source })
                if value == expected && source.raw_os_error() == Some(libc::EACCES)
        );
        assert_eq!(fake.calls, [Call::Identity(Pid::from(42)), call]);
    }

    #[test]
    fn process_errors_retain_the_errno_for_the_diagnostic() {
        let pid = sampled().pid;
        let call = darwin_proc::Call::Signal;
        let errors = [
            darwin_proc::Error::Exited { pid },
            darwin_proc::Error::Denied { pid, call },
            darwin_proc::Error::Os {
                call,
                source: Errno::IO.into(),
            },
        ];
        assert_eq!(
            errors.map(|error| process_error(error).raw_os_error()),
            [Some(libc::ESRCH), Some(libc::EPERM), Some(libc::EIO)]
        );
    }
}
