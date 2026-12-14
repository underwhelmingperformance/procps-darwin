// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{ffi::CStr, ptr, sync::OnceLock};

use crate::{Host, ffi, sysctl::sysctl_value};

/// The `cluster-type` code for an Apple silicon processor. The codes are
/// distinct from the names of the machine's `hw.perflevel` groups. For
/// example, on machines with `M` and `P` these can be Performance and Super.
/// See [hwloc's Darwin topology measurements](https://github.com/open-mpi/hwloc/pull/839#issuecomment-5823705888).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClusterType {
    /// The efficiency cluster.
    E,
    /// The intermediate tier, below `P` and above `E` when all three exist.
    M,
    /// The highest performance tier.
    P,
    /// A code that this crate does not know.
    Other(u8),
}

impl Host {
    /// The local machine's cluster types, indexed by the same logical CPU
    /// numbers as [`Host::processors`]. The first call reads the device tree
    /// and caches the result. An unavailable tree gives an empty slice. A
    /// missing, malformed or ambiguous entry gives `None` for that processor.
    ///
    /// ```
    /// use darwin_proc::{ClusterType, Host};
    ///
    /// let types = Host::processor_types();
    /// let first = types.first().copied().flatten();
    /// let is_efficiency = first.map(|cluster| cluster == ClusterType::E);
    /// assert!(std::ptr::eq(types, Host::processor_types()));
    /// ```
    #[must_use]
    #[tracing::instrument(level = "debug")]
    pub fn processor_types() -> &'static [Option<ClusterType>] {
        static TYPES: OnceLock<Vec<Option<ClusterType>>> = OnceLock::new();

        TYPES.get_or_init(|| {
            read_processor_types().unwrap_or_else(|| {
                tracing::debug!("processor topology unavailable");
                Vec::new()
            })
        })
    }
}

fn cluster_type(data: &[u8]) -> Option<ClusterType> {
    let &[code, 0, ref padding @ ..] = data else {
        return None;
    };
    if padding.iter().any(|&byte| byte != 0) {
        return None;
    }
    match code {
        0 => None,
        b'E' => Some(ClusterType::E),
        b'M' => Some(ClusterType::M),
        b'P' => Some(ClusterType::P),
        other => Some(ClusterType::Other(other)),
    }
}

// XNU's IOPlatformExpert.cpp publishes ml_get_cpu_number(reg) as
// logical-cpu-id. host_processor_info walks processor_array in that order,
// not necessarily the order of the device tree children.
fn by_processor(
    count: usize,
    entries: impl IntoIterator<Item = (i64, Option<ClusterType>)>,
) -> Vec<Option<ClusterType>> {
    let mut types = vec![None; count];
    let mut seen = vec![false; count];
    for (id, cluster) in entries {
        let Ok(index) = usize::try_from(id) else {
            continue;
        };
        if let Some(slot) = types.get_mut(index) {
            *slot = if seen[index] { None } else { cluster };
            seen[index] = true;
        }
    }
    types
}

/// One owned registry entry or iterator.
struct IoObject(libc::mach_port_t);

impl Drop for IoObject {
    fn drop(&mut self) {
        // SAFETY: each successful lookup or iteration transfers one reference.
        unsafe { ffi::IOObjectRelease(self.0) };
    }
}

/// One non-null property created by `IORegistryEntryCreateCFProperty`.
struct Property(*const libc::c_void);

impl Drop for Property {
    fn drop(&mut self) {
        // SAFETY: the create call gave this value one owned reference.
        unsafe { ffi::CFRelease(self.0) };
    }
}

impl Property {
    fn read(entry: &IoObject, name: &CStr) -> Option<Self> {
        // SAFETY: `name` is NUL-terminated. A null allocator selects the
        // default. The key, if created, stays alive through the lookup.
        let value = unsafe {
            let key = ffi::CFStringCreateWithCString(
                ptr::null(),
                name.as_ptr(),
                ffi::K_CF_STRING_ENCODING_ASCII,
            );
            if key.is_null() {
                return None;
            }
            let value = ffi::IORegistryEntryCreateCFProperty(entry.0, key, ptr::null(), 0);
            ffi::CFRelease(key);
            value
        };
        (!value.is_null()).then(|| Self(value))
    }

    fn logical_cpu_id(&self) -> Option<i64> {
        let mut id = 0_i64;
        // SAFETY: `self` owns a live object. Only a CFNumber is passed to
        // CFNumberGetValue, and `id` has the requested signed 64-bit type.
        let valid = unsafe {
            ffi::CFGetTypeID(self.0) == ffi::CFNumberGetTypeID()
                && ffi::CFNumberGetValue(self.0, ffi::K_CF_NUMBER_SINT64_TYPE, (&raw mut id).cast())
                    != 0
        };
        valid.then_some(id)
    }

    fn data(&self) -> Option<&[u8]> {
        // SAFETY: only a CFData reaches the accessors. Its non-empty buffer
        // contains `len` bytes and remains valid throughout this borrow.
        unsafe {
            if ffi::CFGetTypeID(self.0) != ffi::CFDataGetTypeID() {
                return None;
            }
            let len = usize::try_from(ffi::CFDataGetLength(self.0)).ok()?;
            if len == 0 {
                return None;
            }
            Some(std::slice::from_raw_parts(
                ffi::CFDataGetBytePtr(self.0),
                len,
            ))
        }
    }
}

fn read_processor_types() -> Option<Vec<Option<ClusterType>>> {
    let count = usize::try_from(sysctl_value::<i32>(c"hw.logicalcpu_max").ok()?).ok()?;
    // SAFETY: port zero selects the default main port. The path is a C string.
    let root = unsafe { ffi::IORegistryEntryFromPath(0, c"IODeviceTree:/cpus".as_ptr()) };
    if root == 0 {
        return None;
    }
    let root = IoObject(root);
    let mut iterator = 0;
    // SAFETY: `root` owns the entry, the plane is a C string and `iterator`
    // points to storage for the returned port.
    let code = unsafe {
        ffi::IORegistryEntryGetChildIterator(root.0, c"IODeviceTree".as_ptr(), &raw mut iterator)
    };
    if code != libc::KERN_SUCCESS || iterator == 0 {
        return None;
    }
    let iterator = IoObject(iterator);
    let children = std::iter::from_fn(|| {
        // SAFETY: the iterator stays alive until every child has been read.
        let child = unsafe { ffi::IOIteratorNext(iterator.0) };
        (child != 0).then(|| IoObject(child))
    });
    let entries = children.filter_map(|cpu| {
        let id = Property::read(&cpu, c"logical-cpu-id")?.logical_cpu_id()?;
        let cluster =
            Property::read(&cpu, c"cluster-type").and_then(|value| cluster_type(value.data()?));
        Some((id, cluster))
    });
    let types = by_processor(count, entries);
    // SAFETY: the iterator is exhausted but not released. Zero from
    // IOIteratorNext can also mean invalidation; discard a partial traversal.
    let valid = unsafe { ffi::IOIteratorIsValid(iterator.0) };
    (valid != 0).then_some(types)
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{ClusterType, by_processor, cluster_type};

    #[rstest]
    #[case::efficiency(b"E\0", Some(ClusterType::E))]
    #[case::middle(b"M\0", Some(ClusterType::M))]
    #[case::performance(b"P\0", Some(ClusterType::P))]
    #[case::padded(b"P\0\0\0", Some(ClusterType::P))]
    #[case::unknown(b"X\0", Some(ClusterType::Other(b'X')))]
    #[case::empty(b"", None)]
    #[case::no_code(b"\0\0", None)]
    #[case::unterminated(b"P", None)]
    #[case::longer(b"PE\0", None)]
    #[case::extra_data(b"P\0E\0", None)]
    fn cluster_type_is_one_nul_terminated_byte(
        #[case] bytes: &[u8],
        #[case] expected: Option<ClusterType>,
    ) {
        assert_eq!(cluster_type(bytes), expected);
    }

    #[test]
    fn logical_cpu_id_not_device_tree_order_indexes_the_processor_ticks() {
        let entries = [
            (4, Some(ClusterType::P)),
            (2, Some(ClusterType::Other(b'X'))),
            (0, Some(ClusterType::M)),
            (3, Some(ClusterType::E)),
        ];
        assert_eq!(
            by_processor(5, entries),
            [
                Some(ClusterType::M),
                None,
                Some(ClusterType::Other(b'X')),
                Some(ClusterType::E),
                Some(ClusterType::P),
            ]
        );
    }

    #[test]
    fn bad_and_repeated_ids_cannot_assign_a_cluster_to_a_processor() {
        let entries = [
            (-1, Some(ClusterType::E)),
            (i64::MAX, Some(ClusterType::P)),
            (3, Some(ClusterType::P)),
            (0, None),
            (0, Some(ClusterType::E)),
            (2, Some(ClusterType::E)),
            (2, Some(ClusterType::P)),
            (2, Some(ClusterType::P)),
            (1, Some(ClusterType::M)),
        ];
        assert_eq!(by_processor(3, entries), [None, Some(ClusterType::M), None]);
    }
}
