//! `movs`, `stos`, `cmps`, `scas`, `lods`, `ins` and `outs`, a page at a time. Written by piece 2.
//!
//! Every element is a whole iteration: its memory, then its registers. So a fault half way leaves the
//! registers at the element that faulted, and running the instruction again goes on there. The flags of
//! `cmps` and `scas` are the exception: they change when the instruction ends, since a fault before
//! that restores the ones from before it (SDM 2B, REP).
//!
//! In 64-bit code with 32-bit addresses a repeated one clears RCX's upper half before anything else, so with
//! a count of 0 and when its first element faults too, and `movs` and `stos` clear those of their RSI and RDI. Intel's
//! CPUs do exactly this (crates/emu-x86diff), and the model is one; AMD's write only what an iteration moves.
//! `ins` and `outs` couldn't be compared, and are taken to do as `lods`.

use emu_x86cpu::{CpuState, Exception, rflags, seg};
use emu_x86dec::{Insn, Mem, Op, Operand};

use crate::access::{
    RAX, RCX, RDI, RDX, RSI, address, by, check_port, linear, low, mask, misaligned, next_rip, probe, read, read_linear, set_low, write,
    write_linear,
};
use crate::turn::DR7_ENABLED;
use crate::{Env, Ran, Step, alu};

const PAGE: u64 = 4096;
/// So many elements go one at a time before whoever runs this can look for interrupts: about 10 us of them, where a page's worth of bytes
/// was 300 (#4837).
const AT_ONCE: usize = 128;

/// One string instruction, taken apart.
struct Elements {
    op: Op,
    /// The size of an element, and of the index and count registers in use.
    size: usize,
    width: usize,
    /// The segment at RSI, after a prefix. RDI's is always ES.
    source: usize,
    /// What an element adds to RSI and RDI.
    stride: u64,
    repeated: bool,
}

pub(crate) fn step<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Ran {
    let op = match insn.op() {
        Op::Movsb | Op::Movsw | Op::Movsd | Op::Movsq => Op::Movsb,
        Op::Stosb | Op::Stosw | Op::Stosd | Op::Stosq => Op::Stosb,
        Op::Lodsb | Op::Lodsw | Op::Lodsd | Op::Lodsq => Op::Lodsb,
        Op::Cmpsb | Op::Cmpsw | Op::Cmpsd | Op::Cmpsq => Op::Cmpsb,
        Op::Scasb | Op::Scasw | Op::Scasd | Op::Scasq => Op::Scasb,
        Op::Insb | Op::Insw | Op::Insd => Op::Insb,
        Op::Outsb | Op::Outsw | Op::Outsd => Op::Outsb,
        _ => return None,
    };
    // `movsd` and `cmpsd` are also SSE2's names.
    if insn.operands().any(|o| matches!(o, Operand::Reg(r) if r.is_xmm())) {
        return None;
    }
    // The operand at RSI, or the only one.
    let mem = insn.operands().fold(None, |found: Option<Mem>, o| match o {
        Operand::Mem(m) if found.is_none() || m.base.is_some_and(is_source) => Some(m),
        _ => found,
    })?;
    let size = usize::from(mem.size);
    let stride = if s.rflags & rflags::DF != 0 { (size as u64).wrapping_neg() } else { size as u64 };
    let elements = Elements {
        op,
        size,
        width: mem.addr_size.into(),
        source: address(s, &mem).0,
        stride,
        // Either prefix repeats those that compare nothing.
        repeated: insn.rep() || insn.repne(),
    };
    Some(run(s, env, insn, &elements))
}

const fn is_source(r: emu_x86dec::Reg) -> bool {
    use emu_x86dec::Reg;
    matches!(r, Reg::SI | Reg::ESI | Reg::RSI)
}

fn run<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn, e: &Elements) -> Result<Step, Exception> {
    // Asked even when it repeats 0 times, as Intel's and AMD's CPUs do.
    if matches!(e.op, Op::Insb | Op::Outsb) {
        check_port(s, env, low(s, RDX, 2) as u16, e.size)?;
    }
    if !e.repeated {
        if let Some(flags) = element(s, env, e)? {
            s.rflags = s.rflags & !rflags::ARITHMETIC | flags;
        }
        s.rip = next_rip(s, insn);
        return Ok(Step::Next);
    }
    if e.width == 4 && s.is_64bit() {
        bump(s, e, RCX, 0);
        if matches!(e.op, Op::Movsb | Op::Stosb) {
            move_indexes(s, e, 0);
        }
    }
    // With TF on, every iteration ends in a trap (SDM 20.3.1.4), which is the caller's to raise; and one that
    // meets a data breakpoint does.
    let single = s.rflags & rflags::TF != 0 || s.dr[7] & DR7_ENABLED != 0;
    let mut try_many = !single;
    for _ in 0..if single { 1 } else { AT_ONCE } {
        if low(s, RCX, e.width) == 0 {
            break;
        }
        if try_many && let Some(done) = many(s, env, e) {
            advance(s, e, done);
            break;
        }
        let page = pages(s, e);
        let flags = element(s, env, e)?;
        // An element across the end of a page goes alone; the ones after it may go together again.
        try_many = !single && pages(s, e) != page;
        let left = low(s, RCX, e.width) - 1;
        set_low(s, RCX, e.width, left);
        if let Some(flags) = flags {
            let equal = flags & rflags::ZF != 0;
            if left == 0 || equal != insn.rep() {
                s.rflags = s.rflags & !rflags::ARITHMETIC | flags;
                s.rip = next_rip(s, insn);
                return Ok(Step::Next);
            }
        }
    }
    Ok(ended(s, insn, e))
}

/// The linear pages RSI and RDI point into.
fn pages(s: &CpuState, e: &Elements) -> (u64, u64) {
    let page = |n: usize, segment: usize| {
        let base = if s.is_64bit() && segment < seg::FS { 0 } else { s.seg[segment].base };
        base.wrapping_add(low(s, n, e.width)) / PAGE
    };
    (page(RSI, e.source), page(RDI, seg::ES))
}

/// Moves on if the count ran out.
fn ended(s: &mut CpuState, insn: &Insn, e: &Elements) -> Step {
    if low(s, RCX, e.width) != 0 {
        return Step::Repeat;
    }
    s.rip = next_rip(s, insn);
    Step::Next
}

fn bump(s: &mut CpuState, e: &Elements, n: usize, by: u64) {
    let to = low(s, n, e.width).wrapping_add(by);
    set_low(s, n, e.width, to);
}

/// One element: its accesses, then the index registers. The flags, for those that compare.
fn element<E: Env>(s: &mut CpuState, env: &mut E, e: &Elements) -> Result<Option<u64>, Exception> {
    let size = e.size;
    let (from, to) = (low(s, RSI, e.width), low(s, RDI, e.width));
    let mut flags = None;
    match e.op {
        Op::Movsb => {
            let value = read(s, env, e.source, from, size)?;
            write(s, env, seg::ES, to, size, value)?;
        }
        Op::Stosb => write(s, env, seg::ES, to, size, s.gpr[RAX])?,
        Op::Lodsb => {
            let value = read(s, env, e.source, from, size)?;
            set_low(s, RAX, size, value);
        }
        Op::Cmpsb => {
            let left = read(s, env, e.source, from, size)?;
            let right = read(s, env, seg::ES, to, size)?;
            flags = Some(alu::sub(left, right, 0, size).1);
        }
        Op::Scasb => {
            let right = read(s, env, seg::ES, to, size)?;
            flags = Some(alu::sub(low(s, RAX, size), right, 0, size).1);
        }
        Op::Insb => {
            // The port is read once, and only for memory that takes the value.
            probe(s, env, seg::ES, to, size)?;
            let mut bytes = [0; 8];
            env.port_read(low(s, RDX, 2) as u16, &mut bytes[..size]);
            write(s, env, seg::ES, to, size, u64::from_le_bytes(bytes))?;
        }
        _ => {
            let value = read(s, env, e.source, from, size)?;
            env.port_write(low(s, RDX, 2) as u16, &value.to_le_bytes()[..size]);
        }
    }
    move_indexes(s, e, e.stride);
    Ok(flags)
}

/// Moves the index registers the instruction uses.
fn move_indexes(s: &mut CpuState, e: &Elements, by: u64) {
    if matches!(e.op, Op::Movsb | Op::Lodsb | Op::Cmpsb | Op::Outsb) {
        bump(s, e, RSI, by);
    }
    if !matches!(e.op, Op::Lodsb | Op::Outsb) {
        bump(s, e, RDI, by);
    }
}

fn advance(s: &mut CpuState, e: &Elements, elements: u64) {
    move_indexes(s, e, e.stride.wrapping_mul(elements));
    bump(s, e, RCX, elements.wrapping_neg());
}

/// `rep movs` and `rep stos` going up, as far as the nearer end of a page in one access: how many
/// elements it did. `None`, having changed nothing, for whatever has to go one at a time.
///
/// It tells an overlap by linear addresses. Two mappings of one physical page that overlap in a
/// repeated move are the one case where that isn't what single elements give.
#[inline(never)]
fn many<E: Env>(s: &CpuState, env: &mut E, e: &Elements) -> Option<u64> {
    let size = e.size as u64;
    let count = low(s, RCX, e.width);
    if count < 2 || s.rflags & rflags::DF != 0 || !matches!(e.op, Op::Movsb | Op::Stosb) {
        return None;
    }
    // Up to the end of the page, and of the address size.
    let room = |offset: u64, at: u64| (PAGE - at % PAGE).min((mask(e.width) - offset).saturating_add(1));
    let to = low(s, RDI, e.width);
    let at = linear(s, seg::ES, to, e.size, true).ok()?;
    let mut bytes = room(to, at).min(count.saturating_mul(size));
    let mut buffer = [0; PAGE as usize];
    let from = if e.op == Op::Movsb {
        let from = low(s, RSI, e.width);
        let source = linear(s, e.source, from, e.size, false).ok()?;
        bytes = bytes.min(room(from, source));
        // Elements that read what earlier ones wrote.
        let ahead = at.wrapping_sub(source);
        if ahead != 0 {
            bytes = bytes.min(ahead);
        }
        Some((from, source))
    } else {
        None
    };
    bytes -= bytes % size;
    let len = bytes as usize;
    if bytes < 2 * size || misaligned(s, at, e.size) || linear(s, seg::ES, to, len, true).is_err() {
        return None;
    }
    // The source first: to ask for the destination sets its dirty bit, and an element whose load faults stores nothing.
    let readable = from.is_none_or(|(from, source)| {
        !misaligned(s, source, e.size) && linear(s, e.source, from, len, false).is_ok() && env.plain(s, source, false)
    });
    if !readable || !env.plain(s, at, true) {
        return None;
    }
    let chunk = &mut buffer[..len];
    if let Some((_, source)) = from {
        read_linear(s, env, source, by(s), chunk).ok()?;
    } else {
        let value = s.gpr[RAX].to_le_bytes();
        for element in chunk.chunks_exact_mut(e.size) {
            element.copy_from_slice(&value[..e.size]);
        }
    }
    write_linear(s, env, at, by(s), chunk).ok()?;
    Some(bytes / size)
}
