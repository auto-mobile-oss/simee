//! The system calls that confine a process on Linux (#5573): Landlock for files, seccomp for calls, in the child
//! between `fork` and `exec`. What they are given is `sandbox_plan`'s, and every number and rule is decided there;
//! this file only asks the kernel. Neither rustix nor std wraps Landlock, seccomp or `close_range`, so this is the one
//! place of the crate with `unsafe`: `syscall` (one raw call) and `own` (a descriptor the kernel just made).
//!
//! The child runs after `fork` in a process that has other threads, so what runs there allocates nothing and takes
//! no lock: it makes system calls over memory that was made before the `fork`.

#![allow(unsafe_code)]

use std::ffi::CStr;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::Command;

use rustix::fs::{Mode, OFlags};

use crate::sandbox_plan::Plan;

const SYS_CLOSE_RANGE: usize = 436;
const SYS_LANDLOCK_CREATE_RULESET: usize = 444;
const SYS_LANDLOCK_ADD_RULE: usize = 445;
const SYS_LANDLOCK_RESTRICT_SELF: usize = 446;
const SYS_SECCOMP: usize = 317;
const SECCOMP_SET_MODE_FILTER: usize = 1;
const CLOSE_RANGE_CLOEXEC: usize = 4;
const LANDLOCK_CREATE_RULESET_VERSION: usize = 1;
const LANDLOCK_RULE_PATH_BENEATH: usize = 1;

/// One system call, with the result or the error it set.
fn syscall(number: usize, args: [usize; 5]) -> io::Result<usize> {
    // SAFETY: `libc::syscall` takes any number and arguments; what the call does with a pointer among them is the
    // caller's to get right, and every caller passes pointers into live values of the layout the call documents.
    let r = unsafe { libc::syscall(number as libc::c_long, args[0], args[1], args[2], args[3], args[4]) };
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r as usize) }
}

/// A descriptor `syscall` returned, which nothing else owns.
fn own(fd: usize) -> OwnedFd {
    // SAFETY: the kernel just made this descriptor for this call, and it is not used anywhere else.
    unsafe { OwnedFd::from_raw_fd(fd as i32) }
}

/// The ABI of the kernel's Landlock, or why it has none: `ENOSYS` for a kernel built without it (or with it
/// out of `lsm=`), `EOPNOTSUPP` for one that was started with it off.
pub fn abi() -> io::Result<u32> {
    syscall(SYS_LANDLOCK_CREATE_RULESET, [0, 0, LANDLOCK_CREATE_RULESET_VERSION, 0, 0]).map(|v| v as u32)
}

#[repr(C)]
struct RulesetAttr {
    handled_access_fs: u64,
    handled_access_net: u64,
    scoped: u64,
}

#[repr(C, packed)]
struct PathBeneath {
    allowed_access: u64,
    parent_fd: i32,
}

/// Confines the calling process by `plan`, for good: Landlock's rules, then the system call filter. For the child of a
/// `fork`, with one thread.
pub fn apply(plan: &mut Plan) -> io::Result<()> {
    step("sandbox: no_new_privs failed\n", rustix::thread::set_no_new_privs(true).map_err(io::Error::from))?;
    // The descriptors that were inherited stay open until the exec closes them, so that std's own, which
    // reports a failed exec, keeps working; none of them survives into the program.
    step("sandbox: close_range failed\n", syscall(SYS_CLOSE_RANGE, [3, u32::MAX as usize, CLOSE_RANGE_CLOEXEC, 0, 0]))?;
    let pid = rustix::process::getpid().as_raw_nonzero().get() as u32;
    landlock(plan, pid)?;
    plan.filter.set_pid(pid);
    let program = libc::sock_fprog {
        len: u16::try_from(plan.filter.program.len()).map_err(|_| io::Error::from_raw_os_error(libc::E2BIG))?,
        filter: plan.filter.program.as_ptr() as *mut libc::sock_filter,
    };
    let filtered = syscall(SYS_SECCOMP, [SECCOMP_SET_MODE_FILTER, 0, std::ptr::from_ref(&program) as usize, 0, 0]);
    step("sandbox: seccomp failed\n", filtered).map(drop)
}

/// Landlock's rules for `plan`, and the calling process held to them.
fn landlock(plan: &Plan, pid: u32) -> io::Result<()> {
    let attr = RulesetAttr { handled_access_fs: plan.handled_fs, handled_access_net: plan.handled_net, scoped: plan.scoped };
    // The size the kernel's ABI knows: a larger one is refused unless what it adds is zero, and an older kernel
    // needs it to be what it has.
    let size = match plan.abi {
        0..=3 => 8,
        4..=5 => 16,
        _ => 24,
    };
    let made = step(
        "sandbox: landlock_create_ruleset failed\n",
        syscall(SYS_LANDLOCK_CREATE_RULESET, [std::ptr::from_ref(&attr) as usize, size, 0, 0, 0]),
    )?;
    let ruleset = own(made);
    let add = |path: &CStr, access: u64| -> io::Result<()> {
        if access == 0 {
            return Ok(());
        }
        let parent = step(
            "sandbox: a path of the rules can't be opened\n",
            rustix::fs::open(path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty()).map_err(io::Error::from),
        )?;
        let rule = PathBeneath { allowed_access: access, parent_fd: parent.as_raw_fd() };
        let args = [ruleset.as_raw_fd() as usize, LANDLOCK_RULE_PATH_BENEATH, std::ptr::from_ref(&rule) as usize, 0, 0];
        step("sandbox: landlock_add_rule failed\n", syscall(SYS_LANDLOCK_ADD_RULE, args)).map(drop)
    };
    for rule in &plan.rules {
        add(&rule.path, rule.access)?;
    }
    let mut buf = [0u8; 32];
    let len = Plan::proc_path(pid, &mut buf);
    let own_proc = CStr::from_bytes_with_nul(&buf[..=len]).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
    add(own_proc, plan.proc_access)?;
    step("sandbox: landlock_restrict_self failed\n", syscall(SYS_LANDLOCK_RESTRICT_SELF, [ruleset.as_raw_fd() as usize, 0, 0, 0, 0]))
        .map(drop)
}

/// `result`, and when it is an error a line on standard error that says which step: the spawn's error is a number.
fn step<T>(name: &str, result: io::Result<T>) -> io::Result<T> {
    if result.is_err() {
        let _ = syscall(1, [2, name.as_ptr() as usize, name.len(), 0, 0]);
    }
    result
}

/// `command` confined by `plan` just before it is executed. A `plan` that can't be applied makes the spawn fail with
/// the error of the step that did not work.
pub fn confine(command: &mut Command, mut plan: Plan) {
    // SAFETY: after `fork` the closure makes system calls over memory made before it, allocates nothing and takes no lock
    // (`apply`), and returns an error rather than panic.
    unsafe {
        command.pre_exec(move || apply(&mut plan));
    }
}

/// What the probe tries from inside the confinement, and which of it must fail.
pub struct Probe {
    /// A file outside every rule that the process could read and write if it were not confined.
    pub file: std::ffi::CString,
    /// A name in a directory outside every rule, to create.
    pub new: std::ffi::CString,
    /// The parent's PID: a process of the same user that is not this one.
    pub other: u32,
    /// A program that exists, which must not start.
    pub program: std::ffi::CString,
}

const AF_INET: usize = 2;
const AF_INET6: usize = 10;
const AF_UNIX: usize = 1;
const AF_NETLINK: usize = 16;
const AF_PACKET: usize = 17;
const SOCK_STREAM: usize = 1;
const SOCK_RAW: usize = 3;
/// Attaches without stopping the process, as `PTRACE_ATTACH` would.
const PTRACE_SEIZE: usize = 0x4206;

/// Confines `command`'s child by `plan` and has it try what the sandbox must stop, then end with the code 0 and a
/// line for each that worked (`allowed: NAME`) and a last `probe: complete`. A program that started is the one
/// thing that ends it with no last line. Nothing is executed unless confining failed to stop it.
pub fn probe(command: &mut Command, mut plan: Plan, probe: Probe) {
    // SAFETY: as `confine`: system calls over memory made before the `fork`, no allocation, no lock.
    unsafe {
        command.pre_exec(move || {
            apply(&mut plan)?;
            let say = |text: &[u8]| {
                let _ = syscall(1, [2, text.as_ptr() as usize, text.len(), 0, 0]);
            };
            let flags = (OFlags::WRONLY | OFlags::CREATE).bits() as usize;
            let tries: [(&[u8], io::Result<usize>); 6] = [
                (b"allowed: reading a file outside\n", syscall(2, [probe.file.as_ptr() as usize, OFlags::RDONLY.bits() as usize, 0, 0, 0])),
                (b"allowed: creating a file outside\n", syscall(2, [probe.new.as_ptr() as usize, flags, 0o600, 0, 0])),
                (b"allowed: truncating a file outside\n", syscall(76, [probe.file.as_ptr() as usize, 0, 0, 0, 0])),
                (b"allowed: attaching to another process\n", syscall(101, [PTRACE_SEIZE, probe.other as usize, 0, 0, 0])),
                (b"allowed: signaling another process\n", syscall(62, [probe.other as usize, 0, 0, 0, 0])),
                (b"allowed: io_uring\n", syscall(425, [1, std::ptr::from_ref(&[0u64; 15]) as usize, 0, 0, 0])),
            ];
            for (what, result) in tries {
                if result.is_ok() {
                    say(what);
                }
            }
            for (what, domain, kind) in [
                (&b"allowed: an IPv4 socket\n"[..], AF_INET, SOCK_STREAM),
                (b"allowed: an IPv6 socket\n", AF_INET6, SOCK_STREAM),
                (b"allowed: a Unix socket\n", AF_UNIX, SOCK_STREAM),
                (b"allowed: a netlink socket\n", AF_NETLINK, SOCK_RAW),
                (b"allowed: a packet socket\n", AF_PACKET, SOCK_RAW),
            ] {
                if syscall(41, [domain, kind, 0, 0, 0]).is_ok() {
                    say(what);
                }
            }
            say(b"probe: ready to start a program\n");
            let argv = [probe.program.as_ptr(), std::ptr::null()];
            let envp: [*const libc::c_char; 1] = [std::ptr::null()];
            if syscall(59, [probe.program.as_ptr() as usize, argv.as_ptr() as usize, envp.as_ptr() as usize, 0, 0]).is_ok() {
                say(b"allowed: starting a program\n");
            }
            say(b"probe: complete\n");
            // `exit_group`: the child of a `fork` leaves with no destructors and no atexit.
            let _ = syscall(231, [0, 0, 0, 0, 0]);
            Err(io::Error::from_raw_os_error(libc::EINVAL))
        });
    }
}
