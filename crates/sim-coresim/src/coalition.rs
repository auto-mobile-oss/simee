//! What a group of processes used, from the kernel's coalitions: launchd starts each daemon and app
//! in one of its own, and what they start joins it. `proc_pid_rusage` refuses another user's process,
//! but any user may ask which coalition a process is in and what that coalition used, so this is how
//! simee reads a root daemon's CPU time without root (#3987). It is a total: every member's, and that
//! of members that have exited.
//!
//! Both calls are private (`proc_pidinfo`'s flavor 20, `coalition_info_resource_usage`): the second
//! is looked up by name, and either one failing is `None`.

use std::ffi::{c_int, c_void};
use std::sync::OnceLock;

/// `struct proc_pidcoalitioninfo` (`bsd/sys/proc_info_private.h`): the resource coalition's id, the
/// jetsam one's, then reserved words.
type PidCoalitions = [u64; 5];
const PROC_PIDCOALITIONINFO: c_int = 20;

/// `struct coalition_resource_usage`'s first fields (`osfmk/mach/coalition.h`): tasks started and
/// exited, time with a member, CPU time. The kernel copies as many bytes as the buffer holds.
type ResourceUsage = [u64; 4];
const CPU_TIME: usize = 3;

/// The resource coalition `pid` is in.
pub fn of(pid: i32) -> Option<u64> {
    let mut ids: PidCoalitions = [0; 5];
    let size = size_of::<PidCoalitions>() as c_int;
    // SAFETY: `ids` is writable and `size` bytes long, what this flavor fills.
    let n = unsafe { libc::proc_pidinfo(pid, PROC_PIDCOALITIONINFO, 0, ids.as_mut_ptr().cast(), size) };
    (n == size && ids[0] != 0).then_some(ids[0])
}

/// The CPU time coalition `id` has used, nanoseconds.
pub fn cpu_ns(id: u64) -> Option<u64> {
    type Call = unsafe extern "C" fn(u64, *mut c_void, usize) -> c_int;
    static CALL: OnceLock<Option<Call>> = OnceLock::new();
    let call = (*CALL.get_or_init(|| {
        let found = crate::rt::default_symbol(c"coalition_info_resource_usage").ok()?;
        // SAFETY: libsystem_kernel's function of this name takes the id, a buffer and its size.
        Some(unsafe { std::mem::transmute::<*mut c_void, Call>(found.as_ptr()) })
    }))?;
    let mut used: ResourceUsage = [0; 4];
    // SAFETY: `used` is writable and as long as the size says; the kernel copies no more than that.
    let rc = unsafe { call(id, used.as_mut_ptr().cast(), size_of::<ResourceUsage>()) };
    (rc == 0).then(|| crate::procs::to_ns(used[CPU_TIME]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn its_own_coalition_used_at_least_what_this_process_did() {
        let me = std::process::id() as i32;
        let id = of(me).expect("a coalition");
        let own = crate::procs::usage(me).expect("usage").cpu_ns;
        let all = cpu_ns(id).expect("its usage");
        assert!(all >= own, "the coalition used {all} ns, this process {own}");
        assert!(cpu_ns(id).expect("again") >= all, "it only grows");
    }

    #[test]
    fn a_root_daemon_is_read_without_root() {
        let id = of(1).expect("launchd is in a coalition");
        assert!(cpu_ns(id).is_some_and(|ns| ns > 0));
        assert_eq!(cpu_ns(u64::MAX), None, "no such coalition");
        assert_eq!(of(-1), None, "no such process");
    }
}
