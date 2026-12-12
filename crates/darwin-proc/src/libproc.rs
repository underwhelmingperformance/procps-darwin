// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{cmp::Ordering, io};

use crate::{
    Pid, ffi,
    sysctl::{Plain, zeroed},
};

pub(crate) fn task_info(pid: Pid) -> io::Result<libc::proc_taskinfo> {
    pid_info(pid, libc::PROC_PIDTASKINFO, 0)
}

pub(crate) fn thread_info(pid: Pid, id: u64) -> io::Result<libc::proc_threadinfo> {
    pid_info(pid, ffi::PROC_PIDTHREADID64INFO, id)
}

pub(crate) fn region_info(pid: Pid, address: u64) -> io::Result<ffi::ProcRegionInfo> {
    pid_info(pid, ffi::PROC_PIDREGIONINFO, address)
}

pub(crate) fn vnode_path_info(pid: Pid) -> io::Result<libc::proc_vnodepathinfo> {
    pid_info(pid, libc::PROC_PIDVNODEPATHINFO, 0)
}

/// The number of IDs written, or `None` if the buffer filled and the caller
/// must retry with a larger one.
pub(crate) fn thread_ids(pid: Pid, ids: &mut [u64]) -> io::Result<Option<usize>> {
    let written = pid_info_into(pid, ffi::PROC_PIDLISTTHREADIDS, 0, ids)?;
    list_count(ids, written)
}

/// The number of entries suggested by the kernel for `file_descriptors`.
pub(crate) fn file_descriptor_capacity(pid: Pid) -> io::Result<usize> {
    // SAFETY: a null buffer with size 0 asks only for the size, so
    // `proc_pidinfo` writes nothing.
    let size = unsafe {
        libc::proc_pidinfo(
            pid.as_raw(),
            libc::PROC_PIDLISTFDS,
            0,
            std::ptr::null_mut(),
            0,
        )
    };

    match usize::try_from(size) {
        Ok(size) if size > 0 => element_count::<libc::proc_fdinfo>(size),
        _ => Err(io::Error::last_os_error()),
    }
}

/// The number of descriptors written, or `None` if the buffer filled and the
/// caller must ask for the size again.
pub(crate) fn file_descriptors(
    pid: Pid,
    buffer: &mut [libc::proc_fdinfo],
) -> io::Result<Option<usize>> {
    let written = pid_info_into(pid, libc::PROC_PIDLISTFDS, 0, buffer)?;
    list_count(buffer, written)
}

/// Calls `proc_pidinfo` with `flavor` and `argument` for one `T`.
///
/// `proc_pidinfo` returns the number of bytes that it wrote, and 0 or a
/// negative number with `errno` set when it fails. A short write leaves the
/// struct incomplete, so it is a failure. `pid_info` reports it as `ESRCH`
/// because callers treat that as an exited thread or process.
fn pid_info<T: Plain>(pid: Pid, flavor: libc::c_int, argument: u64) -> io::Result<T> {
    let mut value = zeroed::<T>();
    let written = pid_info_into(pid, flavor, argument, std::slice::from_mut(&mut value))?;

    check_fixed_size::<T>(written)?;
    Ok(value)
}

fn check_fixed_size<T: Plain>(written: usize) -> io::Result<()> {
    match written.cmp(&size_of::<T>()) {
        Ordering::Less => Err(io::Error::from_raw_os_error(libc::ESRCH)),
        Ordering::Equal => Ok(()),
        Ordering::Greater => Err(io::ErrorKind::InvalidData.into()),
    }
}

fn element_count<T: Plain>(bytes: usize) -> io::Result<usize> {
    if !bytes.is_multiple_of(size_of::<T>()) {
        return Err(io::ErrorKind::InvalidData.into());
    }

    Ok(bytes / size_of::<T>())
}

fn list_count<T: Plain>(buffer: &[T], written: usize) -> io::Result<Option<usize>> {
    if written > std::mem::size_of_val(buffer) {
        return Err(io::ErrorKind::InvalidData.into());
    }

    let count = element_count::<T>(written)?;
    Ok((count < buffer.len()).then_some(count))
}

/// Calls `proc_pidinfo` with `flavor` and `argument` to fill `buffer`, and
/// returns the number of bytes that it wrote.
///
/// `proc_pidinfo` returns 0 both when it fails and when it succeeds without
/// writing anything, such as for an empty list. `errno` is cleared before the
/// call, so a return of 0 with `errno` still 0 means that the call succeeded.
fn pid_info_into<T: Plain>(
    pid: Pid,
    flavor: libc::c_int,
    argument: u64,
    buffer: &mut [T],
) -> io::Result<usize> {
    let size = libc::c_int::try_from(std::mem::size_of_val(buffer)).map_err(io::Error::other)?;

    // SAFETY: `__error` returns a pointer to this thread's `errno`.
    unsafe { *libc::__error() = 0 };

    // SAFETY: `buffer` has `size` writable bytes, and `proc_pidinfo` writes at
    // most `size` bytes. `T: Plain`, so any bytes that it writes form valid
    // values.
    let written = unsafe {
        libc::proc_pidinfo(
            pid.as_raw(),
            flavor,
            argument,
            buffer.as_mut_ptr().cast::<libc::c_void>(),
            size,
        )
    };

    let error = io::Error::last_os_error();

    match usize::try_from(written) {
        Ok(written) if written > 0 || error.raw_os_error() == Some(0) => Ok(written),
        _ => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use assert_matches::assert_matches;
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{check_fixed_size, element_count, list_count};

    #[rstest]
    #[case::empty(0)]
    #[case::short(size_of::<libc::proc_threadinfo>() - 1)]
    fn a_short_fixed_read_reports_a_vanished_thread(#[case] written: usize) {
        assert_matches!(
            check_fixed_size::<libc::proc_threadinfo>(written),
            Err(error) if error.raw_os_error() == Some(libc::ESRCH)
        );
    }

    #[test]
    fn a_fixed_read_must_fit_the_struct() -> io::Result<()> {
        let size = size_of::<libc::proc_taskinfo>();
        check_fixed_size::<libc::proc_taskinfo>(size)?;
        assert_matches!(
            check_fixed_size::<libc::proc_taskinfo>(size + 1),
            Err(error) if error.kind() == io::ErrorKind::InvalidData
        );
        Ok(())
    }

    #[rstest]
    #[case::empty(0, Some(0))]
    #[case::complete(8, Some(1))]
    #[case::full_needs_a_retry(16, None)]
    fn a_list_counts_complete_ids(
        #[case] written: usize,
        #[case] expected: Option<usize>,
    ) -> io::Result<()> {
        assert_eq!(list_count(&[0_u64; 2], written)?, expected);
        Ok(())
    }

    #[rstest]
    #[case::partial_first_id(7)]
    #[case::partial_last_id(9)]
    #[case::past_the_buffer(24)]
    fn a_malformed_list_is_rejected(#[case] written: usize) {
        assert_matches!(
            list_count(&[0_u64; 2], written),
            Err(error) if error.kind() == io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn a_descriptor_size_must_be_a_whole_number_of_entries() -> io::Result<()> {
        let size = size_of::<libc::proc_fdinfo>();
        assert_eq!(element_count::<libc::proc_fdinfo>(2 * size)?, 2);
        assert_matches!(
            element_count::<libc::proc_fdinfo>(size - 1),
            Err(error) if error.kind() == io::ErrorKind::InvalidData
        );
        Ok(())
    }
}
