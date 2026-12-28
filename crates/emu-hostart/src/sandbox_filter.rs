//! The system calls a confined app's process may not make (#5573), as the classic BPF program seccomp runs on every
//! call. Landlock stops files, and on an old kernel nothing else: this stops the network, other processes, namespaces
//! and mounts, and what reaches a file or a process behind Landlock's back (a file handle, io_uring). x86-64 only: a
//! call under another architecture's numbers, or x32's, is killed. A list of what is denied, not of what is allowed:
//! ART and glibc add calls with each release, and a missing one would end the app.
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

/// What is put where the process's own PID goes; [`Filter::pid_slots`] says where, since the PID isn't known until
/// the process exists.
const PID: u32 = 0xFFFF_FFFF;

const AF_UNIX: u32 = 1;
const TIOCSTI: u32 = 0x5412;
/// `clone`'s flags that make a namespace: mount, cgroup, UTS, IPC, user, PID and network.
const CLONE_NEW: u32 = 0x0002_0000 | 0x0200_0000 | 0x0400_0000 | 0x0800_0000 | 0x1000_0000 | 0x2000_0000 | 0x4000_0000;

/// x86-64 system call numbers, by what is denied for what.
mod nr {
    pub const IOCTL: u32 = 16;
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
    nr::OPEN_TREE,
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
    // the run's folder. The same by descriptor stay, and a descriptor of a file outside needs a right that isn't given.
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
];

/// Calls whose first argument is a process, allowed for the process itself only.
const SELF_ONLY: &[u32] = &[nr::KILL, nr::TGKILL, nr::RT_SIGQUEUEINFO, nr::RT_TGSIGQUEUEINFO];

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
        // A pair of connected sockets of the process's own reaches nobody.
        rule(
            &mut p,
            nr::SOCKETPAIR,
            vec![stmt(LD_W_ABS, arg(0)), jump(JEQ_K, AF_UNIX, 1, 0), stmt(RET_K, errno(EPERM)), stmt(RET_K, ALLOW)],
        );
        // Typing into a terminal the process was given.
        rule(&mut p, nr::IOCTL, vec![stmt(LD_W_ABS, arg(1)), jump(JEQ_K, TIOCSTI, 0, 1), stmt(RET_K, errno(EPERM)), stmt(RET_K, ALLOW)]);
        // With no name it is `futimens`, on a descriptor. Its pointer is 64 bits.
        rule(
            &mut p,
            nr::UTIMENSAT,
            vec![
                stmt(LD_W_ABS, arg(1)),
                jump(JEQ_K, 0, 0, 2),
                stmt(LD_W_ABS, arg(1) + 4),
                jump(JEQ_K, 0, 1, 0),
                stmt(RET_K, errno(EPERM)),
                stmt(RET_K, ALLOW),
            ],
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
        // read, write, openat, mmap, futex, exit_group, execve (Landlock decides that), fchmod.
        for n in [0, 1, 257, 9, 202, 231, 59, 91] {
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
        assert_eq!(call(&f, nr::SOCKETPAIR, [AF_UNIX, 0]), ALLOW);
        assert_eq!(call(&f, nr::SOCKETPAIR, [2, 0]), errno(EPERM));
        assert_eq!(call(&f, nr::IOCTL, [0, TIOCSTI]), errno(EPERM));
        assert_eq!(call(&f, nr::IOCTL, [0, 0x5401]), ALLOW);
    }

    #[test]
    fn times_are_set_on_a_descriptor_and_not_on_a_name() {
        let f = of(1);
        assert_eq!(call(&f, nr::UTIMENSAT, [5, 0]), ALLOW, "futimens");
        for name in [0x1000, 1, 0x8000_0000] {
            assert_eq!(call(&f, nr::UTIMENSAT, [5, name]), errno(EPERM), "{name:#x}");
        }
        assert_eq!(run(&f, AUDIT_ARCH_X86_64, nr::UTIMENSAT, [5, 1 << 32]), errno(EPERM), "a name whose low half is zero");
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
        assert_eq!(f.pid_slots.len(), SELF_ONLY.len());
        assert!(f.pid_slots.iter().all(|&i| f.program[i].k == PID && f.program[i].code == JEQ_K));
    }
}
