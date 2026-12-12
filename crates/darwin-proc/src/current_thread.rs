// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::io;

/// The Darwin thread ID of the calling thread, from `pthread_threadid_np`.
///
/// ```
/// let id = darwin_proc::current_thread_id()?;
/// assert_ne!(id, 0);
/// # Ok::<(), std::io::Error>(())
/// ```
///
/// # Errors
///
/// Returns the error from `pthread_threadid_np` if the ID is unavailable.
#[tracing::instrument(level = "debug", err(level = "debug"))]
pub fn current_thread_id() -> io::Result<u64> {
    let mut id = 0;
    // SAFETY: zero selects the calling thread and `id` is writable for the
    // call.
    let error = unsafe { libc::pthread_threadid_np(0, &raw mut id) };
    if error == 0 {
        Ok(id)
    } else {
        Err(io::Error::from_raw_os_error(error))
    }
}
