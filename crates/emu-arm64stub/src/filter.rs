//! The two filters. A guest thread can run any instruction of the process, the stub's `svc`s included, with any
//! registers, so a rule that names an instruction's address only says which call is the stub's own and which the guest's
//! (a guest's `futex` must reach the guest's kernel). It is never what makes a call harmless: every call allowed here is
//! harmless to the host whoever makes it, with whatever it is allowed to pass.

use crate::bpf::{self, Cond, Field, Insn, Rule};
use crate::layout::{MAILBOX_SHIFT, MAILBOXES, MAP_MAX, REQUEST, high_bottom, low_top, mailbox, request};

pub const SYS_WRITE: u32 = 64;
pub const SYS_FUTEX: u32 = 98;
pub const SYS_RT_SIGRETURN: u32 = 139;
pub const SYS_MUNMAP: u32 = 215;
pub const SYS_MMAP: u32 = 222;
pub const SYS_MPROTECT: u32 = 226;
const FUTEX_WAIT: u64 = 0;
const FUTEX_WAKE: u64 = 1;
/// `MAP_SHARED | MAP_FIXED`.
pub const MAP_FLAGS: u64 = 0x11;

/// The addresses of the instructions after the stub's own `svc`s that a filter allows, offsets from the region's base.
#[derive(Clone, Copy, Debug)]
pub struct Sites {
    pub sigreturn: u64,
    pub futex_wake: u64,
    pub futex_wait: u64,
}

/// What a guest thread may ask the host: return from a signal, which changes only this thread, and wake or wait on a
/// vCPU's own two words. Every other call traps and is reported as the guest's.
pub fn guest(base: u64, vcpus: u64, sites: Sites) -> Vec<Insn> {
    let mut rules = vec![Rule { nr: SYS_RT_SIGRETURN, when: vec![Cond::Eq(Field::Ip, base + sites.sigreturn)] }];
    for i in 0..vcpus {
        let at = base + MAILBOXES + (i << MAILBOX_SHIFT);
        rules.push(Rule {
            nr: SYS_FUTEX,
            when: vec![
                Cond::Eq(Field::Ip, base + sites.futex_wake),
                Cond::Eq(Field::Arg(0), at + mailbox::EVENT),
                Cond::Eq(Field::Arg(1), FUTEX_WAKE),
                Cond::Eq(Field::Arg(2), 1),
            ],
        });
        rules.push(Rule {
            nr: SYS_FUTEX,
            when: vec![
                Cond::Eq(Field::Ip, base + sites.futex_wait),
                Cond::Eq(Field::Arg(0), at + mailbox::REPLY),
                Cond::Eq(Field::Arg(1), FUTEX_WAIT),
                Cond::Eq(Field::Arg(3), 0),
            ],
        });
    }
    bpf::filter(&rules, bpf::TRAP)
}

/// What the mapper thread may ask: map the guest's RAM file shared over addresses outside the stub's region, change or
/// remove what is there, sleep on its request word and acknowledge. It runs on registers alone, so no guest thread can
/// steer it; anything else kills the process.
pub fn mapper(base: u64, task_top: u64, ram_fd: u64, ack_fd: u64) -> Vec<Insn> {
    let mut rules = Vec::new();
    let windows = [
        vec![Cond::AtMost(Field::Arg(0), low_top(base))],
        vec![Cond::AtLeast(Field::Arg(0), high_bottom(base)), Cond::AtMost(Field::Arg(0), task_top - MAP_MAX)],
    ];
    for window in windows {
        let range = |nr, extra: Vec<Cond>| {
            let mut when = window.clone();
            when.push(Cond::AtMost(Field::Arg(1), MAP_MAX));
            when.extend(extra);
            Rule { nr, when }
        };
        rules
            .push(range(SYS_MMAP, vec![Cond::Within3(Field::Arg(2)), Cond::Eq(Field::Arg(3), MAP_FLAGS), Cond::Eq(Field::Arg(4), ram_fd)]));
        rules.push(range(SYS_MPROTECT, vec![Cond::Within3(Field::Arg(2))]));
        rules.push(range(SYS_MUNMAP, vec![]));
    }
    let request_page = base + REQUEST;
    rules.push(Rule {
        nr: SYS_FUTEX,
        when: vec![
            Cond::Eq(Field::Arg(0), request_page + request::MAPPER_SEQ),
            Cond::Eq(Field::Arg(1), FUTEX_WAIT),
            Cond::Eq(Field::Arg(3), 0),
        ],
    });
    for value in [request::ACK_OK, request::ACK_FAIL] {
        rules.push(Rule {
            nr: SYS_WRITE,
            when: vec![Cond::Eq(Field::Arg(0), ack_fd), Cond::Eq(Field::Arg(1), request_page + value), Cond::Eq(Field::Arg(2), 8)],
        });
    }
    bpf::filter(&rules, bpf::KILL_PROCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bpf::{ALLOW, ARCH_AARCH64, KILL_PROCESS, TRAP, eval};
    use crate::layout::{BASE_39, BASE_HIGH, REGION};

    const SITES: Sites = Sites { sigreturn: 0x800, futex_wake: 0x600, futex_wait: 0x700 };

    #[test]
    fn a_guest_thread_can_only_return_and_wake_or_wait_on_its_words() {
        let base = BASE_HIGH;
        let p = guest(base, 2, SITES);
        let ips = [0, 0x40_0000, base + 0x600, base + 0x700, base + 0x800, base + 0x804, base + 0x7fc];
        let words: Vec<u64> = (0..3).flat_map(|i| [base + MAILBOXES + 4096 * i, base + MAILBOXES + 4096 * i + 4]).collect();
        let mut allowed = 0;
        for nr in (0..600).chain([u32::MAX]) {
            for &ip in &ips {
                for &a0 in words.iter().chain(&[0, base, u64::MAX]) {
                    for a1 in [0, 1, 3, 4, 128, 129] {
                        let args = [a0, a1, 1, 0, 0, 0];
                        let got = eval(&p, nr, ARCH_AARCH64, ip, args);
                        let word = |off| (0..2).any(|i| a0 == base + MAILBOXES + 4096 * i + off);
                        let ok = (nr == SYS_RT_SIGRETURN && ip == base + 0x800)
                            || (nr == SYS_FUTEX && ip == base + 0x600 && a1 == 1 && word(0))
                            || (nr == SYS_FUTEX && ip == base + 0x700 && a1 == 0 && word(4));
                        assert_eq!(got, Some(if ok { ALLOW } else { TRAP }), "nr {nr} ip {ip:#x} {args:x?}");
                        allowed += u32::from(ok);
                    }
                }
            }
        }
        assert!(allowed > 0);
    }

    #[test]
    fn the_mapper_maps_the_ram_file_outside_the_region_and_nothing_else() {
        for (base, top) in [(BASE_HIGH, 1u64 << 48), (BASE_39, 1 << 39)] {
            let p = mapper(base, top, 7, 9);
            let ask = |nr, args| eval(&p, nr, ARCH_AARCH64, 0x1234, args);
            let ok = [0x40_0000, 4096, 3, MAP_FLAGS, 7, 0];
            assert_eq!(ask(SYS_MMAP, ok), Some(ALLOW));
            assert_eq!(ask(SYS_MPROTECT, ok), Some(ALLOW));
            assert_eq!(ask(SYS_MUNMAP, ok), Some(ALLOW));
            let mut addresses = vec![base - MAP_MAX, high_bottom(base), top - MAP_MAX];
            for a in &addresses {
                let mut args = ok;
                args[0] = *a;
                args[1] = MAP_MAX;
                assert_eq!(ask(SYS_MMAP, args), Some(ALLOW), "{a:#x}");
            }
            addresses = vec![base - MAP_MAX + 4096, base, base + REGION - 4096, base + REGION, top - 4096, top, u64::MAX];
            for a in addresses {
                for nr in [SYS_MMAP, SYS_MPROTECT, SYS_MUNMAP] {
                    let mut args = ok;
                    args[0] = a;
                    assert_eq!(ask(nr, args), Some(KILL_PROCESS), "{nr} at {a:#x}");
                }
            }
            for (arg, value) in [
                (1, MAP_MAX + 4096),
                (1, 1 << 32),
                (2, 8),
                (2, 0x0100_0003),
                (3, 0x12),
                (3, 0x31),
                (4, 8),
                (4, u64::from(u32::MAX)),
                (4, (1 << 32) | 7),
            ] {
                let mut args = ok;
                args[arg] = value;
                assert_eq!(ask(SYS_MMAP, args), Some(KILL_PROCESS), "argument {arg} = {value:#x}");
            }
            for nr in 0..600 {
                if ![SYS_MMAP, SYS_MPROTECT, SYS_MUNMAP, SYS_FUTEX, SYS_WRITE].contains(&nr) {
                    assert_eq!(ask(nr, ok), Some(KILL_PROCESS), "{nr}");
                }
            }
        }
    }
}
