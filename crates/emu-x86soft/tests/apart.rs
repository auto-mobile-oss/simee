//! The guest's TSC on a host whose CPUs' counters are apart. Such a host can't be had for a test, so here the guest's own offset puts one vCPU
//! ahead of the others: IA32_TSC is a CPU's own, and to who reads the counter it is all the same.
//!
//! **On a busy host** none of these fails for that. Whatever keeps a vCPU from its CPU makes the time from one read to the next longer, never shorter, and a
//! guest gives up its turns after half a second. [`a_wait_hides_that_cpus_are_apart`] is the exception, which has to see time go back: it is
//! a measurement for a quiet host. Under nextest they run alone, with the others that have several vCPUs (`.config/nextest.toml`).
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
    listed("/proc/self/status")
}

/// Those that this thread may run on.
fn own_cpus() -> String {
    let list = cpus(&listed("/proc/thread-self/status"));
    list.iter().map(usize::to_string).collect::<Vec<_>>().join(",")
}

fn listed(status: &str) -> String {
    let status = std::fs::read_to_string(status).expect("Linux");
    status.lines().find_map(|l| l.strip_prefix("Cpus_allowed_list:")).expect("a list").trim().to_string()
}

fn cpus(list: &str) -> Vec<usize> {
    let number = |n: &str| n.parse::<usize>().expect("a number");
    list.split(',').flat_map(|r| r.split_once('-').map_or_else(|| number(r)..=number(r), |(a, b)| number(a)..=number(b))).collect()
}

/// The first vCPU is `ahead` counts ahead, and `cpus` of them read in turns, `rounds` times each. The least that a read was more than the one
/// before it: below zero, time went back. It ends early after 2^30 counts, as a turn takes milliseconds where others want the CPUs.
///
/// Not under a lock: who gives it up takes it again before anybody else sees that, so hardly a read would follow another vCPU's.
fn least(mode: Mode, cpus: usize, read: Read, rounds: u32, ahead: u64) -> i64 {
    // Each in a line of its own, so that who waits for its turn doesn't keep the value from who has it.
    let (turn, last, least, changed, begin) = (word(1), word(2), word(3), word(4), word(5));
    const OVER: i32 = -1;
    let g = smp(mode, Size::cpus(cpus), |a| {
        let (mut again, mut look, mut kept) = (a.create_label(), a.create_label(), a.create_label());
        let (mut mine, mut more, mut begun) = (a.create_label(), a.create_label(), a.create_label());
        let (mut over, mut done) = (a.create_label(), a.create_label());
        meet(a, word(0), cpus)?;
        a.mov(r14d, rounds)?;
        // The runtime's answer to a `pause` takes far longer than two reads may be apart. So only after a wait in which the other has long been
        // kept from its CPU, for which it may need this one.
        a.set_label(&mut again)?;
        a.mov(ecx, 10_000)?;
        a.set_label(&mut look)?;
        a.cmp(dword_ptr(turn), r15d)?;
        a.je(mine)?;
        a.dec(ecx)?;
        a.jnz(look)?;
        a.set_label(&mut kept)?;
        a.cmp(dword_ptr(turn), OVER)?;
        a.je(done)?;
        a.pause()?;
        a.cmp(dword_ptr(turn), r15d)?;
        a.jne(kept)?;
        a.set_label(&mut mine)?;
        a.mov(rbx, qword_ptr(last))?;
        // `rdtsc` has to leave it alone.
        a.mov(rcx, 0x1234_5678_9abc_def0u64)?;
        match read {
            Read::Fenced => {
                a.lfence()?;
                a.rdtsc()?;
                a.mov(rsi, 0x1234_5678_9abc_def0u64)?;
                a.sub(rcx, rsi)?;
                a.add(qword_ptr(changed), rcx)?;
            }
            Read::Rdtscp => a.rdtscp()?,
        }
        a.shl(rdx, 32)?;
        a.or(rax, rdx)?;
        // Not from rax: that has a form of its own, which is the interpreter's and would be most of the time from read to read.
        a.mov(rdi, rax)?;
        a.mov(qword_ptr(last), rdi)?;
        a.test(rbx, rbx)?;
        a.jnz(begun)?;
        a.mov(qword_ptr(begin), rdi)?;
        a.set_label(&mut begun)?;
        a.mov(rsi, rdi)?;
        a.sub(rsi, qword_ptr(begin))?;
        a.sar(rsi, 30)?;
        a.sub(rdi, rbx)?;
        a.cmp(rdi, qword_ptr(least))?;
        a.jge(more)?;
        a.mov(qword_ptr(least), rdi)?;
        a.set_label(&mut more)?;
        a.test(rsi, rsi)?;
        a.jg(over)?;
        a.lea(ecx, dword_ptr(r15 + 1))?;
        a.xor(edx, edx)?;
        a.cmp(ecx, cpus as i32)?;
        a.cmove(ecx, edx)?;
        a.mov(dword_ptr(turn), ecx)?;
        a.dec(r14d)?;
        a.jnz(again)?;
        a.jmp(done)?;
        a.set_label(&mut over)?;
        a.mov(dword_ptr(turn), OVER)?;
        a.set_label(&mut done)?;
        finish(a, cpus)
    });
    g.word(least, i64::MAX as u64);
    let mut boot = boot_state();
    boot.msr.tsc_offset = ahead;
    g.machine.set_boot_state(boot).expect("before it runs");
    g.run();
    assert_eq!(g.peek(changed), 0, "{mode:?}: rdtsc changed rcx");
    g.peek(least) as i64
}

/// Lets a thread of this process run only on the CPUs of the list `on`.
fn put(on: &str, thread: &str) {
    Command::new("taskset").args(["-cp", on, thread]).output().expect("util-linux has it");
}

/// Runs `what` while this process's threads go from one CPU to the next, hundreds of times a second.
fn while_moving<T>(what: impl FnOnce() -> T) -> T {
    let (stop, list) = (AtomicBool::new(false), allowed());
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

/// One vCPU is ahead by a little more than the least time from one's read to the other's. Without a wait time goes back then.
#[test]
#[ignore = "a measurement, for a quiet host"]
fn a_wait_hides_that_cpus_are_apart() {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    if !stand_in(false) {
        return;
    }
    // On two CPUs, always the same: how long a word takes is up to where the threads are, and the host's own may be apart. They get
    // theirs from this one.
    let two = cpus(&allowed())[..2].iter().map(usize::to_string).collect::<Vec<_>>().join(",");
    thread::scope(|scope| scope.spawn(|| on_two(&two)).join()).expect("it holds");
}

fn on_two(cpus: &str) {
    let me = std::fs::read_link("/proc/thread-self").expect("Linux");
    put(cpus, me.file_name().and_then(|n| n.to_str()).expect("a number"));
    assert_eq!(own_cpus(), cpus, "taskset moved it");
    // The interpreter takes far longer from one read to the next.
    let mode = Mode { engine: Engine::Translate, mixed: false };
    for read in [Read::Fenced, Read::Rdtscp] {
        // Ahead and behind by as much: where the host's two CPUs are a little apart, it is less far from one than back, and which vCPU's
        // thread is on which of them is up to the host.
        let of = |waits, ahead: u64| {
            stand_in(waits);
            let both = [ahead, ahead.wrapping_neg()].into_iter().cycle().take(8);
            both.map(|ahead| least(mode, 2, read, times(100_000), ahead)).min().expect("eight")
        };
        // What was measured only counts when nothing kept the vCPUs from being as close as they can be, before and after.
        let seen = (0..20).any(|_| {
            let takes = of(false, 0);
            let ahead = u64::try_from(takes).expect("the host's CPUs aren't that much apart") + 30;
            let (without, with, after) = (of(false, ahead), of(true, ahead), of(false, 0));
            println!("{read:?}: {takes} counts from read to read, {after} after; {ahead} ahead: {without} without a wait, {with} with it");
            let counts = without < 0 && takes <= after + 26;
            assert!(!counts || with >= 0, "{read:?}, {ahead} ahead: time goes back by {}", -with);
            counts
        });
        assert!(seen, "{read:?}: time never went back without a wait, so this test sees nothing");
    }
}

/// The least from a read of the counter, which nothing orders, to one that is ordered after it, on one vCPU.
fn least_after(mode: Mode, way: Ordered) -> u64 {
    let least = word(1);
    let g = smp(mode, Size::cpus(1), |a| {
        let (mut again, mut next, mut more) = (a.create_label(), a.create_label(), a.create_label());
        a.mov(r14d, times(200_000))?;
        a.set_label(&mut again)?;
        // Not the block's first instruction, which may come after a fence.
        a.nop()?;
        a.rdtsc()?;
        a.mov(ebx, eax)?;
        a.mov(edi, edx)?;
        match way {
            Ordered::Fenced => {
                a.lfence()?;
                a.rdtsc()?;
            }
            Ordered::NextBlock => {
                a.lfence()?;
                a.jmp(next)?;
                a.set_label(&mut next)?;
                a.rdtsc()?;
            }
            Ordered::Rdtscp => a.rdtscp()?,
        }
        for (low, high) in [(rax, rdx), (rbx, rdi)] {
            a.shl(high, 32)?;
            a.or(low, high)?;
        }
        a.sub(rax, rbx)?;
        a.mov(rbx, rax)?;
        a.cmp(rbx, qword_ptr(least))?;
        a.jae(more)?;
        a.mov(qword_ptr(least), rbx)?;
        a.set_label(&mut more)?;
        a.dec(r14d)?;
        a.jnz(again)?;
        finish(a, 1)
    });
    g.word(least, u64::MAX);
    g.run();
    g.peek(least)
}

#[derive(Clone, Copy, Debug)]
enum Ordered {
    Fenced,
    /// The fence ends the block before.
    NextBlock,
    Rdtscp,
}

/// Without the wait it takes 25 to 50 counts on the CPUs that were tried. The host can only make it longer.
#[test]
fn an_ordered_read_comes_as_much_later_as_it_says() {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let mode = Mode { engine: Engine::Translate, mixed: false };
    for way in [Ordered::Fenced, Ordered::NextBlock, Ordered::Rdtscp] {
        if !stand_in(false) {
            return;
        }
        let without = least_after(mode, way);
        stand_in(true);
        for mode in modes() {
            let with = least_after(mode, way);
            println!("{way:?}, {mode:?}: {with} counts later, and {without} without a wait");
            assert!(with >= u64::from(emu_x86gen::APART), "{way:?}, {mode:?}: only {with} counts later");
        }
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
            // The host's own CPUs may be apart as well: by 19 more than a word takes, at the most that was seen.
            let least = least(mode, vcpus, read, times(50_000), 40);
            assert!(least >= 0, "{mode:?}, {vcpus} vCPUs, {read:?}: time goes back by {}", -least);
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
            let least = while_moving(|| least(mode, 1, read, rounds, 0));
            assert!(least >= 0, "{mode:?}, {read:?}, waits: {waits}: time goes back by {}", -least);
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
