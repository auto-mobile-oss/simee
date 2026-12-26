//! One turn of a vCPU's loop: the instruction at RIP with everything a CPU does around it, from its
//! breakpoint to the trap after it. Written by piece 8.

use emu_x86cpu::{CodeSize, CpuState, Event, Exception, cr4, rflags, seg};
use emu_x86dec::{Fault, Insn, MAX_LEN, Mode, Model, Op, decode};
use emu_x86walk::By;

use crate::access::canonical;
use crate::system::DR6_BS;
use crate::{Env, Flush, Random, Step, Stop, deliver, step};

/// DR7's L0 to G3 (SDM 20.2.4).
pub(crate) const DR7_ENABLED: u64 = 0xff;

/// What a breakpoint watches: DR7's R/W field, with one bit for each kind of access.
const FETCH: u8 = 0;
const WRITE: u8 = 1;
const PORT: u8 = 2;
const ACCESS: u8 = 3;

/// Fetches, decodes and runs the instruction at RIP, and delivers what comes of it: a fault, a debug
/// exception before it or after it. Afterwards RIP is where the CPU goes on, in a handler or not.
///
/// The loop around it, for a machine that has only the interpreter:
///
/// ```ignore
/// loop {
///     // Between two instructions, in this order (SDM table 7-2). `turn` has delivered the traps.
///     if nmi_waits && takes_nmi(&s) {
///         deliver(&mut s, env, Event::Nmi)?;
///     } else if takes_interrupt(&s) && let Some(vector) = apic.acknowledge() {
///         deliver(&mut s, env, Event::Interrupt(vector))?;
///     }
///     if s.activity == Activity::Halted {
///         wait_for_an_interrupt();
///         continue;
///     }
///     turn(&mut s, env, &Model::ANDROID)?;
/// }
/// ```
///
/// One that has generated code too calls this for what that code leaves to the interpreter, and as long
/// as RFLAGS.TF is set, DR7 has a breakpoint enabled, or [`Blocked`](emu_x86cpu::Blocked) holds interrupts:
/// a block knows none of the three. When generated code reports an exception with an exact state, it goes
/// to [`deliver()`] as it is.
///
/// A trap after `mov ss` or `pop ss` waits for the next instruction (SDM 7.8.3). When the load of SS met a
/// data breakpoint, this turn runs that instruction too: nothing may come between the two. After an `int n`
/// the #DB comes before the handler's first instruction, as on a Xeon 6973P-C and 8573C. If the instruction faults
/// or is an INT1, the breakpoint is lost (a Xeon 6975P-C has it in DR6 after an INT1; an 8370C and EPYCs don't).
///
/// It never answers [`Step::Unsupported`]: that is [`Stop::Unsupported`] here, as from [`deliver()`].
pub fn turn<E: Env>(s: &mut CpuState, env: &mut E, model: &Model) -> Result<Step, Stop> {
    let mut held = 0;
    loop {
        let before = s.rflags;
        let (ran, hits) = if s.dr[7] & DR7_ENABLED == 0 {
            (run(s, env, model), 0)
        } else if let Some(hits) = at_breakpoint(s) {
            s.dr[6] = s.dr[6] & !0xf | hits;
            (Err(Exception::debug()), 0)
        } else {
            let mut watch = Watch { dr: s.dr, ports: s.cr4 & cr4::DE != 0, hits: 0, unstored: 0, env };
            let ran = run(s, &mut watch, model);
            // ENTER only asks whether the new stack could be written.
            let enters = matches!(ran, Ok((_, Op::Enter)));
            (ran, watch.hits | if enters { 0 } else { watch.unstored })
        };
        let (step, op) = match ran {
            Ok((Step::Unsupported, _)) => return Err(Stop::Unsupported),
            Ok(ran) => ran,
            Err(e) => {
                deliver(s, env, Event::Exception(e))?;
                return Ok(Step::Next);
            }
        };
        if s.blocked.after_mov_ss && hits != 0 && held == 0 {
            held = hits;
            continue;
        }
        // The handler's flags have TF off, and nothing is owed for the way there (SDM 20.3.1.4) but what was held before.
        let entered = matches!(op, Op::Int | Op::Int1 | Op::Int3) || op == Op::Into && before & rflags::OF != 0;
        let hits = match op {
            Op::Int1 => 0,
            _ if entered => held,
            _ => held | hits,
        };
        let single = match op {
            _ if entered => false,
            // "The processor will not generate this exception after the instruction that sets the TF flag" (SDM 3B 20.3.1.4),
            // which holds for POPF and IRET. These go by the flags they load, as emu-x86diff's tests/calls.rs has it from EPYCs:
            // a SYSRET that sets TF traps before the user's first instruction, and a kernel whose FMASK has TF isn't stepped into.
            Op::Syscall | Op::Sysret | Op::Sysretq => s.rflags & rflags::TF != 0,
            _ => before & rflags::TF != 0,
        };
        if hits != 0 || single && !s.blocked.after_mov_ss {
            s.dr[6] = s.dr[6] & !0xf | hits | if single { DR6_BS } else { 0 };
            deliver(s, env, Event::Exception(Exception::debug()))?;
            // A CPU that had just halted doesn't stay so.
            return Ok(Step::Next);
        }
        return Ok(step);
    }
}

/// Whether an interrupt can be delivered between these two instructions (SDM 7.8.1, 7.8.3).
pub const fn takes_interrupt(s: &CpuState) -> bool {
    s.rflags & rflags::IF != 0 && !s.blocked.after_sti && !s.blocked.after_mov_ss
}

/// Whether an NMI can. An `sti` holds one back too, as the manual lets it.
pub const fn takes_nmi(s: &CpuState) -> bool {
    !s.blocked.nmi && !s.blocked.after_sti && !s.blocked.after_mov_ss
}

fn run<E: Env>(s: &mut CpuState, env: &mut E, model: &Model) -> Result<(Step, Op), Exception> {
    let insn = fetch(s, env, model)?;
    Ok((step(s, env, &insn)?, insn.op()))
}

/// Where the byte at RIP is, before CS or its canonical form has anything against it.
fn linear_rip(s: &CpuState) -> u64 {
    if s.is_64bit() { s.rip } else { s.seg[seg::CS].base.wrapping_add(s.rip) & 0xffff_ffff }
}

/// Reads and decodes the instruction at RIP. A fetch goes to the next page only if the instruction does.
fn fetch<E: Env>(s: &CpuState, env: &mut E, model: &Model) -> Result<Insn, Exception> {
    let mode = match s.code_size() {
        CodeSize::Bits16 => Mode::Bits16,
        CodeSize::Bits32 => Mode::Bits32,
        CodeSize::Bits64 => Mode::Bits64,
    };
    let at = linear_rip(s);
    // How many bytes there are before CS's limit, or before addresses stop being canonical.
    let room = if s.is_64bit() {
        // Both ends are, almost always, and then so is all between them.
        if canonical(s, at) && canonical(s, at.wrapping_add(MAX_LEN as u64 - 1)) {
            MAX_LEN
        } else {
            (0..MAX_LEN as u64).take_while(|n| canonical(s, at.wrapping_add(*n))).count()
        }
    } else {
        (u64::from(s.seg[seg::CS].limit) + 1).saturating_sub(s.rip).min(MAX_LEN as u64) as usize
    };
    let mut bytes = [0; MAX_LEN];
    let mut have = 0;
    loop {
        if have >= room {
            return Err(Exception::protection(0));
        }
        let mut more = [0; MAX_LEN];
        let next = at.wrapping_add(have as u64);
        let read = env.fetch(s, if s.is_64bit() { next } else { next & 0xffff_ffff }, &mut more)?;
        let read = read.min(room - have);
        bytes[have..have + read].copy_from_slice(&more[..read]);
        have += read;
        match decode(model, mode, &bytes[..have], s.rip) {
            Ok(insn) => return Ok(insn),
            Err(Fault::NeedMore) => {}
            Err(Fault::TooLong) => return Err(Exception::protection(0)),
            Err(Fault::Undefined | Fault::NotOffered(..)) => return Err(Exception::undefined()),
        }
    }
}

/// The breakpoints that `size` bytes at `at` meet, as DR6 has them. `kinds` says which R/W fields count.
fn meets(dr: &[u64; 8], at: u64, size: usize, kinds: &[u8]) -> u64 {
    (0..4).fold(0, |hits, n| {
        let (enabled, field) = (dr[7] >> (2 * n) & 3 != 0, dr[7] >> (16 + 4 * n));
        // 1, 2, 8 and 4 bytes, of which the address leaves out the low bits (SDM 20.2.5).
        let len = [1, 2, 8, 4][(field >> 2 & 3) as usize];
        let first = dr[n] & !(len - 1);
        let apart = at.wrapping_sub(first) >= len && first.wrapping_sub(at) >= size as u64;
        if enabled && kinds.contains(&((field & 3) as u8)) && !apart { hits | 1 << n } else { hits }
    })
}

/// The instruction breakpoints at RIP. RF passes over them, and so does the load of SS before (SDM 7.8.3).
fn at_breakpoint(s: &CpuState) -> Option<u64> {
    if s.rflags & rflags::RF != 0 || s.blocked.after_mov_ss {
        return None;
    }
    let hits = meets(&s.dr, linear_rip(s), 1, &[FETCH]);
    (hits != 0).then_some(hits)
}

/// Looks at every access an instruction makes for data and port breakpoints. The CPU's own reads of its
/// tables aren't the instruction's.
struct Watch<'a> {
    dr: [u64; 8],
    /// CR4.DE: R/W field 2 is for ports.
    ports: bool,
    hits: u64,
    /// Those met by a read for a write that then stored nothing.
    unstored: u64,
    env: &'a mut dyn Env,
}

impl Watch<'_> {
    fn look(&mut self, at: u64, by: By, size: usize, write: bool) {
        if by != By::Implicit {
            self.hits |= meets(&self.dr, at, size, if write { &[WRITE, ACCESS] } else { &[ACCESS] });
        }
    }

    fn look_at_port(&mut self, port: u16, size: usize) {
        if self.ports {
            self.hits |= meets(&self.dr, port.into(), size, &[PORT]);
        }
    }
}

impl Env for Watch<'_> {
    fn fetch(&mut self, s: &CpuState, at: u64, into: &mut [u8; 15]) -> Result<usize, Exception> {
        self.env.fetch(s, at, into)
    }
    fn read(&mut self, s: &CpuState, at: u64, by: By, into: &mut [u8]) -> Result<(), Exception> {
        self.env.read(s, at, by, into)?;
        self.look(at, by, into.len(), false);
        Ok(())
    }
    fn write(&mut self, s: &CpuState, at: u64, by: By, from: &[u8]) -> Result<(), Exception> {
        self.env.write(s, at, by, from)?;
        self.look(at, by, from.len(), true);
        Ok(())
    }
    fn update(
        &mut self,
        s: &CpuState,
        at: u64,
        by: By,
        size: usize,
        locked: bool,
        f: &mut dyn FnMut(u128) -> Option<u128>,
    ) -> Result<(), Exception> {
        let mut stores = false;
        self.env.update(s, at, by, size, locked, &mut |old| {
            let new = f(old);
            stores = new.is_some();
            new
        })?;
        // A compare that failed writes back what it read (SDM 2A, CMPXCHG), and a check comes ahead of the write
        // itself: both meet what a write does.
        let hits = std::mem::take(&mut self.hits);
        self.look(at, by, size, true);
        if !stores {
            self.unstored |= std::mem::take(&mut self.hits);
        }
        self.hits |= hits;
        Ok(())
    }
    // Every element of a string instruction has to be seen.
    fn plain(&mut self, _: &CpuState, _: u64, _: bool) -> bool {
        false
    }
    fn port_read(&mut self, port: u16, into: &mut [u8]) {
        self.look_at_port(port, into.len());
        self.env.port_read(port, into);
    }
    fn port_write(&mut self, port: u16, from: &[u8]) {
        self.look_at_port(port, from.len());
        self.env.port_write(port, from);
    }
    fn msr_read(&mut self, msr: u32) -> Result<u64, Exception> {
        self.env.msr_read(msr)
    }
    fn msr_write(&mut self, msr: u32, value: u64) -> Result<(), Exception> {
        self.env.msr_write(msr, value)
    }
    fn cr8(&mut self) -> u8 {
        self.env.cr8()
    }
    fn set_cr8(&mut self, value: u8) {
        self.env.set_cr8(value);
    }
    fn flush(&mut self, s: &CpuState, what: Flush) {
        self.env.flush(s, what);
    }
    fn tsc(&mut self) -> u64 {
        self.env.tsc()
    }
    fn set_tsc_offset(&mut self, offset: u64) {
        self.env.set_tsc_offset(offset);
    }
    fn random(&mut self, from: Random) -> Option<u64> {
        self.env.random(from)
    }
    fn cpuid(&mut self, leaf: u32, subleaf: u32) -> [u32; 4] {
        self.env.cpuid(leaf, subleaf)
    }
    fn vector(&mut self, s: &mut CpuState, insn: &Insn, memory: Option<&mut [u8]>) -> Result<(), Exception> {
        self.env.vector(s, insn, memory)
    }
}
