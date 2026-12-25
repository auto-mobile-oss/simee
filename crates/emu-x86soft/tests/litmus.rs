//! Memory order. A guest expects what x86 promises (SDM 9.2): stores are seen in order, loads are made in order, a load may pass an
//! older store to another place, and a locked instruction lets nothing pass. Each test is a few accesses on each of up to four
//! vCPUs, made hundreds of thousands of times on fresh memory, and an outcome that must never be.
//!
//! They run in translated code, in the interpreter, and with some vCPUs in each. The accesses are in one cache line, over the
//! end of one, or over the end of a page, where the translator's own paths make them.

mod rig;

use iced_x86::code_asm::*;
use rig::*;
use simee_emu_x86soft::Engine;

type Asm = Result<(), IcedError>;

const RAM: u64 = 64 << 20;
/// The memory for the rounds.
const ROUNDS_AT: u64 = 0x40_0000;
/// How far each vCPU is: the rounds start together.
const PROGRESS: u64 = 0x1c_4000;

/// Where the two variables of a round are, and how long a round's memory is.
#[derive(Clone, Copy, Debug)]
enum Place {
    /// Each in a cache line.
    Line,
    /// Each over the end of one.
    Lines,
    /// Each over the end of a page.
    Pages,
}

impl Place {
    const ALL: [Place; 3] = [Place::Line, Place::Lines, Place::Pages];

    /// x, y, the results, and the length.
    fn offsets(self) -> (i32, i32, i32, u64) {
        match self {
            Place::Line => (0, 64, 128, 256),
            Place::Lines => (60, 188, 80, 256),
            Place::Pages => (4092, 12284, 64, 16384),
        }
    }
}

/// What stands between a store and a load that must not pass it.
#[derive(Clone, Copy, Debug)]
enum Fence {
    None,
    Mfence,
    /// A locked instruction on the stack.
    Locked,
    /// A locked instruction on a bit that a register numbers.
    Bit,
    /// A locked compare that doesn't match. It stores nothing new, and is a barrier all the same.
    Unequal,
    /// The same over the end of a cache line.
    Split,
    /// Serializing instructions (SDM 9.3): a kernel counts on the load of CR3.
    Cr3,
    Cpuid,
    /// To the next instruction. Generated code runs it itself, and that its fence is there is a test of `emu-x86run`'s `enter.rs`: this one hasn't
    /// failed without it yet.
    Iretq,
}

/// The store itself.
#[derive(Clone, Copy, Debug)]
enum Store {
    Mov,
    /// Which is a locked instruction.
    Xchg,
    /// Around the cache, with an `sfence` after it: without one it isn't in order.
    Movnti,
    /// One of a string's, with a count of 1.
    Stos,
}

fn fence(a: &mut CodeAssembler, fence: Fence) -> Asm {
    match fence {
        Fence::None => Ok(()),
        Fence::Mfence => a.mfence(),
        Fence::Locked => a.lock().or(dword_ptr(rsp - 64), 0),
        Fence::Bit => {
            a.mov(ecx, 37)?;
            a.lock().bts(dword_ptr(rsp - 64), ecx)
        }
        Fence::Unequal => {
            a.mov(eax, 1)?;
            a.lock().cmpxchg(dword_ptr(rsp - 64), ecx)
        }
        Fence::Split => {
            a.mov(eax, 1)?;
            a.lock().cmpxchg(qword_ptr(rsp - 68), rcx)
        }
        Fence::Cr3 => {
            a.mov(rax, cr3)?;
            a.mov(cr3, rax)
        }
        Fence::Cpuid => {
            a.push(rbx)?;
            a.xor(eax, eax)?;
            a.cpuid()?;
            a.pop(rbx)
        }
        Fence::Iretq => {
            let mut behind = a.create_label();
            a.lea(rcx, qword_ptr(behind))?;
            a.mov(rax, rsp)?;
            a.push(KDATA as i32)?;
            a.push(rax)?;
            a.pushfq()?;
            a.push(KCODE as i32)?;
            a.push(rcx)?;
            a.iretq()?;
            a.set_label(&mut behind)?;
            a.nop()
        }
    }
}

/// Stores a value whose bytes are all `byte`. Changes rax, rcx and rdi.
fn store(a: &mut CodeAssembler, how: Store, at: i32, byte: u8) -> Asm {
    a.mov(rax, u64::from_ne_bytes([byte; 8]))?;
    match how {
        Store::Mov => a.mov(qword_ptr(rbx + at), rax),
        Store::Xchg => a.xchg(qword_ptr(rbx + at), rax),
        Store::Movnti => {
            a.movnti(qword_ptr(rbx + at), rax)?;
            a.sfence()
        }
        Store::Stos => {
            a.lea(rdi, qword_ptr(rbx + at))?;
            a.mov(ecx, 1)?;
            a.rep().stosq()
        }
    }
}

/// The results of one round, with the last values of the variables.
struct Outcome {
    r: [u64; 4],
    x: u64,
    y: u64,
}

struct Litmus<'a> {
    name: &'a str,
    cpus: usize,
    place: Place,
    /// The accesses of a vCPU: rbx has the round's memory. Its results go to `result(n)`.
    body: &'a dyn Fn(&mut CodeAssembler, usize) -> Asm,
    never: &'a dyn Fn(&Outcome) -> bool,
    /// For the count of an outcome that may be, to see that the vCPUs do meet.
    may_be: &'a dyn Fn(&Outcome) -> bool,
}

impl Litmus<'_> {
    /// Keeps `value` as the round's result `n`.
    fn result(a: &mut CodeAssembler, place: Place, n: i32, value: AsmRegister64) -> Asm {
        a.mov(qword_ptr(rbx + place.offsets().2 + 8 * n), value)
    }

    /// Runs it in every mode, and answers how often what may be was, by mode.
    fn run(&self) -> Vec<(Mode, usize)> {
        let (x, y, results, length) = self.place.offsets();
        let most = times(((RAM - ROUNDS_AT) / length) as u32);
        let mut met = Vec::new();
        for mode in modes() {
            // An instruction takes the interpreter so much longer that its vCPUs meet as often in fewer.
            let rounds = u64::from(if mode.engine == Engine::Interpret || mode.mixed { most / 16 } else { most });
            let g = smp(mode, Size { cpus: self.cpus, ram: RAM, ..Size::default() }, |a| {
                a.mov(ebx, ROUNDS_AT as u32)?;
                a.xor(r14d, r14d)?;
                a.mov(r13d, r15d)?;
                a.shl(r13d, 6)?;
                a.add(r13d, PROGRESS as i32)?;
                let mut again = a.create_label();
                a.set_label(&mut again)?;
                a.inc(r14d)?;
                a.mov(dword_ptr(r13), r14d)?;
                for cpu in 0..self.cpus as u64 {
                    // Without a `pause` at first, which would keep them further apart. With more vCPUs than CPUs somebody has to give one up.
                    let (mut wait, mut there) = (a.create_label(), a.create_label());
                    a.mov(ecx, 1000)?;
                    a.set_label(&mut wait)?;
                    a.cmp(dword_ptr(PROGRESS + 64 * cpu), r14d)?;
                    a.jae(there)?;
                    a.dec(ecx)?;
                    a.jns(wait)?;
                    a.pause()?;
                    a.jmp(wait)?;
                    a.set_label(&mut there)?;
                    a.nop()?;
                }
                // They don't leave that together. A few turns more for one or the other, by the round.
                a.lea(ecx, dword_ptr(r15 * 2 + 1))?;
                a.imul_2(ecx, r14d)?;
                a.shr(ecx, 2)?;
                a.and(ecx, 15)?;
                let mut turn = a.create_label();
                a.set_label(&mut turn)?;
                a.dec(ecx)?;
                a.jns(turn)?;

                let mut done = a.create_label();
                for cpu in 0..self.cpus {
                    let mut next = a.create_label();
                    a.cmp(r15d, cpu as i32)?;
                    a.jne(next)?;
                    (self.body)(a, cpu)?;
                    a.jmp(done)?;
                    a.set_label(&mut next)?;
                    a.nop()?;
                }
                a.set_label(&mut done)?;
                a.add(rbx, length as i32)?;
                a.cmp(r14d, rounds as i32)?;
                a.jb(again)?;
                finish(a, self.cpus)
            });
            g.run();
            let mut count = 0;
            for round in 0..rounds {
                let at = ROUNDS_AT + round * length;
                let read = |offset: i32| {
                    let mut word = [0; 8];
                    g.ram.read(at + offset as u64, &mut word).expect("in RAM");
                    u64::from_le_bytes(word)
                };
                let o = Outcome { r: [0, 1, 2, 3].map(|n| read(results + 8 * n)), x: read(x), y: read(y) };
                let what = || format!("{:x?}, x {:x}, y {:x}", o.r, o.x, o.y);
                assert!(!(self.never)(&o), "{} at {:?}, {mode:?}, round {round} of {rounds}: {}", self.name, self.place, what());
                count += usize::from((self.may_be)(&o));
            }
            println!("{} at {:?}, {mode:?}: {count} of {rounds}", self.name, self.place);
            met.push((mode, count));
        }
        met
    }
}

const NEW: u8 = 0xff;

/// Something of the store was there.
fn seen(value: u64) -> bool {
    value != 0
}

/// All of it was.
fn all(value: u64) -> bool {
    value == u64::MAX
}

/// Each stores to one and then loads the other. Without a fence both may miss the other's store.
fn store_buffering(how: Store, between: Fence, place: Place) -> Vec<(Mode, usize)> {
    let (x, y, ..) = place.offsets();
    let allowed = matches!((how, between), (Store::Mov | Store::Movnti, Fence::None));
    let relaxed = |o: &Outcome| !all(o.r[0]) && !all(o.r[1]);
    Litmus {
        name: &format!("store buffering, {how:?} and {between:?}"),
        cpus: 2,
        place,
        body: &|a, cpu| {
            let (mine, other) = if cpu == 0 { (x, y) } else { (y, x) };
            if matches!(between, Fence::Iretq) {
                // What SYSCALL loads is what generated code returns to without the interpreter. Once is enough.
                let mut known = a.create_label();
                a.cmp(r14d, 2)?;
                a.ja(known)?;
                wrmsr(a, 0xc000_0081, u64::from(KCODE) << 32)?;
                wrmsr(a, 0xc000_0084, 1 << 18)?;
                a.mov(ecx, 0xc000_0080u32)?;
                a.rdmsr()?;
                a.or(eax, 1)?;
                a.wrmsr()?;
                a.set_label(&mut known)?;
                a.nop()?;
            }
            store(a, how, mine, NEW)?;
            fence(a, between)?;
            a.mov(rdx, qword_ptr(rbx + other))?;
            Litmus::result(a, place, cpu as i32, rdx)
        },
        never: &|o| !allowed && relaxed(o),
        may_be: &|o| if allowed { relaxed(o) } else { all(o.r[0]) && all(o.r[1]) },
    }
    .run()
}

#[test]
fn store_buffering_without_a_fence_does_happen() {
    // Not that it must, but if it never does the other tests show nothing. The interpreter's instructions are too slow for it.
    for (mode, count) in store_buffering(Store::Mov, Fence::None, Place::Line) {
        assert!(count > 0 || cfg!(debug_assertions) || mode.engine == simee_emu_x86soft::Engine::Interpret || mode.mixed, "{mode:?}");
    }
}

/// This doesn't show that the interpreter has its fences: without them the weak outcome stays away too. From a guest's store to its load
/// after an `mfence` the interpreter makes 327 stores of its own, and 419 after a `wbinvd`. No CPU tried keeps that many waiting behind one:
/// plain host code shows the outcome with up to 96 stores between and not with 112 (Intel Xeon 6975P-C), and with up to 80 and 64 (AMD EPYC
/// 9V74 and 7763).
#[test]
fn store_buffering_with_fences() {
    for between in [Fence::Mfence, Fence::Locked, Fence::Bit, Fence::Unequal] {
        for place in Place::ALL {
            store_buffering(Store::Mov, between, place);
        }
    }
}

#[test]
fn store_buffering_with_locked_stores() {
    for place in Place::ALL {
        store_buffering(Store::Xchg, Fence::None, place);
    }
}

#[test]
fn store_buffering_with_serializing_instructions() {
    for between in [Fence::Cr3, Fence::Cpuid, Fence::Split, Fence::Iretq] {
        store_buffering(Store::Mov, between, Place::Line);
        store_buffering(Store::Movnti, between, Place::Line);
    }
}

/// Each loads one and then stores to the other: they can't both see what comes later.
#[test]
fn load_buffering() {
    for how in [Store::Mov, Store::Xchg] {
        for place in Place::ALL {
            let (x, y, ..) = place.offsets();
            Litmus {
                name: &format!("load buffering, {how:?}"),
                cpus: 2,
                place,
                body: &|a, cpu| {
                    let (first, then) = if cpu == 0 { (x, y) } else { (y, x) };
                    a.mov(rdx, qword_ptr(rbx + first))?;
                    store(a, how, then, NEW)?;
                    Litmus::result(a, place, cpu as i32, rdx)
                },
                never: &|o| seen(o.r[0]) && seen(o.r[1]),
                may_be: &|o| seen(o.r[0]) || seen(o.r[1]),
            }
            .run();
        }
    }
}

/// Who sees the flag sees the data. Also with data that went around the cache, and a flag set by a locked instruction.
#[test]
fn message_passing() {
    // A string's stores come after older ones and before younger ones.
    let strings = [(Store::Mov, Store::Stos), (Store::Stos, Store::Mov), (Store::Stos, Store::Stos)];
    let others = [(Store::Mov, Store::Mov), (Store::Movnti, Store::Mov), (Store::Mov, Store::Xchg), (Store::Xchg, Store::Mov)];
    for (data, flag) in others.into_iter().chain(strings) {
        for place in Place::ALL {
            let (x, y, ..) = place.offsets();
            Litmus {
                name: &format!("message passing, {data:?} then {flag:?}"),
                cpus: 2,
                place,
                body: &|a, cpu| {
                    if cpu == 0 {
                        store(a, data, x, NEW)?;
                        return store(a, flag, y, NEW);
                    }
                    a.mov(rdx, qword_ptr(rbx + y))?;
                    a.mov(rcx, qword_ptr(rbx + x))?;
                    Litmus::result(a, place, 0, rdx)?;
                    Litmus::result(a, place, 1, rcx)
                },
                never: &|o| seen(o.r[0]) && !all(o.r[1]),
                may_be: &|o| !seen(o.r[0]) && all(o.r[1]),
            }
            .run();
        }
    }
}

/// The data by `rep movsb`, which is one copy of many bytes here: "fast string" stores come before later ones (SDM 9.2.4.2).
#[test]
fn message_passing_with_a_string() {
    const SOURCE: u64 = 0x1c_8000;
    // From the middle of one line into the next.
    const LENGTH: i32 = 96;
    let length = Place::Pages.offsets().3 as i32;
    Litmus {
        name: "message passing, a string",
        cpus: 2,
        place: Place::Pages,
        body: &|a, cpu| {
            let data = length - 0x1000;
            if cpu == 0 {
                a.push(rsi)?;
                a.mov(esi, SOURCE as u32)?;
                a.mov(rax, u64::MAX)?;
                for n in 0..LENGTH / 8 {
                    a.mov(qword_ptr(rsi + 8 * n), rax)?;
                }
                a.lea(rdi, qword_ptr(rbx + data + 40))?;
                a.mov(ecx, LENGTH)?;
                a.rep().movsb()?;
                a.pop(rsi)?;
                return a.mov(qword_ptr(rbx), rax);
            }
            a.mov(rdx, qword_ptr(rbx))?;
            a.mov(rcx, qword_ptr(rbx + data + 40))?;
            a.and(rcx, qword_ptr(rbx + data + 40 + LENGTH - 8))?;
            Litmus::result(a, Place::Pages, 0, rdx)?;
            Litmus::result(a, Place::Pages, 1, rcx)
        },
        never: &|o| seen(o.r[0]) && !all(o.r[1]),
        may_be: &|o| !seen(o.r[0]) && all(o.r[1]),
    }
    .run();
}

/// Two write, two read in opposite orders: the readers agree on which was first.
#[test]
fn independent_reads_of_independent_writes() {
    for how in [Store::Mov, Store::Xchg] {
        for place in Place::ALL {
            let (x, y, ..) = place.offsets();
            Litmus {
                name: &format!("independent reads, {how:?}"),
                cpus: 4,
                place,
                body: &|a, cpu| {
                    if cpu < 2 {
                        return store(a, how, [x, y][cpu], NEW);
                    }
                    let (first, then) = if cpu == 2 { (x, y) } else { (y, x) };
                    a.mov(rdx, qword_ptr(rbx + first))?;
                    a.mov(rcx, qword_ptr(rbx + then))?;
                    Litmus::result(a, place, 2 * (cpu as i32 - 2), rdx)?;
                    Litmus::result(a, place, 2 * (cpu as i32 - 2) + 1, rcx)
                },
                never: &|o| all(o.r[0]) && !seen(o.r[1]) && all(o.r[2]) && !seen(o.r[3]),
                may_be: &|o| all(o.r[0]) != all(o.r[1]) || all(o.r[2]) != all(o.r[3]),
            }
            .run();
        }
    }
}

/// Each writes both, in opposite orders: not both first writes come last.
#[test]
fn two_writes_each() {
    for how in [Store::Mov, Store::Xchg] {
        for place in Place::ALL {
            let (x, y, ..) = place.offsets();
            let has = |value: u64, byte: u8| value.to_ne_bytes().contains(&byte);
            Litmus {
                name: &format!("two writes each, {how:?}"),
                cpus: 2,
                place,
                body: &|a, cpu| {
                    let (first, then) = if cpu == 0 { (x, y) } else { (y, x) };
                    store(a, how, first, 1)?;
                    store(a, how, then, 2)
                },
                never: &|o| has(o.x, 1) && has(o.y, 1),
                may_be: &|o| has(o.x, 1) || has(o.y, 1),
            }
            .run();
        }
    }
}

/// An access inside a cache line is one step, whatever its alignment (SDM 9.1.1). Other hosts have no such access for the interpreter.
#[cfg(target_arch = "x86_64")]
#[test]
fn a_store_inside_a_line_is_seen_whole() {
    let at = 13;
    Litmus {
        name: "one store",
        cpus: 2,
        place: Place::Line,
        body: &|a, cpu| {
            if cpu == 0 {
                return store(a, Store::Mov, at, NEW);
            }
            for n in 0..4 {
                a.mov(rdx, qword_ptr(rbx + at))?;
                Litmus::result(a, Place::Line, n, rdx)?;
            }
            Ok(())
        },
        never: &|o| o.r.iter().any(|&r| seen(r) && !all(r)),
        may_be: &|o| all(o.r[3]) && !seen(o.r[0]),
    }
    .run();
}
