//! One vCPU's loop: requests, the timer, interrupts, `hlt`, and an instruction or a block at a time in between.

use std::fmt::Write;
use std::sync::PoisonError;

use emu_lapic::{Lapic, Wake};
use emu_x86cpu::{Activity, CodeMode, CodeSize, CpuState, Event, rflags, seg};
use emu_x86dec::{Fault, Insn, MAX_LEN, Mode, decode};
use emu_x86interp::{Env, Flush, Step, Stop, deliver, step, turn};
use emu_x86walk::physical;

use crate::count::{Count, Why};
use crate::irq::{Irq, Start, request};
use crate::mmu::Bus;
use crate::time::NEVER;
use crate::translate::Ahead;
use crate::{Board, End, Inner, Registers};

/// What the interpreter decoded last at each place, by the low bits of the address. The bytes are compared each time, so
/// nothing has to be dropped when the guest changes its code.
pub(crate) struct Decoded {
    at: Box<[Option<Known>]>,
}

#[derive(Clone, Copy)]
struct Known {
    pc: u64,
    mode: CodeSize,
    len: usize,
    /// The mode for which no block begins with it. For another one may: CR0.TS is in it, for one.
    refused: Option<CodeMode>,
    /// Its bytes, the first in the low bits, and which bits those are.
    bytes: u128,
    mask: u128,
    insn: Insn,
}

/// Where [`Decoded`] has an instruction with nothing wrong with it, until it is asked for another. A copy of the instruction
/// would cost more than most take to run.
pub(crate) struct Plain(usize);

/// How many instructions are kept decoded.
const KNOWN: usize = 1 << 14;

/// Bytes with the first in the low bits.
fn number(bytes: &[u8; MAX_LEN]) -> u128 {
    bytes.iter().rev().fold(0, |all, b| all << 8 | u128::from(*b))
}

impl Decoded {
    fn new() -> Decoded {
        Decoded { at: vec![None; KNOWN].into() }
    }

    /// What is known of the instruction at RIP, if nothing is wrong with it. [`turn`] finds out about the others, and about those outside
    /// 64-bit mode that go on in the next page.
    fn next(&mut self, s: &CpuState, bus: &mut Bus<'_>) -> Option<Plain> {
        let mode = s.code_size();
        // Outside 64-bit mode CS has a base and a limit.
        let at = if mode == CodeSize::Bits64 { s.rip } else { s.seg[seg::CS].base.wrapping_add(s.rip) & 0xffff_ffff };
        // Sixteen bytes in one page. The end of a page, and code without paging, take longer.
        let direct = bus.code_page(s, at).and_then(|page| bus.memory.read_16(physical(page, at)));
        let (mut bytes, mut have) = match direct {
            Some(bytes) => (bytes, MAX_LEN),
            None => {
                let mut bytes = [0; MAX_LEN];
                let have = bus.fetch(s, at, &mut bytes).ok()?;
                (number(&bytes), have)
            }
        };
        // Those over the end of a page all have nearly the same low bits, so the page's number counts too.
        let n = (s.rip ^ s.rip >> 12) as usize % KNOWN;
        let slot = &mut self.at[n];
        if have < MAX_LEN && mode == CodeSize::Bits64 {
            // Nothing may be asked of the next page unless these bytes alone say that the instruction goes on there.
            let goes_on = match slot {
                Some(k) if k.pc == s.rip && k.mode == mode && (k.bytes ^ bytes) & k.mask & !(u128::MAX << (8 * have)) == 0 => k.len > have,
                _ => decode(bus.decodes, Mode::Bits64, &bytes.to_le_bytes()[..have], s.rip).err() == Some(Fault::NeedMore),
            };
            if goes_on {
                let mut more = [0; MAX_LEN];
                let read = bus.fetch(s, at.wrapping_add(have as u64), &mut more).ok()?;
                bytes |= number(&more) << (8 * have);
                have = MAX_LEN.min(have + read);
            }
        }
        let same = |k: &Known| k.pc == s.rip && k.mode == mode && (k.bytes ^ bytes) & k.mask == 0 && k.len <= have;
        let known = match slot {
            Some(known) if same(known) => known,
            _ => {
                let size = match mode {
                    CodeSize::Bits16 => Mode::Bits16,
                    CodeSize::Bits32 => Mode::Bits32,
                    CodeSize::Bits64 => Mode::Bits64,
                };
                let insn = decode(bus.decodes, size, &bytes.to_le_bytes()[..have], s.rip).ok()?;
                let mask = u128::MAX >> (128 - 8 * insn.len());
                slot.insert(Known { pc: s.rip, mode, len: insn.len(), refused: None, bytes, mask, insn })
            }
        };
        let fits = mode == CodeSize::Bits64 || s.rip + known.len as u64 - 1 <= u64::from(s.seg[seg::CS].limit);
        fits.then_some(Plain(n))
    }

    /// Notes that no block begins with the instruction at RIP, in this mode.
    pub fn refuse(&mut self, s: &CpuState, bus: &mut Bus<'_>) {
        if let Some(Plain(n)) = self.next(s, bus)
            && let Some(known) = &mut self.at[n]
        {
            known.refused = Some(s.code_mode());
        }
    }

    /// The instruction at RIP, if no block begins with it.
    pub fn refused(&mut self, s: &CpuState, bus: &mut Bus<'_>) -> Option<Plain> {
        self.next(s, bus).filter(|&Plain(n)| self.at[n].as_ref().and_then(|known| known.refused).is_some_and(|mode| mode == s.code_mode()))
    }
}

/// DR7's bits that turn a breakpoint on (SDM 20.2.4).
pub(crate) const DR7_ENABLED: u64 = 0xff;

pub(crate) struct Vcpu<'a> {
    inner: &'a Inner,
    cpu: usize,
    pub regs: Registers,
    pub bus: Bus<'a>,
    pub decoded: Decoded,
    pub ahead: Ahead,
    pub count: Option<Box<Count>>,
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
        let regs = match inner.translator.as_ref().and_then(|t| t.take_area(cpu)) {
            Some(mut area) => {
                *area.state() = s;
                Registers::Area(area)
            }
            None => Registers::Own(Box::new(s)),
        };
        Vcpu {
            inner,
            cpu,
            regs,
            bus,
            decoded: Decoded::new(),
            ahead: Ahead::default(),
            count: Count::new(),
            timer: (None, 0),
            deadline: NEVER,
            armed: NEVER,
        }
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
        let mut profile = self.count.as_ref().map(|count| count.report(&self.regs)).unwrap_or_default();
        if self.inner.translator.as_ref().is_some_and(|t| t.check != 0) {
            profile += &self.ahead.checks.report();
        }
        *self.inner.profiles[self.cpu].lock().unwrap_or_else(PoisonError::into_inner) = profile;
        end
    }

    fn publish_counters(&self) {
        *self.inner.counters(self.cpu) = self.bus.counters;
    }

    fn is_rung(&self) -> bool {
        match &self.regs {
            Registers::Own(_) => self.inner.mail[self.cpu].bell.is_rung(),
            Registers::Area(area) => area.has_requests(),
        }
    }

    /// What there is to do before the next instruction, and then that.
    fn once(&mut self) -> Option<End> {
        if self.is_rung()
            && let Some(end) = self.requests()
        {
            return Some(end);
        }
        if self.bus.irq.lapic.next_timer() != self.timer.0 || self.regs.get().msr.tsc_offset != self.timer.1 {
            self.set_timer();
        }
        // One that waits for a startup IPI takes nothing else (SDM table 11-1, note 1).
        if self.regs.get().activity != Activity::WaitForSipi
            && let Some(event) = self.bus.irq.take(self.regs.get())
            && let Err(stop) = deliver(self.regs.get_mut(), &mut self.bus, event)
        {
            return Some(self.stopped(stop));
        }
        if self.regs.get().activity != Activity::Running {
            self.wait();
            return None;
        }
        let ran = match self.bus.code {
            Some(code) => self.translated(code),
            None => self.instruction(),
        };
        if let Err(stop) = ran {
            return Some(self.stopped(stop));
        }
        self.bus.unsupported.map(|what| self.shutdown(what))
    }

    /// Takes the request word and does what it asks for, until there is nothing in it.
    ///
    /// Whoever poked may be waiting for this vCPU to have been outside since, or for an exclusive step to
    /// go out and stay there. It pokes once, so that comes after the word was taken, each time, and after what it
    /// asked for (`emu_x86cache::Grace`, "A poll"). Out and in again is a `point` that also leaves. The runtime's
    /// own bits stay in the word: `Area::run` does what they ask before it uses the jump cache or the return stack.
    #[cold]
    fn requests(&mut self) -> Option<End> {
        while self.is_rung() {
            let bits = match &mut self.regs {
                Registers::Own(_) => self.inner.mail[self.cpu].bell.take(),
                Registers::Area(area) => area.take_requests(),
            };
            if let Some(end) = self.request(bits) {
                return Some(end);
            }
            self.bus.outside(|_| ());
        }
        None
    }

    fn request(&mut self, bits: u32) -> Option<End> {
        let mail = &self.inner.mail[self.cpu];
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
            self.forget_timer();
        }
        if bits & request::MAIL != 0 {
            match self.bus.irq.collect(mail) {
                Some(Start::Init) => self.init(),
                // Only a CPU that waits for it takes one (SDM 10.4.4.1).
                Some(Start::At(page)) if self.regs.get().activity == Activity::WaitForSipi => {
                    let s = self.regs.get_mut();
                    let cs = &mut s.seg[seg::CS];
                    cs.selector = u16::from(page) << 8;
                    cs.base = u64::from(page) << 12;
                    s.rip = 0;
                    s.activity = Activity::Running;
                }
                _ => {}
            }
        }
        None
    }

    /// INIT: as after a reset, but for what SDM table 11-1 says it keeps.
    fn init(&mut self) {
        let old = self.regs.get_mut();
        let mut s = CpuState::reset(self.cpu == 0);
        s.fpu = old.fpu.clone();
        // CD and NW stay as they were.
        const CACHES: u64 = 3 << 29;
        s.cr0 = s.cr0 & !CACHES | old.cr0 & CACHES;
        // The MSRs stay, but for EFER.
        s.msr = emu_x86cpu::Msrs { efer: s.msr.efer, ..old.msr };
        *old = s;
        self.bus.flush(old, Flush::All);
    }

    /// Brings the local APIC's timer up to now.
    fn expire(&mut self) {
        let source = &self.inner.source;
        let now = source.at(source.now(), self.regs.get().msr.tsc_offset);
        self.bus.irq.change().advance(now);
    }

    /// The alarm has rung or was turned off: the next turn works the timer out anew. It may not have expired, when the counter this
    /// thread reads is behind what the alarm's read.
    fn forget_timer(&mut self) {
        self.timer.0 = None;
        if self.bus.irq.lapic.next_timer().is_none() {
            self.deadline = NEVER;
        }
    }

    /// The timer, or the TSC, was changed.
    #[cold]
    fn set_timer(&mut self) {
        let source = &self.inner.source;
        self.bus.offset = self.regs.get().msr.tsc_offset;
        // Twice at most: a short period may be over each time it is looked at. The alarm rings at once for one that is, and the guest
        // gets on in between.
        for last in [false, true] {
            self.timer = (self.bus.irq.lapic.next_timer(), self.regs.get().msr.tsc_offset);
            let now = source.now();
            self.deadline = source.when(self.timer.0, now, self.timer.1);
            if self.deadline > now || last {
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
        let until = self.inner.source.moment(self.deadline);
        match &mut self.regs {
            Registers::Own(_) => self.inner.mail[self.cpu].bell.wait(until),
            Registers::Area(area) => area.wait(until),
        }
        self.bus.enter();
        if self.inner.source.now() >= self.deadline {
            self.expire();
        }
        self.forget_timer();
    }

    /// Notes for [`Count`] why the next instruction is the interpreter's.
    pub fn because(&mut self, why: Why) {
        if let Some(count) = &mut self.count {
            count.why = why;
        }
    }

    /// Runs the instruction at RIP, or enters the handler of the exception it raises.
    pub fn instruction(&mut self) -> Result<(), Stop> {
        let s = self.regs.get();
        // Nothing but the instruction itself: no trap after it, and no breakpoints.
        if s.rflags & rflags::TF == 0
            && s.dr[7] & DR7_ENABLED == 0
            && let Some(plain) = self.decoded.next(s, &mut self.bus)
        {
            return self.plain(plain);
        }
        self.bus.counters.interpreted += 1;
        if let Some(count) = &mut self.count {
            count.interprets(None);
        }
        turn(self.regs.get_mut(), &mut self.bus, self.inner.decodes).map(|_| ())
    }

    /// The same for one that is decoded, with no trap after it.
    pub fn plain(&mut self, Plain(n): Plain) -> Result<(), Stop> {
        let known = self.decoded.at[n].as_ref().expect("it was just found there");
        self.bus.counters.interpreted += 1;
        if let Some(count) = &mut self.count {
            count.interprets(Some(&known.insn));
        }
        let s = self.regs.get_mut();
        match step(s, &mut self.bus, &known.insn) {
            Ok(Step::Unsupported) => Err(Stop::Unsupported),
            Ok(_) => Ok(()),
            Err(e) => deliver(s, &mut self.bus, Event::Exception(e)),
        }
    }

    fn stopped(&self, stop: Stop) -> End {
        self.shutdown(match stop {
            Stop::Shutdown => "a fault while delivering a double fault",
            Stop::Unsupported => "a task switch, or an instruction this CPU doesn't have",
        })
    }

    /// Why the vCPU stopped, with what somebody needs who wants to know how it came to that.
    fn shutdown(&self, why: &str) -> End {
        let s = self.regs.get();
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
