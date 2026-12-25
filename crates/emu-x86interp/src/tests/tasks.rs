//! What isn't built ends the machine, after what a CPU checks first, and nothing the guest runs panics.

use emu_x86cpu::{Activity, Event};

use super::system::*;
use super::*;
use crate::{Stop, deliver, turn};

const fn ts(selector: u16) -> Exception {
    Exception::invalid_tss(selector as u32)
}

const fn gp(selector: u16) -> Exception {
    Exception::protection(selector as u32)
}

/// A TSS that isn't there, one that is too short, and 16-bit ones, by selectors the tables have for something else.
const GONE: u16 = ABSENT;
const SHORT: u16 = FRESH;
const SMALL: u16 = READ_ONLY;

/// Makes them TSSs, busy or not.
fn more_tasks(ram: &mut Ram, busy: bool) {
    let busy = if busy { 2 } else { 0 };
    set_descriptor(ram, GONE, descriptor(TSS32 as u32, 0x67, 0x09 | busy, 0));
    set_descriptor(ram, SHORT, descriptor(TSS32 as u32, 0x66, 0x89 | busy, 0));
    set_descriptor(ram, SMALL, descriptor(TSS32 as u32, 0x2c, 0x81 | busy, 0));
}

#[test]
fn iret_with_nt_looks_at_the_task_it_would_return_to() {
    for (link, error) in [
        (0, Some(ts(0))),
        (KDATA, Some(ts(KDATA))),
        // An LDT's selector, one past the table, and a TSS that nobody waits in.
        (4, Some(ts(4))),
        (0xf0, Some(ts(0xf0))),
        (TASK32, Some(ts(TASK32))),
        (GONE, Some(Exception::not_present(GONE.into()))),
        (SHORT, Some(ts(SHORT))),
        (SMALL, None),
        (BUSY, None),
        // The RPL doesn't count.
        (BUSY | 3, None),
    ] {
        for (mut s, mut ram) in [protected(), protected_user()] {
            more_tasks(&mut ram, true);
            ram.poke(TSS32, &link.to_le_bytes());
            s.rflags |= rflags::NT;
            if let Some(error) = error {
                assert_eq!(fault(&s, &ram, &[0xcf]), error, "{link:x}");
            } else {
                let before = (s.clone(), ram.clone());
                assert_eq!(run(&mut s, &mut ram, &[0xcf]), Ok(Step::Unsupported), "{link:x}");
                assert_eq!((s, ram), before);
            }
        }
    }
    // A TSS too short for a link, and one that isn't mapped.
    let (mut s, mut ram) = protected_user();
    s.rflags |= rflags::NT;
    s.tr.limit = 0;
    assert_eq!(fault(&s, &ram, &[0xcf]), ts(TASK32));
    s.tr.limit = 0x67;
    ram.no_read.insert(TSS32);
    assert_eq!(fault(&s, &ram, &[0xcf]).address, Some(TSS32));
}

/// ```asm
///   pushfd
///   or dword ptr [esp], 0x4000
///   popfd
///   iretd
/// ```
#[test]
fn a_program_that_sets_nt_can_not_panic_the_machine() {
    let code = [0x9c, 0x81, 0x0c, 0x24, 0x00, 0x40, 0x00, 0x00, 0x9d, 0xcf];
    for link in [0, BUSY] {
        let (mut s, mut ram) = protected_user();
        ram.poke(CODE, &code);
        ram.poke(TSS32, &link.to_le_bytes());
        for _ in 0..3 {
            assert_eq!(turn(&mut s, &mut ram, &Model::ANDROID), Ok(Step::Next));
        }
        let ran = turn(&mut s, &mut ram, &Model::ANDROID);
        if link == 0 {
            assert_eq!((ran, s.rip, s.cpl()), (Ok(Step::Next), HANDLERS + 16 * 10, 0));
            // The code, then where the instruction is.
            assert_eq!((ram.peek(s.gpr[4], 4), ram.peek(s.gpr[4] + 4, 4)), (0, CODE + 9));
        } else {
            assert_eq!((ran, s.rip, s.activity), (Err(Stop::Unsupported), CODE + 9, Activity::Running));
        }
    }
}

/// `jmp` and `call` to a selector in 32-bit code.
fn far(op: u8, selector: u16) -> [u8; 7] {
    let [a, b] = selector.to_le_bytes();
    [op, 0, 0, 0, 0, a, b]
}

#[test]
fn a_far_transfer_to_a_task() {
    for op in [0xea, 0x9a] {
        for (selector, error) in [
            (TASK32, None),
            (SMALL, None),
            (BUSY, Some(gp(BUSY))),
            (GONE, Some(Exception::not_present(GONE.into()))),
            (SHORT, Some(ts(SHORT))),
        ] {
            let (mut s, mut ram) = protected();
            more_tasks(&mut ram, false);
            // Straight there, and by a task gate for anybody.
            for (through, user) in [(selector, false), (GATE32, false), (GATE32, true)] {
                if through == GATE32 {
                    ram.poke(GDT + u64::from(GATE32), &gate(5, 3, selector, 0, 0)[..8]);
                }
                if user {
                    s = protected_user().0;
                }
                let bytes = far(op, through);
                if let Some(error) = error {
                    assert_eq!(fault(&s, &ram, &bytes), error, "{op:x} {selector:x}");
                } else {
                    let before = (s.clone(), ram.clone());
                    assert_eq!(run(&mut s, &mut ram, &bytes), Ok(Step::Unsupported), "{op:x} {selector:x}");
                    assert_eq!((&s, &ram), (&before.0, &before.1));
                }
            }
            // The TSS itself is the kernel's.
            if error.is_none() {
                assert_eq!(fault(&protected_user().0, &ram, &far(op, selector)), gp(selector));
            }
        }
    }
}

#[test]
fn a_task_gate_in_the_idt() {
    for (selector, code) in [(TASK32, None), (BUSY, Some(BUSY)), (KDATA, Some(KDATA)), (4, Some(4))] {
        let (s, mut ram) = protected_user();
        ram.poke(IDT32 + 8 * 0x80, &gate(5, 3, selector, 0, 0)[..8]);
        let (mut after, mut asked) = (s.clone(), s.clone());
        let ran = deliver(&mut after, &mut ram, Event::Interrupt(0x80));
        let by_itself = run(&mut asked, &mut ram, &[0xcd, 0x80]);
        if let Some(code) = code {
            // #GP, whose code says who asked in its bit 0.
            assert_eq!((ran, after.rip), (Ok(()), HANDLERS + 16 * 13), "{selector:x}");
            assert_eq!(ram.peek(after.gpr[4], 4), u64::from(code) | 1);
            assert_eq!(by_itself, Err(gp(code)));
        } else {
            assert_eq!((ran, by_itself), (Err(Stop::Unsupported), Ok(Step::Unsupported)));
            assert_eq!(after, s);
        }
        assert_eq!(asked, s);
    }
}

/// Bytes at random in every mode, with tables that are mostly good: no turn may panic, whatever it ends in.
#[test]
fn nothing_a_guest_runs_panics() {
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    // Where a register may well point, and the ends of what it can hold.
    let places = [0, 1, DATA, GDT, IDT32, TSS32, 0x7fff, 0xffff, 0xffff_fff9, u64::MAX, 1 << 47, 0xffff_8000_0000_0000];
    let modes = [kernel, user_mode, compatibility, protected, protected_user, || virtual_8086(3), || (state(Mode::Bits16), Ram::default())];
    let (mut unsupported, mut count) = (0, 0);
    for mode in modes {
        let (start, tables) = mode();
        for _ in 0..6_000 {
            let (mut s, mut ram) = (start.clone(), tables.clone());
            for n in 0..16 {
                let any = random();
                s.gpr[n] = match any % 4 {
                    0 => any >> 32,
                    1 => u64::from(any as u8 & 0xf8),
                    _ => places[(any >> 8) as usize % places.len()].wrapping_add(any >> 60),
                };
            }
            // Mostly a stack that works, or few instructions would come to an end.
            if !random().is_multiple_of(4) {
                s.gpr[4] = STACK;
            }
            s.rflags |= random() & (rflags::DEFINED & !rflags::VM);
            s.cr4 |= random() & (cr4::DE | cr4::TSD);
            if s.cpl() == 0 && random().is_multiple_of(8) {
                s.dr[7] = random() & 0xffff_23ff | 0x400;
            }
            let at = if s.is_64bit() { s.rip } else { s.seg[seg::CS].base + s.rip };
            // Every other one from the two-byte map.
            let mut code = [random().to_le_bytes(), random().to_le_bytes()].concat();
            if random().is_multiple_of(2) {
                code[0] = 0x0f;
            }
            ram.poke(at, &code);
            // What the CPU itself does with SSE, MMX and x87 isn't in this crate.
            ram.operation = Some(|_, _| Ok(()));
            for _ in 0..3 {
                count += 1;
                match turn(&mut s, &mut ram, &Model::ANDROID) {
                    Ok(Step::Halt) | Err(Stop::Shutdown) => break,
                    Ok(_) => {}
                    Err(Stop::Unsupported) => {
                        unsupported += 1;
                        break;
                    }
                }
            }
        }
    }
    // All that decodes is built, but for a task switch, and these bytes ask for none.
    assert!(count > 100_000 && unsupported == 0, "{count} turns, {unsupported} unsupported");
}
