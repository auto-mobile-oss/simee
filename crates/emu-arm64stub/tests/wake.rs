//! A wait that another thread ends early (`Wake`, simee#6502), and a mapping taken away under a thread that runs.
//! arm64 Linux only.
#![cfg(all(target_os = "linux", target_arch = "aarch64"))]

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use simee_emu_arm64stub::asm::{self, Payload};
use simee_emu_arm64stub::regs::Regs;
use simee_emu_arm64stub::stub::{Config, Error, Ram, Stub, Wake, page_size};

const CODE: u64 = 0x40_0000;
const DATA: u64 = 0x50_0000;
const DATA_LEN: u64 = 0x1_0000;
const LIMIT: Duration = Duration::from_secs(10);

struct Guest {
    ram: Ram,
    stub: Stub,
}

impl Guest {
    fn new(config: Config) -> Self {
        let ram = Ram::new(4 << 20).expect("ram");
        ram.write(0, asm::payloads());
        let mut stub = Stub::spawn(&ram, config).expect("a stub");
        stub.map(CODE, (asm::payloads().len() as u64).next_multiple_of(page_size()), 5, 0).expect("code");
        stub.map(DATA, DATA_LEN, 3, 1 << 20).expect("data");
        Self { ram, stub }
    }

    fn regs(&self, p: Payload) -> Regs {
        Regs { pc: CODE + asm::payload(p), sp: DATA + DATA_LEN, ..Regs::default() }
    }

    /// Runs the payload that counts in the word at `DATA`, past its first system call.
    fn count(&mut self) {
        let mut regs = self.regs(Payload::Count);
        regs.x[1] = DATA;
        self.stub.resume(0, &regs);
        let first = self.stub.wait(0, LIMIT).expect("the system call");
        assert_eq!(first.signal, libc::SIGSYS);
        self.stub.resume(0, &first.regs);
    }

    fn counter(&self) -> u64 {
        let mut word = [0; 8];
        self.ram.read(1 << 20, &mut word);
        u64::from_le_bytes(word)
    }
}

#[test]
fn a_post_after_the_mark_ends_the_wait_and_leaves_the_thread_running() {
    for spin in [0, 20_000] {
        let mut g = Guest::new(Config { spin, ..Config::default() });
        g.count();
        let wake = Wake::default();
        let before = g.counter();
        let mark = wake.mark();
        let began = Instant::now();
        let woken = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(50));
                wake.post();
            });
            g.stub.wait_woken(0, LIMIT, Some((&wake, mark)))
        });
        assert!(matches!(woken, Err(Error::Woken)), "spin {spin}: {woken:?}");
        assert!(began.elapsed() < Duration::from_secs(5), "spin {spin}: it did not wait out its limit");
        std::thread::sleep(Duration::from_millis(20));
        assert!(g.counter() > before, "spin {spin}: the thread runs on");
        // The next wait is an ordinary one: the stop a kick makes is its answer.
        g.stub.kick(0).expect("kick");
        assert_eq!(g.stub.wait(0, LIMIT).expect("kicked").signal, libc::SIGUSR1, "spin {spin}");
    }
}

#[test]
fn a_post_before_the_mark_ends_nothing_and_a_wait_times_out_as_before() {
    let mut g = Guest::new(Config::default());
    g.count();
    let wake = Wake::default();
    wake.post();
    let mark = wake.mark();
    let began = Instant::now();
    let waited = g.stub.wait_woken(0, Duration::from_millis(100), Some((&wake, mark)));
    assert!(matches!(waited, Err(Error::Timeout)), "{waited:?}");
    assert!(began.elapsed() >= Duration::from_millis(100));
}

#[test]
fn a_stop_is_the_answer_before_a_wake() {
    let mut g = Guest::new(Config::default());
    let mut regs = g.regs(Payload::Svc);
    regs.x[8] = 172;
    let wake = Wake::default();
    let mark = wake.mark();
    wake.post();
    g.stub.resume(0, &regs);
    // The thread traps at once. Whether the wake or the stop is seen first, a later wait gives the stop: a wake never
    // takes it.
    let mut got = g.stub.wait_woken(0, LIMIT, Some((&wake, mark)));
    if matches!(got, Err(Error::Woken)) {
        got = g.stub.wait(0, LIMIT);
    }
    assert_eq!(got.expect("the stop").signal, libc::SIGSYS);
}

/// A page taken away under a thread that runs is gone when the request returns: the thread's next write to it faults,
/// and no write lands after.
#[test]
fn no_write_lands_after_an_unmap_that_returned_under_a_running_thread() {
    for spin in [0, 20_000] {
        let mut g = Guest::new(Config { spin, ..Config::default() });
        g.count();
        let wake = Wake::default();
        let mark = wake.mark();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(30));
                wake.post();
            });
            assert!(matches!(g.stub.wait_woken(0, LIMIT, Some((&wake, mark))), Err(Error::Woken)));
        });
        assert!(g.counter() > 0, "spin {spin}: it counts");
        g.stub.unmap(DATA, DATA_LEN).expect("unmapped under the running thread");
        let at = g.counter();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(g.counter(), at, "spin {spin}: a write landed after the request returned");
        let fault = g.stub.wait(0, LIMIT).expect("the thread faults on the page");
        assert_eq!(fault.signal, libc::SIGSEGV, "spin {spin}");
        assert!((DATA..DATA + DATA_LEN).contains(&fault.address));
    }
}

/// A stream of wakes never stops a caller from seeing that its own time limit has passed, when it looks at the clock
/// between waits (`Native::waited` looks at the board's timer there).
#[test]
fn a_stream_of_wakes_leaves_a_caller_its_clock() {
    let mut g = Guest::new(Config::default());
    g.count();
    let wake = Wake::default();
    let stop = AtomicBool::new(false);
    let began = Instant::now();
    let deadline = Duration::from_millis(300);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(Ordering::SeqCst) {
                wake.post();
                std::thread::yield_now();
            }
        });
        let mut woken = 0u64;
        while began.elapsed() < deadline {
            let mark = wake.mark();
            match g.stub.wait_woken(0, Duration::from_millis(100), Some((&wake, mark))) {
                Err(Error::Woken | Error::Timeout) => woken += 1,
                other => panic!("{other:?}"),
            }
        }
        stop.store(true, Ordering::SeqCst);
        assert!(woken > 1, "the waits returned");
    });
    assert!(began.elapsed() < Duration::from_secs(2));
}
