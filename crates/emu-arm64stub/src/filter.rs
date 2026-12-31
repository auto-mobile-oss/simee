//! The three filters. A guest thread can run any instruction of the process, the stub's `svc`s included, with any
//! registers, so its filter allows nothing: every call traps, and the supervisor, which traces the thread, is told of it.
//!
use crate::bpf::{self, Cond, Field, Insn, Rule};
use crate::layout::{
    CLONE_FORK_FLAGS, CLONE_THREAD_FLAGS, FORK_PAGE, MAILBOXES, MAP_MAX, REQUEST, SHARED_LEN, fd, high_bottom, low_top, request,
};

pub const SYS_DUP3: u32 = 24;
pub const SYS_CLOSE: u32 = 57;
pub const SYS_WRITE: u32 = 64;
pub const SYS_FUTEX: u32 = 98;
pub const SYS_RT_SIGPROCMASK: u32 = 135;
pub const SYS_RT_SIGRETURN: u32 = 139;
pub const SYS_PRCTL: u32 = 167;
pub const SYS_GETTID: u32 = 178;
pub const SYS_RECVMSG: u32 = 212;
pub const SYS_MUNMAP: u32 = 215;
pub const SYS_CLONE: u32 = 220;
pub const SYS_MMAP: u32 = 222;
pub const SYS_MPROTECT: u32 = 226;
pub const SYS_SECCOMP: u32 = 277;
const SIG_SETMASK: u64 = 2;
const PR_SET_PDEATHSIG: u64 = 1;
const SIGKILL: u64 = 9;
const FUTEX_WAIT: u64 = 0;
/// `MAP_SHARED | MAP_FIXED`.
pub const MAP_FLAGS: u64 = 0x11;

/// What a guest thread may ask the host: nothing. Every call traps and is reported as the guest's.
pub fn guest() -> Vec<Insn> {
    bpf::filter(&[], bpf::TRAP)
}

/// What the mapper thread may ask: map the guest's RAM file shared over addresses outside the stub's region, change or
/// remove what is there, sleep on its request word and acknowledge. It runs on registers alone, so no guest thread can
/// steer it; anything else kills the process.
pub fn mapper(base: u64, task_top: u64) -> Vec<Insn> {
    bpf::filter(&mapper_rules(base, task_top), bpf::KILL_PROCESS)
}

fn mapper_rules(base: u64, task_top: u64) -> Vec<Rule> {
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
        rules.push(range(
            SYS_MMAP,
            vec![Cond::Within3(Field::Arg(2)), Cond::Eq(Field::Arg(3), MAP_FLAGS), Cond::Eq(Field::Arg(4), fd::RAM)],
        ));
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
            when: vec![Cond::Eq(Field::Arg(0), fd::ACK), Cond::Eq(Field::Arg(1), request_page + value), Cond::Eq(Field::Arg(2), 8)],
        });
    }
    rules
}

/// The forker thread's filter, which every thread it starts keeps under its own: in a forked stub that is all of them.
/// The host's kernel answers with the strictest of a thread's filters, so this one must allow what the mapper may (it
/// holds its rules), and traps the rest: a guest thread's own filter traps all, and the mapper's still kills. The forker
/// itself runs on registers and takes descriptors only from the supervisor's socket; what it may do besides is what
/// starting a stub takes.
pub fn forker(base: u64, task_top: u64) -> Vec<Insn> {
    let request_page = base + REQUEST;
    let eq = |nr, args: &[u64]| Rule { nr, when: args.iter().zip(0..).map(|(v, i)| Cond::Eq(Field::Arg(i), *v)).collect() };
    let mut rules = mapper_rules(base, task_top);
    for flags in [CLONE_THREAD_FLAGS, CLONE_FORK_FLAGS] {
        // No stack and no other pointer.
        rules.push(eq(SYS_CLONE, &[flags, 0, 0, 0, 0]));
    }
    rules.push(eq(SYS_GETTID, &[]));
    for prog in [request::GUEST_PROG, request::MAPPER_PROG] {
        rules.push(eq(SYS_SECCOMP, &[1, 0, request_page + prog]));
    }
    rules.push(eq(SYS_RT_SIGPROCMASK, &[SIG_SETMASK, request_page + request::NO_SIGNALS, 0, 8]));
    rules.push(eq(SYS_RECVMSG, &[fd::CONTROL, base + FORK_PAGE, 0]));
    rules.push(eq(SYS_PRCTL, &[PR_SET_PDEATHSIG, SIGKILL]));
    rules.push(eq(SYS_DUP3, &[fd::NEW_ACK, fd::ACK, 0]));
    rules.push(eq(SYS_DUP3, &[fd::NEW_CONTROL, fd::CONTROL, 0]));
    rules.push(eq(SYS_MMAP, &[request_page, SHARED_LEN, 1, MAP_FLAGS, fd::NEW_CHANNEL, 0]));
    rules.push(eq(SYS_MMAP, &[base + MAILBOXES, SHARED_LEN, 3, MAP_FLAGS, fd::NEW_CHANNEL, SHARED_LEN]));
    for n in [fd::NEW_CHANNEL, fd::NEW_ACK, fd::NEW_CONTROL] {
        rules.push(eq(SYS_CLOSE, &[n]));
    }
    rules.push(eq(SYS_WRITE, &[fd::NEW_ACK, request_page + request::ACK_FAIL, 8]));
    bpf::filter(&rules, bpf::TRAP)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bpf::{ALLOW, ARCH_AARCH64, KILL_PROCESS, TRAP, eval};
    use crate::layout::{BASE_39, BASE_HIGH, REGION};

    #[test]
    fn a_guest_thread_can_ask_for_nothing() {
        let p = guest();
        for nr in (0..600).chain([u32::MAX]) {
            for args in [[0; 6], [BASE_HIGH + MAILBOXES, 1, 1, 0, 0, 0], [u64::MAX; 6]] {
                assert_eq!(eval(&p, nr, ARCH_AARCH64, BASE_HIGH, args), Some(TRAP), "{nr} {args:x?}");
            }
        }
    }

    #[test]
    fn the_mapper_maps_the_ram_file_outside_the_region_and_nothing_else() {
        for (base, top) in [(BASE_HIGH, 1u64 << 48), (BASE_39, 1 << 39)] {
            let p = mapper(base, top);
            let ask = |nr, args| eval(&p, nr, ARCH_AARCH64, 0x1234, args);
            let ok = [0x40_0000, 4096, 3, MAP_FLAGS, fd::RAM, 0];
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
                (4, fd::NEW_CHANNEL),
                (4, u64::from(u32::MAX)),
                (4, (1 << 32) | fd::RAM),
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

    /// Calls that name every descriptor, page and flag word the filters know, and ones next to them.
    fn calls(base: u64) -> Vec<(u32, u64, [u64; 6])> {
        let page = base + REQUEST;
        let values = [
            0,
            1,
            2,
            3,
            4,
            5,
            6,
            7,
            8,
            9,
            0x11,
            CLONE_THREAD_FLAGS,
            CLONE_FORK_FLAGS,
            SHARED_LEN,
            0x40_0000,
            base,
            page,
            page + request::MAPPER_SEQ,
            page + request::ACK_OK,
            page + request::ACK_FAIL,
            page + request::GUEST_PROG,
            page + request::NO_SIGNALS,
            base + MAILBOXES,
            base + FORK_PAGE,
            u64::MAX,
        ];
        let mut out = Vec::new();
        for nr in 0..300 {
            for ip in [0x40_0000, base] {
                for a0 in values {
                    for a1 in values {
                        out.push((nr, ip, [a0, a1, 0, 0, 0, 0]));
                    }
                }
            }
        }
        out
    }

    #[test]
    fn the_forkers_filter_allows_all_the_mapper_may_and_traps_the_rest() {
        let (base, top) = (BASE_HIGH, 1u64 << 48);
        let f = forker(base, top);
        let m = mapper(base, top);
        for (nr, ip, args) in calls(base) {
            let got = eval(&f, nr, ARCH_AARCH64, ip, args);
            assert!(got == Some(ALLOW) || got == Some(TRAP), "{nr} {args:x?}");
            if eval(&m, nr, ARCH_AARCH64, ip, args) == Some(ALLOW) {
                assert_eq!(got, Some(ALLOW), "{nr} {args:x?}");
            }
        }
    }

    #[test]
    fn the_forker_clones_two_ways_and_takes_descriptors_only_from_its_socket() {
        let base = BASE_HIGH;
        let f = forker(base, 1 << 48);
        let ask = |nr, args| eval(&f, nr, ARCH_AARCH64, 0x1234, args);
        assert_eq!(ask(SYS_CLONE, [CLONE_FORK_FLAGS, 0, 0, 0, 0, 0]), Some(ALLOW));
        for flags in [0, 17, CLONE_FORK_FLAGS | 0x1000_0000, CLONE_THREAD_FLAGS | 0x2000_0000, (1 << 32) | CLONE_FORK_FLAGS] {
            assert_eq!(ask(SYS_CLONE, [flags, 0, 0, 0, 0, 0]), Some(TRAP), "{flags:#x}");
        }
        assert_eq!(ask(SYS_CLONE, [CLONE_FORK_FLAGS, 0, base, 0, 0, 0]), Some(TRAP));
        assert_eq!(ask(SYS_RECVMSG, [fd::CONTROL, base + FORK_PAGE, 0, 0, 0, 0]), Some(ALLOW));
        assert_eq!(ask(SYS_RECVMSG, [fd::RAM, base + FORK_PAGE, 0, 0, 0, 0]), Some(TRAP));
        // Nothing that reaches the host's files, other processes or new code: by number, whatever the arguments.
        for nr in [25, 29, 35, 56, 63, 67, 129, 130, 131, 198, 200, 203, 206, 211, 221, 270, 279, 280, 434, 435, 437, 438] {
            assert_eq!(ask(nr, [0; 6]), Some(TRAP), "{nr}");
        }
    }

    #[test]
    fn every_filter_fits_its_table_with_the_most_vcpus() {
        for base in [BASE_HIGH, BASE_39] {
            for p in [guest(), mapper(base, 1 << 48), forker(base, 1 << 48)] {
                assert!(p.len() as u64 * 8 <= request::FILTER_MAX, "{}", p.len());
            }
        }
    }
}
