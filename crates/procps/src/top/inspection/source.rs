// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
// SPDX-FileCopyrightText: 2011-2025 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated in part from procps-ng v4.0.8 src/top/top.c and src/top/top_nls.c.

use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read},
    os::unix::{ffi::OsStringExt, process::CommandExt},
    process::{Child, Command, Stdio},
    thread::{self, JoinHandle},
};

use darwin_proc::TerminalGuard;
use rustix::process::{Pid, Signal, kill_process_group};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Source {
    Demo,
    File,
    Pipe,
}

pub(super) struct Entry {
    pub(super) source: Source,
    pub(super) name: Vec<u8>,
    pub(super) query: String,
    kind: Vec<u8>,
    format: Vec<u8>,
}

impl Entry {
    pub(super) fn parse(line: &[u8]) -> Option<Self> {
        if line.contains(&0) || line.starts_with(b"#") {
            return None;
        }
        let source = match line.first()?.to_ascii_uppercase() {
            b'F' => Source::File,
            b'P' => Source::Pipe,
            _ => return None,
        };
        let mut fields = line
            .split(|&c| c == b'\t')
            .filter(|s| !s.is_empty())
            .map(|field| {
                field
                    .iter()
                    .map(|&c| if c < b' ' { b'.' } else { c })
                    .collect()
            });
        let kind = fields.next()?;
        let name = fields.next()?;
        Some(Self {
            source,
            name,
            query: String::new(),
            kind,
            format: fields.next()?,
        })
    }

    pub(super) fn demo(name: &str) -> Self {
        Self {
            source: Source::Demo,
            name: name.as_bytes().to_vec(),
            query: String::new(),
            kind: b"demo".to_vec(),
            format:
                b"the '=' key will eventually show the actual file read or command(s) executed ..."
                    .to_vec(),
        }
    }

    pub(super) fn description(&self) -> Vec<u8> {
        [self.kind.as_slice(), b": ", &self.format].concat()
    }

    // The rcfile format specifies %d and %%. Never interpret an imported
    // string as a variadic printf format or run a truncated command.
    pub(super) fn expand(&self, pid: i32) -> io::Result<Vec<u8>> {
        let mut result = Vec::new();
        let mut bytes = self.format.iter();
        while let Some(&c) = bytes.next() {
            if c != b'%' {
                result.push(c);
                continue;
            }
            match bytes.next() {
                Some(b'%') => result.push(b'%'),
                Some(b'd') => result.extend_from_slice(pid.to_string().as_bytes()),
                _ => return Err(io::Error::from_raw_os_error(libc::EINVAL)),
            }
        }
        Ok(result)
    }

    pub(super) fn start(&self, pid: i32) -> io::Result<Job> {
        let argument = OsString::from_vec(self.expand(pid)?);
        match self.source {
            Source::Demo => unreachable!("demo text is built in"),
            Source::File => Job::read(None, move || File::open(argument)),
            Source::Pipe => {
                let mut child = Command::new("/bin/sh")
                    .arg("-c")
                    .arg(argument)
                    .process_group(0)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .spawn()?;
                let output = child.stdout.take().expect("requested piped stdout");
                Job::read(Some(child), move || Ok(output))
            }
        }
    }
}

pub(super) struct Job {
    child: Option<Child>,
    reader: Option<JoinHandle<io::Result<Vec<u8>>>>,
}

impl Job {
    fn read<R: Read>(
        child: Option<Child>,
        open: impl FnOnce() -> io::Result<R> + Send + 'static,
    ) -> io::Result<Self> {
        let mut job = Self {
            child,
            reader: None,
        };
        job.reader = Some(TerminalGuard::with_continue_blocked(|| {
            thread::Builder::new()
                .name("top-inspection".into())
                .spawn(move || {
                    let mut bytes = Vec::new();
                    open()?.read_to_end(&mut bytes)?;
                    Ok(bytes)
                })
        })?);
        Ok(job)
    }

    pub(super) fn interrupt(&self) -> bool {
        let Some(child) = &self.child else {
            return false;
        };
        let _ = kill_process_group(Pid::from_child(child), Signal::INT);
        true
    }

    pub(super) fn poll(&mut self) -> io::Result<Option<Vec<u8>>> {
        let Some(reader) = &self.reader else {
            return Ok(None);
        };
        if !reader.is_finished() {
            return Ok(None);
        }
        // Delay reaping until EOF: the process group ID must still belong
        // to this shell if Ctrl-C interrupts a descendant writing the pipe.
        if let Some(child) = &mut self.child {
            if child.try_wait()?.is_none() {
                return Ok(None);
            }
            self.child = None;
        }
        self.reader
            .take()
            .expect("finished reader")
            .join()
            .map_err(|_| io::Error::other("inspection reader panicked"))?
            .map(Some)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = kill_process_group(Pid::from_child(child), Signal::KILL);
            let _ = child.wait();
        }
    }
}

pub(super) const DEMO: &str = concat!(
    "This is simulated output representing the contents of some file or the output\n",
    "from some command.  Exactly which commands and/or files are solely up to you.\n",
    "\n",
    "Although this text is for information purposes only, it can still be scrolled\n",
    "and searched like real output will be.  You are encouraged to experiment with\n",
    "those features as explained in the prologue above.\n",
    "\n",
    "To enable real Inspect functionality, entries must be added to the end of the\n",
    "top personal personal configuration file.  You could use your favorite editor\n",
    "to accomplish this, taking care not to disturb existing entries.\n",
    "\n",
    "Another way to add entries is illustrated below, but it risks overwriting the\n",
    "rcfile.  Redirected echoes must not replace (>) but append (>>) to that file.\n",
    "\n",
    "  /bin/echo -e \"pipe\\tOpen Files\\tlsof -P -p %d 2>&1\" >> ~/.toprc\n",
    "  /bin/echo -e \"file\\tNUMA Info\\t/proc/%d/numa_maps\" >> ~/.toprc\n",
    "  /bin/echo -e \"pipe\\tLog\\ttail -n200 /var/log/syslog | sort -Mr\" >> ~/.toprc\n",
    "\n",
    "If you don't know the location or name of the top rcfile, use the 'W' command\n",
    "and note those details.  After backing up the current rcfile, try issuing the\n",
    "above echoes exactly as shown, replacing '.toprc' as appropriate.  The safest\n",
    "approach would be to use copy then paste to avoid any typing mistakes.\n",
    "\n",
    "Finally, restart top to reveal what actual Inspect entries combined with this\n",
    "new command can offer.  The possibilities are endless, especially considering\n",
    "that 'pipe' type entries can include shell scripts too!\n",
    "\n",
    "For additional important information, please consult the top(1) man document.\n",
    "Then, enhance top with your very own customized 'file' and/or 'pipe' entries.\n",
    "\n",
    "Enjoy!\n",
);
