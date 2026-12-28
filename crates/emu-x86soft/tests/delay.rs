//! How long an interrupt from another thread waits for a guest that never halts. Translated code looks for one at least every 4,096
//! instructions (docs/design/x86-translator.md, "Interrupts"), so the guests here are whole pages of the slowest ones.
//! Run in release on a quiet host: `cargo test --release -p simee-emu-x86soft --test delay -- --ignored --nocapture`.

mod rig;

use std::time::{Duration, Instant};

use iced_x86::IcedError;
use iced_x86::code_asm::*;
use rig::*;
use simee_emu_x86soft::{Engine, Message};

const VECTOR: u8 = 0x52;
/// The page an arm fills, and the code that leads to it again.
const PAGE: u64 = 0x30_0000;
const AGAIN: u64 = 0x31_0000;
/// The interrupts that came, counted by their handler.
const COUNT: u64 = SHARED;

/// 64 MiB in 4 KiB pages, more than any TLB holds: at [`CHAIN`] for the guest, from [`CHAIN_RAM`] on in RAM, by tables at [`TABLES`].
const CHAIN: u64 = 0x4000_0000;
const CHAIN_RAM: u64 = 0x80_0000;
const TABLES: u64 = 0x20_0000;
const PAGES: u64 = 32 * 512;
/// Zeros behind it, in 2 MiB pages: what the string instructions read, and what they write.
const FROM: u64 = 0x480_0000;
const TO: u64 = 0x490_0000;
const LENGTH: u32 = 1 << 20;
const SIZE: Size = Size { cpus: 1, ram: 0x500_0000, code_cache: 8 << 20 };

/// Fixed before the first run: what translated code may take for all but one interrupt in a thousand, and for every one of them with the
/// host's own longest pause on top.
const LIMIT: Duration = Duration::from_millis(1);
/// And the median in a short loop.
const USUAL: Duration = Duration::from_micros(1);

type Code = fn(&mut CodeAssembler) -> Result<(), IcedError>;

struct Arm {
    what: &'static str,
    /// The instruction the page is full of; none, and `again` is all there is.
    page: &'static [u8],
    start: Code,
    /// What runs before the page each time.
    again: Code,
}

const NOTHING: Code = |_| Ok(());

/// A string instruction over [`LENGTH`] bytes, from `rsi` to `rdi`.
fn string(a: &mut CodeAssembler, from: u64, to: u64) -> Result<(), IcedError> {
    a.mov(rsi, from)?;
    a.mov(rdi, to)?;
    a.mov(ecx, LENGTH)
}

const ARMS: [Arm; 13] = [
    Arm { what: "a short loop", page: &[], start: NOTHING, again: |a| a.inc(rbx) },
    Arm { what: "a page of nop", page: &[0x90], start: NOTHING, again: NOTHING },
    Arm { what: "a page of cpuid", page: &[0x0f, 0xa2], start: NOTHING, again: NOTHING },
    Arm { what: "a page of mov eax, [rax], each a TLB miss", page: &[0x8b, 0], start: |a| a.mov(rax, CHAIN), again: NOTHING },
    Arm { what: "a page of pop rsp, each a TLB miss", page: &[0x5c], start: |a| a.mov(rsp, CHAIN), again: NOTHING },
    Arm { what: "a page of lock inc over two lines", page: &[0xf0, 0xff, 3], start: |a| a.mov(rbx, word(8) + 62), again: NOTHING },
    Arm { what: "a page of loads from a device", page: &[0x8a, 3], start: |a| a.mov(rbx, 0xfed0_0000u64), again: NOTHING },
    Arm { what: "a page of nop, written each time", page: &[0x90], start: NOTHING, again: |a| a.mov(byte_ptr(PAGE + 2000), 0x90) },
    Arm {
        what: "rep movsb",
        page: &[],
        start: NOTHING,
        again: |a| {
            string(a, FROM, TO)?;
            a.rep().movsb()
        },
    },
    Arm {
        what: "rep movsb to the next byte",
        page: &[],
        start: NOTHING,
        again: |a| {
            string(a, FROM, FROM + 1)?;
            a.rep().movsb()
        },
    },
    Arm {
        what: "rep movsb, backward",
        page: &[],
        start: |a| a.std(),
        again: |a| {
            string(a, FROM + u64::from(LENGTH) - 1, TO + u64::from(LENGTH) - 1)?;
            a.rep().movsb()
        },
    },
    Arm {
        what: "repe cmpsb",
        page: &[],
        start: NOTHING,
        again: |a| {
            string(a, FROM, TO)?;
            a.repe().cmpsb()
        },
    },
    Arm {
        what: "repne scasb",
        page: &[],
        start: |a| a.mov(eax, 1),
        again: |a| {
            string(a, FROM, TO)?;
            a.repne().scasb()
        },
    },
];

fn random(x: &mut u64) -> u64 {
    *x ^= *x << 13;
    *x ^= *x >> 7;
    *x ^= *x << 17;
    *x
}

/// Every page of the chain once, in no order: a word of each has the address of the next.
fn chain(g: &Guest) {
    g.word(ROOT + 0x1008, TABLES | 7);
    for n in 0..PAGES / 512 {
        let table = TABLES + 0x1000 * (n + 1);
        g.word(TABLES + 8 * n, table | 7);
        for i in 0..512 {
            g.word(table + 8 * i, (CHAIN_RAM + ((n * 512 + i) << 12)) | 0x67);
        }
    }
    let mut x = 0x1234_5677;
    let mut order: Vec<u64> = (0..PAGES).collect();
    for i in (2..PAGES).rev() {
        // The first stays: the guest starts there.
        order.swap(i as usize, (1 + random(&mut x) % i) as usize);
    }
    // Not all in the same set of the host's caches.
    let at = |n: u64| (n << 12) + if n == 0 { 0 } else { n * 0x9e37 % 512 * 8 };
    for (i, &n) in order.iter().enumerate() {
        g.word(CHAIN_RAM + at(n), CHAIN + at(order[(i + 1) % order.len()]));
    }
}

/// How long each of `rounds` interrupts took, from before it is sent until its handler's first store is seen here; shortest first.
fn delays(engine: Engine, arm: &Arm, rounds: u32) -> Vec<Duration> {
    let code = assemble(64, CODE, |a| {
        let (mut handler, mut done) = (a.create_label(), a.create_label());
        gate(a, VECTOR, handler, 0)?;
        // On a stack of its own: rsp is something else in one of the guests.
        a.or(byte_ptr(IDT + 16 * u64::from(VECTOR) + 4), 1)?;
        apic_on(a)?;
        (arm.start)(a)?;
        a.sti()?;
        a.jmp(AGAIN)?;
        a.set_label(&mut handler)?;
        a.inc(dword_ptr(COUNT))?;
        a.push(rax)?;
        a.mov(eax, APIC as u32)?;
        a.mov(dword_ptr(rax + 0xb0), 0)?;
        a.cmp(dword_ptr(COUNT), rounds as i32)?;
        a.pop(rax)?;
        a.je(done)?;
        a.iretq()?;
        a.set_label(&mut done)?;
        exit(a)
    });
    let g = Guest::with(engine, SIZE, &code);
    g.word(TSS + 0x24, KERNEL_STACK);
    chain(&g);
    let to = if arm.page.is_empty() { AGAIN } else { PAGE };
    let again = assemble(64, AGAIN, |a| {
        (arm.again)(a)?;
        a.jmp(to)
    });
    g.ram.write(AGAIN, &again).expect("in RAM");
    if !arm.page.is_empty() {
        let mut page = arm.page.repeat((4096 - 5) / arm.page.len());
        page.resize(4096 - 5, 0x90);
        page.push(0xe9);
        page.extend(((AGAIN - PAGE - 4096) as i32).to_le_bytes());
        g.ram.write(PAGE, &page).expect("in RAM");
    }
    let mut all = Vec::with_capacity(rounds as usize);
    let took = &mut all;
    let ran = g.run_beside(|| {
        let message = Message { vector: VECTOR, dest: 0, logical: false, delivery: 0, level: false };
        // Its APIC takes none before it is on.
        while !g.machine.interrupt(message) {
            std::thread::yield_now();
        }
        let begun = Instant::now();
        let mut x = 0x7654_3211;
        let mut before = g.machine.counters(0);
        for i in 0..u64::from(rounds) {
            let sent = Instant::now();
            // The first went out above. A guest that hangs is stopped by the watchdog; this must end too.
            if i > 0 && !g.machine.interrupt(message) {
                return;
            }
            let (mut last, mut gap) = (sent, Duration::ZERO);
            while g.peek(COUNT) as u32 as u64 <= i {
                let now = Instant::now();
                gap = gap.max(now - last);
                last = now;
                if begun.elapsed() > g.patience {
                    return;
                }
                std::hint::spin_loop();
            }
            if i > 0 {
                let waited = sent.elapsed();
                took.push(waited);
                let c = g.machine.counters(0);
                if waited > Duration::from_millis(100) {
                    let d = |f: fn(&simee_emu_x86soft::Counters) -> u64| f(&c) - f(&before);
                    println!(
                        "LONG {}: {i} waited {waited:.1?}, the sender away {gap:.1?}; blocks {} copied {} lookups {} entries {} interpreted {} invalidated {} watched {} retired {} evictions {} walks {}",
                        arm.what, d(|c| c.blocks), d(|c| c.copied), d(|c| c.lookups), d(|c| c.entries), d(|c| c.interpreted), d(|c| c.invalidated),
                        d(|c| c.watched_writes), d(|c| c.after_retired), d(|c| c.evictions), d(|c| c.walks)
                    );
                }
                before = c;
            }
            // Long enough for the handler to be over, and never the same place of the page.
            let rest = Duration::from_nanos(5_000 + random(&mut x) % 45_000);
            let since = Instant::now();
            while since.elapsed() < rest {
                std::hint::spin_loop();
            }
        }
    });
    assert_eq!((ran.said.len(), all.len()), (0, rounds as usize - 1), "{engine:?}, {}: {:?}", arm.what, ran.end);
    all.sort_unstable();
    all
}

/// The longest that two threads which only look at the clock were away from it: what the host does to any program.
fn pause(long: Duration) -> Duration {
    let look = || {
        let begun = Instant::now();
        let (mut last, mut longest) = (begun, Duration::ZERO);
        while last - begun < long {
            let now = Instant::now();
            longest = longest.max(now - last);
            last = now;
        }
        longest
    };
    std::thread::scope(|s| {
        let other = s.spawn(look);
        look().max(other.join().expect("no panic"))
    })
}

#[test]
#[ignore = "a measurement, for a quiet host: run it in release"]
fn an_interrupt_waits_a_millisecond_at_most() {
    let mut longest_pause = pause(Duration::from_secs(5));
    println!("the host's longest pause: {longest_pause:.1?}");
    let mut late = Vec::new();
    for engine in engines() {
        let rounds = if engine == Engine::Interpret { 2_000 } else { 20_000 };
        for arm in &ARMS {
            let all = delays(engine, arm, rounds);
            let of = |share: f64| all[((all.len() - 1) as f64 * share) as usize];
            let (median, most, longest) = (of(0.5), of(0.999), of(1.0));
            println!("{engine:?}, {}: median {median:.2?}, 99.9 % {most:.2?}, longest {longest:.2?}", arm.what);
            if engine == Engine::Translate {
                late.push((arm.what, median, most, longest));
            }
        }
    }
    let after = pause(Duration::from_secs(5));
    println!("the host's longest pause afterwards: {after:.1?}");
    longest_pause = longest_pause.max(after);
    late.retain(|&(what, median, most, longest)| {
        most > LIMIT || longest > LIMIT + longest_pause || (what == ARMS[0].what && median > USUAL)
    });
    assert!(late.is_empty(), "over the limit: {late:.2?}");
}

#[test]
#[ignore = "throwaway"]
fn soak() {
    for round in 0..3 {
        for what in ["a page of nop", "a page of nop, written each time"] {
            let arm = ARMS.iter().find(|a| a.what == what).expect("an arm");
            let all = delays(Engine::Translate, arm, 200_000);
            let over = |us| all.iter().filter(|d| **d > Duration::from_micros(us)).count();
            println!(
                "SOAK {round} {what}: median {:.2?}, 99.9 % {:.1?}, over 300 us {}, 500 us {}, 1 ms {}, longest {:.1?}",
                all[all.len() / 2],
                all[all.len() / 1000 * 999],
                over(300),
                over(500),
                over(1000),
                all[all.len() - 1]
            );
        }
    }
}
