//! Where the vCPUs' time goes, against what the guest reads on its TSC and what the test measures around it.

mod rig;

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use emu_hvf::GuestRam;
use iced_x86::code_asm::*;
use rig::*;
use simee_emu_x86soft::{Clock, Engine, Message, Part, tsc_hz};

const VECTOR: u8 = 0x41;
const HELD: Duration = Duration::from_millis(200);

/// [`HELD`] on the TSC.
fn held() -> u32 {
    (tsc_hz() / 5) as u32
}

/// Counts of the TSC that a guest left in memory. Its rate was measured, and may be off by a little.
fn time(g: &Guest, at: u64) -> Duration {
    Duration::from_secs_f64(g.peek(at) as f64 / tsc_hz() as f64)
}

/// `time` by the TSC, as the longest it may have been.
fn at_most(time: Duration) -> Duration {
    time.mul_f64(1.01)
}

/// Leaves the time since `since` at `at`. Changes rax and rdx.
fn leave_since(a: &mut CodeAssembler, since: AsmRegister64, at: u64) -> Result<(), IcedError> {
    now(a)?;
    a.sub(rax, since)?;
    a.mov(qword_ptr(at), rax)
}

/// The guest halts until the test sends it an interrupt, and the test looks on.
#[test]
fn a_halt_is_as_long_as_the_guest_and_the_test_find_it() {
    let (halt, all) = (word(0), word(1));
    let code = assemble(64, CODE, |a| {
        let (mut handler, mut over) = (a.create_label(), a.create_label());
        now(a)?;
        a.mov(r12, rax)?;
        a.jmp(over)?;
        a.set_label(&mut handler)?;
        eoi(a)?;
        a.iretq()?;
        a.set_label(&mut over)?;
        gate(a, VECTOR, handler, 0)?;
        apic_on(a)?;
        delay(a, held())?;
        now(a)?;
        a.mov(r13, rax)?;
        a.sti()?;
        a.hlt()?;
        leave_since(a, r13, halt)?;
        say(a, eax)?;
        let mut wait = a.create_label();
        a.set_label(&mut wait)?;
        a.mov(edx, TOLD)?;
        a.in_(al, dx)?;
        a.test(al, al)?;
        a.jz(wait)?;
        leave_since(a, r12, all)?;
        exit(a)
    });
    for engine in engines() {
        let g = Guest::new(engine, &code);
        let halted = || g.machine.counters(0).spent.on(Part::Halted);
        let mut slept = Duration::ZERO;
        let begin = Instant::now();
        g.run_beside(|| {
            while halted().times == 0 {
                assert!(begin.elapsed() < g.patience, "it never halts");
                std::thread::sleep(Duration::from_millis(1));
            }
            let (before, from) = (halted().time(), Instant::now());
            std::thread::sleep(HELD);
            slept = from.elapsed();
            assert!(halted().time() - before >= slept, "it is still in there");
            let message = Message { vector: VECTOR, dest: 0, logical: false, delivery: 0, level: false };
            assert!(g.machine.interrupt(message));
            while g.ports.said.lock().expect("no panic").is_empty() {
                assert!(begin.elapsed() < g.patience, "it never wakes");
                std::thread::sleep(Duration::from_millis(1));
            }
            let (before, rest) = (halted(), g.machine.counters(0).spent.on(Part::Rest));
            std::thread::sleep(HELD / 4);
            assert_eq!(halted(), before, "it runs");
            assert!(g.machine.counters(0).spent.on(Part::Rest).time() - rest.time() >= HELD / 4);
            g.ports.told.store(1, Ordering::SeqCst);
        });
        let outside = begin.elapsed();
        let spent = g.machine.counters(0).spent;
        println!("{engine:?}: {spent}, of {outside:?}");
        let halted = spent.on(Part::Halted).time();
        assert!(slept <= halted && halted <= at_most(time(&g, halt)), "{engine:?}: {slept:?}, {:?}, {spent}", time(&g, halt));
        assert!(time(&g, all) <= at_most(spent.all()) && spent.all() <= outside, "{engine:?}: {:?}, {outside:?}, {spent}", time(&g, all));
        assert_eq!(g.machine.counters(0).spent.all(), spent.all(), "it is over");
    }
}

#[test]
fn a_vcpu_that_nobody_starts_is_not_in_hlt() {
    let code = assemble(64, CODE, |a| {
        delay(a, held())?;
        exit(a)
    });
    for engine in engines() {
        let g = Guest::with(engine, Size::cpus(2), &code);
        g.run();
        let [first, other] = [0, 1].map(|cpu| g.machine.counters(cpu).spent);
        println!("{engine:?}: {first}; {other}");
        // The thread may begin a little after the first one's.
        assert!(other.on(Part::Unstarted).time() >= HELD / 2 && other.on(Part::Halted).times == 0, "{engine:?}: {other}");
        assert!(other.on(Part::Rest).time() < HELD / 2, "{engine:?}: {other}");
        assert!(first.on(Part::Spinning).times > 0 && first.on(Part::Unstarted).times == 0, "{engine:?}: {first}");
    }
}

/// Sleeps for [`HELD`] in the guest, once, when a word of its memory is 1, and makes it 2 before.
struct Slow {
    begin: Instant,
    ram: OnceLock<Arc<GuestRam>>,
    slept: Mutex<Duration>,
}

const HOLD: u64 = word(0);

impl Clock for Slow {
    fn now(&self) -> Option<u64> {
        if let Some(ram) = self.ram.get() {
            let mut hold = [0; 4];
            ram.read(HOLD, &mut hold).expect("in RAM");
            if u32::from_le_bytes(hold) == 1 {
                ram.write(HOLD, &2u32.to_le_bytes()).expect("in RAM");
                let from = Instant::now();
                std::thread::sleep(HELD);
                *self.slept.lock().expect("no panic") = from.elapsed();
            }
        }
        Some((self.begin.elapsed().as_nanos() * u128::from(tsc_hz()) / 1_000_000_000) as u64)
    }
}

/// The second vCPU stays inside, in an `rdtsc`, while the first needs it out.
#[test]
fn a_vcpu_that_holds_up_another_shows_in_what_that_one_waited_for() {
    const FUNCTION: u64 = 0x20_0000;
    let (wait, all) = (word(1), word(2));
    let translates = |&(engine, part): &(Engine, Part)| engine == Engine::Translate || part == Part::Exclusive;
    for (engine, part) in engines().into_iter().flat_map(|e| [(e, Part::Exclusive), (e, Part::Grace)]).filter(translates) {
        let code = assemble(64, CODE, |a| {
            let mut other = a.create_label();
            now(a)?;
            a.mov(r12, rax)?;
            bring_up(a, 2)?;
            a.test(r15, r15)?;
            a.jnz(other)?;
            a.mov(ebx, FUNCTION as u32)?;
            for _ in 0..3 {
                a.call(rbx)?;
            }
            delay(a, held())?;
            meet(a, word(3), 2)?;
            wait_for(a, HOLD, 2)?;
            now(a)?;
            a.mov(r13, rax)?;
            if part == Part::Exclusive {
                // Over the end of a cache line.
                a.lock().inc(dword_ptr(word(8) + 62))?;
            } else {
                // The block made from it has to go.
                a.mov(byte_ptr(rbx), 0x90)?;
            }
            leave_since(a, r13, wait)?;
            leave_since(a, r12, all)?;
            finish(a, 2)?;
            a.set_label(&mut other)?;
            meet(a, word(3), 2)?;
            a.mov(dword_ptr(HOLD), 1)?;
            a.rdtsc()?;
            finish(a, 2)
        });
        let clock = Arc::new(Slow { begin: Instant::now(), ram: OnceLock::new(), slept: Mutex::default() });
        let g = Guest::with_all(engine, Size::cpus(2), &code, clock.clone());
        // nop; ret
        g.ram.write(FUNCTION, &[0x90, 0xc3]).expect("in RAM");
        assert!(clock.ram.set(g.ram.clone()).is_ok());
        let begin = Instant::now();
        g.run();
        let outside = begin.elapsed();
        let [first, other] = [0, 1].map(|cpu| g.machine.counters(cpu).spent);
        println!("{engine:?}, {part:?}: {first}; {other}");
        let (waited, wait, all) = (first.on(part), time(&g, wait), time(&g, all));
        assert!(wait >= HELD / 2, "{engine:?}: the first came too late to wait: {wait:?}");
        assert!(waited.times > 0 && waited.time() >= wait / 2, "{engine:?}, {part:?}: {wait:?}, {first}");
        // The rest of its time it did other things.
        assert!(waited.time() <= at_most(all) - HELD / 2, "{engine:?}, {part:?}: {all:?}, {first}");
        for not in [Part::Grace, Part::Exclusive, Part::Parked, Part::Lock, Part::Serialize].into_iter().filter(|p| *p != part) {
            assert!(first.on(not).time() < wait / 2, "{engine:?}: {not:?} for {part:?}: {first}");
        }
        assert!(all <= at_most(first.all()) && first.all() <= outside, "{engine:?}: {all:?}, {outside:?}, {first}");
        let slept = *clock.slept.lock().expect("no panic");
        assert!(
            slept >= HELD && other.on(Part::Rest).time() + other.on(Part::Interpreting).time() >= slept,
            "{engine:?}: {slept:?}, {other}"
        );
    }
}
