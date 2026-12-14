// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Declarations from the macOS SDK that the `libc` crate lacks.
//!
//! The items are `pub` so that public types can convert from them, but the
//! module is private.

use libc::{c_char, c_int, c_short, c_uchar, c_ushort, dev_t, gid_t, pid_t, uid_t};

/// `struct kinfo_proc` from `<sys/sysctl.h>`.
#[repr(C)]
pub struct KinfoProc {
    pub kp_proc: ExternProc,
    pub kp_eproc: Eproc,
}

/// `struct extern_proc` from `<sys/proc.h>`. Only `p_starttime` of the leading
/// union is read.
#[repr(C)]
pub struct ExternProc {
    pub p_starttime: libc::timeval,
    pub p_vmspace: *mut libc::c_void,
    pub p_sigacts: *mut libc::c_void,
    pub p_flag: c_int,
    pub p_stat: c_char,
    pub p_pid: pid_t,
    pub p_oppid: pid_t,
    pub p_dupfd: c_int,
    pub user_stack: *mut c_char,
    pub exit_thread: *mut libc::c_void,
    pub p_debugger: c_int,
    pub sigwait: c_int,
    pub p_estcpu: u32,
    pub p_cpticks: c_int,
    pub p_pctcpu: u32,
    pub p_wchan: *mut libc::c_void,
    pub p_wmesg: *mut c_char,
    pub p_swtime: u32,
    pub p_slptime: u32,
    pub p_realtimer: libc::itimerval,
    pub p_rtime: libc::timeval,
    pub p_uticks: u64,
    pub p_sticks: u64,
    pub p_iticks: u64,
    pub p_traceflag: c_int,
    pub p_tracep: *mut libc::c_void,
    pub p_siglist: c_int,
    pub p_textvp: *mut libc::c_void,
    pub p_holdcnt: c_int,
    pub p_sigmask: libc::sigset_t,
    pub p_sigignore: libc::sigset_t,
    pub p_sigcatch: libc::sigset_t,
    pub p_priority: c_uchar,
    pub p_usrpri: c_uchar,
    pub p_nice: c_char,
    pub p_comm: [c_char; MAXCOMLEN + 1],
    pub p_pgrp: *mut libc::c_void,
    pub p_addr: *mut libc::c_void,
    pub p_xstat: c_ushort,
    pub p_acflag: c_ushort,
    pub p_ru: *mut libc::c_void,
}

/// `struct eproc` from `<sys/sysctl.h>`.
#[repr(C)]
#[expect(
    clippy::struct_field_names,
    reason = "the fields keep their names from the SDK header"
)]
pub struct Eproc {
    pub e_paddr: *mut libc::c_void,
    pub e_sess: *mut libc::c_void,
    pub e_pcred: Pcred,
    pub e_ucred: Ucred,
    pub e_vm: Vmspace,
    pub e_ppid: pid_t,
    pub e_pgid: pid_t,
    pub e_jobc: c_short,
    pub e_tdev: dev_t,
    pub e_tpgid: pid_t,
    pub e_tsess: *mut libc::c_void,
    pub e_wmesg: [c_char; 8],
    pub e_xsize: i32,
    pub e_xrssize: c_short,
    pub e_xccount: c_short,
    pub e_xswrss: c_short,
    pub e_flag: i32,
    pub e_login: [c_char; 12],
    pub e_spare: [i32; 4],
}

/// `struct _pcred` from `<sys/sysctl.h>`.
#[repr(C)]
pub struct Pcred {
    pub pc_lock: [c_char; 72],
    pub pc_ucred: *mut libc::c_void,
    pub p_ruid: uid_t,
    pub p_svuid: uid_t,
    pub p_rgid: gid_t,
    pub p_svgid: gid_t,
    pub p_refcnt: c_int,
}

/// `struct _ucred` from `<sys/sysctl.h>`.
#[repr(C)]
#[expect(
    clippy::struct_field_names,
    reason = "the fields keep their names from the SDK header"
)]
pub struct Ucred {
    pub cr_ref: i32,
    pub cr_uid: uid_t,
    pub cr_ngroups: c_short,
    pub cr_groups: [gid_t; NGROUPS],
}

/// `struct vmspace` from `<sys/vm.h>`.
#[repr(C)]
pub struct Vmspace {
    pub dummy: i32,
    pub dummy2: *mut c_char,
    pub dummy3: [i32; 5],
    pub dummy4: [*mut c_char; 3],
}

/// `struct rusage_info_v6` from `<sys/resource.h>`.
#[repr(C)]
#[expect(
    clippy::struct_field_names,
    reason = "the fields keep their names from the SDK header"
)]
pub struct RusageInfoV6 {
    pub ri_uuid: [u8; 16],
    pub ri_user_time: u64,
    pub ri_system_time: u64,
    pub ri_pkg_idle_wkups: u64,
    pub ri_interrupt_wkups: u64,
    pub ri_pageins: u64,
    pub ri_wired_size: u64,
    pub ri_resident_size: u64,
    pub ri_phys_footprint: u64,
    pub ri_proc_start_abstime: u64,
    pub ri_proc_exit_abstime: u64,
    pub ri_child_user_time: u64,
    pub ri_child_system_time: u64,
    pub ri_child_pkg_idle_wkups: u64,
    pub ri_child_interrupt_wkups: u64,
    pub ri_child_pageins: u64,
    pub ri_child_elapsed_abstime: u64,
    pub ri_diskio_bytesread: u64,
    pub ri_diskio_byteswritten: u64,
    pub ri_cpu_time_qos_default: u64,
    pub ri_cpu_time_qos_maintenance: u64,
    pub ri_cpu_time_qos_background: u64,
    pub ri_cpu_time_qos_utility: u64,
    pub ri_cpu_time_qos_legacy: u64,
    pub ri_cpu_time_qos_user_initiated: u64,
    pub ri_cpu_time_qos_user_interactive: u64,
    pub ri_billed_system_time: u64,
    pub ri_serviced_system_time: u64,
    pub ri_logical_writes: u64,
    pub ri_lifetime_max_phys_footprint: u64,
    pub ri_instructions: u64,
    pub ri_cycles: u64,
    pub ri_billed_energy: u64,
    pub ri_serviced_energy: u64,
    pub ri_interval_max_phys_footprint: u64,
    pub ri_runnable_time: u64,
    pub ri_flags: u64,
    pub ri_user_ptime: u64,
    pub ri_system_ptime: u64,
    pub ri_pinstructions: u64,
    pub ri_pcycles: u64,
    pub ri_energy_nj: u64,
    pub ri_penergy_nj: u64,
    pub ri_secure_time_in_system: u64,
    pub ri_secure_ptime_in_system: u64,
    pub ri_reserved: [u64; 12],
}

/// The fields of `struct task_vm_info` from `<mach/task_info.h>` that
/// revision 0 of the structure has. The header packs the structure to 4
/// bytes.
#[repr(C, packed(4))]
pub struct TaskVmInfo {
    pub virtual_size: u64,
    pub region_count: i32,
    pub page_size: i32,
    pub resident_size: u64,
    pub resident_size_peak: u64,
    pub device: u64,
    pub device_peak: u64,
    pub internal: u64,
    pub internal_peak: u64,
    pub external: u64,
    pub external_peak: u64,
    pub reusable: u64,
    pub reusable_peak: u64,
    pub purgeable_volatile_pmap: u64,
    pub purgeable_volatile_resident: u64,
    pub purgeable_volatile_virtual: u64,
    pub compressed: u64,
    pub compressed_peak: u64,
    pub compressed_lifetime: u64,
}

/// `TASK_VM_INFO` from `<mach/task_info.h>`.
pub const TASK_VM_INFO: libc::task_flavor_t = 22;

/// `TASK_VM_INFO_REV0_COUNT` from `<mach/task_info.h>`: the size of
/// [`TaskVmInfo`] in integers.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the struct has 36 integers, and the count 36 fits in a mach_msg_type_number_t"
)]
pub const TASK_VM_INFO_REV0_COUNT: libc::mach_msg_type_number_t =
    (size_of::<TaskVmInfo>() / size_of::<libc::integer_t>()) as _;

/// `struct mach_timebase_info` from `<mach/mach_time.h>`. The `libc` crate's
/// declaration is deprecated in favour of the `mach2` crate.
#[repr(C)]
pub struct MachTimebaseInfo {
    pub numer: u32,
    pub denom: u32,
}

/// `LC_GLOBAL_LOCALE` from `<xlocale.h>`, which the `libc` crate does not
/// declare for Darwin.
pub const LC_GLOBAL_LOCALE: libc::locale_t = std::ptr::without_provenance_mut(usize::MAX);

// <IOKit/IOKitLib.h>. Registry entries and iterators are both io_object_t,
// a mach_port_t in user space.
#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    pub fn IORegistryEntryFromPath(
        port: libc::mach_port_t,
        path: *const c_char,
    ) -> libc::mach_port_t;
    pub fn IORegistryEntryGetChildIterator(
        entry: libc::mach_port_t,
        plane: *const c_char,
        iterator: *mut libc::mach_port_t,
    ) -> libc::kern_return_t;
    pub fn IOIteratorNext(iterator: libc::mach_port_t) -> libc::mach_port_t;
    pub fn IOIteratorIsValid(iterator: libc::mach_port_t) -> libc::boolean_t;
    pub fn IOObjectRelease(object: libc::mach_port_t) -> libc::kern_return_t;
    pub fn IORegistryEntryCreateCFProperty(
        entry: libc::mach_port_t,
        key: *const libc::c_void,
        allocator: *const libc::c_void,
        options: u32,
    ) -> *const libc::c_void;
}

// <CoreFoundation/CFString.h> and <CoreFoundation/CFNumber.h>.
pub const K_CF_STRING_ENCODING_ASCII: u32 = 0x0600;
pub const K_CF_NUMBER_SINT64_TYPE: libc::c_long = 4;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    pub fn CFStringCreateWithCString(
        allocator: *const libc::c_void,
        string: *const c_char,
        encoding: u32,
    ) -> *const libc::c_void;
    pub fn CFRelease(object: *const libc::c_void);
    pub fn CFGetTypeID(object: *const libc::c_void) -> libc::c_ulong;
    pub fn CFNumberGetTypeID() -> libc::c_ulong;
    pub fn CFNumberGetValue(
        number: *const libc::c_void,
        kind: libc::c_long,
        value: *mut libc::c_void,
    ) -> u8;
    pub fn CFDataGetTypeID() -> libc::c_ulong;
    pub fn CFDataGetLength(data: *const libc::c_void) -> libc::c_long;
    pub fn CFDataGetBytePtr(data: *const libc::c_void) -> *const u8;
}

// The functions of `<iconv.h>`, in `libiconv`. The `libc` crate declares these
// functions too, but deprecates those declarations.
#[link(name = "iconv")]
unsafe extern "C" {
    pub fn iconv_open(to: *const libc::c_char, from: *const libc::c_char) -> *mut libc::c_void;
    pub fn iconv(
        descriptor: *mut libc::c_void,
        input: *mut *mut libc::c_char,
        input_left: *mut libc::size_t,
        output: *mut *mut libc::c_char,
        output_left: *mut libc::size_t,
    ) -> libc::size_t;
    pub fn iconv_close(descriptor: *mut libc::c_void) -> libc::c_int;
}

unsafe extern "C" {
    /// `mach_continuous_time` from `<mach/mach_time.h>`, which the `libc` crate
    /// does not declare.
    pub fn mach_continuous_time() -> u64;

    /// `mach_timebase_info` from `<mach/mach_time.h>`.
    pub fn mach_timebase_info(info: *mut MachTimebaseInfo) -> libc::c_int;

    /// The port of the calling task, which the `mach_task_self()` macro in
    /// `<mach/mach_init.h>` reads. The `libc` crate deprecates its declaration
    /// in favour of the `mach2` crate.
    pub static mach_task_self_: libc::mach_port_t;

    /// `mach_host_self` from `<mach/mach_init.h>`. The `libc` crate
    /// deprecates its declaration in favour of the `mach2` crate.
    pub fn mach_host_self() -> libc::mach_port_t;

    /// `processor_set_default` from `<mach/mach_host.h>`.
    pub fn processor_set_default(
        host: libc::mach_port_t,
        default_set: *mut libc::mach_port_t,
    ) -> libc::kern_return_t;

    /// `processor_set_statistics` from `<mach/processor_set.h>`.
    pub fn processor_set_statistics(
        set: libc::mach_port_t,
        flavor: libc::c_int,
        info: *mut libc::integer_t,
        count: *mut libc::mach_msg_type_number_t,
    ) -> libc::kern_return_t;

    /// `task_name_for_pid` from `<mach/mach_traps.h>`.
    pub fn task_name_for_pid(
        target: libc::mach_port_t,
        pid: libc::pid_t,
        name: *mut libc::mach_port_t,
    ) -> libc::kern_return_t;

    /// `mach_port_deallocate` from `<mach/mach_port.h>`.
    pub fn mach_port_deallocate(
        task: libc::mach_port_t,
        name: libc::mach_port_t,
    ) -> libc::kern_return_t;

    /// `tzset` from `<time.h>`, which the `libc` crate does not declare for
    /// Darwin.
    pub fn tzset();

    /// `devname_r` from `<stdlib.h>`, which the `libc` crate does not declare.
    pub fn devname_r(
        dev: libc::dev_t,
        kind: libc::mode_t,
        buffer: *mut libc::c_char,
        length: libc::c_int,
    ) -> *mut libc::c_char;

    /// `launch_activate_socket` from `<launch.h>`, which the `libc` crate does
    /// not declare. On success, the caller owns the descriptors and frees the
    /// array with `free`.
    pub fn launch_activate_socket(
        name: *const libc::c_char,
        fds: *mut *mut libc::c_int,
        count: *mut libc::size_t,
    ) -> libc::c_int;
}

/// `struct proc_regioninfo` from `<sys/proc_info.h>`.
#[repr(C)]
#[expect(
    clippy::struct_field_names,
    reason = "the fields keep their names from the SDK header"
)]
pub struct ProcRegionInfo {
    pub pri_protection: u32,
    pub pri_max_protection: u32,
    pub pri_inheritance: u32,
    pub pri_flags: u32,
    pub pri_offset: u64,
    pub pri_behavior: u32,
    pub pri_user_wired_count: u32,
    pub pri_user_tag: u32,
    pub pri_pages_resident: u32,
    pub pri_pages_shared_now_private: u32,
    pub pri_pages_swapped_out: u32,
    pub pri_pages_dirtied: u32,
    pub pri_ref_count: u32,
    pub pri_shadow_depth: u32,
    pub pri_share_mode: u32,
    pub pri_private_pages_resident: u32,
    pub pri_shared_pages_resident: u32,
    pub pri_obj_id: u32,
    pub pri_depth: u32,
    pub pri_address: u64,
    pub pri_size: u64,
}

pub const PROC_PIDREGIONINFO: libc::c_int = 7;

/// `PROCESSOR_SET_LOAD_INFO_COUNT` from `<mach/processor_info.h>`: the size of
/// `processor_set_load_info` in integers.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the struct has 4 integers, and the count 4 fits in a mach_msg_type_number_t"
)]
pub const PROCESSOR_SET_LOAD_INFO_COUNT: libc::mach_msg_type_number_t =
    (size_of::<libc::processor_set_load_info>() / size_of::<libc::integer_t>()) as _;

pub const PROC_REGION_SUBMAP: u32 = 1;
pub const PROC_REGION_SHARED: u32 = 2;

pub const SM_COW: u32 = 1;
pub const SM_PRIVATE: u32 = 2;
pub const SM_EMPTY: u32 = 3;
pub const SM_SHARED: u32 = 4;
pub const SM_TRUESHARED: u32 = 5;
pub const SM_PRIVATE_ALIASED: u32 = 6;
pub const SM_SHARED_ALIASED: u32 = 7;
pub const SM_LARGE_PAGE: u32 = 8;

pub const VM_PROT_READ: u32 = 0x1;
pub const VM_PROT_WRITE: u32 = 0x2;
pub const VM_PROT_EXECUTE: u32 = 0x4;

pub const RUSAGE_INFO_V6: libc::c_int = 6;

pub const PROC_PIDTHREADID64INFO: libc::c_int = 15;

/// Lists a process's 64-bit thread IDs. XNU declares it only in the private
/// `bsd/sys/proc_info_private.h`. `PROC_PIDTHREADID64INFO` needs the IDs, and
/// the only other source is a task port, which the tools do not have.
pub const PROC_PIDLISTTHREADIDS: libc::c_int = 28;

pub const POLICY_TIMESHARE: libc::c_int = 1;
pub const POLICY_RR: libc::c_int = 2;
pub const POLICY_FIFO: libc::c_int = 4;

pub const MAXCOMLEN: usize = 16;
pub const NGROUPS: usize = 16;

/// The terminal device of a process that has no controlling terminal.
pub const NODEV: dev_t = -1;

pub const SIDL: c_char = 1;
pub const SRUN: c_char = 2;
pub const SSLEEP: c_char = 3;
pub const SSTOP: c_char = 4;
pub const SZOMB: c_char = 5;

pub const P_LP64: c_int = 0x4;
pub const P_SUGID: c_int = 0x100;
pub const P_SYSTEM: c_int = 0x200;
pub const P_TRACED: c_int = 0x800;
pub const P_WEXIT: c_int = 0x2000;
pub const P_EXEC: c_int = 0x4000;
pub const P_TRANSLATED: c_int = 0x20000;

pub const AFORK: c_ushort = 0x1;
pub const ASU: c_ushort = 0x2;

pub const EPROC_SLEADER: i32 = 0x2;

#[cfg(test)]
mod tests {
    use std::mem::{offset_of, size_of};

    use pretty_assertions::assert_eq;

    use super::{
        Eproc, ExternProc, KinfoProc, Pcred, ProcRegionInfo, RusageInfoV6, TASK_VM_INFO_REV0_COUNT,
        TaskVmInfo, Ucred,
    };

    // The expected values come from a C program built against the macOS 27 SDK
    // that prints `sizeof` and `offsetof` for each struct.

    #[test]
    fn kinfo_proc_matches_the_sdk() {
        assert_eq!(
            [
                size_of::<KinfoProc>(),
                offset_of!(KinfoProc, kp_eproc),
                size_of::<ExternProc>(),
                size_of::<Eproc>(),
                size_of::<Pcred>(),
                size_of::<Ucred>(),
            ],
            [648, 296, 296, 352, 104, 76]
        );
    }

    #[test]
    fn extern_proc_fields_match_the_sdk() {
        assert_eq!(
            [
                offset_of!(ExternProc, p_starttime),
                offset_of!(ExternProc, p_flag),
                offset_of!(ExternProc, p_stat),
                offset_of!(ExternProc, p_pid),
                offset_of!(ExternProc, p_sigignore),
                offset_of!(ExternProc, p_sigcatch),
                offset_of!(ExternProc, p_priority),
                offset_of!(ExternProc, p_nice),
                offset_of!(ExternProc, p_comm),
                offset_of!(ExternProc, p_xstat),
            ],
            [0, 32, 36, 40, 232, 236, 240, 242, 243, 280]
        );
    }

    #[test]
    fn eproc_fields_match_the_sdk() {
        assert_eq!(
            [
                offset_of!(Eproc, e_pcred),
                offset_of!(Eproc, e_ucred),
                offset_of!(Eproc, e_ppid),
                offset_of!(Eproc, e_pgid),
                offset_of!(Eproc, e_tdev),
                offset_of!(Eproc, e_tpgid),
                offset_of!(Eproc, e_flag),
                offset_of!(Pcred, p_ruid),
                offset_of!(Pcred, p_svuid),
                offset_of!(Pcred, p_rgid),
                offset_of!(Pcred, p_svgid),
                offset_of!(Ucred, cr_uid),
                offset_of!(Ucred, cr_ngroups),
                offset_of!(Ucred, cr_groups),
            ],
            [16, 120, 264, 268, 276, 280, 316, 80, 84, 88, 92, 4, 8, 12]
        );
    }

    #[test]
    fn proc_regioninfo_matches_the_sdk() {
        assert_eq!(
            [
                size_of::<ProcRegionInfo>(),
                offset_of!(ProcRegionInfo, pri_user_tag),
                offset_of!(ProcRegionInfo, pri_pages_resident),
                offset_of!(ProcRegionInfo, pri_pages_swapped_out),
                offset_of!(ProcRegionInfo, pri_share_mode),
                offset_of!(ProcRegionInfo, pri_private_pages_resident),
                offset_of!(ProcRegionInfo, pri_address),
                offset_of!(ProcRegionInfo, pri_size),
            ],
            [96, 32, 36, 44, 60, 64, 80, 88]
        );
    }

    #[test]
    fn task_vm_info_matches_the_sdk() {
        assert_eq!(
            [
                size_of::<TaskVmInfo>(),
                offset_of!(TaskVmInfo, internal),
                offset_of!(TaskVmInfo, external),
                offset_of!(TaskVmInfo, compressed),
                usize::try_from(TASK_VM_INFO_REV0_COUNT).unwrap_or(0),
            ],
            [144, 48, 64, 120, 36]
        );
    }

    #[test]
    fn rusage_info_v6_matches_the_sdk() {
        assert_eq!(
            [
                size_of::<RusageInfoV6>(),
                offset_of!(RusageInfoV6, ri_phys_footprint),
                offset_of!(RusageInfoV6, ri_lifetime_max_phys_footprint),
                offset_of!(RusageInfoV6, ri_instructions),
                offset_of!(RusageInfoV6, ri_cycles),
                offset_of!(RusageInfoV6, ri_billed_energy),
                offset_of!(RusageInfoV6, ri_flags),
                offset_of!(RusageInfoV6, ri_reserved),
            ],
            [464, 72, 240, 248, 256, 264, 296, 368]
        );
    }
}
