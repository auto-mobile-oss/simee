//! What an instruction that reaches a device leaves behind, with each engine.
//!
//! Translated code can't do such an access: it leaves the block, and the interpreter does the instruction and for a while those that follow it.
//! Wherever the change is, nobody may see it. Each guest here goes round often enough that the code behind an access is run by the
//! interpreter first and by a block later, and notes all registers and flags after every step, and what each handler finds on its stack.

mod rig;

use std::sync::atomic::Ordering;
use std::time::Instant;

use emu_x86cpu::rflags;
use iced_x86::code_asm::*;
use rig::*;
use simee_emu_x86soft::{Counters, End, Engine};

type Asm = Result<(), IcedError>;

/// There is nothing but a device here, and at the end of RAM.
const AT: u64 = 0xd000_0000;
/// A page of RAM, and nothing mapped after it.
const BEFORE_MISSING: u64 = 0x1f_e000;
const MISSING: u64 = BEFORE_MISSING + 0x1000;

/// Where the next record goes, and room for two registers.
const NEXT: u64 = SHARED;
const SAVED: u64 = SHARED + 8;
const LOG: u64 = 0x20_0000;
/// What it is, the flags, and the registers in their order.
const RECORD: usize = 18;
/// What it is, five words of the stack, and CR2.
const FRAME: usize = 7;

/// More than it takes until every place has its block.
const ROUNDS: u32 = 40;

/// Notes all registers and flags, and changes none.
fn note(a: &mut CodeAssembler, what: u32) -> Asm {
    a.mov(qword_ptr(SAVED), rax)?;
    a.pushfq()?;
    a.pop(rax)?;
    a.mov(qword_ptr(SAVED + 8), rax)?;
    a.mov(rax, qword_ptr(NEXT))?;
    a.mov(qword_ptr(rax), what as i32)?;
    for (i, r) in [rcx, rdx, rbx, rsp, rbp, rsi, rdi, r8, r9, r10, r11, r12, r13, r14, r15].into_iter().enumerate() {
        a.mov(qword_ptr(rax + 24 + 8 * i as i32), r)?;
    }
    for i in 0..2 {
        a.mov(rbx, qword_ptr(SAVED + 8 * i))?;
        a.mov(qword_ptr(rax + 16 - 8 * i as i32), rbx)?;
    }
    a.lea(rbx, qword_ptr(rax + 8 * RECORD as i32))?;
    a.mov(qword_ptr(NEXT), rbx)?;
    a.mov(rbx, qword_ptr(rax + 24 + 16))?;
    a.mov(rax, qword_ptr(SAVED))
}

/// Notes all registers, the top of the stack and CR2.
fn note_entry(a: &mut CodeAssembler, what: u32) -> Asm {
    note(a, what)?;
    a.push(rax)?;
    a.push(rbx)?;
    a.mov(rbx, qword_ptr(NEXT))?;
    a.mov(qword_ptr(rbx), what as i32)?;
    for i in 0..5 {
        a.mov(rax, qword_ptr(rsp + 16 + 8 * i))?;
        a.mov(qword_ptr(rbx + 8 + 8 * i), rax)?;
    }
    a.mov(rax, cr2)?;
    a.mov(qword_ptr(rbx + 48), rax)?;
    a.add(rbx, 8 * FRAME as i32)?;
    a.mov(qword_ptr(NEXT), rbx)?;
    a.pop(rbx)?;
    a.pop(rax)
}

/// The arithmetic flags as in the low bits of `from`, and IF.
fn flags(a: &mut CodeAssembler, from: AsmRegister64) -> Asm {
    a.push(from)?;
    a.and(dword_ptr(rsp), rflags::ARITHMETIC as i32)?;
    a.or(dword_ptr(rsp), rflags::IF as i32 | 2)?;
    a.popfq()
}

struct Seen {
    log: Vec<u64>,
    writes: Vec<(u64, Vec<u8>)>,
    reads: u64,
    counters: Counters,
}

/// `write`'s code handles `vector`. Changes rax and rbx.
fn handler(a: &mut CodeAssembler, vector: u8, write: impl Fn(&mut CodeAssembler) -> Asm) -> Asm {
    let (mut over, mut entry) = (a.create_label(), a.create_label());
    a.jmp(over)?;
    a.set_label(&mut entry)?;
    write(a)?;
    a.set_label(&mut over)?;
    gate(a, vector, entry, 0)
}

/// Runs `body` [`ROUNDS`] times with each engine, r15 counting down, and compares all they saw.
fn same(handlers: impl Fn(&mut CodeAssembler) -> Asm, body: impl Fn(&mut CodeAssembler) -> Asm) -> Seen {
    let code = assemble(64, CODE, |a| {
        handlers(a)?;
        apic_on(a)?;
        a.mov(r15d, ROUNDS)?;
        let mut again = a.create_label();
        a.set_label(&mut again)?;
        body(a)?;
        a.dec(r15d)?;
        a.jnz(again)?;
        exit(a)
    });
    let mut all = engines().into_iter().map(|engine| {
        let g = Guest::new(engine, &code);
        g.word(NEXT, LOG);
        g.word(TABLE + 8 * (MISSING >> 12), 0);
        let ran = g.run();
        assert_eq!(ran.end, End::Stopped, "{engine:?}");
        let end = g.peek(NEXT);
        assert!(end > LOG && end < RAM - 0x1000, "{end:x}");
        let log = (LOG..end).step_by(8).map(|at| g.peek(at)).collect();
        let writes = g.ports.mmio.lock().expect("no panic").clone();
        let reads = g.ports.reads.load(Ordering::SeqCst);
        (engine, Seen { log, writes, reads, counters: ran.counters })
    });
    let (_, first) = all.next().expect("an engine");
    for (engine, other) in all {
        assert_eq!(first.log.len(), other.log.len(), "{engine:?}");
        if let Some(i) = (0..first.log.len()).find(|&i| first.log[i] != other.log[i]) {
            let from = i.saturating_sub(RECORD);
            panic!("{engine:?} differs in word {i}: {:x?}, not {:x?}", &other.log[from..=i], &first.log[from..=i]);
        }
        assert_eq!((&first.writes, first.reads), (&other.writes, other.reads), "{engine:?}");
        // Both ways of getting on behind an access were used.
        assert!(other.counters.blocks > 0 && other.counters.interpreted > u64::from(ROUNDS), "{:?}", other.counters);
    }
    first
}

/// The records of `what` in a log that has only [`note`]'s and [`note_entry`]'s: the notes, and the frames.
fn records(log: &[u64], frames: &[u64]) -> (Vec<Vec<u64>>, Vec<Vec<u64>>) {
    let (mut notes, mut entries, mut at) = (Vec::new(), Vec::new(), 0);
    while at < log.len() {
        notes.push(log[at..at + RECORD].to_vec());
        at += RECORD;
        if frames.contains(&notes[notes.len() - 1][0]) {
            entries.push(log[at..at + FRAME].to_vec());
            at += FRAME;
        }
    }
    (notes, entries)
}

/// Where [`note`] has a register, by its number.
const fn at(register: usize) -> usize {
    2 + register
}
const RCX: usize = at(1);
const RSI: usize = at(6);
const RDI: usize = at(7);
const R11: usize = at(11);

#[test]
fn registers_and_flags_are_right_after_every_access() {
    let seen = same(
        |_| Ok(()),
        |a| {
            a.mov(rdi, AT)?;
            // Other flags and values in each round.
            a.mov(rax, 0x9e37_79b9_7f4a_7c15u64)?;
            a.imul_2(rax, r15)?;
            a.mov(rbx, rax)?;
            a.mov(r8, rax)?;
            a.ror(r8, 17)?;
            flags(a, rax)?;
            let steps: [&dyn Fn(&mut CodeAssembler) -> Asm; 17] = [
                &|a| a.mov(ecx, dword_ptr(rdi)),
                &|a| a.adc(rbx, rcx),
                &|a| a.add(dword_ptr(rdi + 8), ebx),
                &|a| a.sbb(edx, dword_ptr(rdi + 0x10)),
                &|a| a.adc(byte_ptr(rdi + 0x13), dl),
                &|a| a.lock().xadd(dword_ptr(rdi + 0x18), r8d),
                &|a| a.lock().inc(qword_ptr(rdi + 0x20)),
                // The first one finds something else there, and the second one that.
                &|a| a.cmpxchg(dword_ptr(rdi + 0x28), r9d),
                &|a| a.lock().cmpxchg(dword_ptr(rdi + 0x28), r9d),
                &|a| a.sete(byte_ptr(rdi + 0x30)),
                &|a| a.cmovc(r10, qword_ptr(rdi + 0x38)),
                &|a| a.push(qword_ptr(rdi + 0x40)),
                &|a| a.pop(r11),
                &|a| a.movdqu(xmm0, xmmword_ptr(rdi + 0x48)),
                &|a| a.movdqu(xmmword_ptr(rdi + 0x59), xmm0),
                // Over the end of a page, and over the end of RAM.
                &|a| a.sub(qword_ptr(rdi + 0xffd), r8),
                &|a| a.sub(r9, qword_ptr(RAM - 3)),
            ];
            for (i, step) in steps.iter().enumerate() {
                step(a)?;
                note(a, i as u32 + 1)?;
            }
            Ok(())
        },
    );
    let (notes, _) = records(&seen.log, &[]);
    assert_eq!(notes.len(), 17 * ROUNDS as usize);
    // A device says its address.
    assert!(notes.iter().filter(|n| n[0] == 1).all(|n| n[RCX] == AT));
    assert!(notes.iter().filter(|n| n[0] == 13).all(|n| n[R11] == AT + 0x40));
    // What was written, and the flags: `add [rdi + 8], ebx` with the ebx of the note before.
    let writes: Vec<_> = seen.writes.iter().filter(|(at, _)| *at == AT + 8).map(|(_, bytes)| bytes.clone()).collect();
    assert_eq!(writes.len(), ROUNDS as usize);
    for (pair, wrote) in notes.windows(2).filter(|w| w[1][0] == 3).zip(writes) {
        let (sum, carry) = ((AT + 8) as u32).overflowing_add(pair[0][at(3)] as u32);
        assert_eq!(wrote, sum.to_le_bytes());
        assert_eq!((pair[1][1] & rflags::CF != 0, pair[1][1] & rflags::ZF != 0), (carry, sum == 0));
    }
}

/// The access, or an instruction close behind it, faults.
#[test]
fn a_fault_names_its_own_instruction() {
    const FAULTS: [u8; 3] = [0, 6, 14];
    let seen = same(
        |a| {
            for vector in FAULTS {
                handler(a, vector, move |a| {
                    note_entry(a, 0x100 | u32::from(vector))?;
                    if vector == 14 {
                        a.lea(rsp, qword_ptr(rsp + 8))?;
                    }
                    // On behind it.
                    a.mov(qword_ptr(rsp), r12)?;
                    a.iretq()
                })?;
            }
            Ok(())
        },
        |a| {
            a.mov(rdi, AT)?;
            a.mov(rbx, r15)?;
            let pieces: [&dyn Fn(&mut CodeAssembler) -> Asm; 6] = [
                &|a| a.mov(rcx, qword_ptr(MISSING)),
                &|a| a.ud2(),
                &|a| {
                    a.mov(ecx, 0)?;
                    a.div(ecx)
                },
                // The device is read, and nothing is written.
                &|a| {
                    a.push(qword_ptr(rdi + 0x20))?;
                    a.pop(qword_ptr(MISSING + 8))
                },
                // Four of its sixteen find a page.
                &|a| {
                    a.mov(rsi, rdi)?;
                    a.mov(edi, (MISSING - 16) as u32)?;
                    a.mov(ecx, 16)?;
                    a.rep().movsd()
                },
                // The other way, from the last four bytes that are there.
                &|a| {
                    a.mov(esi, (MISSING - 4) as u32)?;
                    a.mov(rdi, AT + 0x100)?;
                    a.mov(ecx, 3)?;
                    a.rep().movsd()
                },
            ];
            for (i, piece) in pieces.iter().enumerate() {
                let mut behind = a.create_label();
                a.lea(r12, qword_ptr(behind))?;
                a.mov(rdi, AT)?;
                a.add(dword_ptr(rdi + 4 * i as i32), ebx)?;
                piece(a)?;
                a.set_label(&mut behind)?;
                a.nop()?;
                note(a, i as u32 + 1)?;
            }
            Ok(())
        },
    );
    let entries: Vec<u64> = FAULTS.iter().map(|v| 0x100 | u64::from(*v)).collect();
    let (notes, frames) = records(&seen.log, &entries);
    assert_eq!(frames.len(), 6 * ROUNDS as usize);
    let faults = notes.iter().filter(|n| n[0] >= 0x100);
    for (round, (n, f)) in faults.zip(&frames).enumerate() {
        let (first, address) = (f[1], f[6]);
        // From the faulting instruction to the end of its piece: nothing follows it there.
        let to_end = |rip: u64| n[at(12)] - rip;
        match round % 6 {
            0 => assert_eq!((n[0], first, address, to_end(f[2])), (0x10e, 0, MISSING, 8)),
            1 => assert_eq!((n[0], to_end(first)), (0x106, 2)),
            2 => assert_eq!((n[0], to_end(first)), (0x100, 2)),
            3 => assert_eq!((n[0], first, address, to_end(f[2])), (0x10e, 2, MISSING + 8, 7)),
            4 => assert_eq!((n[0], first, address, n[RCX], n[RSI], n[RDI]), (0x10e, 2, MISSING, 12, AT + 16, MISSING)),
            _ => assert_eq!((n[0], first, address, n[RCX], n[RSI], n[RDI]), (0x10e, 0, MISSING, 2, MISSING, AT + 0x104)),
        }
    }
}

/// A store to the APIC is an access to a device too, and sends this vCPU an interrupt while it is on.
#[test]
fn an_interrupt_during_an_access_comes_right_behind_it() {
    const VECTOR: u8 = 0x40;
    /// To itself.
    const SELF: i32 = 0x4_4000 | VECTOR as i32;
    let seen = same(
        |a| {
            handler(a, VECTOR, |a| {
                note_entry(a, 0x100)?;
                eoi(a)?;
                a.iretq()
            })
        },
        |a| {
            a.mov(rdi, AT)?;
            // r12: where it has to come.
            let mut behind = a.create_label();
            a.lea(r12, qword_ptr(behind))?;
            a.sti()?;
            a.nop()?;
            a.stc()?;
            a.mov(dword_ptr(rsi + 0x300), SELF)?;
            a.set_label(&mut behind)?;
            a.adc(ebx, dword_ptr(rdi))?;
            note(a, 1)?;

            // Between two accesses.
            let mut behind = a.create_label();
            a.lea(r12, qword_ptr(behind))?;
            a.mov(ecx, dword_ptr(rdi + 4))?;
            a.mov(dword_ptr(rsi + 0x300), SELF)?;
            a.set_label(&mut behind)?;
            a.mov(edx, dword_ptr(rdi + 8))?;
            note(a, 2)?;

            // It waits for the instruction after `sti`, which is an access here.
            let mut behind = a.create_label();
            a.lea(r12, qword_ptr(behind))?;
            a.cli()?;
            a.mov(dword_ptr(rsi + 0x300), SELF)?;
            a.add(dword_ptr(rdi + 12), ebx)?;
            a.inc(ebx)?;
            a.sti()?;
            a.sub(ebx, dword_ptr(rdi + 16))?;
            a.set_label(&mut behind)?;
            a.nop()?;
            a.cli()?;
            note(a, 3)
        },
    );
    let (notes, frames) = records(&seen.log, &[0x100]);
    assert_eq!((notes.len(), frames.len()), (6 * ROUNDS as usize, 3 * ROUNDS as usize));
    for (i, pair) in notes.chunks(2).enumerate() {
        assert_eq!((pair[0][0], pair[1][0]), (0x100, i as u64 % 3 + 1), "the interrupt comes first");
        assert_eq!(frames[i][1], pair[0][at(12)], "interrupt {i}");
        // The flags that the interrupted code goes on with.
        assert_eq!(frames[i][3] & rflags::IF, rflags::IF);
        assert!(i % 3 != 0 || frames[i][3] & rflags::CF != 0);
    }
}

/// Interrupts come into string instructions that write to a device, and those go on where they were.
#[test]
fn a_string_to_a_device_is_written_once_whatever_comes_in_between() {
    const WORDS: u32 = 3000;
    const TICKS: u64 = SHARED + 0x40;
    let code = assemble(64, CODE, |a| {
        handler(a, 0x40, |a| {
            // What is left and where it goes on belong together, wherever this is.
            let mut good = a.create_label();
            a.push(rax)?;
            a.lea(rax, qword_ptr(rdi + rcx * 4))?;
            a.cmp(rax, r12)?;
            a.je(good)?;
            a.mov(ebp, 1)?;
            a.set_label(&mut good)?;
            a.pop(rax)?;
            a.lock().inc(dword_ptr(TICKS))?;
            eoi(a)?;
            a.iretq()
        })?;
        apic_on(a)?;
        a.xor(ebp, ebp)?;
        a.mov(rdi, AT)?;
        a.mov(ecx, WORDS)?;
        a.lea(r12, qword_ptr(rdi + rcx * 4))?;
        a.mov(eax, 0x1234_5678)?;
        // Divide by 1, periodic, 50 µs.
        a.mov(dword_ptr(rsi + 0x3e0), 0xb)?;
        a.mov(dword_ptr(rsi + 0x320), 1 << 17 | 0x40)?;
        a.mov(dword_ptr(rsi + 0x380), 50)?;
        a.mov(r15d, ROUNDS)?;
        let mut again = a.create_label();
        a.set_label(&mut again)?;
        a.sti()?;
        a.rep().stosd()?;
        a.cli()?;
        a.mov(rdi, AT)?;
        a.mov(ecx, WORDS)?;
        a.dec(r15d)?;
        a.jnz(again)?;
        say(a, ebp)?;
        exit(a)
    });
    for engine in engines() {
        let g = Guest::new(engine, &code);
        let ran = g.run();
        assert_eq!((&ran.end, &ran.said[..]), (&End::Stopped, &[0][..]), "{engine:?}");
        assert!(g.peek(TICKS) > 0, "{engine:?}");
        let writes = g.ports.mmio.lock().expect("no panic");
        // One store may be several words.
        let mut next = AT;
        for (at, bytes) in writes.iter() {
            assert_eq!(*at, next, "{engine:?}");
            assert!(bytes.chunks(4).all(|b| b == 0x1234_5678u32.to_le_bytes()));
            next += bytes.len() as u64;
            if next == AT + u64::from(WORDS) * 4 {
                next = AT;
            }
        }
        assert_eq!((next, writes.iter().map(|w| w.1.len()).sum::<usize>()), (AT, (WORDS * ROUNDS * 4) as usize), "{engine:?}");
    }
}

/// `count` accesses in a row, `rounds` times, and how long they took.
fn accesses(engine: Engine, count: usize, tail: usize, rounds: u32) -> (Counters, f64) {
    let code = assemble(64, CODE, |a| {
        a.mov(rdi, AT)?;
        a.mov(ecx, rounds)?;
        let (mut again, mut last) = (a.create_label(), a.create_label());
        a.set_label(&mut again)?;
        for _ in 0..count {
            a.add(al, byte_ptr(rdi))?;
        }
        for _ in 0..tail {
            a.lea(rdx, qword_ptr(rdx + rcx * 8 + 1))?;
        }
        a.dec(ecx)?;
        a.jz(last)?;
        a.jmp(again)?;
        a.set_label(&mut last)?;
        exit(a)
    });
    let g = Guest::new(engine, &code);
    let started = Instant::now();
    let ran = g.run();
    assert_eq!(ran.end, End::Stopped);
    assert_eq!(g.ports.reads.load(Ordering::SeqCst), count as u64 * u64::from(rounds));
    (ran.counters, started.elapsed().as_secs_f64())
}

/// #5367: a block was made for each access of a row, from the next instruction on.
#[test]
fn accesses_in_a_row_have_no_block_each() {
    if engines().contains(&Engine::Translate) {
        // The fourth time each place would have one.
        let (c, _) = accesses(Engine::Translate, 4096, 0, 3);
        assert!(c.blocks < 100, "{c:?}");
    }
}

/// What is left of a block after an access isn't the interpreter's for good.
#[test]
fn what_follows_an_access_gets_a_block() {
    if engines().contains(&Engine::Translate) {
        let (c, _) = accesses(Engine::Translate, 1, 40, 5000);
        // The access, and at first the 43 instructions after it.
        assert!(c.interpreted < 5000 + 500, "{c:?}");
    }
}

/// What an access costs: `cargo test --release --test devices -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn what_an_access_costs() {
    for engine in engines() {
        for (what, count, tail, rounds) in
            [("16,384 in a row", 16384, 0, 40), ("the same one", 1, 0, 500_000), ("the same one, and 40 instructions", 1, 40, 500_000)]
        {
            let mut took: Vec<_> = (0..5).map(|_| accesses(engine, count, tail, rounds)).collect();
            took.sort_by(|a, b| a.1.total_cmp(&b.1));
            let (counters, seconds) = &took[2];
            println!("{engine:?}, {what}: {:.0} ns an access; {counters:?}", seconds * 1e9 / (count as f64 * f64::from(rounds)));
        }
    }
}
