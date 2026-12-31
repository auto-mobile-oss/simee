//! The seccomp filter: which system calls of the container's processes wait for the supervisor.
//!
//! Every other call runs untouched, at the cost of a few dozen instructions of classic BPF.

/// One classic BPF instruction (`struct sock_filter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct Insn {
    pub code: u16,
    pub jt: u8,
    pub jf: u8,
    pub k: u32,
}

/// The system call numbers the filter names, for one architecture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Calls {
    /// `AUDIT_ARCH_*`: a 32-bit app's calls have other numbers and go to the kernel.
    pub arch: u32,
    pub mount: u32,
    pub ioctl: u32,
    pub bpf: u32,
    pub setpriority: u32,
    pub sched_setscheduler: u32,
    pub setrlimit: u32,
    pub prlimit64: u32,
    pub setsockopt: u32,
    pub timerfd_create: u32,
}

pub const X86_64: Calls = Calls {
    arch: 0xc000_003e,
    mount: 165,
    ioctl: 16,
    bpf: 321,
    setpriority: 141,
    sched_setscheduler: 144,
    setrlimit: 160,
    prlimit64: 302,
    setsockopt: 54,
    timerfd_create: 283,
};

pub const AARCH64: Calls = Calls {
    arch: 0xc000_00b7,
    mount: 40,
    ioctl: 29,
    bpf: 280,
    setpriority: 140,
    sched_setscheduler: 119,
    setrlimit: 164,
    prlimit64: 261,
    setsockopt: 208,
    timerfd_create: 85,
};

/// This build's numbers.
pub const HOST: Calls = if cfg!(target_arch = "aarch64") { AARCH64 } else { X86_64 };

pub const SOL_SOCKET: u32 = 1;
pub const SO_SNDBUFFORCE: u32 = 32;
pub const SO_RCVBUFFORCE: u32 = 33;
/// The first of the clocks that wake a sleeping host (`CLOCK_REALTIME_ALARM`, then `CLOCK_BOOTTIME_ALARM`).
pub const CLOCK_REALTIME_ALARM: u32 = 8;

/// `DMA_HEAP_IOCTL_ALLOC`: a buffer from a DMA-BUF heap (`struct dma_heap_allocation_data`).
pub const HEAP_ALLOC: u32 = 0xc018_4800;

const RET_ALLOW: u32 = 0x7fff_0000;
const RET_USER_NOTIF: u32 = 0x7fc0_0000;

// Opcodes: load a word of `seccomp_data`, mask it, jump, return.
const LOAD: u16 = 0x20;
const AND: u16 = 0x54;
const JEQ: u16 = 0x15;
const JGE: u16 = 0x35;
const RET: u16 = 0x06;

// Offsets in `seccomp_data`; both architectures are little-endian, so an argument's low word is first.
const NR: u32 = 0;
const ARCH: u32 = 4;
const fn arg(n: u32) -> u32 {
    16 + 8 * n
}

/// The filter for `c`'s architecture.
pub fn program(c: &Calls) -> Vec<Insn> {
    let op = |code, k| Insn { code, jt: 0, jf: 0, k };
    let jump = |code, k, jt, jf| Insn { code, jt, jf, k };
    let (notify, allow) = (op(RET, RET_USER_NOTIF), op(RET, RET_ALLOW));
    let mut p = vec![op(LOAD, ARCH), jump(JEQ, c.arch, 1, 0), allow, op(LOAD, NR)];
    let mut on = |nr: u32, body: &[Insn]| {
        p.push(jump(JEQ, nr, 0, body.len() as u8));
        p.extend_from_slice(body);
    };
    // Loop devices' requests (0x4cxx), and a buffer from a heap.
    on(c.ioctl, &[op(LOAD, arg(1)), jump(JEQ, HEAP_ALLOC, 2, 0), op(AND, 0xffff_ff00), jump(JEQ, 0x4c00, 0, 1), notify, allow]);
    // A new limit, not a question.
    on(c.prlimit64, &[op(LOAD, arg(2)), jump(JEQ, 0, 0, 2), op(LOAD, arg(2) + 4), jump(JEQ, 0, 1, 0), notify, allow]);
    on(
        c.setsockopt,
        &[
            op(LOAD, arg(1)),
            jump(JEQ, SOL_SOCKET, 0, 4),
            op(LOAD, arg(2)),
            jump(JEQ, SO_RCVBUFFORCE, 1, 0),
            jump(JEQ, SO_SNDBUFFORCE, 0, 1),
            notify,
            allow,
        ],
    );
    on(c.timerfd_create, &[op(LOAD, arg(0)), jump(JGE, CLOCK_REALTIME_ALARM, 0, 1), notify, allow]);
    for nr in [c.mount, c.bpf, c.setpriority, c.sched_setscheduler, c.setrlimit] {
        on(nr, &[notify]);
    }
    p.push(allow);
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs the filter as the kernel does; true when the call waits for the supervisor.
    fn waits(p: &[Insn], arch: u32, nr: u32, args: [u64; 6]) -> bool {
        let mut data = Vec::new();
        data.extend(nr.to_le_bytes());
        data.extend(arch.to_le_bytes());
        data.extend(0u64.to_le_bytes());
        args.iter().for_each(|a| data.extend(a.to_le_bytes()));
        let (mut pc, mut a) = (0, 0u32);
        loop {
            let i = p[pc];
            pc += 1;
            let mut branch = |taken: bool| pc += usize::from(if taken { i.jt } else { i.jf });
            match i.code {
                LOAD => a = u32::from_le_bytes(data[i.k as usize..][..4].try_into().expect("a word")),
                AND => a &= i.k,
                JEQ => branch(a == i.k),
                JGE => branch(a >= i.k),
                RET => return i.k == RET_USER_NOTIF,
                other => panic!("opcode {other:#x}"),
            }
        }
    }

    #[test]
    fn only_the_calls_android_cant_make_alone_wait() {
        for c in [X86_64, AARCH64] {
            let p = program(&c);
            let asks = |nr, args| waits(&p, c.arch, nr, args);
            for nr in [c.mount, c.bpf, c.setpriority, c.sched_setscheduler, c.setrlimit] {
                assert!(asks(nr, [0; 6]), "{nr}");
                assert!(!waits(&p, 0x4000_0003, nr, [0; 6]), "a 32-bit program's {nr}");
            }
            // An ioctl of a loop device, not a terminal's or binder's.
            assert!(asks(c.ioctl, [3, 0x4c0a, 0, 0, 0, 0]) && asks(c.ioctl, [3, 0x4c82, 0, 0, 0, 0]));
            assert!(asks(c.ioctl, [3, u64::from(HEAP_ALLOC), 0, 0, 0, 0]), "a buffer");
            assert!(!asks(c.ioctl, [3, 0xc018_4801, 0, 0, 0, 0]));
            assert!(!asks(c.ioctl, [3, 0x5401, 0, 0, 0, 0]) && !asks(c.ioctl, [3, 0xc030_6201, 0, 0, 0, 0]));
            // Setting a limit, wherever the pointer's bits are; not reading one.
            assert!(asks(c.prlimit64, [0, 7, 0x1000, 0, 0, 0]) && asks(c.prlimit64, [0, 7, 0xb400_0000_0000_0000, 0, 0, 0]));
            assert!(!asks(c.prlimit64, [0, 7, 0, 0x1000, 0, 0]));
            assert!(asks(c.setsockopt, [3, 1, 33, 0, 4, 0]) && asks(c.setsockopt, [3, 1, 32, 0, 4, 0]));
            assert!(!asks(c.setsockopt, [3, 1, 8, 0, 4, 0]) && !asks(c.setsockopt, [3, 6, 33, 0, 4, 0]));
            assert!(asks(c.timerfd_create, [8, 0, 0, 0, 0, 0]) && asks(c.timerfd_create, [9, 0, 0, 0, 0, 0]));
            assert!(!asks(c.timerfd_create, [1, 0, 0, 0, 0, 0]));
            for nr in (0..500).filter(|n| ![c.mount, c.bpf, c.setpriority, c.sched_setscheduler, c.setrlimit].contains(n)) {
                assert!(!asks(nr, [0; 6]), "{nr}");
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_numbers_are_the_systems() {
        let c = HOST;
        for (ours, theirs) in [
            (c.mount, libc::SYS_mount),
            (c.ioctl, libc::SYS_ioctl),
            (c.bpf, libc::SYS_bpf),
            (c.setpriority, libc::SYS_setpriority),
            (c.sched_setscheduler, libc::SYS_sched_setscheduler),
            (c.setrlimit, libc::SYS_setrlimit),
            (c.prlimit64, libc::SYS_prlimit64),
            (c.setsockopt, libc::SYS_setsockopt),
            (c.timerfd_create, libc::SYS_timerfd_create),
        ] {
            assert_eq!(i64::from(ours), theirs);
        }
        assert_eq!(
            (SOL_SOCKET as i32, SO_SNDBUFFORCE as i32, SO_RCVBUFFORCE as i32),
            (libc::SOL_SOCKET, libc::SO_SNDBUFFORCE, libc::SO_RCVBUFFORCE)
        );
    }
}
