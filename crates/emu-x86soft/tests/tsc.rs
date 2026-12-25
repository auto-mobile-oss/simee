//! The guest's TSC from one vCPU to another, as Linux tests it when it starts a CPU: under a lock, each looks at what the one before read.

mod rig;

use iced_x86::code_asm::*;
use rig::*;

/// Ways for a guest to read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Read {
    /// Nothing orders it with the load before it (SDM volume 2B, "RDTSC"), so it may be older than what that found.
    Bare,
    Fenced,
    Rdtscp,
}

/// What a guest found.
struct Behind {
    /// How often a read was behind the one before.
    times: u64,
    /// By how much at most.
    most: u64,
    /// The vCPU before, the one that found it, and how often.
    with: Vec<(usize, usize, u64)>,
}

/// Each of `cpus` vCPUs reads it `rounds` times.
fn behind(mode: Mode, cpus: usize, read: Read, rounds: u32) -> Behind {
    let (lock, last, by, most, counts) = (word(1), word(1) + 8, word(1) + 16, word(2), word(4));
    let g = smp(mode, Size::cpus(cpus), |a| {
        let (mut again, mut held, mut good) = (a.create_label(), a.create_label(), a.create_label());
        let mut less = a.create_label();
        meet(a, word(0), cpus)?;
        a.mov(r14d, rounds)?;
        a.jmp(again)?;
        a.set_label(&mut held)?;
        a.pause()?;
        a.set_label(&mut again)?;
        a.xor(eax, eax)?;
        a.mov(ecx, 1)?;
        a.lock().cmpxchg(dword_ptr(lock), ecx)?;
        a.jne(held)?;
        a.mov(rbx, qword_ptr(last))?;
        match read {
            Read::Bare => a.rdtsc()?,
            Read::Fenced => {
                a.lfence()?;
                a.rdtsc()?;
            }
            Read::Rdtscp => a.rdtscp()?,
        }
        a.shl(rdx, 32)?;
        a.or(rax, rdx)?;
        a.mov(qword_ptr(last), rax)?;
        a.cmp(rax, rbx)?;
        a.jae(good)?;
        // The lock is still held.
        a.sub(rbx, rax)?;
        a.mov(rdx, qword_ptr(by))?;
        a.shl(rdx, 2)?;
        a.add(rdx, r15)?;
        a.inc(qword_ptr(rdx * 8 + counts as i32))?;
        a.cmp(rbx, qword_ptr(most))?;
        a.jbe(less)?;
        a.mov(qword_ptr(most), rbx)?;
        a.set_label(&mut less)?;
        a.nop()?;
        a.set_label(&mut good)?;
        a.mov(qword_ptr(by), r15)?;
        a.mov(dword_ptr(lock), 0)?;
        a.dec(r14d)?;
        a.jnz(again)?;
        finish(a, cpus)
    });
    g.run();
    let with: Vec<_> = (0..16).map(|n| (n / 4, n % 4, g.peek(counts + 8 * n as u64))).filter(|w| w.2 != 0).collect();
    Behind { times: with.iter().map(|w| w.2).sum(), most: g.peek(most), with }
}

/// Linux stops using a TSC that it saw go back by a single cycle, and goes on with a clock that is far slower to read.
#[test]
fn a_time_read_in_order_never_goes_back() {
    let rounds = std::env::var("EMU_TEST_TSC_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or_else(|| times(100_000));
    let mut wrong = Vec::new();
    for (mode, cpus) in modes().into_iter().flat_map(|mode| [(mode, 2), (mode, 4)]) {
        for read in [Read::Bare, Read::Fenced, Read::Rdtscp] {
            let Behind { times, most, with } = behind(mode, cpus, read, rounds);
            println!("{mode:?}, {cpus} vCPUs, {read:?}: {times} of {} went back, by {most} at most, {with:?}", rounds as usize * cpus);
            if times != 0 && read != Read::Bare {
                wrong.push((mode, cpus, read, times, most));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}
