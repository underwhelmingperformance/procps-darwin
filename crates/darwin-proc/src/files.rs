// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    ffi::{CStr, OsStr},
    os::{fd::RawFd, unix::ffi::OsStrExt},
    path::PathBuf,
};

use crate::{Call, Error, Pid, libproc, sysctl::zeroed};

impl Pid {
    /// The process's working directory. If the directory has been removed,
    /// the kernel still returns its old path, without the ` (deleted)` suffix
    /// that Linux adds.
    ///
    /// ```
    /// use darwin_proc::Pid;
    ///
    /// assert_eq!(
    ///     Pid::current().working_directory()?,
    ///     std::env::current_dir()?.canonicalize()?
    /// );
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`Error::Exited`] if the process does not exist,
    /// [`Error::Unsupported`] for a zombie or if the kernel's path is not
    /// NUL-terminated, [`Error::Denied`] for another user's process or for
    /// `kernel_task`, or [`Error::Os`] if `proc_pidinfo` fails for another
    /// reason.
    #[tracing::instrument(level = "debug", err(level = "debug"))]
    pub fn working_directory(self) -> Result<PathBuf, Error> {
        let info = libproc::vnode_path_info(self)
            .map_err(|source| self.live_error(Call::WorkingDirectory, source))?;
        let bytes: Vec<u8> = info
            .pvi_cdir
            .vip_path
            .as_flattened()
            .iter()
            .map(|&byte| byte.cast_unsigned())
            .collect();

        let Ok(path) = CStr::from_bytes_until_nul(&bytes) else {
            return Err(Error::Unsupported {
                pid: self,
                call: Call::WorkingDirectory,
            });
        };

        Ok(PathBuf::from(OsStr::from_bytes(path.to_bytes())))
    }

    /// The process's open file descriptors, in ascending order.
    ///
    /// ```
    /// use darwin_proc::Pid;
    ///
    /// assert!(Pid::current().file_descriptors()?.contains(&0));
    /// # Ok::<(), darwin_proc::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`Error::Exited`] if the process does not exist,
    /// [`Error::Unsupported`] for a zombie, [`Error::Denied`] for another
    /// user's process or for `kernel_task`, or [`Error::Os`] if `proc_pidinfo`
    /// fails for another reason.
    #[tracing::instrument(level = "debug", err(level = "debug"))]
    pub fn file_descriptors(self) -> Result<Vec<RawFd>, Error> {
        self.read_descriptors(|entries| entries.iter().map(|info| info.proc_fd).collect())
    }

    /// Counts open descriptors without copying their numbers into a second
    /// list.
    ///
    /// ```
    /// use darwin_proc::Pid;
    ///
    /// assert!(Pid::current().file_descriptor_count()? > 0);
    /// # Ok::<(), darwin_proc::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::file_descriptors`].
    #[tracing::instrument(level = "debug", err(level = "debug"))]
    pub fn file_descriptor_count(self) -> Result<usize, Error> {
        self.read_descriptors(<[_]>::len)
    }

    fn read_descriptors<T>(
        self,
        project: impl FnOnce(&[libc::proc_fdinfo]) -> T,
    ) -> Result<T, Error> {
        let error = |source| self.live_error(Call::FileDescriptors, source);

        loop {
            let capacity = libproc::file_descriptor_capacity(self).map_err(error)?;

            let mut buffer = vec![zeroed::<libc::proc_fdinfo>(); capacity];

            // A full buffer can mean that the process opened more descriptors
            // after the kernel reported the size, so the list may be
            // incomplete.
            if let Some(count) = libproc::file_descriptors(self, &mut buffer).map_err(error)? {
                return Ok(project(&buffer[..count]));
            }
        }
    }
}
