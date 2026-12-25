//! One vCPU's loop: requests, the timer, interrupts, `hlt`, and an instruction or a block at a time in between.

use std::fmt::Write;

use emu_lapic::{Lapic, Wake};
use emu_x86cpu::{Activity, CodeSize, CpuState, Event, rflags, seg};
use emu_x86dec::{Insn, MAX_LEN, Mode, Model, decode};
use emu_x86interp::{Env, Flush, Shutdown, deliver, step, turn};

use crate::irq::{Irq, Start, request};
use crate::mmu::Bus;
use crate::time::NEVER;
use crate::{Board, End, Inner};

/// What the interpreter decoded last at each place, by the low bits of the address. The bytes are compared each time, so
/// nothing has to be dropped when the guest changes its code.
struct Decoded {
    at: Box<[Option<Known>]>,
}

#[derive(Clone, Copy)]
struct Known {
    pc: u64,
    mode: CodeSize,
    len: usize,
    bytes: [u8; MAX_LEN],
    insn: Insn,
}

/// How many instructions are kept decoded.
const KNOWN: usize = 1 << 14;

impl Decoded {
    fn new() -> Decoded {
        Decoded { at: vec![None; KNOWN].into() }
    }

    /// The instruction at RIP, if it is all in one page and nothing is wrong with it. [`turn`] finds out about the others.
    fn next(&mut self, s: &CpuState, bus: &mut Bus<'_>) -> Option<Insn> {
        let mode = s.code_size();
        // Outside 64-bit mode CS has a base and a limit.
        let at = if mode == CodeSize::Bits64 { s.rip } else { s.seg[seg::CS].base.wrapping_add(s.rip) & 0xffff_ffff };
        let mut bytes = [0; MAX_LEN];
        let have = bus.fetch(s, at, &mut bytes).ok()?;
        let slot = &mut self.at[s.rip as usize % KNOWN];
        let same = |k: &Known| k.pc == s.rip && k.mode == mode && k.len <= have && k.bytes[..k.len] == bytes[..k.len];
        let known = match slot {
            Some(known) if same(known) => known,
            _ => {
                let size = match mode {
                    CodeSize::Bits16 => Mode::Bits16,
                    CodeSize::Bits32 => Mode::Bits32,
                    CodeSize::Bits64 => Mode::Bits64,
                };
                let insn = decode(&Model::ANDROID, size, &bytes[..have], s.rip).ok()?;
                slot.insert(Known { pc: s.rip, mode, len: insn.next_pc().wrapping_sub(s.rip) as usize, bytes, insn })
            }
        };
        let fits = mode == CodeSize::Bits64 || s.rip + known.len as u64 - 1 <= u64::from(s.seg[seg::CS].limit);
        fits.then_some(known.insn)
    }
}

/// DR7's bits that turn a breakpoint on (SDM 20.2.4).
const DR7_ENABLED: u64 = 0xff;

pub(crate) struct Vcpu<'a> {
    inner: &'a Inner,
    cpu: usize,
    s: CpuState,
    bus: Bus<'a>,
    decoded: Decoded,
    /// The timer as `deadline` was worked out from it: what the APIC said, and the TSC's offset.
    timer: (Option<Wake>, u64),
    /// The counter's value when it is due.
    deadline: u64,
    /// What the alarm has.
    armed: u64,
}

impl<'a> Vcpu<'a> {
    pub fn new(inner: &'a Inner, cpu: usize, board: &'a dyn Board, s: CpuState) -> Vcpu<'a> {
        let irq = Irq::new(Lapic::new(cpu as u32, cpu == 0));
        let mut bus = Bus::new(inner, cpu, board, irq);
        bus.offset = s.msr.tsc_offset;
        Vcpu { inner, cpu, s, bus, decoded: Decoded::new(), timer: (None, 0), deadline: NEVER, armed: NEVER }
    }

    pub fn run(mut self) -> End {
        self.bus.enter();
        let end = loop {
            if let Some(end) = self.once() {
                break end;
            }
        };
        self.inner.alarm.set(self.cpu, NEVER);
        self.publish_counters();
        end
    }

    fn publish_counters(&self) {
        *self.inner.counters(self.cpu) = self.bus.counters;
    }

    /// What there is to do before the next instruction, and then that.
    fn once(&mut self) -> Option<End> {
        if self.inner.mail[self.cpu].bell.is_rung()
            && let Some(end) = self.requests()
        {
            return Some(end);
        }
        if self.bus.irq.lapic.next_timer() != self.timer.0 || self.s.msr.tsc_offset != self.timer.1 {
            self.set_timer();
        }
        // One that waits for a startup IPI takes nothing else (SDM table 11-1, note 1).
        if self.s.activity != Activity::WaitForSipi
            && let Some(event) = self.bus.irq.take(&self.s)
            && let Err(Shutdown) = deliver(&mut self.s, &mut self.bus, event)
        {
            return Some(self.shutdown("a fault while delivering a double fault"));
        }
        if self.s.activity != Activity::Running {
            self.wait();
            return None;
        }
        if self.instruction().is_err() {
            return Some(self.shutdown("a fault while delivering a double fault"));
        }
        self.bus.unsupported.map(|what| self.shutdown(what))
    }

    #[cold]
    fn requests(&mut self) -> Option<End> {
        let mail = &self.inner.mail[self.cpu];
        let bits = mail.bell.take();
        if let Some(inside) = &self.bus.inside {
            inside.point();
        }
        self.bus.counters.polls_taken += 1;
        self.publish_counters();
        if bits & request::STOP != 0 {
            // For whoever runs this vCPU again.
            mail.bell.request(request::STOP);
            return Some(End::Stopped);
        }
        if bits & request::TIMER != 0 {
            self.armed = NEVER;
            self.expire();
        }
        if bits & request::MAIL != 0 {
            match self.bus.irq.collect(mail) {
                Some(Start::Init) => self.init(),
                // Only a CPU that waits for it takes one (SDM 10.4.4.1).
                Some(Start::At(page)) if self.s.activity == Activity::WaitForSipi => {
                    let cs = &mut self.s.seg[seg::CS];
                    cs.selector = u16::from(page) << 8;
                    cs.base = u64::from(page) << 12;
                    self.s.rip = 0;
                    self.s.activity = Activity::Running;
                }
                _ => {}
            }
        }
        None
    }

    /// INIT: as after a reset, but for what SDM table 11-1 says it keeps.
    fn init(&mut self) {
        let old = &self.s;
        let mut s = CpuState::reset(self.cpu == 0);
        s.fpu = old.fpu.clone();
        // CD and NW stay as they were.
        const CACHES: u64 = 3 << 29;
        s.cr0 = s.cr0 & !CACHES | old.cr0 & CACHES;
        // The MSRs stay, but for EFER.
        s.msr = emu_x86cpu::Msrs { efer: s.msr.efer, ..old.msr };
        self.s = s;
        self.bus.flush(&self.s, Flush::All);
    }

    /// Brings the local APIC's timer up to now.
    fn expire(&mut self) {
        let source = &self.inner.source;
        let now = source.at(source.now(), self.s.msr.tsc_offset);
        self.bus.irq.change().advance(now);
    }

    /// The timer, or the TSC, was changed.
    #[cold]
    fn set_timer(&mut self) {
        let source = &self.inner.source;
        loop {
            self.bus.offset = self.s.msr.tsc_offset;
            self.timer = (self.bus.irq.lapic.next_timer(), self.s.msr.tsc_offset);
            let now = source.now();
            self.deadline = source.when(self.timer.0, now, self.timer.1);
            if self.deadline > now {
                break;
            }
            self.expire();
        }
        self.arm(self.deadline);
    }

    /// Has the alarm ring at `when`, which may be [`NEVER`].
    fn arm(&mut self, when: u64) {
        if when != self.armed {
            self.armed = when;
            self.inner.alarm.set(self.cpu, when);
        }
    }

    /// Sleeps until there may be something to do: a request, or the timer.
    fn wait(&mut self) {
        self.publish_counters();
        // This thread keeps the time itself, which saves waking the other one.
        self.arm(NEVER);
        self.bus.inside = None;
        self.inner.mail[self.cpu].bell.wait(self.inner.source.moment(self.deadline));
        self.bus.enter();
        if self.inner.source.now() >= self.deadline {
            self.expire();
        }
        // The next turn sets the alarm again, if it is still to ring.
        self.timer.0 = None;
        if self.bus.irq.lapic.next_timer().is_none() {
            self.deadline = NEVER;
        }
    }

    /// Runs the instruction at RIP, or enters the handler of the exception it raises.
    fn instruction(&mut self) -> Result<(), Shutdown> {
        self.bus.counters.interpreted += 1;
        let (s, bus) = (&mut self.s, &mut self.bus);
        // Nothing but the instruction itself: no trap after it, and no breakpoints.
        if s.rflags & rflags::TF == 0
            && s.dr[7] & DR7_ENABLED == 0
            && let Some(insn) = self.decoded.next(s, bus)
        {
            return match step(s, bus, &insn) {
                Ok(_) => Ok(()),
                Err(e) => deliver(s, bus, Event::Exception(e)),
            };
        }
        turn(s, bus, &Model::ANDROID).map(|_| ())
    }

    /// Why the vCPU stopped, with what somebody needs who wants to know how it came to that.
    fn shutdown(&self, why: &str) -> End {
        let s = &self.s;
        let mut text = format!("{why}: rip {:x} rflags {:x} cpl {}\n", s.rip, s.rflags, s.cpl());
        for (name, value) in "rax rcx rdx rbx rsp rbp rsi rdi r8 r9 r10 r11 r12 r13 r14 r15".split(' ').zip(s.gpr) {
            let _ = write!(text, "{name} {value:x} ");
        }
        let _ = write!(text, "\ncr0 {:x} cr2 {:x} cr3 {:x} cr4 {:x} efer {:x}", s.cr0, s.cr2, s.cr3, s.cr4, s.msr.efer);
        for (name, r) in "es cs ss ds fs gs".split(' ').zip(s.seg) {
            let _ = write!(text, "\n{name} {:x} base {:x} limit {:x} attrs {:x}", r.selector, r.base, r.limit, r.attrs);
        }
        let _ = write!(
            text,
            "\ngdt {:x} {:x} idt {:x} {:x} tr {:x} {:x}",
            s.gdt.base, s.gdt.limit, s.idt.base, s.idt.limit, s.tr.selector, s.tr.base
        );
        End::Shutdown(text)
    }
}
