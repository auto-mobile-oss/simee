//! The system calls a confined app's process may not make (#5573), as the classic BPF program seccomp runs on every
//! call. Landlock stops files, and on an old kernel nothing else: this stops the network, other processes, namespaces
//! and mounts, and what reaches a file or a process behind Landlock's back (a file handle, io_uring). x86-64 only: a
//! call under another architecture's numbers, or x32's, is killed. A list of what is denied, not of what is allowed,
//! with two exceptions: a number the kernel's table doesn't have answers `ENOSYS`, as on a kernel too old to know it,
//! and `ioctl` is allowed for the few commands a run needs and answers `ENOTTY` for the rest, which every caller of an
//! `ioctl` has to expect.
//!
//! No `unsafe` here and nothing the kernel is asked for: the program is data, and the tests below run it.

/// One BPF instruction, as `struct sock_filter` has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Insn {
    pub code: u16,
    pub jt: u8,
    pub jf: u8,
    pub k: u32,
}

const LD_W_ABS: u16 = 0x20;
const JEQ_K: u16 = 0x15;
const JGE_K: u16 = 0x35;
const JSET_K: u16 = 0x45;
const RET_K: u16 = 0x06;

const OFFSET_NR: u32 = 0;
const OFFSET_ARCH: u32 = 4;
/// `seccomp_data.args[i]`' low half (little endian).
const fn arg(i: u32) -> u32 {
    16 + 8 * i
}

pub const AUDIT_ARCH_X86_64: u32 = 0xC000_003E;
const X32_BIT: u32 = 0x4000_0000;
const ALLOW: u32 = 0x7FFF_0000;
const KILL_PROCESS: u32 = 0x8000_0000;
const fn errno(e: u32) -> u32 {
    0x0005_0000 | e
}
const EPERM: u32 = 1;
const ENOSYS: u32 = 38;
const ENOTTY: u32 = 25;

/// The highest call of the kernel's table (`sandbox_syscalls_x86_64.tbl`), and the numbers between its calls that it
/// doesn't give out. A number outside the table is a call this filter hasn't been read against: it answers `ENOSYS`.
const LAST_CALL: u32 = 472;
const UNASSIGNED: (u32, u32) = (337, 423);

/// What is put where the process's own PID goes; [`Filter::pid_slots`] says where, since the PID isn't known until
/// the process exists.
const PID: u32 = 0xFFFF_FFFF;

const AND_K: u16 = 0x54;
const AF_UNIX: u32 = 1;
const SOCK_STREAM: u32 = 1;
const SOCK_SEQPACKET: u32 = 5;
const SOCK_TYPE_MASK: u32 = 0xF;
/// `fcntl` commands that make the kernel signal a process the descriptor names (`F_SETOWN`, `F_SETOWN_EX`), hold up
/// whoever opens a file the app may only read (`F_SETLEASE`), watch a folder (`F_NOTIFY`, dnotify) and set a file's
/// write hint (`F_SET_RW_HINT`).
const F_SETOWN: u32 = 8;
const F_SETOWN_EX: u32 = 15;
const F_SETLEASE: u32 = 1024;
const F_NOTIFY: u32 = 1026;
const F_SET_RW_HINT: u32 = 1036;
const FCNTL_DENIED: &[u32] = &[F_SETOWN, F_SETOWN_EX, F_SETLEASE, F_NOTIFY, F_SET_RW_HINT];
/// The `ioctl` commands a run needs, each with its reason. Every other one answers `ENOTTY`: a command that changes a
/// file or a folder through a descriptor opened for reading (fs-verity, a file's version, flags and attributes, an
/// encryption policy, a subvolume) is no check of Landlock's, and a list of those would never be complete.
///
/// What a run of the Playground asks for, as `strace -f -e trace=ioctl` saw it (2026-12-29, Linux 7.0, glibc): `FIONREAD`
/// six times, `UFFDIO_API` once (userfaultfd, which the filter refuses, so ART compacts with everything stopped) and
/// `F2FS_IOC_GET_FEATURES` once, which a file system that isn't f2fs answers with `ENOTTY` and ART expects to. `host_test`
/// isn't confined. The other five are the starting list, which the run didn't ask for: its output is a pipe, so no
/// `isatty` and no terminal size. They are kept so that those calls and the descriptor flags answer as they would.
const IOCTL_ALLOWED: &[u32] = &[
    // `isatty`, `tcgetattr` and `tcgetwinsize` on the standard descriptors: how the C library decides to buffer.
    0x5401, // TCGETS
    0x5413, // TIOCGWINSZ
    // How much a pipe, a socket pair or a file has to read (`available()`), and the descriptor flags.
    0x541B, // FIONREAD
    0x5421, // FIONBIO
    0x5451, // FIOCLEX
    0x5450, // FIONCLEX
];
/// `clone`'s flags that make a namespace: mount, cgroup, UTS, IPC, user, PID and network.
const CLONE_NEW: u32 = 0x0002_0000 | 0x0200_0000 | 0x0400_0000 | 0x0800_0000 | 0x1000_0000 | 0x2000_0000 | 0x4000_0000;

/// x86-64 system call numbers, by what is denied for what.
mod nr {
    pub const IOCTL: u32 = 16;
    pub const MQ_OPEN: u32 = 240;
    pub const MQ_UNLINK: u32 = 241;
    pub const MQ_TIMEDSEND: u32 = 242;
    pub const MQ_TIMEDRECEIVE: u32 = 243;
    pub const MQ_NOTIFY: u32 = 244;
    pub const MQ_GETSETATTR: u32 = 245;
    pub const QUOTACTL_FD: u32 = 443;
    pub const OPEN_TREE_ATTR: u32 = 467;
    pub const FCHROOT: u32 = 472;
    pub const FCNTL: u32 = 72;
    pub const SHMGET: u32 = 29;
    pub const SHMAT: u32 = 30;
    pub const SHMCTL: u32 = 31;
    pub const SEMGET: u32 = 64;
    pub const SEMOP: u32 = 65;
    pub const SEMCTL: u32 = 66;
    pub const SHMDT: u32 = 67;
    pub const MSGGET: u32 = 68;
    pub const MSGSND: u32 = 69;
    pub const MSGRCV: u32 = 70;
    pub const MSGCTL: u32 = 71;
    pub const SEMTIMEDOP: u32 = 220;
    pub const INOTIFY_INIT: u32 = 253;
    pub const INOTIFY_ADD_WATCH: u32 = 254;
    pub const INOTIFY_RM_WATCH: u32 = 255;
    pub const INOTIFY_INIT1: u32 = 294;
    pub const FANOTIFY_INIT: u32 = 300;
    pub const FANOTIFY_MARK: u32 = 301;
    pub const PRLIMIT64: u32 = 302;
    pub const SETPGID: u32 = 109;
    pub const SETSID: u32 = 112;
    pub const FCHMOD: u32 = 91;
    pub const FCHOWN: u32 = 93;
    pub const FSETXATTR: u32 = 190;
    pub const FREMOVEXATTR: u32 = 199;
    pub const SETXATTRAT: u32 = 463;
    pub const REMOVEXATTRAT: u32 = 466;
    pub const FILE_SETATTR: u32 = 469;
    pub const SOCKET: u32 = 41;
    pub const CONNECT: u32 = 42;
    pub const ACCEPT: u32 = 43;
    pub const BIND: u32 = 49;
    pub const LISTEN: u32 = 50;
    pub const SOCKETPAIR: u32 = 53;
    pub const CLONE: u32 = 56;
    pub const KILL: u32 = 62;
    pub const PTRACE: u32 = 101;
    pub const SYSLOG: u32 = 103;
    pub const MODIFY_LDT: u32 = 154;
    pub const PIVOT_ROOT: u32 = 155;
    pub const SYSCTL: u32 = 156;
    pub const ACCT: u32 = 163;
    pub const MOUNT: u32 = 165;
    pub const UMOUNT2: u32 = 166;
    pub const SWAPON: u32 = 167;
    pub const SWAPOFF: u32 = 168;
    pub const REBOOT: u32 = 169;
    pub const CHROOT: u32 = 161;
    pub const IOPL: u32 = 172;
    pub const IOPERM: u32 = 173;
    pub const INIT_MODULE: u32 = 175;
    pub const DELETE_MODULE: u32 = 176;
    pub const QUOTACTL: u32 = 179;
    pub const TKILL: u32 = 200;
    pub const LOOKUP_DCOOKIE: u32 = 212;
    pub const TGKILL: u32 = 234;
    pub const MIGRATE_PAGES: u32 = 256;
    pub const MOVE_PAGES: u32 = 279;
    pub const KEXEC_LOAD: u32 = 246;
    pub const ADD_KEY: u32 = 248;
    pub const REQUEST_KEY: u32 = 249;
    pub const KEYCTL: u32 = 250;
    pub const UNSHARE: u32 = 272;
    pub const ACCEPT4: u32 = 288;
    pub const PERF_EVENT_OPEN: u32 = 298;
    pub const NAME_TO_HANDLE_AT: u32 = 303;
    pub const OPEN_BY_HANDLE_AT: u32 = 304;
    pub const SETNS: u32 = 308;
    pub const PROCESS_VM_READV: u32 = 310;
    pub const PROCESS_VM_WRITEV: u32 = 311;
    pub const KCMP: u32 = 312;
    pub const FINIT_MODULE: u32 = 313;
    pub const BPF: u32 = 321;
    pub const EXECVEAT: u32 = 322;
    pub const USERFAULTFD: u32 = 323;
    pub const KEXEC_FILE_LOAD: u32 = 320;
    pub const RT_SIGQUEUEINFO: u32 = 129;
    pub const RT_TGSIGQUEUEINFO: u32 = 297;
    pub const IO_URING_SETUP: u32 = 425;
    pub const IO_URING_ENTER: u32 = 426;
    pub const IO_URING_REGISTER: u32 = 427;
    pub const OPEN_TREE: u32 = 428;
    pub const MOVE_MOUNT: u32 = 429;
    pub const FSOPEN: u32 = 430;
    pub const FSCONFIG: u32 = 431;
    pub const FSMOUNT: u32 = 432;
    pub const FSPICK: u32 = 433;
    pub const PIDFD_OPEN: u32 = 434;
    pub const PIDFD_SEND_SIGNAL: u32 = 424;
    pub const CLONE3: u32 = 435;
    pub const MOUNT_SETATTR: u32 = 442;
    pub const PIDFD_GETFD: u32 = 438;
    pub const USELIB: u32 = 134;
    pub const SET_MEMPOLICY_HOME_NODE: u32 = 450;
    pub const MEMFD_CREATE: u32 = 319;
    pub const CHMOD: u32 = 90;
    pub const CHOWN: u32 = 92;
    pub const LCHOWN: u32 = 94;
    pub const UTIME: u32 = 132;
    pub const SETXATTR: u32 = 188;
    pub const LSETXATTR: u32 = 189;
    pub const REMOVEXATTR: u32 = 197;
    pub const LREMOVEXATTR: u32 = 198;
    pub const UTIMES: u32 = 235;
    pub const FCHOWNAT: u32 = 260;
    pub const FUTIMESAT: u32 = 261;
    pub const FCHMODAT: u32 = 268;
    pub const UTIMENSAT: u32 = 280;
    pub const FCHMODAT2: u32 = 452;
}

/// Calls that fail with `EPERM` whatever they are given.
const DENIED: &[u32] = &[
    // The network: a socket can't be made, and what is inherited can't be connected, bound or accepted on.
    nr::SOCKET,
    nr::CONNECT,
    nr::BIND,
    nr::LISTEN,
    nr::ACCEPT,
    nr::ACCEPT4,
    // Other processes: their memory, their file descriptors, a handle to them.
    nr::PTRACE,
    nr::PROCESS_VM_READV,
    nr::PROCESS_VM_WRITEV,
    nr::KCMP,
    nr::PIDFD_OPEN,
    nr::PIDFD_GETFD,
    nr::PIDFD_SEND_SIGNAL,
    nr::MOVE_PAGES,
    nr::MIGRATE_PAGES,
    nr::TKILL,
    // What reaches a file or a process behind the path checks.
    nr::IO_URING_SETUP,
    nr::IO_URING_ENTER,
    nr::IO_URING_REGISTER,
    nr::OPEN_BY_HANDLE_AT,
    nr::NAME_TO_HANDLE_AT,
    nr::EXECVEAT,
    nr::USERFAULTFD,
    nr::PERF_EVENT_OPEN,
    nr::BPF,
    // Namespaces, mounts and the machine.
    nr::UNSHARE,
    nr::SETNS,
    nr::MOUNT,
    nr::UMOUNT2,
    nr::PIVOT_ROOT,
    nr::CHROOT,
    nr::FCHROOT,
    nr::OPEN_TREE,
    nr::OPEN_TREE_ATTR,
    nr::MOVE_MOUNT,
    nr::FSOPEN,
    nr::FSCONFIG,
    nr::FSMOUNT,
    nr::FSPICK,
    nr::MOUNT_SETATTR,
    nr::REBOOT,
    nr::KEXEC_LOAD,
    nr::KEXEC_FILE_LOAD,
    nr::INIT_MODULE,
    nr::FINIT_MODULE,
    nr::DELETE_MODULE,
    nr::SWAPON,
    nr::SWAPOFF,
    nr::ACCT,
    nr::QUOTACTL,
    nr::QUOTACTL_FD,
    nr::SYSLOG,
    nr::IOPL,
    nr::IOPERM,
    nr::MODIFY_LDT,
    nr::SYSCTL,
    nr::USELIB,
    nr::LOOKUP_DCOOKIE,
    nr::SET_MEMPOLICY_HOME_NODE,
    // A memory file can be run, and Landlock sees no path in it.
    nr::MEMFD_CREATE,
    // A file's mode, owner, times and attributes by name: Landlock doesn't cover them, and a name can't be told to be in
    // the run's folder. By descriptor they're refused further down.
    nr::CHMOD,
    nr::FCHMODAT,
    nr::FCHMODAT2,
    nr::CHOWN,
    nr::LCHOWN,
    nr::FCHOWNAT,
    nr::UTIME,
    nr::UTIMES,
    nr::FUTIMESAT,
    nr::SETXATTR,
    nr::LSETXATTR,
    nr::REMOVEXATTR,
    nr::LREMOVEXATTR,
    nr::KEYCTL,
    nr::ADD_KEY,
    nr::REQUEST_KEY,
    // The same through a descriptor that was opened for reading: the runtime, the framework and the app's APK are read
    // by it, and a change by descriptor needs no right that Landlock takes away. `utimensat` with no name is `futimens`.
    nr::FCHMOD,
    nr::FCHOWN,
    nr::FSETXATTR,
    nr::FREMOVEXATTR,
    nr::UTIMENSAT,
    // Attributes by name, in the calls of Linux 6.13 and 6.17.
    nr::SETXATTRAT,
    nr::REMOVEXATTRAT,
    nr::FILE_SETATTR,
    // System V shared memory, semaphores and message queues belong to the machine, not to a path: another process of
    // the user's can be read and written through them.
    nr::SHMGET,
    nr::SHMAT,
    nr::SHMCTL,
    nr::SHMDT,
    nr::SEMGET,
    nr::SEMOP,
    nr::SEMCTL,
    nr::SEMTIMEDOP,
    nr::MSGGET,
    nr::MSGSND,
    nr::MSGRCV,
    nr::MSGCTL,
    // POSIX message queues are the machine's as well.
    nr::MQ_OPEN,
    nr::MQ_UNLINK,
    nr::MQ_TIMEDSEND,
    nr::MQ_TIMEDRECEIVE,
    nr::MQ_NOTIFY,
    nr::MQ_GETSETATTR,
    // Watching a folder: Landlock has no right for it, and it tells of names as they appear.
    nr::INOTIFY_INIT,
    nr::INOTIFY_INIT1,
    nr::INOTIFY_ADD_WATCH,
    nr::INOTIFY_RM_WATCH,
    nr::FANOTIFY_INIT,
    nr::FANOTIFY_MARK,
    // A new session or process group: the run is stopped by its group, and a child in another one would outlive it.
    nr::SETSID,
    nr::SETPGID,
];

/// Calls whose first argument is a process, allowed for the process itself only.
const SELF_ONLY: &[u32] = &[nr::KILL, nr::TGKILL, nr::RT_SIGQUEUEINFO, nr::RT_TGSIGQUEUEINFO];

/// Calls whose answer depends on their arguments: allowed for some, refused for others.
#[cfg(test)]
const CONDITIONAL: &[u32] =
    &[nr::IOCTL, nr::FCNTL, nr::CLONE, nr::SOCKETPAIR, nr::PRLIMIT64, nr::KILL, nr::TGKILL, nr::RT_SIGQUEUEINFO, nr::RT_TGSIGQUEUEINFO];

/// The program and what to patch in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filter {
    pub program: Vec<Insn>,
    /// The instructions whose `k` is the process's PID once it is known ([`Filter::set_pid`]).
    pub pid_slots: Vec<usize>,
}

fn stmt(code: u16, k: u32) -> Insn {
    Insn { code, jt: 0, jf: 0, k }
}

fn jump(code: u16, k: u32, jt: u8, jf: u8) -> Insn {
    Insn { code, jt, jf, k }
}

/// A rule's body that fails with `EPERM` when argument `i` is any of `values` and allows the call otherwise.
fn deny_if_in(i: u32, values: &[u32]) -> Vec<Insn> {
    let mut body = vec![stmt(LD_W_ABS, arg(i))];
    for (at, &v) in values.iter().enumerate() {
        // The values after this one and the allow stand between it and the `EPERM`.
        body.push(jump(JEQ_K, v, u8::try_from(values.len() - at).expect("a short list"), 0));
    }
    body.push(stmt(RET_K, ALLOW));
    body.push(stmt(RET_K, errno(EPERM)));
    body
}

/// A rule's body that allows the call when argument `i` is any of `values` and fails with `error` otherwise.
fn allow_only(i: u32, values: &[u32], error: u32) -> Vec<Insn> {
    let mut body = vec![stmt(LD_W_ABS, arg(i))];
    for (at, &v) in values.iter().enumerate() {
        // The values after this one and the failure stand between it and the allow.
        body.push(jump(JEQ_K, v, u8::try_from(values.len() - at).expect("a short list"), 0));
    }
    body.push(stmt(RET_K, errno(error)));
    body.push(stmt(RET_K, ALLOW));
    body
}

impl Filter {
    pub fn build() -> Filter {
        let mut p = vec![
            stmt(LD_W_ABS, OFFSET_ARCH),
            jump(JEQ_K, AUDIT_ARCH_X86_64, 1, 0),
            stmt(RET_K, KILL_PROCESS),
            stmt(LD_W_ABS, OFFSET_NR),
            // x32 numbers are x86-64's with a bit set, and a second set of every call.
            jump(JGE_K, X32_BIT, 0, 1),
            stmt(RET_K, KILL_PROCESS),
            // What the kernel's table doesn't have: above its last call, and in the gap it leaves.
            jump(JGE_K, LAST_CALL + 1, 0, 1),
            stmt(RET_K, errno(ENOSYS)),
            jump(JGE_K, UNASSIGNED.0, 0, 2),
            jump(JGE_K, UNASSIGNED.1 + 1, 1, 0),
            stmt(RET_K, errno(ENOSYS)),
        ];
        let mut pid_slots = Vec::new();
        let rule = |p: &mut Vec<Insn>, call: u32, body: Vec<Insn>| {
            // `body` ends in a return on every path, so what follows still has the call number in A.
            p.push(jump(JEQ_K, call, 0, u8::try_from(body.len()).expect("a short rule")));
            p.extend(body);
        };
        for &call in DENIED {
            rule(&mut p, call, vec![stmt(RET_K, errno(EPERM))]);
        }
        // `glibc` falls back to `clone` when it is told there is no `clone3`, whose flags a filter can't see.
        rule(&mut p, nr::CLONE3, vec![stmt(RET_K, errno(ENOSYS))]);
        rule(&mut p, nr::CLONE, vec![stmt(LD_W_ABS, arg(0)), jump(JSET_K, CLONE_NEW, 0, 1), stmt(RET_K, errno(EPERM)), stmt(RET_K, ALLOW)]);
        // A pair of connected stream sockets of the process's own reaches nobody; a datagram socket can send to any
        // other that it names, by path or by abstract name.
        rule(
            &mut p,
            nr::SOCKETPAIR,
            vec![
                stmt(LD_W_ABS, arg(0)),
                jump(JEQ_K, AF_UNIX, 1, 0),
                stmt(RET_K, errno(EPERM)),
                stmt(LD_W_ABS, arg(1)),
                stmt(AND_K, SOCK_TYPE_MASK),
                jump(JEQ_K, SOCK_STREAM, 2, 0),
                jump(JEQ_K, SOCK_SEQPACKET, 1, 0),
                stmt(RET_K, errno(EPERM)),
                stmt(RET_K, ALLOW),
            ],
        );
        rule(&mut p, nr::IOCTL, allow_only(1, IOCTL_ALLOWED, ENOTTY));
        rule(&mut p, nr::FCNTL, deny_if_in(1, FCNTL_DENIED));
        // Another process's limits: only the process itself, and the caller's own with 0.
        pid_slots.push(p.len() + 3);
        rule(
            &mut p,
            nr::PRLIMIT64,
            vec![stmt(LD_W_ABS, arg(0)), jump(JEQ_K, 0, 2, 0), jump(JEQ_K, PID, 1, 0), stmt(RET_K, errno(EPERM)), stmt(RET_K, ALLOW)],
        );
        for &call in SELF_ONLY {
            // The index the PID goes in is the second instruction of the body, after the rule's own.
            pid_slots.push(p.len() + 2);
            rule(&mut p, call, vec![stmt(LD_W_ABS, arg(0)), jump(JEQ_K, PID, 1, 0), stmt(RET_K, errno(EPERM)), stmt(RET_K, ALLOW)]);
        }
        p.push(stmt(RET_K, ALLOW));
        Filter { program: p, pid_slots }
    }

    /// Puts the process's PID where the rules for itself compare with it. Allocates nothing.
    pub fn set_pid(&mut self, pid: u32) {
        for &i in &self.pid_slots {
            self.program[i].k = pid;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the kernel does with a call: the filter run on its number and first two arguments, as `seccomp_data`.
    fn run(f: &Filter, arch: u32, nr: u32, args: [u64; 2]) -> u32 {
        let load = |off: u32| match off {
            OFFSET_NR => nr,
            OFFSET_ARCH => arch,
            16 => args[0] as u32,
            20 => (args[0] >> 32) as u32,
            24 => args[1] as u32,
            28 => (args[1] >> 32) as u32,
            _ => panic!("unexpected offset {off}"),
        };
        let (mut a, mut pc) = (0u32, 0usize);
        loop {
            let i = f.program[pc];
            pc += 1;
            let take = |c: bool| usize::from(if c { i.jt } else { i.jf });
            match i.code {
                LD_W_ABS => a = load(i.k),
                JEQ_K => pc += take(a == i.k),
                JGE_K => pc += take(a >= i.k),
                JSET_K => pc += take(a & i.k != 0),
                AND_K => a &= i.k,
                RET_K => return i.k,
                c => panic!("unexpected instruction {c:#x}"),
            }
        }
    }

    fn of(pid: u32) -> Filter {
        let mut f = Filter::build();
        f.set_pid(pid);
        f
    }

    fn call(f: &Filter, nr: u32, a: [u32; 2]) -> u32 {
        run(f, AUDIT_ARCH_X86_64, nr, a.map(u64::from))
    }

    #[test]
    fn what_is_denied_fails_and_what_isnt_is_allowed() {
        let f = of(100);
        for &n in DENIED {
            assert_eq!(call(&f, n, [0, 0]), errno(EPERM), "call {n}");
        }
        assert_eq!(call(&f, nr::CLONE3, [0, 0]), errno(ENOSYS));
        // read, write, openat, mmap, futex, exit_group, execve (Landlock decides that), fsync.
        for n in [0, 1, 257, 9, 202, 231, 59, 74] {
            assert_eq!(call(&f, n, [0, 0]), ALLOW, "call {n}");
        }
    }

    #[test]
    fn only_the_process_itself_is_signaled() {
        let f = of(100);
        for n in SELF_ONLY {
            assert_eq!(call(&f, *n, [100, 0]), ALLOW, "call {n} to itself");
            for other in [1, 99, 101, 0, u32::MAX, u32::MAX - 1] {
                assert_eq!(call(&f, *n, [other, 0]), errno(EPERM), "call {n} to {other}");
            }
        }
        // A different process is a different filter: the PID is a patch, not a constant.
        assert_eq!(call(&of(7), nr::KILL, [7, 0]), ALLOW);
        assert_eq!(call(&of(7), nr::KILL, [100, 0]), errno(EPERM));
    }

    #[test]
    fn a_namespace_a_socket_and_a_terminal_are_refused() {
        let f = of(1);
        assert_eq!(call(&f, nr::CLONE, [0x0000_0100 | 0x0001_0000, 0]), ALLOW, "a thread");
        for flag in [0x1000_0000, 0x4000_0000, 0x2000_0000, 0x0002_0000, 0x0200_0000, 0x0400_0000, 0x0800_0000] {
            assert_eq!(call(&f, nr::CLONE, [flag | 0x11, 0]), errno(EPERM), "flag {flag:#x}");
        }
        assert_eq!(call(&f, nr::SOCKETPAIR, [2, SOCK_STREAM]), errno(EPERM), "another domain");
        assert_eq!(call(&f, nr::FCNTL, [0, 1]), ALLOW, "F_GETFD");
    }

    #[test]
    fn only_a_pair_of_streams_is_a_socket_that_reaches_nobody() {
        let f = of(1);
        // Stream and sequenced packets, with the flags `socketpair` takes in the type's high bits (CLOEXEC, NONBLOCK).
        for ty in [SOCK_STREAM, SOCK_SEQPACKET, SOCK_STREAM | 0x8_0000, SOCK_SEQPACKET | 0x8_0800] {
            assert_eq!(call(&f, nr::SOCKETPAIR, [AF_UNIX, ty]), ALLOW, "type {ty:#x}");
        }
        // Datagrams, raw, and the rest: 2 is `SOCK_DGRAM`, 3 `SOCK_RAW`.
        for ty in [0, 2, 3, 4, 6, 10, 2 | 0x8_0000, 0xF] {
            assert_eq!(call(&f, nr::SOCKETPAIR, [AF_UNIX, ty]), errno(EPERM), "type {ty:#x}");
        }
    }

    #[test]
    fn a_descriptor_that_signals_a_process_or_changes_a_file_is_refused() {
        let f = of(1);
        for cmd in FCNTL_DENIED {
            assert_eq!(call(&f, nr::FCNTL, [0, *cmd]), errno(EPERM), "fcntl {cmd}");
        }
        // The neighbors: `F_GETFD`, `F_SETFD`, `F_GETFL`, `F_SETFL`, `F_GETOWN`, `F_SETSIG`, `F_GETLEASE`, `F_SETPIPE_SZ`,
        // `F_ADD_SEALS`, `F_GET_RW_HINT`.
        for cmd in [1, 2, 3, 4, 9, 10, 1025, 1031, 1033, 1035] {
            assert_eq!(call(&f, nr::FCNTL, [0, cmd]), ALLOW, "fcntl {cmd}");
        }
    }

    #[test]
    fn an_ioctl_is_answered_for_the_few_a_run_needs() {
        let f = of(1);
        for cmd in IOCTL_ALLOWED {
            assert_eq!(call(&f, nr::IOCTL, [0, *cmd]), ALLOW, "ioctl {cmd:#x}");
        }
        // Signals and typing (FIOSETOWN, SIOCSPGRP, TIOCSTI, TIOCLINUX), a file's flags, version and attributes (set and
        // read), fs-verity, an encryption policy, ext4's and btrfs's own, a clone, the terminal's modes, a block
        // device's read-only flag.
        for cmd in [
            0x8901,
            0x8902,
            0x5412,
            0x541C,
            0x4008_6602,
            0x8008_6601,
            0x401C_5820,
            0x801C_581F,
            0x4008_7602,
            0x4008_6604,
            0x4080_6685,
            0x800C_6613,
            0x5000_9401,
            0x4004_9409,
            0x5402,
            0x5403,
            0x540E,
            0x5414,
            0x125D,
            0x0000_0002,
            0,
        ] {
            assert_eq!(call(&f, nr::IOCTL, [0, cmd]), errno(ENOTTY), "ioctl {cmd:#x}");
        }
        // No other command in the low numbers (terminals, descriptors, sockets, blocks) is let through.
        for cmd in 0..0x9000 {
            let want = if IOCTL_ALLOWED.contains(&cmd) { ALLOW } else { errno(ENOTTY) };
            assert_eq!(call(&f, nr::IOCTL, [0, cmd]), want, "ioctl {cmd:#x}");
        }
        // The command is an `unsigned int`: the argument's upper half is not part of it.
        assert_eq!(run(&f, AUDIT_ARCH_X86_64, nr::IOCTL, [0, (7 << 32) | 0x541B]), ALLOW);
        assert_eq!(run(&f, AUDIT_ARCH_X86_64, nr::IOCTL, [0, (7 << 32) | 0x5412]), errno(ENOTTY));
    }

    #[test]
    fn a_number_the_table_lacks_is_not_implemented() {
        let f = of(1);
        let numbers: Vec<u32> = table().iter().map(|t| t.0).collect();
        assert_eq!(numbers.iter().max(), Some(&LAST_CALL), "LAST_CALL is the table's last number");
        let missing: Vec<u32> = (0..=LAST_CALL).filter(|n| !numbers.contains(n)).collect();
        assert_eq!(missing, (UNASSIGNED.0..=UNASSIGNED.1).collect::<Vec<_>>(), "the one gap of the table");
        // The last call of the table is the filter's own answer; the one after it, and every number up to x32's, isn't.
        assert_ne!(call(&f, LAST_CALL, [0, 0]), errno(ENOSYS));
        for n in [LAST_CALL + 1, LAST_CALL + 2, 500, 511, 512, 1000, 0x3FFF_FFFF, UNASSIGNED.0, UNASSIGNED.0 + 1, UNASSIGNED.1] {
            assert_eq!(call(&f, n, [0, 0]), errno(ENOSYS), "call {n}");
        }
        assert_ne!(call(&f, UNASSIGNED.0 - 1, [0, 0]), errno(ENOSYS));
        assert_ne!(call(&f, UNASSIGNED.1 + 1, [0, 0]), errno(ENOSYS));
        assert_eq!(call(&f, X32_BIT, [0, 0]), KILL_PROCESS, "x32's numbers are still not answered");
    }

    #[test]
    fn limits_are_set_on_the_process_itself_only() {
        let f = of(100);
        assert_eq!(call(&f, nr::PRLIMIT64, [0, 0]), ALLOW, "the caller, as getrlimit does");
        assert_eq!(call(&f, nr::PRLIMIT64, [100, 0]), ALLOW, "itself by number");
        for other in [1, 99, 101, u32::MAX] {
            assert_eq!(call(&f, nr::PRLIMIT64, [other, 0]), errno(EPERM), "{other}");
        }
    }

    #[test]
    fn another_architectures_numbers_and_x32_are_killed() {
        let f = of(1);
        assert_eq!(run(&f, 0x4000_0028, 0, [0, 0]), KILL_PROCESS, "arm");
        assert_eq!(run(&f, 0xC000_00B7, 0, [0, 0]), KILL_PROCESS, "aarch64");
        assert_eq!(call(&f, X32_BIT | nr::SOCKET, [0, 0]), KILL_PROCESS);
        assert_eq!(call(&f, X32_BIT, [0, 0]), KILL_PROCESS);
    }

    #[test]
    fn the_program_fits_what_the_kernel_takes() {
        let f = Filter::build();
        assert!(f.program.len() < 512, "{} instructions; the kernel takes 4096", f.program.len());
        assert_eq!(f.pid_slots.len(), SELF_ONLY.len() + 1);
        assert!(f.pid_slots.iter().all(|&i| f.program[i].k == PID && f.program[i].code == JEQ_K));
    }

    /// The kernel's x86-64 calls, `number name` per line, from the committed copy of its table.
    fn table() -> Vec<(u32, &'static str)> {
        include_str!("sandbox_syscalls_x86_64.tbl")
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
            .map(|l| {
                let (n, name) = l.split_once(' ').expect("a number and a name");
                (n.parse().expect("a number"), name)
            })
            .collect()
    }

    /// What the filter does with each call of the kernel's table, one line each for the ones it doesn't refuse: a new
    /// kernel's calls are allowed unless named, and a change here shows in review as a change to the list.
    fn listing(f: &Filter) -> String {
        let mut out = String::from(
            "# What the filter lets through of the kernel's x86-64 calls (sandbox_syscalls_x86_64.tbl): `allowed` for every\n\
             # argument, `conditional` for some. A call that isn't here is refused (`EPERM`, or `ENOSYS` for clone3).\n\
             # Regenerate: SIMEE_BLESS=1 cargo nextest run -p simee-emu-hostart sandbox_filter\n",
        );
        for (n, name) in table() {
            if CONDITIONAL.contains(&n) {
                out += &format!("conditional {name}\n");
            } else if call(f, n, [0, 0]) == ALLOW {
                out += &format!("allowed {name}\n");
            }
        }
        out
    }

    #[test]
    fn every_call_the_filter_lets_through_is_named() {
        let f = of(1);
        let now = listing(&f);
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/sandbox_allowed_x86_64.txt");
        if std::env::var_os("SIMEE_BLESS").is_some() {
            std::fs::write(&path, &now).expect("written");
        }
        let committed = include_str!("sandbox_allowed_x86_64.txt");
        assert!(
            committed == now,
            "the calls the filter lets through changed: review the difference with git diff, after SIMEE_BLESS=1 cargo nextest run -p simee-emu-hostart sandbox_filter"
        );
    }

    #[test]
    fn what_the_filter_names_is_a_call_of_the_table() {
        let numbers: Vec<u32> = table().iter().map(|t| t.0).collect();
        let named = DENIED.iter().chain(SELF_ONLY).chain(CONDITIONAL).chain(&[nr::CLONE3]);
        for n in named {
            assert!(numbers.contains(n), "call {n} isn't in the kernel's table");
        }
    }
}
