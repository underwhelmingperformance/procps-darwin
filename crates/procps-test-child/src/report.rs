// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{collections::BTreeMap, io, os::unix::net::UnixDatagram, time::Duration};

use darwin_proc::Pid;

fn ready_fields(bytes: &[u8]) -> Option<BTreeMap<&str, &str>> {
    let mut fields = BTreeMap::new();
    for line in str::from_utf8(bytes).ok()?.lines() {
        let (key, value) = line.split_once('=')?;
        if fields.insert(key, value).is_some() {
            return None;
        }
    }
    (fields.remove("READY")? == "1").then_some(fields)
}

/// A readiness report from a libtest fixture. Any reported PID describes a
/// grandchild, not the sender, whose PID comes from its process handle.
#[derive(Debug, Eq, PartialEq)]
pub enum FixtureReport {
    /// The child is waiting for standard input to close.
    Plain,
    /// The session leader has acquired a terminal and started a member.
    Session {
        /// The controlling terminal's device path.
        terminal: String,
        /// The PID of the session member.
        member: Pid,
    },
    /// The PID of the child that will be orphaned when its parent exits.
    Orphan(Pid),
}

impl FixtureReport {
    fn encode(&self) -> String {
        match self {
            Self::Plain => "READY=1\n".to_owned(),
            Self::Session { terminal, member } => {
                format!("READY=1\nTERMINAL={terminal}\nMEMBER={member}\n")
            }
            Self::Orphan(pid) => format!("READY=1\nORPHAN={pid}\n"),
        }
    }

    pub(crate) fn parse(bytes: &[u8]) -> Option<Self> {
        let fields = ready_fields(bytes)?;
        let pid = |key: &str| {
            let raw = fields.get(key)?.parse::<i32>().ok()?;
            (raw > 0).then_some(Pid::from(raw))
        };
        match fields.len() {
            0 => Some(Self::Plain),
            1 => Some(Self::Orphan(pid("ORPHAN")?)),
            2 => {
                let terminal = *fields.get("TERMINAL")?;
                if !terminal.starts_with("/dev/tty") || terminal.contains('\0') {
                    return None;
                }
                Some(Self::Session {
                    terminal: terminal.to_owned(),
                    member: pid("MEMBER")?,
                })
            }
            _ => None,
        }
    }

    /// Sends the fixture's report to its parent's `NOTIFY_SOCKET`.
    ///
    /// ```no_run
    /// procps_test_child::FixtureReport::Plain.notify()?;
    /// # Ok::<(), std::io::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the socket is missing or the datagram cannot be
    /// sent.
    pub fn notify(&self) -> io::Result<()> {
        let path = std::env::var_os("NOTIFY_SOCKET")
            .ok_or_else(|| io::Error::other("missing NOTIFY_SOCKET"))?;
        UnixDatagram::unbound()?.send_to(self.encode().as_bytes(), path)?;
        Ok(())
    }
}

/// Facts from one readiness datagram. The PID comes from the child handle,
/// never from the sender of a datagram.
#[derive(Debug, Eq, PartialEq)]
pub struct Report {
    /// Nice value read back with `getpriority`.
    pub nice: i32,
    /// IDs reported by the main thread and each additional thread.
    pub threads: Vec<u64>,
    /// Total process CPU time from `getrusage` before notification.
    pub cpu: Duration,
    /// MiB allocated and touched by the child.
    pub memory_mib: u16,
}

impl Report {
    pub(crate) fn encode(&self) -> String {
        let threads = self
            .threads
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "READY=1\nNICE={}\nTHREADS={threads}\nCPU_US={}\nMEMORY_MIB={}\n",
            self.nice,
            self.cpu.as_micros(),
            self.memory_mib
        )
    }

    pub(crate) fn parse(bytes: &[u8]) -> Option<Self> {
        let fields = ready_fields(bytes)?;
        if fields.len() != 4 {
            return None;
        }
        let mut threads = Vec::new();
        for id in fields.get("THREADS")?.split(',') {
            let id = id.parse().ok()?;
            if id == 0 || threads.contains(&id) {
                return None;
            }
            threads.push(id);
        }
        let nice = fields.get("NICE")?.parse().ok()?;
        if !(-20..=20).contains(&nice) {
            return None;
        }
        Some(Self {
            nice,
            cpu: Duration::from_micros(fields.get("CPU_US")?.parse().ok()?),
            memory_mib: fields.get("MEMORY_MIB")?.parse().ok()?,
            threads,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use darwin_proc::Pid;
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{FixtureReport, Report};

    #[rstest]
    #[case::plain(FixtureReport::Plain, b"READY=1\n")]
    #[case::session(
        FixtureReport::Session { terminal: "/dev/ttys004".into(), member: Pid::from(123) },
        b"READY=1\nTERMINAL=/dev/ttys004\nMEMBER=123\n"
    )]
    #[case::orphan(FixtureReport::Orphan(Pid::from(456)), b"READY=1\nORPHAN=456\n")]
    fn fixture_reports(#[case] report: FixtureReport, #[case] bytes: &[u8]) {
        assert_eq!(report.encode().as_bytes(), bytes);
        assert_eq!(FixtureReport::parse(bytes), Some(report));
        assert_eq!(Report::parse(bytes), None);
    }

    #[rstest]
    #[case::not_ready(b"READY=0\n")]
    #[case::duplicate(b"READY=1\nREADY=1\n")]
    #[case::missing_member(b"READY=1\nTERMINAL=/dev/ttys004\n")]
    #[case::invalid_terminal(b"READY=1\nTERMINAL=\nMEMBER=123\n")]
    #[case::invalid_member(b"READY=1\nTERMINAL=/dev/ttys004\nMEMBER=-1\n")]
    #[case::invalid_orphan(b"READY=1\nORPHAN=0\n")]
    #[case::mixed(b"READY=1\nTERMINAL=/dev/ttys004\nMEMBER=123\nORPHAN=456\n")]
    fn invalid_fixture_reports(#[case] bytes: &[u8]) {
        assert_eq!(FixtureReport::parse(bytes), None);
    }

    #[test]
    fn ready_with_all_facts() {
        let report = Report {
            nice: 5,
            threads: vec![7, 8],
            cpu: Duration::from_micros(3),
            memory_mib: 4,
        };
        let bytes = b"READY=1\nNICE=5\nTHREADS=7,8\nCPU_US=3\nMEMORY_MIB=4\n";
        assert_eq!(report.encode().as_bytes(), bytes);
        assert_eq!(Report::parse(bytes), Some(report));
    }

    #[rstest]
    #[case::missing(b"READY=1\n")]
    #[case::not_ready(b"READY=0\nNICE=5\nTHREADS=7\nCPU_US=3\nMEMORY_MIB=4")]
    #[case::duplicate(b"READY=1\nNICE=5\nTHREADS=7\nCPU_US=3\nMEMORY_MIB=4\nREADY=1")]
    #[case::invalid_nice(b"READY=1\nNICE=21\nTHREADS=7\nCPU_US=3\nMEMORY_MIB=4")]
    #[case::bad_number(b"READY=1\nNICE=5\nTHREADS=7\nCPU_US=x\nMEMORY_MIB=4")]
    #[case::no_threads(b"READY=1\nNICE=5\nTHREADS=\nCPU_US=3\nMEMORY_MIB=4")]
    #[case::same_thread(b"READY=1\nNICE=5\nTHREADS=7,7\nCPU_US=3\nMEMORY_MIB=4")]
    #[case::encoding(b"READY=1\nNICE=5\nTHREADS=7\nCPU_US=3\nMEMORY_MIB=4\xff")]
    fn invalid_report(#[case] bytes: &[u8]) {
        assert_eq!(Report::parse(bytes), None);
    }
}
