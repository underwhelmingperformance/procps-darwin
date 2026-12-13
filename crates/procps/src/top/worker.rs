// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    io::{self, Read, Write},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream,
    },
    sync::mpsc::{Receiver, SyncSender, sync_channel},
    thread,
};

use procps_core::{ChoiceError, ProcessSource};

use super::{
    error::TopError,
    frame::{Plan, Reading},
};

pub(super) struct Worker {
    requests: SyncSender<Plan>,
    replies: Receiver<Result<Reading, TopError>>,
    wake: UnixStream,
    generation: Option<u64>,
}

fn disconnected() -> io::Error {
    io::Error::other("the snapshot worker stopped")
}

impl Worker {
    pub(super) fn start<S: ProcessSource>(
        choose: impl FnOnce() -> Result<S, ChoiceError> + Send + 'static,
    ) -> io::Result<Self> {
        let (requests, queue) = sync_channel::<Plan>(1);
        let (results, replies) = sync_channel(1);
        let (wake, mut notify) = UnixStream::pair()?;
        // The UI can close its end and restore SIGPIPE before this write.
        rustix::net::sockopt::set_socket_nosigpipe(&notify, true)?;
        thread::Builder::new()
            .name("top-collect".into())
            .spawn(move || {
                let source = choose();
                for plan in queue {
                    let _refresh = tracing::debug_span!("refresh").entered();
                    let result = match source {
                        Ok(ref source) => plan.collect(source).map_err(TopError::from),
                        Err(error) => {
                            if results.send(Err(error.into())).is_ok() {
                                let _ = notify.write_all(&[1]);
                            }
                            return;
                        }
                    };
                    if results.send(result).is_err() || notify.write_all(&[1]).is_err() {
                        return;
                    }
                }
            })?;
        Ok(Self {
            requests,
            replies,
            wake,
            generation: None,
        })
    }

    pub(super) const fn busy(&self) -> bool {
        self.generation.is_some()
    }

    pub(super) fn request(&mut self, plan: Plan, generation: u64) -> io::Result<()> {
        if self.busy() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        self.requests.try_send(plan).map_err(|_| disconnected())?;
        self.generation = Some(generation);
        Ok(())
    }

    pub(super) fn receive(&mut self) -> io::Result<(u64, Result<Reading, TopError>)> {
        self.wake.read_exact(&mut [0])?;
        let generation = self.generation.take().ok_or_else(disconnected)?;
        let result = self.replies.try_recv().map_err(|_| disconnected())?;
        Ok((generation, result))
    }
}

impl AsFd for Worker {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.wake.as_fd()
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::{
        sync::mpsc,
        time::{Duration, SystemTime},
    };

    use pretty_assertions::assert_eq;
    use procps_core::{FixtureSource, ProcessSource, Snapshot, SnapshotRequest, SourceError};
    use rustix::event::{PollFd, PollFlags, Timespec, poll};

    use super::Worker;
    use crate::top::{frame::Plan, options::Options};

    struct Blocked {
        started: mpsc::Sender<()>,
        resume: mpsc::Receiver<Result<(), SourceError>>,
    }

    impl ProcessSource for Blocked {
        fn snapshot(&self, request: &SnapshotRequest) -> Result<Snapshot, SourceError> {
            self.started.send(()).expect("the test is waiting");
            self.resume
                .recv_timeout(Duration::from_secs(5))
                .expect("the UI must not wait for the worker")?;
            FixtureSource::new(SystemTime::UNIX_EPOCH, Duration::ZERO, vec![])?.snapshot(request)
        }
    }

    type Resume = mpsc::Sender<Result<(), SourceError>>;

    pub(in crate::top) fn delayed() -> std::io::Result<(Worker, mpsc::Receiver<()>, Resume)> {
        let (started, waiting) = mpsc::channel();
        let (resume, blocked) = mpsc::channel();
        let worker = Worker::start(move || {
            Ok(Blocked {
                started,
                resume: blocked,
            })
        })?;
        Ok((worker, waiting, resume))
    }

    #[test]
    fn quit_does_not_wait_for_a_snapshot() -> Result<(), Box<dyn std::error::Error>> {
        let (mut worker, waiting, resume) = delayed()?;
        worker.request(Plan::prime(&Options::default()), 1)?;
        waiting.recv_timeout(Duration::from_secs(3))?;
        assert!(worker.busy());
        drop(worker);
        resume.send(Ok(()))?;
        assert_eq!(
            waiting.recv_timeout(Duration::from_secs(3)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        Ok(())
    }

    #[test]
    fn the_wakeup_identifies_the_requested_generation() -> Result<(), Box<dyn std::error::Error>> {
        let source = FixtureSource::new(SystemTime::UNIX_EPOCH, Duration::ZERO, vec![])?;
        let mut worker = Worker::start(move || Ok(source))?;
        worker.request(Plan::prime(&Options::default()), 5)?;
        let timeout = Timespec::try_from(Duration::from_secs(3))?;
        assert_eq!(
            poll(&mut [PollFd::new(&worker, PollFlags::IN)], Some(&timeout))?,
            1
        );
        let (generation, result) = worker.receive()?;
        result?;
        assert_eq!((generation, worker.busy()), (5, false));
        Ok(())
    }
}
