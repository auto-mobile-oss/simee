//! One vCPU's loop: requests, the timer, interrupts, `hlt`, and an instruction or a block at a time in between.

use std::fmt::Write;
use std::sync::PoisonError;

use emu_lapic::{Lapic, Wake};
use emu_x86cpu::{Activity, CodeMode, CodeSize, CpuState, Event, rflags, seg};
use emu_x86dec::{Fault, Insn, MAX_LEN, Mode, Op, decode};
use emu_x86interp::{By, Env, Flush, Step, Stop, deliver, step, turn};
use emu_x86walk::{Access, Operation, physical};

use crate::count::{Count, Why};
use crate::idle::Spin;
use crate::irq::Irq;
use crate::mailbox::request;
use crate::mmu::Bus;
use crate::spent::Part;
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
    /// How often [`Decoded::early`] was asked, since it last said no.
    asked: u8,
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
/// How often the interpreter gets to an instruction behind an access of its own before a block is made from there on. An ordinary block takes
/// about twice as long to make as its instructions take to interpret, and one of 64 device accesses 7 µs for nothing: each of them ends it.
const ASKED: u8 = 4;

impl Decoded {
    fn new() -> Decoded {
        Decoded { at: vec![None; KNOWN].into() }
    }

    /// What is known of the instruction at RIP, if nothing is wrong with it or with fetching it. [`turn`] finds out about the others.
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
                (bytes.iter().rev().fold(0, |all, b| all << 8 | u128::from(*b)), have)
            }
        };
        // Those over the end of a page all have nearly the same low bits, so the page's number counts too.
        let n = (s.rip ^ s.rip >> 12) as usize % KNOWN;
        let slot = &mut self.at[n];
        let size = match mode {
            CodeSize::Bits16 => Mode::Bits16,
            CodeSize::Bits32 => Mode::Bits32,
            CodeSize::Bits64 => Mode::Bits64,
        };
        // Instructions that go on in the next page are in loops too, and no block has one. That page is looked at for these alone.
        debug_assert!((1..=MAX_LEN).contains(&have), "a fetch gives a byte or more");
        if have < MAX_LEN {
            let here = u128::MAX >> (128 - 8 * have);
            let goes_on = match slot {
                Some(k) if k.pc == s.rip && k.mode == mode && (k.bytes ^ bytes) & k.mask & here == 0 => k.len > have,
                _ => decode(bus.decodes, size, &bytes.to_le_bytes()[..have], s.rip) == Err(Fault::NeedMore),
            };
            if goes_on {
                bytes |= next_page(s, bus, at)? << (8 * have);
                have = MAX_LEN;
            }
        }
        let same = |k: &Known| k.pc == s.rip && k.mode == mode && (k.bytes ^ bytes) & k.mask == 0 && k.len <= have;
        let known = match slot {
            Some(known) if same(known) => known,
            _ => {
                let insn = decode(bus.decodes, size, &bytes.to_le_bytes()[..have], s.rip).ok()?;
                let mask = u128::MAX >> (128 - 8 * insn.len());
                slot.insert(Known { pc: s.rip, mode, len: insn.len(), refused: None, asked: 0, bytes, mask, insn })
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

    /// The instruction at RIP, if it is too early to make a block from there on. Every [`ASKED`]th time it isn't: a block that was made may have
    /// gone away since.
    pub fn early(&mut self, s: &CpuState, bus: &mut Bus<'_>) -> Option<Plain> {
        let plain = self.next(s, bus)?;
        let known = self.at[plain.0].as_mut()?;
        known.asked = (known.asked + 1) % ASKED;
        (known.asked != 0).then_some(plain)
    }
}

/// The first bytes of the page behind that of `at`, for a fetch. `None` when they can't be fetched, and when they aren't RAM.
fn next_page(s: &CpuState, bus: &mut Bus<'_>, at: u64) -> Option<u128> {
    let by = if s.cpl() == 3 { By::User } else { By::Supervisor };
    let next = (at | 0xfff).wrapping_add(1);
    // Outside 64-bit mode addresses have 32 bits, and what is behind the last of them is at 0 (SDM 3A, 3.3).
    let next = if s.code_size() == CodeSize::Bits64 { next } else { next & 0xffff_ffff };
    let from = physical(bus.page(s, next, Access { kind: Operation::Fetch, by }).ok()??, next);
    if bus.is_apic(from) { None } else { bus.memory.read_16(from) }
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
    spin: Spin,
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
            spin: Spin::default(),
            count: Count::new(),
            timer: (None, 0),
            deadline: NEVER,
            armed: NEVER,
        }
    }

    pub fn run(mut self) -> End {
        self.bus.counters.spent.start(self.count.is_some());
        self.publish_counters();
        self.bus.enter();
        let end = loop {
            if let Some(end) = self.once() {
                break end;
            }
        };
        self.inner.alarm.set(self.cpu, NEVER);
        self.bus.counters.spent.end();
        self.publish_counters();
        let mut profile = self.count.as_ref().map(|count| count.report(&self.regs)).unwrap_or_default();
        if self.inner.translator.as_ref().is_some_and(|t| t.check != 0) {
            profile += &self.ahead.checks.report();
        }
        *self.inner.profiles[self.cpu].lock().unwrap_or_else(PoisonError::into_inner) = profile;
        end
    }

    fn publish_counters(&mut self) {
        self.bus.counters.spent.collect();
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
            let orders = self.bus.irq.collect(mail);
            self.bus.end_refused();
            let s = self.regs.get_mut();
            if orders.apply(s, self.cpu == 0) {
                self.bus.flush(s, Flush::All);
            }
        }
        None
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
        let halted = self.regs.get().activity != Activity::WaitForSipi;
        let before = self.bus.counters.spent.turn_to(if halted { Part::Halted } else { Part::Unstarted });
        self.publish_counters();
        // This thread keeps the time itself, which saves waking the other one.
        self.arm(NEVER);
        self.bus.inside = None;
        let until = self.inner.source.moment(self.deadline);
        match &mut self.regs {
            Registers::Own(_) => self.inner.mail[self.cpu].bell.wait(until),
            Registers::Area(area) => area.wait(until),
        }
        self.bus.counters.spent.back_to(before);
        self.bus.enter();
        if self.inner.source.now() >= self.deadline {
            self.expire();
            // A request does that itself.
            self.publish_counters();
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
        self.bus.counters.spent.enter(Part::Interpreting);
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
        let done = turn(self.regs.get_mut(), &mut self.bus, self.inner.decodes).map(|_| ());
        self.bus.counters.spent.leave(Part::Rest);
        done
    }

    /// The same for one that is decoded, with no trap after it.
    pub fn plain(&mut self, Plain(n): Plain) -> Result<(), Stop> {
        let known = self.decoded.at[n].as_ref().expect("it was just found there");
        self.bus.counters.interpreted += 1;
        if let Some(count) = &mut self.count {
            count.interprets(Some(&known.insn));
            self.bus.counters.spent.enter(Part::Interpreting);
            if known.insn.op() == Op::Pause {
                self.bus.counters.spent.pause(&mut count.paused, known.pc, self.bus.counters.interpreted);
            }
        }
        let s = self.regs.get_mut();
        if known.insn.op() == Op::Pause && self.spin.round(s.rip) {
            self.bus.counters.yields += 1;
            self.bus.outside(|b| {
                let before = b.counters.spent.turn_to(Part::Spinning);
                std::thread::yield_now();
                b.counters.spent.back_to(before);
            });
        }
        // Unlike a POPF or an IRET, one that turns TF on has its trap at once.
        let done = if matches!(known.insn.op(), Op::Sysret | Op::Sysretq) && s.gpr[11] & rflags::TF != 0 {
            turn(s, &mut self.bus, self.inner.decodes).map(|_| ())
        } else {
            match step(s, &mut self.bus, &known.insn) {
                Ok(Step::Unsupported) => Err(Stop::Unsupported),
                Ok(_) => Ok(()),
                Err(e) => deliver(s, &mut self.bus, Event::Exception(e)),
            }
        };
        self.bus.counters.spent.leave(Part::Rest);
        done
    }

    fn stopped(&self, stop: Stop) -> End {
        self.shutdown(match stop {
            Stop::Shutdown => "triple fault, one while delivering a double fault",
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

#[cfg(test)]
mod tests {
    use emu_lapic::Delivery;
    use emu_x86cpu::{Segment, cr4};
    use emu_x86walk::{NO_EXECUTE, PRESENT, USER, WRITABLE};

    use super::*;
    use crate::mmu::tests::{Rig, kernel};

    /// `mov eax, 0x4030201`, of which the first page has two bytes.
    const MOV: [u8; 5] = [0xb8, 1, 2, 3, 4];
    const AT: u64 = 0x8_0ffe;
    const SECOND: u64 = 0x8_1000;

    /// The entry of the page at `at`, one of the first 512, in the page table that `Rig` has.
    fn map(r: &Rig, at: u64, entry: u64) {
        assert!(r.inner.memory.write(0x4000 + (at >> 12) * 8, &entry.to_le_bytes()));
    }

    /// A vCPU that has run `MOV` at `AT`, so that it is known, and is there again.
    fn has_run(r: &Rig, s: CpuState) -> Vcpu<'_> {
        assert!(r.inner.memory.write(AT, &MOV));
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, CpuState { rip: AT, ..s });
        cpu.instruction().expect("it runs");
        again(&mut cpu);
        assert!(known(&mut cpu));
        cpu
    }

    fn known(cpu: &mut Vcpu<'_>) -> bool {
        cpu.decoded.next(cpu.regs.get(), &mut cpu.bus).is_some()
    }

    fn again(cpu: &mut Vcpu<'_>) {
        let s = cpu.regs.get_mut();
        assert_eq!((s.gpr[0], s.rip), (0x403_0201, AT + 5));
        (s.gpr[0], s.rip) = (0, AT);
    }

    /// It raises the page fault of its second page. There are no handlers here, so that ends the vCPU.
    fn faults(cpu: &mut Vcpu<'_>) {
        assert!(!known(cpu));
        assert!(cpu.instruction().is_err());
        let s = cpu.regs.get();
        assert_eq!((s.gpr[0], s.cr2), (0, SECOND));
    }

    /// A page may be taken from under an instruction that is known: it counts from the INVLPG on.
    #[test]
    fn a_second_page_that_cant_be_run_any_more_faults_after_an_invlpg() {
        let (all, user) = (SECOND | PRESENT | WRITABLE | USER, 0x60);
        for (dpl, entry) in [(0, 0), (0, all | NO_EXECUTE), (user, all & !USER), (user, all | NO_EXECUTE)] {
            let r = Rig::new(1);
            let mut s = kernel();
            s.seg[seg::SS].attrs |= dpl;
            s.seg[seg::CS].attrs |= dpl;
            let mut cpu = has_run(&r, s);
            map(&r, SECOND, entry);
            cpu.bus.flush(cpu.regs.get(), Flush::Page { va: SECOND, pcid: 0 });
            faults(&mut cpu);
        }
    }

    /// Without an INVLPG the entry stays, and says who may run the page.
    #[test]
    fn who_may_run_the_second_page_is_asked_each_time() {
        let r = Rig::new(1);
        map(&r, SECOND, SECOND | PRESENT | WRITABLE);
        let mut cpu = has_run(&r, kernel());
        cpu.regs.get_mut().seg[seg::SS].attrs |= 0x60;
        cpu.regs.get_mut().seg[seg::CS].attrs |= 0x60;
        faults(&mut cpu);

        // The first page is a kernel's, and the second a program's.
        let r = Rig::new(1);
        map(&r, AT, (AT & !0xfff) | PRESENT | WRITABLE);
        let mut cpu = has_run(&r, kernel());
        cpu.regs.get_mut().cr4 |= cr4::SMEP;
        faults(&mut cpu);
    }

    /// Other bytes in either page are another instruction, whoever wrote them.
    #[test]
    fn an_instruction_over_two_pages_is_known_by_all_its_bytes() {
        let r = Rig::new(1);
        let mut cpu = has_run(&r, kernel());
        for (at, byte, rax) in [(SECOND + 2, 9, 0x903_0201), (AT + 1, 8, 0x903_0208), (SECOND, 7, 0x903_0708)] {
            assert!(r.inner.memory.write(at, &[byte]));
            cpu.regs.get_mut().rip = AT;
            cpu.instruction().expect("it runs");
            assert_eq!((cpu.regs.get().gpr[0], cpu.regs.get().rip), (rax, AT + 5));
        }
        // nop: the second page is no part of it.
        map(&r, SECOND, 0);
        cpu.bus.flush(cpu.regs.get(), Flush::Page { va: SECOND, pcid: 0 });
        assert!(r.inner.memory.write(AT, &[0x90]));
        cpu.regs.get_mut().rip = AT;
        assert!(known(&mut cpu));
        cpu.instruction().expect("it runs");
        assert_eq!(cpu.regs.get().rip, AT + 1);
    }

    /// Their addresses differ in the page's number alone, or nearly so.
    #[test]
    fn instructions_over_the_ends_of_many_pages_are_known_together() {
        let r = Rig::new(1);
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
        let mut slots = std::collections::BTreeSet::new();
        for n in 0..64 {
            let at = AT + (n << 12);
            assert!(r.inner.memory.write(at, &MOV));
            cpu.regs.get_mut().rip = at;
            slots.insert(cpu.decoded.next(cpu.regs.get(), &mut cpu.bus).expect("a mov").0);
        }
        assert_eq!(slots.len(), 64);
    }

    /// Each place by itself, and anew after a block was worth it and after the instruction changed.
    #[test]
    fn every_fourth_time_behind_an_access_is_worth_a_block() {
        let r = Rig::new(1);
        let mut cpu = has_run(&r, kernel());
        const NOP: u64 = 0x8_2000;
        assert!(r.inner.memory.write(NOP, &[0x90]));
        let early = |cpu: &mut Vcpu<'_>, at| {
            cpu.regs.get_mut().rip = at;
            cpu.decoded.early(cpu.regs.get(), &mut cpu.bus).is_some()
        };
        assert!(early(&mut cpu, NOP));
        for _ in 0..2 {
            assert!((1..ASKED).all(|_| early(&mut cpu, AT)) && !early(&mut cpu, AT));
        }
        assert!((2..ASKED).all(|_| early(&mut cpu, NOP)) && !early(&mut cpu, NOP));
        assert!((0..2).all(|_| early(&mut cpu, AT)));
        assert!(r.inner.memory.write(AT + 1, &[7]));
        assert_eq!((1..=ASKED).filter(|_| early(&mut cpu, AT)).count(), usize::from(ASKED) - 1);
    }

    #[test]
    fn a_breakpoint_at_an_instruction_over_two_pages_comes_before_it() {
        let r = Rig::new(1);
        let mut cpu = has_run(&r, kernel());
        // For code, one byte long (SDM 3B, 19.2.4). It is about the first byte.
        cpu.regs.get_mut().dr[7] |= 1;
        cpu.regs.get_mut().dr[0] = SECOND;
        cpu.instruction().expect("it runs");
        again(&mut cpu);
        cpu.regs.get_mut().dr[0] = AT;
        assert!(cpu.instruction().is_err(), "there is no handler");
        let s = cpu.regs.get();
        assert_eq!((s.gpr[0], s.dr[6] & 0xf), (0, 1));
    }

    /// 32-bit code under a 64-bit kernel.
    fn compatibility(base: u64, rip: u64) -> CpuState {
        let mut s = CpuState { rip, ..kernel() };
        s.seg[seg::CS] = Segment { selector: 8, attrs: 0xc09b, limit: u32::MAX, base };
        s
    }

    /// Addresses have 32 bits there: behind the last page is the first, not the one at 4 GiB.
    #[test]
    fn in_compatibility_mode_an_instruction_goes_on_at_address_0() {
        let r = Rig::new(1);
        let entry = |at: u64, value: u64| assert!(r.inner.memory.write(at, &(value | 7).to_le_bytes()));
        // The last page below 4 GiB is at 90000H, with a page table in place of a large page, and the next, at 4 GiB, at A0000H.
        entry(0x5000 + 511 * 8, 0x6000);
        entry(0x6000 + 511 * 8, 0x9_0000);
        entry(0x2000 + 4 * 8, 0x7000);
        entry(0x7000, 0xb000);
        entry(0xb000, 0xa_0000);
        for (at, bytes) in [(0x9_0ffe, &MOV[..2]), (0, &MOV[2..]), (0xa_0000, &[9, 9, 9][..])] {
            assert!(r.inner.memory.write(at, bytes));
        }
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, compatibility(0xffff_f000, 0xffe));
        for _ in 0..2 {
            assert!(known(&mut cpu));
            cpu.instruction().expect("it runs");
            let s = cpu.regs.get_mut();
            assert_eq!((s.gpr[0], s.rip), (0x403_0201, 0x1003));
            (s.gpr[0], s.rip) = (0, 0xffe);
        }
        // From 0 on, RIP is over CS's limit there.
        let s = compatibility(0, 0xffff_fffe);
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, s);
        assert!(!known(&mut cpu) && cpu.instruction().is_err());
        assert_eq!((cpu.regs.get().gpr[0], cpu.regs.get().cr2), (0, 0));
    }

    /// That is #GP, and comes before the page fault of a page that isn't there (SDM 3A, 7.15).
    #[test]
    fn the_part_of_an_instruction_in_the_next_page_is_subject_to_cs_limit() {
        let r = Rig::new(1);
        assert!(r.inner.memory.write(AT, &MOV));
        for (limit, there, runs) in [(AT + 4, true, true), (AT + 3, true, false), (AT + 1, true, false), (AT + 1, false, false)] {
            map(&r, SECOND, if there { SECOND | 7 } else { 0 });
            let mut s = compatibility(0, AT);
            s.seg[seg::CS].limit = limit as u32;
            let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, s);
            for _ in 0..2 {
                assert_eq!(known(&mut cpu), runs, "{limit:x}");
            }
            assert_eq!(cpu.instruction().is_ok(), runs, "{limit:x}");
            assert_eq!((cpu.regs.get().gpr[0], cpu.regs.get().cr2), (if runs { 0x403_0201 } else { 0 }, 0), "{limit:x}");
        }
    }

    /// The way up from an INIT turns paging on, which empties the TLB as well. So this looks at the TLB before that.
    #[test]
    fn after_an_init_the_tlb_is_empty() {
        const AT: u64 = 0x9_0000;
        // 16 KiB on, by the page table that `Rig` has: present, writable, for users, and global.
        const ENTRY: u64 = 0x4000 + (AT >> 12) * 8;
        let r = Rig::new(2);
        let put = |at: u64, value: u64| assert!(r.inner.memory.write(at, &value.to_le_bytes()));
        for global in [0, 0x100] {
            let mut cpu = Vcpu::new(&r.inner, 1, &r.devices, kernel());
            cpu.bus.enter();
            let word = |cpu: &mut Vcpu<'_>| {
                let mut word = [0; 8];
                cpu.bus.read(&kernel(), AT, By::Supervisor, &mut word).map(|()| u64::from_le_bytes(word))
            };
            put(AT, 1);
            put(AT + 0x4000, 2);
            put(ENTRY, AT | 7 | global);
            assert_eq!(word(&mut cpu), Ok(1));
            put(ENTRY, (AT + 0x4000) | 7 | global);
            assert_eq!(word(&mut cpu), Ok(1), "from the TLB");
            r.inner.mail[1].post(Delivery::Init, 0, false);
            assert!(cpu.requests().is_none());
            assert_eq!(cpu.regs.get().activity, Activity::WaitForSipi);
            assert_eq!(word(&mut cpu), Ok(2), "from the page table");
        }
    }

    /// The same for the TLB of translated code, which hears of it before the vCPU's next block.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn after_an_init_the_areas_tlb_is_to_be_emptied() {
        use crate::translate::Translator;

        let mut r = Rig::new(2);
        r.inner.translator = Some(Translator::new(r.inner.decodes, 1 << 20, 256, 2).expect("a translator"));
        let mut cpu = Vcpu::new(&r.inner, 1, &r.devices, kernel());
        cpu.bus.enter();
        cpu.request(request::MAIL);
        assert_eq!(cpu.bus.flushes, []);
        assert!(r.inner.mail[1].leave(Delivery::Init, 0, false));
        cpu.request(request::MAIL);
        assert_eq!(cpu.bus.flushes, [Flush::All]);
    }
}
