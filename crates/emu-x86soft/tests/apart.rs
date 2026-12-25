//! The guest's TSC on a host whose CPUs' counters are apart. Such a host can't be had, so differences are put on top of this one's:
//! [`Counter::stand_in`].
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

/// Every other CPU is ahead by more than a word takes to it: 700 counts are a few hundred ns.
fn every_other(cpu: usize) -> u32 {
    if cpu % 2 == 1 { 700 } else { 0 }
}

/// How often a vCPU of `cpus` read less than the one before it had, under a lock, in `rounds` reads each; and by how much at most.
fn behind(mode: Mode, cpus: usize, read: Read, rounds: u32) -> (u64, u64) {
    let (lock, last, most, count) = (word(1), word(1) + 8, word(2), word(3));
    let g = smp(mode, Size::cpus(cpus), |a| {
        let (mut again, mut held, mut good, mut less) = (a.create_label(), a.create_label(), a.create_label(), a.create_label());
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
        // The lock is still held.
        a.inc(qword_ptr(count))?;
        a.sub(rbx, rax)?;
        a.cmp(rbx, qword_ptr(most))?;
        a.jbe(less)?;
        a.mov(qword_ptr(most), rbx)?;
        a.set_label(&mut less)?;
        a.nop()?;
        a.set_label(&mut good)?;
        a.mov(dword_ptr(lock), 0)?;
        a.dec(r14d)?;
        a.jnz(again)?;
        finish(a, cpus)
    });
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

/// Whether there are two CPUs, and their counters can be used.
fn stand_in(corrects: bool) -> bool {
    let can = cpus(&allowed()).len() > 1 && Counter::stand_in(every_other, corrects);
    if !can {
        eprintln!("skipped: one CPU, or no steady TSC");
    }
    can
}

/// What the next test would miss if it couldn't see it.
#[test]
fn cpus_that_are_apart_turn_time_back() {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    if !stand_in(false) {
        return;
    }
    for mode in modes() {
        for read in [Read::Fenced, Read::Rdtscp] {
            let (times, most) = behind(mode, 2, read, times(50_000));
            println!("{mode:?}, {read:?}: {times} went back, by {most} at most");
            assert!(times != 0 && most < 700, "{mode:?}, {read:?}: {times}, {most}");
        }
    }
}

#[test]
fn time_never_goes_back_where_that_is_put_right() {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    if !stand_in(true) {
        return;
    }
    assert!(Counter::new().apart().is_some(), "nothing to put right was found");
    for (mode, vcpus) in modes().into_iter().flat_map(|mode| [(mode, 2), (mode, 4)]) {
        for read in [Read::Fenced, Read::Rdtscp] {
            assert_eq!(behind(mode, vcpus, read, times(50_000)), (0, 0), "{mode:?}, {vcpus} vCPUs, {read:?}");
        }
    }
}

/// One vCPU by itself, and several.
#[test]
fn time_never_goes_back_on_a_thread_that_moves() {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    if !stand_in(true) {
        return;
    }
    for (mode, vcpus) in modes().into_iter().flat_map(|mode| [(mode, 1), (mode, 3)]) {
        for read in [Read::Fenced, Read::Rdtscp] {
            let went = while_moving(|| behind(mode, vcpus, read, 10 * times(50_000)));
            assert_eq!(went, (0, 0), "{mode:?}, {vcpus} vCPUs, {read:?}");
        }
    }
}

/// ns for each way to read it, translated, as it is on this host and with something to put right.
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
    assert!(Counter::stand_in(|_| 0, false), "no steady TSC");
    show("as the host is", all());
    if stand_in(true) {
        show("put right", all());
    }
}
