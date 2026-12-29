//! Tries to make a real CPU run stale code, with each of the protections that new code relies on left out in turn (#4827).
//!
//! Code is written through one mapping and run through another, as the code cache does it. Every piece of code returns a version
//! number. A writer stores the code of a version and then publishes the number. A runner loads the number and runs the code: an older
//! number than the one it had loaded is stale code.
//!
//! What has every protection that the CPU's manual asks for must never be stale, which is asserted. The rest is counted and printed: a
//! zero there says that this CPU wasn't caught, not that it can't happen. `close` tells how much a zero is worth.
//!
//! All code is made of 8-byte pieces, each whole instructions and stored at once, so any mix of old and new ones runs to a `ret`.
//!
//! By itself each case takes 25 ms, a few seconds in all. All of it, which is what a change to how a vCPU goes into translated code needs,
//! takes about ten minutes and a host of its own:
//!
//!   SIMEE_X86_FULL=1 cargo test --release -p simee-emu-x86run --test serialize -- --nocapture --test-threads=1
//!
//! `EMU_X86_SERIALIZE_MS=<n>` sets another time for each case. With `--ignored` it measures what serializing costs.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::arch::asm;
use std::arch::x86_64::{__cpuid, __cpuid_count};
use std::hint::spin_loop;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release, SeqCst};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
use std::thread;
use std::time::{Duration, Instant};

// ---- Instructions ----

/// What a runner does between the load of the version and the jump. A number, to be a const parameter.
type Barrier = usize;
const NONE: Barrier = 0;
/// Waits for the loads before it. It serializes nothing: a control.
const LFENCE: Barrier = 1;
/// Serializes on AMD (APM volume 2, 7.6.4), not on Intel.
const MFENCE: Barrier = 2;
const CPUID: Barrier = 3;
const IRETQ: Barrier = 4;
const SERIALIZE: Barrier = 5;
const BARRIERS: [&str; 6] = ["nothing", "lfence", "mfence", "cpuid", "iretq", "serialize"];

#[inline(always)]
fn barrier<const B: Barrier>() {
    match B {
        NONE => {}
        // SAFETY: changes nothing.
        LFENCE => unsafe { asm!("lfence", options(nostack, preserves_flags)) },
        // SAFETY: changes nothing.
        MFENCE => unsafe { asm!("mfence", options(nostack, preserves_flags)) },
        // SAFETY: rbx, which can't be named as an operand, is put back.
        CPUID => unsafe {
            asm!("mov {b}, rbx", "cpuid", "mov rbx, {b}", b = out(reg) _, inout("eax") 0 => _, inout("ecx") 0 => _, out("edx") _,
                 options(nostack));
        },
        // SAFETY: returns to the next instruction with the stack pointer, flags and segments it has now. The frame goes on the
        // stack, which this may use: there is no `nostack`.
        IRETQ => unsafe {
            asm!("mov {sp}, rsp", "mov {t:e}, ss", "push {t}", "push {sp}", "pushfq", "mov {t:e}, cs", "push {t}",
                 "lea {t}, [rip + 2f]", "push {t}", "iretq", "2:", sp = out(reg) _, t = out(reg) _);
        },
        // SAFETY: SERIALIZE changes nothing. `Cpu::barriers` offers it only where the CPU has it.
        SERIALIZE => unsafe { asm!(".byte 0x0f, 0x01, 0xe8", options(nostack, preserves_flags)) },
        _ => unreachable!(),
    }
}

/// [`barrier`] for a number that isn't constant.
fn barrier_of(b: Barrier) {
    match b {
        LFENCE => barrier::<LFENCE>(),
        MFENCE => barrier::<MFENCE>(),
        CPUID => barrier::<CPUID>(),
        IRETQ => barrier::<IRETQ>(),
        SERIALIZE => barrier::<SERIALIZE>(),
        _ => {}
    }
}

/// Calls a function whose first parameters are the barrier and whether the load is late.
macro_rules! with {
    ($b:expr, $late:expr, $f:ident($($a:expr),*)) => {
        match ($b, $late) {
            (LFENCE, false) => $f::<LFENCE, false>($($a),*),
            (LFENCE, true) => $f::<LFENCE, true>($($a),*),
            (MFENCE, false) => $f::<MFENCE, false>($($a),*),
            (MFENCE, true) => $f::<MFENCE, true>($($a),*),
            (CPUID, false) => $f::<CPUID, false>($($a),*),
            (CPUID, true) => $f::<CPUID, true>($($a),*),
            (IRETQ, false) => $f::<IRETQ, false>($($a),*),
            (IRETQ, true) => $f::<IRETQ, true>($($a),*),
            (SERIALIZE, false) => $f::<SERIALIZE, false>($($a),*),
            (SERIALIZE, true) => $f::<SERIALIZE, true>($($a),*),
            (_, false) => $f::<NONE, false>($($a),*),
            (_, true) => $f::<NONE, true>($($a),*),
        }
    };
}

/// Answers 0. When `LATE`, the CPU knows it only after about 200 cycles, while it fetches what comes after. A load from an address that
/// depends on it is made that much later than the code behind it was fetched.
#[inline(always)]
fn zero<const LATE: bool>() -> usize {
    let mut zero = 0usize;
    if LATE {
        // SAFETY: registers only.
        unsafe { asm!(".rept 64", "imul {z}, {z}, 1", ".endr", z = inout(reg) zero, options(nomem, nostack)) };
    }
    zero
}

/// Loads `word`, no earlier than `zero` is known.
#[inline(always)]
fn load(word: &AtomicU64, zero: usize) -> u64 {
    // SAFETY: `zero` is 0, which only the CPU doesn't know in time.
    unsafe { &*std::ptr::from_ref(word).add(zero) }.load(Acquire)
}

#[inline(always)]
fn tsc() -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: reads a counter.
    unsafe { asm!("rdtsc", out("eax") low, out("edx") high, options(nomem, nostack, preserves_flags)) };
    u64::from(high) << 32 | u64::from(low)
}

fn membarrier(command: libc::c_int) -> bool {
    // SAFETY: a system call that takes three integers and no memory.
    unsafe { libc::syscall(libc::SYS_membarrier, command as libc::c_long, 0 as libc::c_long, 0 as libc::c_long) == 0 }
}

/// Every CPU that runs a thread of this process serializes. [`Cpu::new`] registered for it.
fn serialize_all() {
    assert!(membarrier(libc::MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE), "membarrier: {}", std::io::Error::last_os_error());
}

fn cpu_number() -> i32 {
    // SAFETY: takes nothing.
    unsafe { libc::sched_getcpu() }
}

/// Moves this thread to `cpu`.
fn go_to(cpu: usize) {
    // SAFETY: a set of zeroes is an empty one, and the call reads it.
    let done = unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(cpu, &mut set);
        libc::sched_setaffinity(0, size_of::<libc::cpu_set_t>(), &set)
    };
    assert_eq!(done, 0, "sched_setaffinity to {cpu}: {}", std::io::Error::last_os_error());
}

// ---- This CPU ----

struct Cpu {
    amd: bool,
    has_serialize: bool,
    /// `membarrier` can serialize.
    sync_core: bool,
    /// Those that this process may use.
    numbers: Vec<usize>,
}

impl Cpu {
    fn new() -> Cpu {
        let vendor = __cpuid(0);
        // SAFETY: a set of zeroes is an empty one, and the call fills it.
        let numbers = unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            assert_eq!(libc::sched_getaffinity(0, size_of::<libc::cpu_set_t>(), &mut set), 0, "sched_getaffinity");
            (0..libc::CPU_SETSIZE as usize).filter(|&n| libc::CPU_ISSET(n, &set)).collect()
        };
        Cpu {
            // "AuthenticAMD".
            amd: vendor.ebx == u32::from_le_bytes(*b"Auth") && vendor.ecx == u32::from_le_bytes(*b"cAMD"),
            // CPUID.(EAX=7,ECX=0):EDX bit 14 (SDM volume 2A, table 3-17).
            has_serialize: vendor.eax >= 7 && __cpuid_count(7, 0).edx & 1 << 14 != 0,
            sync_core: membarrier(libc::MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED_SYNC_CORE),
            numbers,
        }
    }

    /// Those that the CPU has.
    fn barriers(&self) -> Vec<Barrier> {
        (NONE..=if self.has_serialize { SERIALIZE } else { IRETQ }).collect()
    }

    /// Whether its manual says that it serializes.
    fn serializes(&self, b: Barrier) -> bool {
        matches!(b, CPUID | IRETQ | SERIALIZE) || b == MFENCE && self.amd
    }

    /// The one to use.
    fn best(&self) -> Barrier {
        match self {
            _ if self.has_serialize => SERIALIZE,
            _ if self.amd => MFENCE,
            _ => IRETQ,
        }
    }

    /// How many runners there is room for beside `others`.
    fn runners(&self, others: usize) -> usize {
        self.numbers.len().saturating_sub(others).clamp(1, 3)
    }

    /// A CPU for each thread, as long as there are enough.
    fn pin(&self, thread: usize) {
        go_to(self.numbers[thread % self.numbers.len()]);
    }
}

// ---- Code ----

/// Memory written through one address and run through another.
struct Code {
    writable: *mut u8,
    runnable: *mut u8,
    len: usize,
}

// SAFETY: two addresses and a length. All stores are atomic.
unsafe impl Sync for Code {}

/// `nop; mov register, value`, with the value in the upper 4 bytes. The registers are those of [`call`].
fn mov(register: usize, value: u32) -> u64 {
    let opcode = 0xb8 + [0, 1, 2, 6][register];
    u64::from(value) << 32 | u64::from(u32::from_le_bytes([0x0f, 0x1f, 0x00, opcode]))
}

/// `nop; jmp to`, for a place `at`, with the displacement in the upper 4 bytes.
fn jmp(at: u32, to: u32) -> u64 {
    u64::from(displacement(at, to)) << 32 | u64::from(u32::from_le_bytes([0x0f, 0x1f, 0x00, 0xe9]))
}

fn displacement(at: u32, to: u32) -> u32 {
    to.wrapping_sub(at + 8)
}

const RET: u64 = u64::from_le_bytes([0xc3, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc]);
const NOP: u64 = u64::from_le_bytes([0x0f, 0x1f, 0x84, 0, 0, 0, 0, 0]);

impl Code {
    fn new(len: usize) -> Code {
        let memfd = |flags| {
            // SAFETY: the name is NUL-terminated.
            let fd = unsafe { libc::memfd_create(c"simee-serialize-test".as_ptr(), flags | libc::MFD_CLOEXEC) };
            // SAFETY: a descriptor that this just made, owned by nobody else.
            (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
        };
        // Kernels before 6.3 don't know the flag.
        let file = memfd(libc::MFD_EXEC).or_else(|| memfd(0)).expect("memfd_create");
        // SAFETY: a system call on a descriptor that is open.
        assert_eq!(unsafe { libc::ftruncate(file.as_raw_fd(), len as libc::off_t) }, 0, "ftruncate");
        let map = |prot| {
            // SAFETY: a new mapping at an address that the kernel picks.
            let at = unsafe { libc::mmap(std::ptr::null_mut(), len, prot, libc::MAP_SHARED, file.as_raw_fd(), 0) };
            assert_ne!(at, libc::MAP_FAILED, "mmap: {}", std::io::Error::last_os_error());
            at.cast()
        };
        Code { writable: map(libc::PROT_READ | libc::PROT_WRITE), runnable: map(libc::PROT_READ | libc::PROT_EXEC), len }
    }

    /// Stores 8 bytes of code. Release keeps the compiler from changing the order; the CPU stores in order anyway.
    fn put(&self, at: u32, piece: u64) {
        assert!(at.is_multiple_of(8) && at as usize + 8 <= self.len);
        // SAFETY: aligned, in the mapping, and only ever stored to atomically.
        unsafe { AtomicU64::from_ptr(self.writable.add(at as usize).cast()) }.store(piece, Release);
    }

    /// Stores the 4-byte operand of the piece at `at`, which may be running.
    fn put_operand(&self, at: u32, operand: u32) {
        assert!(at.is_multiple_of(8) && at as usize + 8 <= self.len);
        // SAFETY: as in `put`.
        unsafe { AtomicU32::from_ptr(self.writable.add(at as usize + 4).cast()) }.store(operand, Release);
    }

    /// Runs the code at `at`, and answers eax, ecx, edx and esi.
    ///
    /// rax points to `scratch`: memory that was never written is a row of `add [rax], al`.
    #[inline(always)]
    fn call(&self, at: u32, scratch: &mut u64) -> [u32; 4] {
        debug_assert!((at as usize) < self.len);
        let (a, c, d, s): (u64, u32, u32, u32);
        // SAFETY: only pieces of code from this file are there, or zeroes with some of them behind. They change these registers, the
        // flags and `scratch`, and return.
        unsafe {
            asm!("call {to}", to = in(reg) self.runnable.add(at as usize), inout("rax") std::ptr::from_mut(scratch) => a,
                 out("ecx") c, out("edx") d, out("esi") s);
        }
        [a as u32, c, d, s]
    }
}

impl Drop for Code {
    fn drop(&mut self) {
        // SAFETY: the two mappings, which nothing uses any more.
        unsafe {
            libc::munmap(self.writable.cast(), self.len);
            libc::munmap(self.runnable.cast(), self.len);
        }
    }
}

/// Code that returns its version in four registers.
#[derive(Clone, Copy)]
enum Body {
    /// In one cache line.
    Line,
    /// Each in a line of its own.
    Lines,
}

impl Body {
    fn place(self, n: u32) -> u32 {
        match self {
            Body::Line => 8 * n,
            Body::Lines => 64 * n,
        }
    }

    /// Stores all of it. The registers are in another order when `turned`, so that not only operands differ.
    fn put(self, code: &Code, at: u32, version: u32, turned: bool) {
        let end = self.place(3) + 8;
        for offset in (0..end).step_by(8) {
            let piece = match offset / self.place(1) {
                n if offset % self.place(1) == 0 => mov(if turned { 3 - n } else { n } as usize, version),
                _ => NOP,
            };
            code.put(at + offset, piece);
        }
        code.put(at + end, RET);
    }

    /// Stores another version where the first may be running.
    fn renew(self, code: &Code, at: u32, version: u32) {
        for n in 0..4 {
            code.put_operand(at + self.place(n), version);
        }
    }
}

// ---- The race ----

/// Something in cache lines of its own.
#[repr(align(128))]
#[derive(Default)]
struct Alone<T>(T);

/// What the threads share.
#[derive(Default)]
struct Shared {
    /// The newest version, and where its code is: what a table of blocks would answer.
    found: Alone<AtomicU64>,
    /// The newest version whose code is stored, as the writer says.
    stored: Alone<AtomicU32>,
    /// How many link barriers were begun.
    barriers: Alone<AtomicU32>,
    /// The version that each runner loaded last: it is done with all code from before that.
    seen: [Alone<AtomicU32>; 3],
    /// The time at which the writing of a version began, by its last 4 bits.
    began: Alone<[AtomicU64; 16]>,
    stop: Alone<AtomicBool>,
}

fn is_before(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

impl Shared {
    fn publish(&self, version: u32, at: u32) {
        self.found.0.store(u64::from(version) << 32 | u64::from(at), Release);
    }

    fn begin(&self, version: u32) {
        self.began.0[version as usize % 16].store(tsc(), Release);
    }

    fn stopped(&self) -> bool {
        self.stop.0.load(Relaxed)
    }

    /// Waits for `f`. False when the time is over.
    fn wait(&self, f: impl Fn() -> bool) -> bool {
        let mut turns = 0u32;
        while !f() {
            if self.stopped() {
                return false;
            }
            turns += 1;
            // Whoever is waited for may need this CPU.
            if turns.is_multiple_of(4096) { thread::yield_now() } else { spin_loop() }
        }
        true
    }

    /// Waits until the runners are done with what was before `version`.
    fn all_saw(&self, runners: usize, version: u32) -> bool {
        self.wait(|| self.seen[..runners].iter().all(|s| !is_before(s.0.load(Acquire), version)))
    }
}

/// Waits for up to `most` cycles, so that the writer meets the runners everywhere in their loops.
struct Pause(u64);

impl Pause {
    fn cycles(&mut self, most: u64) {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        let (start, length) = (tsc(), self.0 % most);
        while tsc().wrapping_sub(start) < length {}
    }
}

#[derive(Clone, Copy, Default)]
struct Tally {
    runs: u64,
    rewrites: u64,
    /// Runs that were a runner's first with a version.
    first: u64,
    /// Of these, the ones that a protection is about. The code was written after the run began: its fetch goes ahead of the load. In
    /// [`counted`], the runner went in without serializing; in [`moved`], the CPU had run older code and nothing here serialized it since.
    close: u64,
    /// The code was newer than the version loaded before: it changed on the way.
    newer: u64,
    stale: u64,
    /// Not stale code, but an old link to code that is still right.
    old_link: u64,
}

impl Tally {
    fn add(&mut self, o: Tally) {
        self.runs += o.runs;
        self.rewrites += o.rewrites;
        self.first += o.first;
        self.close += o.close;
        self.newer += o.newer;
        self.stale += o.stale;
        self.old_link += o.old_link;
    }

    fn count(&mut self, seen: u32, returned: &[u32]) {
        self.runs += 1;
        self.stale += u64::from(returned.iter().any(|&v| is_before(v, seen)));
        self.newer += u64::from(returned.iter().any(|&v| is_before(seen, v)));
    }
}

/// Runs the threads for `time`, and adds up what they counted.
fn race(shared: &Shared, time: Duration, threads: Vec<Box<dyn FnOnce() -> Tally + Send + '_>>) -> Tally {
    let mut all = Tally::default();
    thread::scope(|s| {
        let threads: Vec<_> = threads.into_iter().map(|f| s.spawn(f)).collect();
        let end = Instant::now() + time;
        // Some end early, when there is no more memory.
        while Instant::now() < end && !threads.iter().any(|t| t.is_finished()) {
            thread::sleep(Duration::from_millis(1).min(time));
        }
        shared.stop.0.store(true, SeqCst);
        for t in threads {
            all.add(t.join().expect("a thread of the test"));
        }
    });
    all
}

/// Finds the newest code and runs it, again and again.
struct Runner<'a> {
    shared: &'a Shared,
    code: &'a Code,
    me: usize,
    /// How many registers have the version.
    values: usize,
    /// Runs the first block of the newest one's 128 bytes before it.
    neighbor: bool,
    /// The number of bodies behind a link. Something so old was reached by a new link.
    links: u32,
}

impl Runner<'_> {
    fn run<const B: Barrier, const LATE: bool>(self) -> Tally {
        let (shared, code) = (self.shared, self.code);
        let (mut t, mut last, mut scratch) = (Tally::default(), 0, 0);
        let mut line = load(&shared.found.0, 0) as u32 & !127;
        while !shared.stopped() {
            if self.neighbor {
                code.call(line, &mut scratch);
            }
            let start = tsc();
            let found = load(&shared.found.0, zero::<LATE>());
            barrier::<B>();
            let returned = code.call(found as u32, &mut scratch);

            let seen = (found >> 32) as u32;
            shared.seen[self.me].0.store(seen, Release);
            line = found as u32 & !127;
            if self.links != 0 && is_before(returned[0], seen) && seen.wrapping_sub(returned[0]) < self.links - 2 {
                t.runs += 1;
                t.old_link += 1;
            } else {
                t.count(seen, &returned[..self.values]);
            }
            if seen != last {
                t.first += 1;
                t.close += u64::from(shared.began.0[seen as usize % 16].load(Acquire) > start);
                last = seen;
            }
        }
        t
    }
}

type Thread<'a> = Box<dyn FnOnce() -> Tally + Send + 'a>;

/// Threads that run what `runner` answers, on CPUs from `first` on.
fn runners<'a>(cpu: &'a Cpu, first: usize, b: Barrier, late: bool, runner: impl Fn(usize) -> Runner<'a>) -> Vec<Thread<'a>> {
    let start = |me| {
        let r = runner(me);
        Box::new(move || {
            cpu.pin(first + me);
            with!(b, late, find_and_run(r))
        }) as Thread<'a>
    };
    (0..cpu.runners(first)).map(start).collect()
}

fn find_and_run<const B: Barrier, const LATE: bool>(r: Runner<'_>) -> Tally {
    r.run::<B, LATE>()
}

/// A slot rewritten in place while it is run. `early` publishes a version before its code is there, which must show.
fn slot(cpu: &Cpu, time: Duration, body: Body, b: Barrier, late: bool, early: bool) -> Tally {
    let (code, shared) = (&Code::new(4096), &Shared::default());
    body.put(code, 0, 1, false);
    shared.publish(1, 0);
    let mut threads = runners(cpu, 1, b, late, |me| Runner { shared, code, me, values: 4, neighbor: false, links: 0 });
    threads.push(Box::new(move || {
        cpu.pin(0);
        let (mut pause, mut version) = (Pause(0x9e37_79b9_7f4a_7c15), 1u32);
        while !shared.stopped() {
            pause.cycles(3000);
            version = version.wrapping_add(1);
            shared.begin(version);
            if early {
                shared.publish(version, 0);
                pause.cycles(1000);
            }
            body.renew(code, 0, version);
            shared.publish(version, 0);
        }
        Tally { rewrites: version.into(), ..Tally::default() }
    }));
    race(shared, time, threads)
}

/// A thread that writes a slot and runs it right away, as a vCPU does with a block that it translated.
fn own<const B: Barrier, const LATE: bool>(shared: &Shared, code: &Code, body: Body) -> Tally {
    let (mut t, mut version, mut scratch) = (Tally::default(), 1u32, 0);
    body.put(code, 0, version, false);
    while !shared.stopped() {
        version = version.wrapping_add(1);
        body.renew(code, 0, version);
        barrier::<B>();
        t.count(version, &code.call(0, &mut scratch));
    }
    Tally { rewrites: t.runs, first: t.runs, close: t.runs, ..t }
}

fn written_and_run(cpu: &Cpu, time: Duration, body: Body, b: Barrier) -> Tally {
    let shared = &Shared::default();
    let thread = |me| {
        Box::new(move || {
            cpu.pin(me);
            let code = &Code::new(4096);
            with!(b, false, own(shared, code, body))
        }) as Thread
    };
    race(shared, time, (0..cpu.runners(0)).map(thread).collect())
}

/// Two slots in turn: all of a slot is written again, in another order, when nobody is in it any more.
fn reused(cpu: &Cpu, time: Duration, body: Body, b: Barrier, late: bool) -> Tally {
    let (code, shared) = (&Code::new(4096), &Shared::default());
    let place = |version: u32| version % 2 * 1024;
    body.put(code, place(0), 0, false);
    body.put(code, place(1), 1, false);
    shared.publish(1, place(1));
    let mut threads = runners(cpu, 1, b, late, |me| Runner { shared, code, me, values: 4, neighbor: false, links: 0 });
    let count = threads.len();
    threads.push(Box::new(move || {
        cpu.pin(0);
        let (mut pause, mut version) = (Pause(0x9e37_79b9_7f4a_7c15), 1u32);
        while shared.all_saw(count, version) {
            pause.cycles(1000);
            version = version.wrapping_add(1);
            shared.begin(version);
            body.put(code, place(version), version, version & 2 != 0);
            shared.publish(version, place(version));
        }
        Tally { rewrites: version.into(), ..Tally::default() }
    }));
    race(shared, time, threads)
}

/// Four blocks of 16 bytes to a cache line, written one after the other while the first is run. The line was never written before, or
/// held other blocks.
fn neighbors(cpu: &Cpu, time: Duration, fresh: bool, b: Barrier, late: bool) -> Tally {
    const LINES: u32 = 8;
    let len = if fresh { 16 << 20 } else { LINES as usize * 128 };
    let (mut all, end) = (Tally::default(), Instant::now() + time);
    while Instant::now() < end {
        let (code, shared) = (&Code::new(len), &Shared::default());
        // Behind each line there is another one, where whoever runs into the zeroes gets a version that is too old.
        let open = |line: u32| {
            code.put(line + 64, mov(0, 0));
            code.put(line + 72, RET);
        };
        let block = |at: u32, version: u32| {
            code.put(at, mov(0, version));
            code.put(at + 8, RET);
        };
        if !fresh {
            for line in 0..LINES {
                open(line * 128);
                (0..4).for_each(|n| block(line * 128 + n * 16, 0));
            }
        }
        open(0);
        block(0, 1);
        shared.publish(1, 0);
        let mut threads = runners(cpu, 1, b, late, |me| Runner { shared, code, me, values: 1, neighbor: true, links: 0 });
        let count = threads.len();
        threads.push(Box::new(move || {
            cpu.pin(0);
            let (mut pause, mut version) = (Pause(0x9e37_79b9_7f4a_7c15), 1u32);
            while !shared.stopped() {
                let (line, n) = (version / 4 * 128, version % 4);
                let line = if fresh { line } else { line % (LINES * 128) };
                if line as usize >= len {
                    break;
                }
                version += 1;
                // The line to be used again is one that everybody has left.
                if !fresh && n == 0 && !shared.all_saw(count, version.saturating_sub(4 * LINES - 4)) {
                    break;
                }
                pause.cycles(1500);
                shared.begin(version);
                if n == 0 && fresh {
                    open(line);
                }
                block(line + n * 16, version);
                shared.publish(version, line + n * 16);
            }
            Tally { rewrites: version.into(), ..Tally::default() }
        }));
        all.add(race(shared, end.saturating_duration_since(Instant::now()), threads));
    }
    all
}

/// How many bodies take turns behind a link. They are 16 bytes apart: the next one is in the line that is running, or right behind it.
const BODIES: u32 = 8;
const LINK: u32 = 1024;

fn body_of(version: u32) -> u32 {
    version % BODIES * 16
}

/// The code of a link and the bodies behind it, linked to version 1.
fn linked(code: &Code, shared: &Shared) {
    for version in 0..BODIES {
        code.put(body_of(version), mov(0, if version < 2 { version } else { version.wrapping_sub(BODIES) }));
        code.put(body_of(version) + 8, RET);
    }
    code.put(LINK, jmp(LINK, body_of(1)));
    shared.publish(1, LINK);
}

/// Stores the versions of a linked body and links to them, on one thread or on two. `barrier`: every CPU serializes in between.
fn link_writers<'a>(cpu: &'a Cpu, shared: &'a Shared, code: &'a Code, count: usize, two: bool, barrier: bool) -> Vec<Thread<'a>> {
    // A body is written again when the runners have seen one that is newer than the last to be there.
    let store = move |version: u32| {
        let free = shared.all_saw(count, version.saturating_sub(BODIES - 2));
        if free {
            shared.begin(version);
            code.put_operand(body_of(version), version);
        }
        free
    };
    let link = move |version: u32| {
        if barrier {
            shared.barriers.0.fetch_add(1, SeqCst);
            serialize_all();
        }
        code.put_operand(LINK, displacement(LINK, body_of(version)));
        shared.publish(version, LINK);
    };
    let linker = move || {
        cpu.pin(0);
        let (mut pause, mut version) = (Pause(0x9e37_79b9_7f4a_7c15), 1);
        loop {
            version += 1;
            if two {
                if !shared.wait(|| shared.stored.0.load(Acquire) == version) {
                    break;
                }
            } else {
                pause.cycles(1500);
                if !store(version) {
                    break;
                }
            }
            link(version);
        }
        Tally { rewrites: version.into(), ..Tally::default() }
    };
    let writer = move || {
        cpu.pin(1);
        let (mut pause, mut version) = (Pause(0x2545_f491_4f6c_dd1d), 1);
        while shared.wait(|| (shared.found.0.load(Acquire) >> 32) as u32 == version) {
            version += 1;
            pause.cycles(1500);
            if !store(version) {
                break;
            }
            shared.stored.0.store(version, Release);
        }
        Tally::default()
    };
    let mut threads: Vec<Thread<'a>> = vec![Box::new(linker)];
    if two {
        threads.push(Box::new(writer));
    }
    threads
}

/// A jump pointed to new code while it is run.
fn link(cpu: &Cpu, time: Duration, two: bool, barrier: bool, b: Barrier, late: bool) -> Tally {
    let (code, shared) = (&Code::new(4096), &Shared::default());
    linked(code, shared);
    let first = if two { 2 } else { 1 };
    let mut threads = runners(cpu, first, b, late, |me| Runner { shared, code, me, values: 1, neighbor: false, links: BODIES });
    threads.extend(link_writers(cpu, shared, code, threads.len(), two, barrier));
    race(shared, time, threads)
}

/// [`link`] with runners that go to another CPU after every few runs. `test`: they serialize when the CPU or the count of barriers is
/// another than the last time.
fn link_and_move(cpu: &Cpu, time: Duration, barrier: bool, test: bool) -> Tally {
    let (code, shared) = (&Code::new(4096), &Shared::default());
    linked(code, shared);
    let count = 2;
    let mut threads: Vec<Thread> = (0..count)
        .map(|me| {
            Box::new(move || {
                let (mut t, mut scratch, mut last, mut mark) = (Tally::default(), 0, 0, (0, -1));
                for n in 0.. {
                    if shared.stopped() {
                        break;
                    }
                    if n % 4 == 0 {
                        cpu.pin(1 + (me + n / 4) % (cpu.numbers.len() - 1));
                    }
                    let start = tsc();
                    let seen = (shared.found.0.load(Acquire) >> 32) as u32;
                    if test {
                        let barriers = shared.barriers.0.load(SeqCst);
                        if (barriers, cpu_number()) != mark {
                            barrier_of(cpu.best());
                            mark = (barriers, cpu_number());
                        }
                    }
                    let returned = code.call(LINK, &mut scratch)[0];
                    shared.seen[me].0.store(seen, Release);
                    if is_before(returned, seen) && seen.wrapping_sub(returned) < BODIES - 2 {
                        t.runs += 1;
                        t.old_link += 1;
                    } else {
                        t.count(seen, &[returned]);
                    }
                    if seen != last {
                        t.first += 1;
                        t.close += u64::from(shared.began.0[seen as usize % 16].load(Acquire) > start);
                        last = seen;
                    }
                }
                t
            }) as Thread
        })
        .collect();
    threads.extend(link_writers(cpu, shared, code, count, false, barrier));
    race(shared, time, threads)
}

const TARGET: u32 = 0;
const NOWHERE: u32 = 512;
/// In the version of a body that is somebody else's by now.
const REUSED: u32 = 1 << 31;

/// Runs a link that is taken away now and then. A runner answers each time, and must not get to the old target after its answer.
fn unlinked<const B: Barrier, const LATE: bool>(shared: &Shared, code: &Code, me: usize) -> Tally {
    let (mut t, mut last, mut scratch) = (Tally::default(), 0, 0);
    while !shared.stopped() {
        let start = tsc();
        let order = load(&shared.found.0, zero::<LATE>()) as u32;
        barrier::<B>();
        shared.seen[me].0.store(order, Release);
        let [version, target, ..] = code.call(LINK, &mut scratch);

        t.runs += 1;
        if target == 1 {
            t.stale += u64::from(version & REUSED != 0);
            t.old_link += u64::from(version & REUSED == 0 && version <= order);
            t.newer += u64::from(version & REUSED == 0 && version > order);
        }
        if order != last {
            t.first += 1;
            t.close += u64::from(shared.began.0[order as usize % 16].load(Acquire) > start);
            last = order;
        }
    }
    t
}

fn unlink(cpu: &Cpu, time: Duration, b: Barrier, late: bool) -> Tally {
    let (code, shared) = (&Code::new(4096), &Shared::default());
    for (at, target) in [(TARGET, 1), (NOWHERE, 0)] {
        code.put(at, mov(1, target));
        code.put(at + 8, mov(0, 0));
        code.put(at + 16, RET);
    }
    code.put(LINK, jmp(LINK, NOWHERE));
    let count = cpu.runners(1);
    let mut threads: Vec<Thread> = (0..count)
        .map(|me| {
            Box::new(move || {
                cpu.pin(1 + me);
                with!(b, late, unlinked(shared, code, me))
            }) as Thread
        })
        .collect();
    threads.push(Box::new(move || {
        cpu.pin(0);
        let (mut pause, mut version) = (Pause(0x9e37_79b9_7f4a_7c15), 0);
        while shared.all_saw(count, version) {
            // Everybody has answered: the target is free, and is used for something else. Then it is the target again.
            code.put_operand(TARGET + 8, version | REUSED);
            pause.cycles(1000);
            version += 1;
            code.put_operand(TARGET + 8, version);
            if cpu.sync_core && !cpu.amd {
                serialize_all();
            }
            code.put_operand(LINK, displacement(LINK, TARGET));
            pause.cycles(1500);
            shared.begin(version);
            code.put_operand(LINK, displacement(LINK, NOWHERE));
            shared.found.0.store(version.into(), Release);
        }
        Tally { rewrites: version.into(), ..Tally::default() }
    }));
    race(shared, time, threads)
}

/// What a runner's last serializing instruction was good for.
struct Mark {
    stored: u32,
    cpu: i32,
}

/// Code found by its number: a runner serializes when the number is after its mark. `count_first`: the writer says that the code is
/// stored before it is.
fn counted(cpu: &Cpu, time: Duration, count_first: bool) -> Tally {
    let (code, shared) = (&Code::new(4096), &Shared::default());
    Body::Line.put(code, 0, 1, false);
    shared.publish(1, 0);
    shared.stored.0.store(1, Release);
    let mut threads: Vec<Thread> = (0..cpu.runners(1))
        .map(|me| {
            Box::new(move || {
                cpu.pin(1 + me);
                let (mut t, mut last, mut scratch, mut mark) = (Tally::default(), 1, 0, 0);
                while !shared.stopped() {
                    let seen = (load(&shared.found.0, zero::<true>()) >> 32) as u32;
                    let serialize = is_before(mark, seen);
                    if serialize {
                        mark = shared.stored.0.load(Acquire);
                        barrier_of(cpu.best());
                    }
                    let returned = code.call(0, &mut scratch);
                    t.count(seen, &returned);
                    if seen != last {
                        t.first += 1;
                        t.close += u64::from(!serialize);
                        last = seen;
                    }
                }
                t
            }) as Thread
        })
        .collect();
    threads.push(Box::new(move || {
        cpu.pin(0);
        let (mut pause, mut version) = (Pause(0x9e37_79b9_7f4a_7c15), 1u32);
        while !shared.stopped() {
            version += 1;
            if count_first {
                shared.stored.0.store(version, Release);
            }
            pause.cycles(3000);
            Body::Line.renew(code, 0, version);
            shared.stored.0.store(version, Release);
            shared.publish(version, 0);
        }
        Tally { rewrites: version.into(), ..Tally::default() }
    }));
    race(shared, time, threads)
}

#[derive(Clone, Copy, PartialEq)]
enum Test {
    /// The CPU's number is read after the serializing instruction, and compared on the next entry.
    Right,
    /// It isn't compared.
    NoCpu,
    /// It is read before the instruction, and the thread is moved in between.
    ReadBefore,
    /// Nothing ever serializes.
    Nothing,
}

/// A thread that goes to and fro between two CPUs, both of which ran the code before the one rewrite of each round.
///
/// `busy`: other threads of this process run the code on the two CPUs whenever this one isn't there, so that the switch is
/// between threads of one process. Otherwise the CPU was idle.
fn moved(cpu: &Cpu, time: Duration, test: Test, busy: bool) -> Tally {
    let (code, shared) = (&Code::new(4096), &Shared::default());
    let (wanted, hold) = (&Alone(AtomicU32::new(1)), &Alone(AtomicBool::new(false)));
    Body::Line.put(code, 0, 1, false);
    shared.publish(1, 0);
    shared.stored.0.store(1, Release);
    let cpus = [cpu.numbers[1], cpu.numbers[2]];
    let mut threads: Vec<Thread> = vec![Box::new(move || {
        cpu.pin(0);
        let mut version = 1;
        while shared.wait(|| wanted.0.load(Acquire) != version) {
            version += 1;
            Body::Line.renew(code, 0, version);
            shared.stored.0.store(version, Release);
            shared.publish(version, 0);
        }
        Tally { rewrites: version.into(), ..Tally::default() }
    })];
    threads.push(Box::new(move || {
        let (mut t, mut scratch, mut mark, mut here) = (Tally::default(), 0, Mark { stored: 0, cpu: -1 }, 0);
        // What each of the two CPUs ran last, and what was stored when it last serialized, as far as this thread knows.
        let (mut ran, mut serialized, mut last) = ([1; 2], [0; 2], 1);
        go_to(cpus[here]);
        'rounds: loop {
            hold.0.store(true, SeqCst);
            let version = wanted.0.fetch_add(1, SeqCst) + 1;
            if !shared.wait(|| (shared.found.0.load(Acquire) >> 32) as u32 == version) {
                break 'rounds;
            }
            // On this CPU, and then on the other.
            for again in [false, true] {
                if again {
                    here = 1 - here;
                    go_to(cpus[here]);
                }
                let seen = (shared.found.0.load(Acquire) >> 32) as u32;
                if test != Test::Nothing && (is_before(mark.stored, seen) || test != Test::NoCpu && cpu_number() != mark.cpu) {
                    let (stored, before) = (shared.stored.0.load(Acquire), cpu_number());
                    if test == Test::ReadBefore {
                        go_to(cpus[1 - here]);
                    }
                    barrier_of(cpu.best());
                    let after = cpu_number();
                    serialized[usize::from(after == cpus[1] as i32)] = stored;
                    if test == Test::ReadBefore {
                        go_to(cpus[here]);
                    }
                    mark = Mark { stored, cpu: if test == Test::ReadBefore { before } else { after } };
                }
                let returned = code.call(0, &mut scratch);
                t.count(seen, &returned);
                t.close += u64::from(is_before(ran[here], seen) && is_before(serialized[here], seen));
                t.first += u64::from(seen != last);
                (ran[here], last) = (returned[0], seen);
            }
            hold.0.store(false, SeqCst);
        }
        t
    }));
    if busy {
        threads.extend(cpus.map(|number| {
            Box::new(move || {
                go_to(number);
                let mut scratch = 0;
                while !shared.stopped() {
                    for _ in 0..16 {
                        if !hold.0.load(Acquire) {
                            code.call(0, &mut scratch);
                        }
                    }
                    thread::yield_now();
                }
                Tally::default()
            }) as Thread
        }));
    }
    race(shared, time, threads)
}

// ---- What the instructions cost ----

/// Cycles and nanoseconds of `f`: the median of 15 rounds. A cycle is one of a chain of additions.
fn cost(what: &str, n: u32, mut f: impl FnMut()) {
    let mut rounds: Vec<(f64, f64)> = (0..15)
        .map(|_| {
            let start = Instant::now();
            // SAFETY: registers only.
            unsafe {
                asm!("2:", ".rept 100", "add {a}, {b}", ".endr", "dec {n}", "jnz 2b",
                     n = inout(reg) 20_000u64 => _, a = inout(reg) 0u64 => _, b = in(reg) 1u64, options(nomem, nostack));
            }
            let cycle = start.elapsed().as_nanos() as f64 / 2_000_000.0;
            let start = Instant::now();
            (0..n).for_each(|_| f());
            let each = start.elapsed().as_nanos() as f64 / f64::from(n);
            (each, each / cycle)
        })
        .collect();
    rounds.sort_by(|a, b| a.0.total_cmp(&b.0));
    println!("cost|{what}|{:.1} ns|{:.0} cycles|{:.1} to {:.1} ns", rounds[7].0, rounds[7].1, rounds[0].0, rounds[14].0);
}

fn costs(cpu: &Cpu, n: u32) {
    let store = AtomicU64::new(0);
    cpu.pin(0);
    cost("an empty loop", n, || _ = std::hint::black_box(0));
    for b in cpu.barriers().into_iter().skip(1) {
        cost(BARRIERS[b], n, || barrier_of(std::hint::black_box(b)));
        cost(&format!("a store and {}", BARRIERS[b]), n, || {
            store.store(1, Relaxed);
            barrier_of(std::hint::black_box(b));
        });
    }
    cost("sched_getcpu", n, || _ = std::hint::black_box(cpu_number()));
    cost("sched_getaffinity, a system call", n / 8, || {
        // SAFETY: a set of zeroes, which the call fills.
        unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            libc::sched_getaffinity(0, size_of::<libc::cpu_set_t>(), &mut set);
        }
    });
    // A late load, a slot, and both: the CPU ran the slot before it had the load if both take as long as the load alone.
    let (code, mut scratch) = (Code::new(4096), 0);
    Body::Lines.put(&code, 0, 1, false);
    cost("lfence, late load", n, || {
        barrier::<LFENCE>();
        std::hint::black_box(load(&store, zero::<true>()));
    });
    cost("lfence, load, slot of 4 lines", n, || {
        barrier::<LFENCE>();
        std::hint::black_box(load(&store, zero::<false>()));
        code.call(0, &mut scratch);
    });
    cost("lfence, late load, slot of 4 lines", n, || {
        barrier::<LFENCE>();
        std::hint::black_box(load(&store, zero::<true>()));
        code.call(0, &mut scratch);
    });
    if !cpu.sync_core {
        return;
    }
    for others in 0..cpu.numbers.len().min(4) {
        let stop = &AtomicBool::new(false);
        let ready = &AtomicU32::new(0);
        thread::scope(|s| {
            for other in 1..=others {
                s.spawn(move || {
                    cpu.pin(other);
                    ready.fetch_add(1, SeqCst);
                    while !stop.load(Relaxed) {
                        spin_loop();
                    }
                });
            }
            while ready.load(SeqCst) < others as u32 {
                thread::yield_now();
            }
            cost(&format!("membarrier, {others} other threads running"), n / 16, serialize_all);
            stop.store(true, SeqCst);
        });
    }
}

// ---- All of it ----

/// Runs every case for `time` each.
fn everything(time: Duration) {
    let cpu = &Cpu::new();
    println!(
        "{} CPUs, {}, SERIALIZE {}, membarrier {}, {time:?} each",
        cpu.numbers.len(),
        if cpu.amd { "AMD" } else { "not AMD" },
        cpu.has_serialize,
        cpu.sync_core
    );
    println!("row|case|left out or used|must be 0|runs|rewrites|first runs|close|newer|stale|old link");
    let mut wrong = Vec::new();
    // `must` is about stale code, `link_must` about old links too.
    let mut row = |case: &str, how: &str, must: bool, link_must: bool, t: Tally| {
        println!(
            "row|{case}|{how}|{}|{}|{}|{}|{}|{}|{}|{}",
            if must { "yes" } else { "no" },
            t.runs,
            t.rewrites,
            t.first,
            t.close,
            t.newer,
            t.stale,
            t.old_link
        );
        if must && t.stale != 0 || link_must && t.old_link != 0 {
            wrong.push(format!("{case}, {how}: {} stale, {} old links in {} runs", t.stale, t.old_link, t.runs));
        }
    };
    for b in cpu.barriers() {
        for (body, lines) in [(Body::Line, "1 line"), (Body::Lines, "4 lines")] {
            let must = cpu.serializes(b);
            row(&format!("0 written and run by one thread, {lines}"), BARRIERS[b], must, must, written_and_run(cpu, time, body, b));
        }
    }
    let loads = [(false, ""), (true, ", late load")];

    if cpu.numbers.len() > 1 {
        // On a busy host the two threads may not have run at the same time yet.
        let begun = Instant::now();
        let t = loop {
            let t = slot(cpu, time, Body::Line, cpu.best(), false, true);
            if t.stale > 0 || begun.elapsed() > Duration::from_secs(10) {
                break t;
            }
        };
        row("control: published before it is written", BARRIERS[cpu.best()], false, false, t);
        assert!(t.stale > 0, "stale code isn't noticed");
    }
    for (late, load) in loads {
        for b in cpu.barriers() {
            let (name, must) = (BARRIERS[b], cpu.serializes(b));
            for (body, lines) in [(Body::Line, "1 line"), (Body::Lines, "4 lines")] {
                row(&format!("1 slot rewritten in place, {lines}{load}"), name, must, must, slot(cpu, time, body, b, late, false));
            }
            row(&format!("1 slot reused, 4 lines{load}"), name, must, must, reused(cpu, time, Body::Lines, b, late));
            row(&format!("2 neighbor in used memory{load}"), name, must, must, neighbors(cpu, time, false, b, late));
            row(&format!("2 neighbor in fresh memory{load}"), name, must, must, neighbors(cpu, time, true, b, late));
            row(&format!("3 link taken away{load}"), name, must, must, unlink(cpu, time, b, late));
        }
        for (two, threads) in [(false, "1 thread"), (true, "2 threads")] {
            if cpu.numbers.len() < 3 && two {
                continue;
            }
            let case = format!("3 link to new code, {threads}{load}");
            // On AMD a link stored after the code needs nothing (APM volume 2, 7.6.1). An old link may be followed for a while.
            row(&case, "no barrier", cpu.amd, false, link(cpu, time, two, false, NONE, late));
            if cpu.sync_core {
                row(&case, "membarrier", true, false, link(cpu, time, two, true, NONE, late));
            }
            row(&case, "no barrier, runners serialize", true, true, link(cpu, time, two, false, cpu.best(), late));
        }
    }
    row("order: code, then count", "all protections", true, true, counted(cpu, time, false));
    row("order: code, then count", "count first", false, false, counted(cpu, time, true));
    if cpu.numbers.len() < 3 {
        println!("3 CPUs are needed for threads that move");
    } else {
        for (busy, switch) in [(false, "from an idle CPU"), (true, "from a sibling")] {
            let case = format!("4 moved thread, {switch}");
            row(&case, "all protections", true, true, moved(cpu, time, Test::Right, busy));
            row(&case, "no CPU test", false, false, moved(cpu, time, Test::NoCpu, busy));
            row(&case, "CPU read before serializing", false, false, moved(cpu, time, Test::ReadBefore, busy));
            row(&case, "nothing serializes", false, false, moved(cpu, time, Test::Nothing, busy));
        }
        let barrier = cpu.sync_core && !cpu.amd;
        let case = "4 moved thread and a link";
        row(case, "all protections", barrier || cpu.amd, false, link_and_move(cpu, time, barrier, true));
        row(case, "no entry test", false, false, link_and_move(cpu, time, barrier, false));
        row(case, "no entry test, no barrier", false, false, link_and_move(cpu, time, false, false));
    }
    assert!(wrong.is_empty(), "stale code with every protection:\n{}", wrong.join("\n"));
}

#[test]
fn no_stale_code() {
    let full = std::env::var("SIMEE_X86_FULL").is_ok_and(|n| n != "0");
    let ms = std::env::var("EMU_X86_SERIALIZE_MS").ok().map(|ms| ms.parse().expect("EMU_X86_SERIALIZE_MS is a number"));
    everything(Duration::from_millis(ms.unwrap_or(if full { 5000 } else { 25 })));
}

#[test]
#[ignore = "a measurement"]
fn speed_of_serializing() {
    costs(&Cpu::new(), 100_000);
}
