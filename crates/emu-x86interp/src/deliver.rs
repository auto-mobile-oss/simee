//! Exceptions and interrupts through the IDT. Written by piece 8.
//!
//! Not built: what is behind a task gate, which long mode doesn't have.

use emu_x86cpu::{Activity, CpuState, Event, Exception, Segment, cr0, rflags, seg, vector};
use emu_x86walk::tlb;

use crate::access::{RSP, canonical, mask, read_system, write_system};
use crate::segment::{enter, gate_code, null_stack, plain_code, push_frame, rpl, switch_stack, switch_task, target, task_stack};
use crate::system::DR7_GD;
use crate::{By, Env, Refusal, Stop};

/// Delivers `event` through the IDT, turning faults on the way into the exceptions the manual names.
///
/// RIP has to be what the handler returns to: the instruction that faulted, or for a trap or an
/// interrupt the next one. For [`Event::Software`] it is on the instruction. A caller that uses
/// [`turn`](crate::turn()) delivers only interrupts and NMIs, when
/// [`takes_interrupt`](crate::takes_interrupt) and [`takes_nmi`](crate::takes_nmi) say so; the rest it does itself.
///
/// Besides the registers a handler starts with, it keeps:
///
/// - CR2, for a page fault, and drops the page from the TLB (SDM 5.10.4.1);
/// - [`Blocked`](emu_x86cpu::Blocked): the hold of an `sti` or a load of SS ends, and an NMI holds the
///   next one until `iret`;
/// - RF in the pushed flags (SDM 20.3.1.1): set for a fault, and as it is for the rest;
/// - DR7.GD, off for the handler of a #DB. DR6 is the caller's, before;
/// - the activity: a halted CPU runs again.
///
/// After [`Stop::Shutdown`] the activity is [`Activity::Shutdown`], and all else as it was at the third fault. After
/// [`Stop::Unsupported`], which only a task gate brings, no handler has been entered: the hold, the activity and DR7 are
/// as they were.
pub fn deliver<E: Env>(s: &mut CpuState, env: &mut E, event: Event) -> Result<(), Stop> {
    let mut event = event;
    s.blocked.nmi |= event == Event::Nmi;
    if let Event::Exception(e) = event {
        note(s, env, e);
    }
    loop {
        let entry = match event {
            Event::Exception(e) => Entry::exception(s, e),
            Event::Software(vector, len) => Entry::software(s, vector, len),
            Event::Interrupt(vector) => Entry::interrupt(s, vector),
            Event::Nmi => Entry::interrupt(s, vector::NMI),
        };
        let second = match enter_handler(s, env, &entry) {
            Ok(()) => return Ok(()),
            Err(Refusal::Fault(e)) => e,
            Err(Refusal::Unsupported) => return Err(Stop::Unsupported),
        };
        note(s, env, second);
        let first = if let Event::Exception(e) = event { Some(e.vector) } else { None };
        match together(first, second) {
            Some(e) => event = Event::Exception(e),
            None => {
                s.activity = Activity::Shutdown;
                return Err(Stop::Shutdown);
            }
        }
    }
}

/// What a page fault does as soon as it is found, delivered or not.
fn note<E: Env>(s: &mut CpuState, env: &mut E, e: Exception) {
    let Some(at) = e.address else { return };
    s.cr2 = at;
    if s.cr0 & cr0::PG != 0 {
        env.flush(s, tlb::invlpg(at, tlb::current_pcid(s.cr3, s.cr4)));
    }
}

/// What comes of `second`, raised while an exception with vector `first`, or something else, was being
/// delivered (SDM table 7-5): itself, #DF, or `None` for a shutdown.
fn together(first: Option<u8>, second: Exception) -> Option<Exception> {
    let contributory = |v: u8| matches!(v, vector::DE | vector::TS | vector::NP | vector::SS | vector::GP);
    let page = second.vector == vector::PF;
    let worse = contributory(second.vector) || page;
    match first {
        Some(vector::DF) if worse => None,
        Some(vector::PF) if worse => Some(Exception::double_fault()),
        Some(first) if contributory(first) && contributory(second.vector) => Some(Exception::double_fault()),
        _ => Some(second),
    }
}

/// One entry into a handler.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Entry {
    pub vector: u8,
    pub code: Option<u32>,
    /// What the handler returns to, and the flags it finds there.
    pub rip: u64,
    pub flags: u64,
    /// The EXT bit of the error code when the delivery fails: 1 unless the program asked for it (SDM 7.13).
    pub ext: u32,
    /// `int n`, `int3` or `into`: the gate's DPL counts.
    pub software: bool,
}

impl Entry {
    fn interrupt(s: &CpuState, vector: u8) -> Entry {
        Entry { vector, code: None, rip: s.rip, flags: s.rflags, ext: 1, software: false }
    }

    fn exception(s: &CpuState, e: Exception) -> Entry {
        // A #DB is a trap, or an instruction breakpoint, which leaves RF to its handler. The third kind, general detect, is
        // a fault that the manual gives RF like any other; but a Xeon 6975P-C and 8573C and an EPYC 7763 and 9V74 push it
        // off (crates/emu-x86diff). A #DF has it: the manual speaks only of faults, and Intel's CPUs and AMD's agree.
        let fault = e.vector != vector::DB;
        let flags = s.rflags | if fault { rflags::RF } else { 0 };
        Entry { code: e.code, flags, ..Entry::interrupt(s, e.vector) }
    }

    /// An error code that names the vector's gate: bit 1 is the IDT (SDM figure 7-7).
    fn named(&self) -> u32 {
        u32::from(self.vector) << 3 | 2 | self.ext
    }

    /// For an instruction of `len` bytes at RIP.
    pub fn software(s: &CpuState, vector: u8, len: u8) -> Entry {
        let rip = s.rip.wrapping_add(len.into()) & if s.is_64bit() { u64::MAX } else { mask(4) };
        Entry { vector, code: None, rip, flags: s.rflags & !rflags::RF, ext: 0, software: true }
    }
}

/// Enters the handler for `e`, or says what is in the way and changes nothing.
pub(crate) fn enter_handler<E: Env>(s: &mut CpuState, env: &mut E, e: &Entry) -> Result<(), Refusal> {
    if s.cr0 & cr0::PE == 0 {
        through_vector(s, env, e)?;
    } else if s.in_long_mode() {
        through_long_gate(s, env, e)?;
    } else {
        through_gate(s, env, e)?;
    }
    (s.blocked.after_sti, s.blocked.after_mov_ss) = (false, false);
    s.activity = Activity::Running;
    if e.vector == vector::DB && !e.software {
        s.dr[7] &= !DR7_GD;
    }
    Ok(())
}

/// Real mode (SDM 22.1.4): four bytes a vector, and no error codes.
fn through_vector<E: Env>(s: &mut CpuState, env: &mut E, e: &Entry) -> Result<(), Exception> {
    let at = u64::from(e.vector) * 4;
    if at + 3 > s.idt.limit.into() {
        return Err(Exception::protection(e.named()));
    }
    let [a, b, c, d] = read_system(s, env, s.idt.base.wrapping_add(at))?;
    let cs = plain_code(s, u16::from_le_bytes([c, d]));
    let rip = target(s, &cs, u16::from_le_bytes([a, b]).into(), 0)?;
    push_frame(s, env, 2, &[e.flags, s.seg[seg::CS].selector.into(), e.rip], false, e.ext)?;
    enter(s, cs, rip);
    s.rflags &= !(rflags::IF | rflags::TF | rflags::AC | rflags::RF);
    Ok(())
}

/// Bits of a gate's first eight bytes (SDM figures 7-2 and 7-8): its type with S above it, DPL and P.
struct Gate {
    kind: u8,
    dpl: u8,
    present: bool,
}

const fn gate(raw: u64) -> Gate {
    Gate { kind: (raw >> 40 & 0x1f) as u8, dpl: (raw >> 45 & 3) as u8, present: raw >> 47 & 1 != 0 }
}

/// What every gate is asked. `known` says that its type is one of the mode's.
fn check_gate(s: &CpuState, e: &Entry, gate: &Gate, known: bool) -> Result<(), Exception> {
    let named = e.named();
    if !known || e.software && gate.dpl < s.cpl() {
        Err(Exception::protection(named))
    } else if !gate.present {
        Err(Exception::not_present(named))
    } else {
        Ok(())
    }
}

/// The flags a handler starts with: interrupts off after an interrupt gate, whose type is even.
const fn handler_flags(flags: u64, kind: u8) -> u64 {
    let off = rflags::TF | rflags::NT | rflags::RF | rflags::VM;
    flags & !(off | if kind & 1 == 0 { rflags::IF } else { 0 })
}

/// Long mode (SDM 7.14): 16-byte gates, a frame of 8-byte values that always has the stack, and IST.
fn through_long_gate<E: Env>(s: &mut CpuState, env: &mut E, e: &Entry) -> Result<(), Exception> {
    let at = u64::from(e.vector) * 16;
    if at + 15 > s.idt.limit.into() {
        return Err(Exception::protection(e.named()));
    }
    let raw = u128::from_le_bytes(read_system(s, env, s.idt.base.wrapping_add(at))?);
    let (raw, high) = (raw as u64, (raw >> 64) as u64);
    let gate = gate(raw);
    check_gate(s, e, &gate, matches!(gate.kind, 0xe | 0xf))?;
    let cs = gate_code(s, env, (raw >> 16) as u16, false, e.ext)?;
    let rip = target(s, &cs, raw & 0xffff | raw >> 32 & 0xffff_0000 | high << 32, e.ext)?;

    let level = rpl(cs.selector);
    let switches = level != s.cpl();
    let sp = match (raw >> 32 & 7) as u32 {
        0 if switches => task_stack(s, env, level.into(), e.ext)?,
        0 => s.gpr[RSP],
        // IST1 is the fourth pointer after RSP0.
        ist => task_stack(s, env, 3 + ist, e.ext)?,
    } & !15;
    let values = [s.seg[seg::SS].selector.into(), s.gpr[RSP], e.flags, s.seg[seg::CS].selector.into(), e.rip, e.code.unwrap_or(0).into()];
    let pushed = &values[..if e.code.is_some() { 6 } else { 5 }];
    let len = pushed.len() * 8;
    let mut frame = [0; 48];
    for (place, value) in frame[..len].as_chunks_mut().0.iter_mut().rev().zip(pushed) {
        *place = value.to_le_bytes();
    }
    let at = sp.wrapping_sub(len as u64);
    if !canonical(s, at) || !canonical(s, sp.wrapping_sub(1)) {
        return Err(Exception::stack(e.ext));
    }
    let by = if level == 3 { By::User } else { By::Supervisor };
    if let Err(any) = write_system(s, env, at, by, &frame[..len]) {
        // The first push that can't be made names the fault, and they go down from `sp`.
        for n in 1..=pushed.len() as u64 {
            env.update(s, sp.wrapping_sub(8 * n), by, 8, false, &mut |_| None)?;
        }
        return Err(any);
    }

    s.gpr[RSP] = at;
    if switches {
        s.seg[seg::SS] = null_stack(level.into());
    }
    s.rflags = handler_flags(s.rflags, gate.kind);
    enter(s, cs, rip);
    Ok(())
}

/// Protected mode's 8-byte gates, from virtual-8086 mode too (SDM 7.12.1, 22.3.1).
#[inline(never)]
fn through_gate<E: Env>(s: &mut CpuState, env: &mut E, e: &Entry) -> Result<(), Refusal> {
    let at = u64::from(e.vector) * 8;
    if at + 7 > s.idt.limit.into() {
        return Err(Exception::protection(e.named()).into());
    }
    let raw = u64::from_le_bytes(read_system(s, env, s.idt.base.wrapping_add(at))?);
    let gate = gate(raw);
    check_gate(s, e, &gate, matches!(gate.kind, 5..=7 | 0xe | 0xf))?;
    let size = match gate.kind {
        5 => return Err(switch_task(s, env, (raw >> 16) as u16, false, e.ext)),
        6 | 7 => 2,
        _ => 4,
    };
    let cs = gate_code(s, env, (raw >> 16) as u16, false, e.ext)?;
    let rip = target(s, &cs, (raw & 0xffff | raw >> 32 & 0xffff_0000) & mask(size), e.ext)?;

    let level = rpl(cs.selector);
    let switches = level != s.cpl();
    let virtual_8086 = s.is_virtual_8086();
    let selector = |n: usize| u64::from(s.seg[n].selector);
    let mut values = Vec::with_capacity(10);
    if virtual_8086 {
        values.extend([seg::GS, seg::FS, seg::DS, seg::ES].map(selector));
    }
    if switches {
        values.extend([selector(seg::SS), s.gpr[RSP]]);
    }
    values.extend([e.flags, selector(seg::CS), e.rip]);
    values.extend(e.code.map(u64::from));

    // The pushes are the handler's, on its stack and in its mode.
    let mut after = s.clone();
    after.rflags = handler_flags(s.rflags, gate.kind);
    if switches {
        switch_stack(&mut after, env, level, e.ext)?;
    }
    enter(&mut after, cs, rip);
    push_frame(&mut after, env, size, &values, switches, e.ext)?;
    if virtual_8086 {
        for n in [seg::GS, seg::FS, seg::DS, seg::ES] {
            after.seg[n] = Segment::default();
        }
    }
    *s = after;
    Ok(())
}
