//! The guest's TSC on a host whose CPUs' counters are apart. Such a host can't be had for a test, so here the guest's own offset puts one vCPU
//! ahead of the others: IA32_TSC is a CPU's own, and to who reads the counter it is all the same.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

mod rig;

use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;

use emu_x86run::Counter;
use iced_x86::code_asm::*;
use rig::*;
use simee_emu_x86soft::Engine;

/// Ways for a guest to read it after the loads before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Read {
    Fenced,
    Rdtscp,
}

/// Only one test at a time: one of them moves every thread of the process.
static ALONE: Mutex<()> = Mutex::new(());

/// What the kernel lists as the CPUs this process may run on: "0-3,8".
fn allowed() -> String {
    let status = std::fs::read_to_string("/proc/self/status").expect("Linux");
    status.lines().find_map(|l| l.strip_prefix("Cpus_allowed_list:")).expect("a list").trim().to_string()
}

fn cpus(list: &str) -> Vec<usize> {
    let number = |n: &str| n.parse::<usize>().expect("a number");
    list.split(',').flat_map(|r| r.split_once('-').map_or_else(|| number(r)..=number(r), |(a, b)| number(a)..=number(b))).collect()
}

/// The first vCPU is `ahead` counts ahead, and `cpus` of them read in turns, `rounds` times each. How often one read less than the one before it
/// had, and by how much at most.
///
/// Not under a lock: who gives it up takes it again before anybody else sees that, so hardly a read would follow another vCPU's.
fn behind(mode: Mode, cpus: usize, read: Read, rounds: u32, ahead: u64) -> (u64, u64) {
    let (turn, last, most, count) = (word(1), word(1) + 8, word(2), word(3));
    let g = smp(mode, Size::cpus(cpus), |a| {
        let (mut again, mut good, mut less) = (a.create_label(), a.create_label(), a.create_label());
        meet(a, word(0), cpus)?;
        a.mov(r14d, rounds)?;
        // No `pause`: the runtime's answer to it takes far longer than the two reads may be apart.
        a.set_label(&mut again)?;
        a.cmp(dword_ptr(turn), r15d)?;
        a.jne(again)?;
        a.mov(rbx, qword_ptr(last))?;
        // `rdtsc` has to leave it alone.
        a.mov(rcx, 0x1234_5678_9abc_def0u64)?;
        match read {
            Read::Fenced => {
                a.lfence()?;
                a.rdtsc()?;
                a.mov(rsi, 0x1234_5678_9abc_def0u64)?;
                a.sub(rcx, rsi)?;
                a.add(qword_ptr(count + 8), rcx)?;
            }
            Read::Rdtscp => a.rdtscp()?,
        }
        a.shl(rdx, 32)?;
        a.or(rax, rdx)?;
        a.mov(qword_ptr(last), rax)?;
        a.cmp(rax, rbx)?;
        a.jae(good)?;
        a.inc(qword_ptr(count))?;
        a.sub(rbx, rax)?;
        a.cmp(rbx, qword_ptr(most))?;
        a.jbe(less)?;
        a.mov(qword_ptr(most), rbx)?;
        a.set_label(&mut less)?;
        a.nop()?;
        a.set_label(&mut good)?;
        a.lea(ecx, dword_ptr(r15 + 1))?;
        a.xor(edx, edx)?;
        a.cmp(ecx, cpus as i32)?;
        a.cmove(ecx, edx)?;
        a.mov(dword_ptr(turn), ecx)?;
        a.dec(r14d)?;
        a.jnz(again)?;
        finish(a, cpus)
    });
    let mut boot = boot_state();
    boot.msr.tsc_offset = ahead;
    g.machine.set_boot_state(boot).expect("before it runs");
    g.run();
    assert_eq!(g.peek(count + 8), 0, "{mode:?}: rdtsc changed rcx");
    (g.peek(count), g.peek(most))
}

/// Runs `what` while this process's threads go from one CPU to the next, hundreds of times a second.
fn while_moving<T>(what: impl FnOnce() -> T) -> T {
    let (stop, list) = (AtomicBool::new(false), allowed());
    let put = |on: &str, thread: &str| Command::new("taskset").args(["-cp", on, thread]).output().expect("util-linux has it");
    let threads = || -> Vec<String> {
        let all = std::fs::read_dir("/proc/self/task").expect("Linux").flatten();
        all.filter_map(|t| t.file_name().into_string().ok()).collect()
    };
    thread::scope(|scope| {
        scope.spawn(|| {
            let cpus = cpus(&list);
            let mut at = 0;
            while !stop.load(Ordering::Relaxed) {
                at += 1;
                for (n, thread) in threads().iter().enumerate() {
                    put(&cpus[(at + n) % cpus.len()].to_string(), thread);
                }
            }
            for thread in threads() {
                put(&list, &thread);
            }
        });
        let result = what();
        stop.store(true, Ordering::Relaxed);
        result
    })
}

/// Whether the guest gets the host's counter. The host here is one that `waits`, or one that has no need to.
fn stand_in(waits: bool) -> bool {
    let counter = Counter::new();
    counter.stand_in(waits);
    if !counter.is_hosts() || cpus(&allowed()).len() < 2 {
        eprintln!("skipped: no steady TSC, or one CPU");
        return false;
    }
    true
}

/// By how much a vCPU has to be ahead for time to go back, without a wait; with it that is nowhere near enough.
#[test]
fn a_wait_hides_that_cpus_are_apart() {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let rounds = times(100_000);
    // The interpreter takes far longer from one read to the next.
    let mode = Mode { engine: Engine::Translate, mixed: false };
    for read in [Read::Fenced, Read::Rdtscp] {
        if !stand_in(false) {
            return;
        }
        let ahead = (0..100).map(|n| 8 * n).find(|&ahead| behind(mode, 4, read, rounds, ahead).0 != 0);
        let ahead = ahead.expect("time doesn't go back however far a vCPU is ahead, so this test sees nothing");
        stand_in(true);
        let more = ahead + 24;
        println!("{read:?}: goes back from {ahead} on; with a wait and {more}: {:?}", behind(mode, 4, read, rounds, more));
        assert_eq!(behind(mode, 4, read, 4 * rounds, more), (0, 0), "{read:?}, {more} ahead");
    }
}

#[test]
fn time_never_goes_back_in_any_mode() {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    if !stand_in(true) {
        return;
    }
    for (mode, vcpus) in modes().into_iter().flat_map(|mode| [(mode, 2), (mode, 4)]) {
        for read in [Read::Fenced, Read::Rdtscp] {
            assert_eq!(behind(mode, vcpus, read, times(50_000), 60), (0, 0), "{mode:?}, {vcpus} vCPUs, {read:?}");
        }
    }
}

/// A vCPU's own time, on a host that waits and on one that doesn't.
#[test]
fn time_never_goes_back_on_a_thread_that_moves() {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    for waits in [false, true] {
        if !stand_in(waits) {
            return;
        }
        for (mode, read) in modes().into_iter().flat_map(|mode| [(mode, Read::Fenced), (mode, Read::Rdtscp)]) {
            let rounds = times(if mode.engine == Engine::Translate { 2_000_000 } else { 100_000 });
            let went = while_moving(|| behind(mode, 1, read, rounds, 0));
            assert_eq!(went, (0, 0), "{mode:?}, {read:?}, waits: {waits}");
        }
    }
}

/// ns for each way to read it, translated.
#[test]
#[ignore = "a measurement"]
fn what_a_read_costs() {
    const ROUNDS: u32 = 20_000_000;
    let cost = |way: u8| {
        let mode = Mode { engine: Engine::Translate, mixed: false };
        let g = smp(mode, Size::cpus(1), |a| {
            let mut again = a.create_label();
            a.mov(r14d, ROUNDS)?;
            a.set_label(&mut again)?;
            match way {
                0 => a.nop()?,
                1 => a.rdtsc()?,
                2 => {
                    a.lfence()?;
                    a.rdtsc()?;
                }
                _ => a.rdtscp()?,
            }
            a.dec(r14d)?;
            a.jnz(again)?;
            finish(a, 1)
        });
        let begin = std::time::Instant::now();
        g.run();
        begin.elapsed().as_nanos() as f64 / f64::from(ROUNDS)
    };
    let all = || (0..5).map(|_| [0, 1, 2, 3].map(cost)).reduce(|a, b| std::array::from_fn(|i| f64::min(a[i], b[i]))).expect("five");
    let show = |what: &str, [nothing, bare, fenced, rdtscp]: [f64; 4]| {
        println!("{what}: rdtsc {:.2} ns, lfence and rdtsc {:.2}, rdtscp {:.2}", bare - nothing, fenced - nothing, rdtscp - nothing);
    };
    for (what, waits) in [("without a wait", false), ("with one", true)] {
        assert!(stand_in(waits));
        show(what, all());
    }
}
