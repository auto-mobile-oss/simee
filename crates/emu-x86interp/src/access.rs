//! What every group of instructions shares: registers by width, operands, the segment, canonical and
//! alignment checks around memory, the stack, and moving RIP.
//!
//! Nothing here changes the state before it can no longer fail: a caller computes first, makes its one
//! access that may fault, and then writes registers. An instruction that writes memory more than once
//! asks [`probe`] about every write before it makes the first.

use emu_x86cpu::{CpuState, Exception, cr0, rflags, seg};
use emu_x86dec::{Insn, Mem, Operand, Reg};
use emu_x86walk::{By, CR4_LA57, is_canonical};

use crate::{Env, Ran, Step};

/// Numbers of the registers that instructions use without naming them.
pub(crate) const RAX: usize = 0;
pub(crate) const RCX: usize = 1;
pub(crate) const RDX: usize = 2;
pub(crate) const RBX: usize = 3;
pub(crate) const RSP: usize = 4;
pub(crate) const RBP: usize = 5;
pub(crate) const RSI: usize = 6;
pub(crate) const RDI: usize = 7;

/// The bits of a value of `size` bytes, 1 to 8.
pub(crate) const fn mask(size: usize) -> u64 {
    u64::MAX >> (64 - size * 8)
}

/// The sign bit of a value of `size` bytes.
pub(crate) const fn sign_bit(size: usize) -> u64 {
    1 << (size * 8 - 1)
}

/// The low `size` bytes of `value`, sign-extended to 64 bits.
pub(crate) const fn sign_extend(value: u64, size: usize) -> u64 {
    let unused = 64 - size * 8;
    ((value << unused) as i64 >> unused) as u64
}

/// The low `size` bytes of general register `n`. For AH to BH use [`get`].
pub(crate) const fn low(s: &CpuState, n: usize, size: usize) -> u64 {
    s.gpr[n] & mask(size)
}

/// Writes the low `size` bytes of general register `n`: 4 bytes clear the upper half, 1 and 2 keep the
/// rest (SDM 1, 3.4.1.1).
pub(crate) const fn set_low(s: &mut CpuState, n: usize, size: usize, value: u64) {
    let keep = if size >= 4 { 0 } else { !mask(size) };
    s.gpr[n] = s.gpr[n] & keep | value & mask(size);
}

/// A general register's number, its size, and how far up its lowest bit is (8 for AH to BH).
fn place(reg: Reg) -> (usize, usize, u32) {
    let n = reg as usize;
    match n {
        1..=4 => (n - 1, 1, 0),
        // AH, CH, DH, BH.
        5..=8 => (n - 5, 1, 8),
        // SPL to R15B.
        9..=20 => (n - 5, 1, 0),
        21..=36 => (n - 21, 2, 0),
        37..=52 => (n - 37, 4, 0),
        53..=68 => (n - 53, 8, 0),
        _ => unreachable!("{reg:?} is not a general register"),
    }
}

/// A general register's value, zero-extended.
pub(crate) fn get(s: &CpuState, reg: Reg) -> u64 {
    let (n, size, up) = place(reg);
    s.gpr[n] >> up & mask(size)
}

/// Writes a general register, as [`set_low`] does.
pub(crate) fn set(s: &mut CpuState, reg: Reg, value: u64) {
    let (n, size, up) = place(reg);
    if up == 0 {
        set_low(s, n, size, value);
    } else {
        s.gpr[n] = s.gpr[n] & !0xff00 | (value & 0xff) << 8;
    }
}

/// A segment register's index in [`CpuState::seg`]; `None` for any other register.
pub(crate) const fn segment(reg: Reg) -> Option<usize> {
    Some(match reg {
        Reg::ES => seg::ES,
        Reg::CS => seg::CS,
        Reg::SS => seg::SS,
        Reg::DS => seg::DS,
        Reg::FS => seg::FS,
        Reg::GS => seg::GS,
        _ => return None,
    })
}

/// Who the running code is to paging. A read of the GDT, LDT, IDT or TSS is [`By::Implicit`] instead.
pub(crate) fn by(s: &CpuState) -> By {
    if s.cpl() == 3 { By::User } else { By::Supervisor }
}

/// Where a memory operand is: its segment's index, and its offset there.
pub(crate) fn address(s: &CpuState, mem: &Mem) -> (usize, u64) {
    let named = segment(mem.seg).unwrap_or(seg::DS);
    // 64-bit mode ignores the CS, DS, ES and SS prefixes (SDM 3.2.4), but still raises #SS
    // rather than #GP for an operand based on RSP or RBP.
    let segment = if s.is_64bit() && named < seg::FS {
        if matches!(mem.base, Some(Reg::RSP | Reg::RBP | Reg::ESP | Reg::EBP)) { seg::SS } else { seg::DS }
    } else {
        named
    };
    (segment, mem.offset(|r| get(s, r)))
}

/// The linear address of the `size` bytes at `offset` in segment `n`, or what the segment has against
/// them: #SS(0) for the stack's, #GP(0) for any other.
///
/// In 64-bit mode every byte has to be canonical (SDM 1, 3.3.7.1). Elsewhere the segment has to be
/// there, allow the access, and hold every byte (SDM 6.3 and 6.4). An access that wraps around a 4 GiB
/// segment, where the manual lets CPUs differ (6.3), is refused.
pub(crate) fn linear(s: &CpuState, n: usize, offset: u64, size: usize, write: bool) -> Result<u64, Exception> {
    let fault = || if n == seg::SS { Exception::stack(0) } else { Exception::protection(0) };
    let segment = &s.seg[n];
    let more = size as u64 - 1;
    if s.is_64bit() {
        let base = if n >= seg::FS { segment.base } else { 0 };
        let at = base.wrapping_add(offset);
        let la57 = s.cr4 & CR4_LA57 != 0;
        let fits = is_canonical(at, la57) && is_canonical(at.wrapping_add(more), la57);
        return if fits { Ok(at) } else { Err(fault()) };
    }
    let last = offset + more;
    let limit = u64::from(segment.limit);
    let mut fits = last <= limit;
    // Real and virtual-8086 mode have a limit but no types.
    if s.cr0 & cr0::PE != 0 && !s.is_virtual_8086() {
        let kind = segment.kind();
        let code = kind & 0b1000 != 0;
        // Bit 1: a data segment is writable, a code segment readable.
        let allowed = if write { !code && kind & 0b10 != 0 } else { !code || kind & 0b10 != 0 };
        if !segment.present() || !allowed {
            return Err(fault());
        }
        // Bit 2 of a data segment: it grows down, and the limit is the last offset below it.
        if !code && kind & 0b100 != 0 {
            let top = if segment.big() { 0xffff_ffff } else { 0xffff };
            fits = offset > limit && last <= top;
        }
    }
    if fits { Ok(segment.base.wrapping_add(offset) & 0xffff_ffff) } else { Err(fault()) }
}

/// Whether the access raises #AC: misaligned data at CPL 3 with CR0.AM and RFLAGS.AC. After what the
/// segment has against it, and before any page fault: SDM table 7-2 leaves the order of an instruction's
/// own faults to the CPU, and every one measured (Intel's and AMD's, crates/emu-x86diff) does it so.
pub(crate) fn misaligned(s: &CpuState, at: u64, size: usize) -> bool {
    at & (size as u64 - 1) != 0 && s.rflags & rflags::AC != 0 && s.cr0 & cr0::AM != 0 && s.cpl() == 3
}

/// [`linear`], for an access that has to be aligned when alignment is checked.
fn aligned(s: &CpuState, n: usize, offset: u64, size: usize, write: bool) -> Result<u64, Exception> {
    let at = linear(s, n, offset, size, write)?;
    if misaligned(s, at, size) { Err(Exception::alignment()) } else { Ok(at) }
}

/// How many of `len` bytes come before linear addresses start again at 0: all, but for an access that
/// wraps at the very top when addresses are `wide`, or else at 4 GiB.
const fn before_wrap(wide: bool, at: u64, len: usize) -> usize {
    let room = at.wrapping_neg() & if wide { u64::MAX } else { 0xffff_ffff };
    if room != 0 && room < len as u64 { room as usize } else { len }
}

/// Reads at a linear address of the running code.
pub(crate) fn read_linear<E: Env>(s: &CpuState, env: &mut E, at: u64, by: By, into: &mut [u8]) -> Result<(), Exception> {
    read_at(s, env, (s.is_64bit(), at), by, into)
}

/// Reads at an address and whether such addresses are wide.
fn read_at<E: Env>(s: &CpuState, env: &mut E, (wide, at): (bool, u64), by: By, into: &mut [u8]) -> Result<(), Exception> {
    let (first, rest) = into.split_at_mut(before_wrap(wide, at, into.len()));
    env.read(s, at, by, first)?;
    if rest.is_empty() { Ok(()) } else { env.read(s, 0, by, rest) }
}

/// Whether nothing is wrong with an address in this CPU's canonical form (SDM 4.5).
pub(crate) fn canonical(s: &CpuState, at: u64) -> bool {
    is_canonical(at, s.cr4 & CR4_LA57 != 0)
}

/// Reads from a descriptor table or the TSS, as the CPU itself. Long mode has all 64 bits of an address
/// here even while it runs 32-bit code; elsewhere addresses wrap at 4 GiB.
pub(crate) fn read_system<const N: usize, E: Env>(s: &CpuState, env: &mut E, at: u64) -> Result<[u8; N], Exception> {
    let mut bytes = [0; N];
    let long = s.in_long_mode();
    if long && !(canonical(s, at) && canonical(s, at.wrapping_add(N as u64 - 1))) {
        return Err(Exception::protection(0));
    }
    read_at(s, env, (long, if long { at } else { at & 0xffff_ffff }), By::Implicit, &mut bytes)?;
    Ok(bytes)
}

/// Writes for the CPU itself at an address as [`read_system`] has them, all of it or nothing.
pub(crate) fn write_system<E: Env>(s: &CpuState, env: &mut E, at: u64, by: By, from: &[u8]) -> Result<(), Exception> {
    write_at(s, env, (s.in_long_mode(), at), by, from)
}

/// Changes eight bytes of a descriptor table in one atomic step, at an address as [`read_system`] has them.
pub(crate) fn update_system<E: Env>(s: &CpuState, env: &mut E, at: u64, f: &mut dyn FnMut(u128) -> Option<u128>) -> Result<(), Exception> {
    update_at(s, env, (s.in_long_mode(), at), By::Implicit, 8, true, f)
}

/// Writes at a linear address of the running code, all of it or nothing.
pub(crate) fn write_linear<E: Env>(s: &CpuState, env: &mut E, at: u64, by: By, from: &[u8]) -> Result<(), Exception> {
    write_at(s, env, (s.is_64bit(), at), by, from)
}

fn write_at<E: Env>(s: &CpuState, env: &mut E, (wide, at): (bool, u64), by: By, from: &[u8]) -> Result<(), Exception> {
    let (first, rest) = from.split_at(before_wrap(wide, at, from.len()));
    if !rest.is_empty() {
        probe_at(s, env, (wide, at), by, from.len())?;
    }
    env.write(s, at, by, first)?;
    if rest.is_empty() { Ok(()) } else { env.write(s, 0, by, rest) }
}

/// Reads `size` bytes (1 to 8) at `offset` in segment `n`.
pub(crate) fn read<E: Env>(s: &CpuState, env: &mut E, n: usize, offset: u64, size: usize) -> Result<u64, Exception> {
    let at = aligned(s, n, offset, size, false)?;
    let mut bytes = [0; 8];
    read_linear(s, env, at, by(s), &mut bytes[..size])?;
    Ok(u64::from_le_bytes(bytes))
}

/// Writes the low `size` bytes (1 to 8) of `value` at `offset` in segment `n`.
pub(crate) fn write<E: Env>(s: &CpuState, env: &mut E, n: usize, offset: u64, size: usize, value: u64) -> Result<(), Exception> {
    let at = aligned(s, n, offset, size, true)?;
    write_linear(s, env, at, by(s), &value.to_le_bytes()[..size])
}

/// Raises what a write of `size` bytes (1 to 16) at `offset` in segment `n` would, and writes nothing.
pub(crate) fn probe<E: Env>(s: &CpuState, env: &mut E, n: usize, offset: u64, size: usize) -> Result<(), Exception> {
    let at = aligned(s, n, offset, size, true)?;
    probe_at(s, env, (s.is_64bit(), at), by(s), size)
}

/// Raises what a write of `size` bytes at a linear address of the running code would, and writes nothing.
pub(crate) fn probe_linear<E: Env>(s: &CpuState, env: &mut E, at: u64, by: By, size: usize) -> Result<(), Exception> {
    probe_at(s, env, (s.is_64bit(), at), by, size)
}

/// Of more than 16 bytes only for an access that wraps.
fn probe_at<E: Env>(s: &CpuState, env: &mut E, (wide, at): (bool, u64), by: By, size: usize) -> Result<(), Exception> {
    let first = before_wrap(wide, at, size);
    if first == size {
        return env.update(s, at, by, size, false, &mut |_| None);
    }
    for (at, len) in [(at, first), (0, size - first)] {
        for done in (0..len).step_by(16) {
            env.update(s, at + done as u64, by, (len - done).min(16), false, &mut |_| None)?;
        }
    }
    Ok(())
}

/// Reads `size` bytes (1 to 16) at `offset` in segment `n` and stores what `f` makes of them, if
/// anything: in one atomic step when `locked`. `f` may run more than once.
pub(crate) fn update<E: Env>(
    s: &CpuState,
    env: &mut E,
    (n, offset): (usize, u64),
    size: usize,
    locked: bool,
    f: &mut dyn FnMut(u128) -> Option<u128>,
) -> Result<(), Exception> {
    let at = aligned(s, n, offset, size, true)?;
    update_at(s, env, (s.is_64bit(), at), by(s), size, locked, f)
}

/// An access that wraps is two, and not atomic.
fn update_at<E: Env>(
    s: &CpuState,
    env: &mut E,
    (wide, at): (bool, u64),
    by: By,
    size: usize,
    locked: bool,
    f: &mut dyn FnMut(u128) -> Option<u128>,
) -> Result<(), Exception> {
    if before_wrap(wide, at, size) == size {
        return env.update(s, at, by, size, locked, f);
    }
    probe_at(s, env, (wide, at), by, size)?;
    let mut bytes = [0; 16];
    read_at(s, env, (wide, at), by, &mut bytes[..size])?;
    match f(u128::from_le_bytes(bytes)) {
        Some(new) => write_at(s, env, (wide, at), by, &new.to_le_bytes()[..size]),
        None => Ok(()),
    }
}

/// The first operand, of an instruction that has one.
pub(crate) fn first(insn: &Insn) -> Operand {
    insn.operand(0).unwrap_or_else(|| unreachable!("{:?} has an operand", insn.form()))
}

/// The first two operands, of an instruction that has them: the destination comes first.
pub(crate) fn pair(insn: &Insn) -> (Operand, Operand) {
    insn.operand(0).zip(insn.operand(1)).unwrap_or_else(|| unreachable!("{:?} has two operands", insn.form()))
}

/// An operand's size in bytes. An immediate is as wide as the instruction made it.
pub(crate) fn size_of(operand: &Operand) -> usize {
    match operand {
        Operand::Reg(r) => r.size(),
        Operand::Mem(m) => m.size.into(),
        _ => 8,
    }
}

/// The value of a general register, of memory, or an immediate, zero-extended.
pub(crate) fn load<E: Env>(s: &CpuState, env: &mut E, operand: &Operand) -> Result<u64, Exception> {
    match operand {
        Operand::Reg(r) => Ok(get(s, *r)),
        Operand::Mem(m) => {
            let (n, offset) = address(s, m);
            read(s, env, n, offset, m.size.into())
        }
        Operand::Imm(value) => Ok(*value),
        other => unreachable!("{other:?} has no value"),
    }
}

/// Writes a general register or memory.
pub(crate) fn store<E: Env>(s: &mut CpuState, env: &mut E, operand: &Operand, value: u64) -> Result<(), Exception> {
    match operand {
        Operand::Reg(r) => set(s, *r, value),
        Operand::Mem(m) => {
            let (n, offset) = address(s, m);
            write(s, env, n, offset, m.size.into(), value)?;
        }
        other => unreachable!("{other:?} can't be written"),
    }
    Ok(())
}

/// Replaces a general register's or memory's value with what `f` makes of it, if anything; memory
/// atomically when `locked`. `f` may run more than once, so what it leaves behind has to come from its
/// last run.
///
/// A 4-byte register is written even then, which clears its upper half: the operand was a destination.
pub(crate) fn modify<E: Env>(
    s: &mut CpuState,
    env: &mut E,
    operand: &Operand,
    locked: bool,
    mut f: impl FnMut(u64) -> Option<u64>,
) -> Result<(), Exception> {
    match operand {
        Operand::Reg(r) => {
            let old = get(s, *r);
            let new = f(old).unwrap_or(old);
            set(s, *r, new);
            Ok(())
        }
        Operand::Mem(m) => update(s, env, address(s, m), m.size.into(), locked, &mut |old| f(old as u64).map(u128::from)),
        other => unreachable!("{other:?} can't be written"),
    }
}

/// Whether the code may use `size` ports from `port` on, or #GP(0): by IOPL, or by the TSS's I/O
/// permission bit map (SDM 1, 19.5).
pub(crate) fn check_port<E: Env>(s: &CpuState, env: &mut E, port: u16, size: usize) -> Result<(), Exception> {
    let iopl = (s.rflags & rflags::IOPL) >> 12;
    if s.cr0 & cr0::PE == 0 || !s.is_virtual_8086() && u64::from(s.cpl()) <= iopl {
        return Ok(());
    }
    // 1 and 3 are 16-bit TSSs, which have no map. A word at 66H says where it starts.
    const MAP: u64 = 0x66;
    let limit = u64::from(s.tr.limit);
    if matches!(s.tr.kind(), 1 | 3) || limit < MAP + 1 {
        return Err(Exception::protection(0));
    }
    let word = read_system(s, env, s.tr.base.wrapping_add(MAP))?;
    let start = u64::from(u16::from_le_bytes(word)) + u64::from(port / 8);
    // Two bytes always, both inside the segment.
    if start + 1 > limit {
        return Err(Exception::protection(0));
    }
    let word = read_system(s, env, s.tr.base.wrapping_add(start))?;
    let used = ((1 << size) - 1) << (port % 8);
    if u16::from_le_bytes(word) & used == 0 { Ok(()) } else { Err(Exception::protection(0)) }
}

/// The stack pointer while an instruction pushes or pops: the state's own moves in [`Stack::commit`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stack {
    pub sp: u64,
    /// The bytes of RSP in use: 8 in 64-bit mode, else 4 or 2 by SS's B bit (SDM 1, 6.2.3).
    pub width: usize,
}

impl Stack {
    pub(crate) fn of(s: &CpuState) -> Stack {
        let width = if s.is_64bit() {
            8
        } else if s.seg[seg::SS].big() {
            4
        } else {
            2
        };
        Stack { sp: low(s, RSP, width), width }
    }

    /// Moves the pointer by `bytes`, wrapping at its width.
    pub(crate) const fn skip(&mut self, bytes: u64) {
        self.sp = self.sp.wrapping_add(bytes) & mask(self.width);
    }

    /// Pushes the low `size` bytes of `value`.
    pub(crate) fn push<E: Env>(&mut self, s: &CpuState, env: &mut E, size: usize, value: u64) -> Result<(), Exception> {
        self.skip((size as u64).wrapping_neg());
        write(s, env, seg::SS, self.sp, size, value)
    }

    /// Moves as a push does, and raises what it would, but writes nothing.
    pub(crate) fn probe_push<E: Env>(&mut self, s: &CpuState, env: &mut E, size: usize) -> Result<(), Exception> {
        self.skip((size as u64).wrapping_neg());
        probe(s, env, seg::SS, self.sp, size)
    }

    /// Pushes each of `values`, `size` bytes of it, or none of them.
    pub(crate) fn push_all<E: Env>(&mut self, s: &CpuState, env: &mut E, size: usize, values: &[u64]) -> Result<(), Exception> {
        let mut probe = *self;
        for _ in values {
            probe.probe_push(s, env, size)?;
        }
        values.iter().try_for_each(|value| self.push(s, env, size, *value))
    }

    pub(crate) fn pop<E: Env>(&mut self, s: &CpuState, env: &mut E, size: usize) -> Result<u64, Exception> {
        let value = read(s, env, seg::SS, self.sp, size)?;
        self.skip(size as u64);
        Ok(value)
    }

    /// Reads `size` bytes that are `bytes` above the pointer, which stays.
    pub(crate) fn peek<E: Env>(&self, s: &CpuState, env: &mut E, bytes: usize, size: usize) -> Result<u64, Exception> {
        let mut at = *self;
        at.skip(bytes as u64);
        at.pop(s, env, size)
    }

    /// Makes this the state's stack pointer.
    pub(crate) const fn commit(self, s: &mut CpuState) {
        set_low(s, RSP, self.width, self.sp);
    }
}

/// Where a near branch to `target` goes with an operand size of `size` bytes, or #GP(0) if no code can
/// be there: not canonical, or past CS's limit (SDM 2A, JMP). RIP hasn't moved then.
pub(crate) fn near(s: &CpuState, target: u64, size: usize) -> Result<u64, Exception> {
    let target = target & mask(size);
    let good = if s.is_64bit() { canonical(s, target) } else { target <= u64::from(s.seg[seg::CS].limit) };
    if good { Ok(target) } else { Err(Exception::protection(0)) }
}

/// Where the next instruction is. EIP has 32 bits even in 16-bit code: running past FFFFH doesn't start
/// again at 0, and the fetch there finds the limit (SDM 3B, "Segment Wraparound").
pub(crate) fn next_rip(s: &CpuState, insn: &Insn) -> u64 {
    if s.is_64bit() { insn.next_pc() } else { insn.next_pc() & 0xffff_ffff }
}

/// Ends an instruction that doesn't branch: RIP moves past it, unless it failed.
pub(crate) fn finish(s: &mut CpuState, insn: &Insn, ran: Result<(), Exception>) -> Ran {
    Some(ran.map(|()| {
        s.rip = next_rip(s, insn);
        Step::Next
    }))
}
