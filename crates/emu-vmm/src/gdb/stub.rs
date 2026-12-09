//! `gdbstub`'s `Target` over a hypervisor backend's [`Debuggee`].

use std::io;

use gdbstub::common::{Signal, Tid};
use gdbstub::conn::ConnectionExt;
use gdbstub::stub::run_blocking::{self, BlockingEventLoop, WaitForStopReasonError};
use gdbstub::stub::{DisconnectReason, GdbStub, MultiThreadStopReason};
use gdbstub::target::ext::base::BaseOps;
use gdbstub::target::ext::base::multithread::{
    MultiThreadBase, MultiThreadResume, MultiThreadResumeOps, MultiThreadSchedulerLocking, MultiThreadSchedulerLockingOps,
    MultiThreadSingleStep, MultiThreadSingleStepOps,
};
use gdbstub::target::ext::breakpoints::{Breakpoints as GdbBreakpoints, BreakpointsOps, SwBreakpoint, SwBreakpointOps};
use gdbstub::target::{Target, TargetError, TargetResult};
use gdbstub_arch::aarch64::AArch64;
use gdbstub_arch::aarch64::reg::AArch64CoreRegs;

use super::esr::{self, DebugExit};
use super::swbp::{Breakpoints, GuestMem};
use crate::profile::mmu::{PhysMem, Translation};

/// The errno gdb shows for an address that isn't mapped (EFAULT).
const EFAULT: u8 = 14;
/// Memory is translated and moved in pieces that never cross a 4 KiB boundary: contiguous in
/// guest physical memory for every granule.
const PIECE: u64 = 4096;

#[derive(Debug, thiserror::Error)]
pub enum DebugError {
    /// The backend can't do this yet (`what` says what is missing).
    #[error("not available on this backend: {0}")]
    Unavailable(&'static str),
    #[error("no such vCPU {0}")]
    NoVcpu(usize),
    #[error("the vCPU can't be read now")]
    Unreadable,
}

/// What a vCPU does in one [`Debuggee::run`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Run {
    /// Stays held.
    Hold,
    Continue,
    /// Executes one instruction.
    Step,
}

/// A vCPU's debug exit: the syndrome and fault address the hypervisor reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stop {
    pub vcpu: usize,
    pub esr: u64,
    pub far: u64,
}

/// Why [`Debuggee::run`] returned. Every vCPU is held (out of the guest, the guest clock frozen)
/// when it does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Stopped(Stop),
    /// `interrupt` said the client sent a byte; the vCPUs were stopped for it.
    Interrupted,
}

/// A hypervisor backend's half of the stub. Called from the gdb thread with every vCPU held;
/// Hypervisor.framework backends answer register calls through the vCPU's mailbox.
pub trait Debuggee: GuestMem {
    fn vcpus(&self) -> usize;
    fn read_regs(&mut self, vcpu: usize) -> Result<AArch64CoreRegs, DebugError>;
    fn write_regs(&mut self, vcpu: usize, regs: &AArch64CoreRegs) -> Result<(), DebugError>;
    /// The vCPU's EL1&0 translation registers.
    fn translation(&mut self, vcpu: usize) -> Result<Translation, DebugError>;
    /// Releases the vCPUs `plan` names (one entry per vCPU) and returns when one takes a debug
    /// exit, or when `interrupt()` is true (polled while the guest runs), with all held again.
    ///
    /// Two vCPUs can take a debug exit at once. The backend reports one and parks the other with
    /// its exit pending: it must not be re-injected into the guest by the backend, and it must not
    /// be lost. The pending exit is dropped and the vCPU re-executes the instruction on its next
    /// release, so a `BRK` whose breakpoint was removed meanwhile just runs the original word
    /// (the table is unplanted before the stub looks at any stop). A pending step exit is likewise
    /// dropped, and the step is retried.
    fn run(&mut self, plan: &[Run], interrupt: &mut dyn FnMut() -> bool) -> Result<Event, DebugError>;
    /// Delivers the exception `esr`/`far` to the guest's own handler, as if no debugger were there
    /// (a `BRK` the kernel's `BUG()` executed).
    fn reinject(&mut self, _vcpu: usize, _esr: u64, _far: u64) -> Result<(), DebugError> {
        Err(DebugError::Unavailable("re-injecting a guest exception (#2568)"))
    }
    /// Makes debug exceptions (`BRK`, software step) exit to the VMM on every vCPU
    /// (`hv_vcpu_set_trap_debug_exceptions` on HVF, `KVM_SET_GUEST_DEBUG` on KVM).
    fn trap_debug_exceptions(&mut self, _on: bool) -> Result<(), DebugError> {
        Err(DebugError::Unavailable("trapping debug exceptions (#2568)"))
    }
}

/// `Translation` walks tables through this.
struct Phys<'a, D>(&'a D);

impl<D: GuestMem> PhysMem for Phys<'_, D> {
    fn read_u64(&self, ipa: u64) -> Option<u64> {
        let mut b = [0u8; 8];
        self.0.read_phys(ipa, &mut b).then(|| u64::from_le_bytes(b))
    }
}

/// What a run ended with.
enum Outcome {
    Stop(MultiThreadStopReason<u64>),
    Incoming,
}

/// The gdb target: vCPU *n* is thread *n + 1*.
pub struct Stub<D: Debuggee> {
    dbg: D,
    bps: Breakpoints,
    plan: Vec<Run>,
    /// Which vCPUs gdb named in this resume.
    named: Vec<bool>,
    /// gdb asked for scheduler locking (a lone `vCont;s:<tid>`): vCPUs it didn't name stay held.
    locked: bool,
    trapping: bool,
}

fn tid(vcpu: usize) -> Tid {
    Tid::new(vcpu + 1).expect("vcpu + 1 is never zero")
}

impl<D: Debuggee> Stub<D> {
    pub fn new(dbg: D) -> Stub<D> {
        let plan = vec![Run::Continue; dbg.vcpus()];
        let named = vec![false; plan.len()];
        Stub { dbg, bps: Breakpoints::default(), plan, named, locked: false, trapping: false }
    }

    pub fn debuggee(&mut self) -> &mut D {
        &mut self.dbg
    }

    fn vcpu(&self, t: Tid) -> Result<usize, DebugError> {
        let v = t.get() - 1;
        if v < self.dbg.vcpus() { Ok(v) } else { Err(DebugError::NoVcpu(v)) }
    }

    /// The IPA of `va` as vCPU `vcpu` sees it.
    fn translate(&mut self, vcpu: usize, va: u64) -> Result<Option<u64>, DebugError> {
        let t = self.dbg.translation(vcpu)?;
        Ok(t.translate(&Phys(&self.dbg), va).ok())
    }

    /// Runs `f` on each piece of `[va, va + len)`, with its IPA; stops at the first untranslatable
    /// piece. Returns how many bytes were done.
    fn pieces(
        &mut self,
        vcpu: usize,
        va: u64,
        len: usize,
        mut f: impl FnMut(&mut D, u64, std::ops::Range<usize>) -> bool,
    ) -> Result<usize, DebugError> {
        let mut done = 0usize;
        while done < len {
            let at = va.wrapping_add(done as u64);
            let n = ((PIECE - at % PIECE) as usize).min(len - done);
            let Some(ipa) = self.translate(vcpu, at)? else { break };
            if !f(&mut self.dbg, ipa, done..done + n) {
                break;
            }
            done += n;
        }
        Ok(done)
    }

    /// Resumes per the plan until something stops or the client sends a byte. Breakpoints are in
    /// guest memory only while this runs.
    fn run_until_stop(&mut self, interrupt: &mut dyn FnMut() -> bool) -> Result<Outcome, DebugError> {
        if !self.trapping {
            self.dbg.trap_debug_exceptions(true)?;
            self.trapping = true;
        }
        // A vCPU continuing from a breakpoint steps off it, alone, with the table out of memory.
        for v in 0..self.plan.len() {
            if self.plan[v] != Run::Continue {
                continue;
            }
            if !self.bps.contains(self.dbg.read_regs(v)?.pc) {
                continue;
            }
            let mut one = vec![Run::Hold; self.plan.len()];
            one[v] = Run::Step;
            match self.dbg.run(&one, &mut || false)? {
                Event::Stopped(s) if matches!(esr::decode(s.esr), DebugExit::Step) => {}
                Event::Stopped(s) => {
                    if let Some(stop) = self.report(s)? {
                        return Ok(Outcome::Stop(stop));
                    }
                }
                Event::Interrupted => return Ok(Outcome::Incoming),
            }
        }
        loop {
            self.bps.plant(&mut self.dbg);
            let ev = self.dbg.run(&self.plan.clone(), interrupt);
            self.bps.unplant(&mut self.dbg);
            match ev? {
                Event::Interrupted => return Ok(Outcome::Incoming),
                Event::Stopped(s) => {
                    if let Some(stop) = self.report(s)? {
                        return Ok(Outcome::Stop(stop));
                    }
                }
            }
        }
    }

    /// The gdb stop reason for `s`, or `None` after handing the exception back to the guest.
    fn report(&mut self, s: Stop) -> Result<Option<MultiThreadStopReason<u64>>, DebugError> {
        let t = tid(s.vcpu);
        Ok(Some(match esr::decode(s.esr) {
            DebugExit::Brk { .. } => {
                if self.bps.contains(self.dbg.read_regs(s.vcpu)?.pc) {
                    MultiThreadStopReason::SwBreak(t)
                } else {
                    self.dbg.reinject(s.vcpu, s.esr, s.far)?;
                    return Ok(None);
                }
            }
            DebugExit::Step => MultiThreadStopReason::DoneStep,
            DebugExit::HwBreakpoint | DebugExit::Watchpoint { .. } | DebugExit::Other { .. } => {
                MultiThreadStopReason::Signal(Signal::SIGTRAP)
            }
        }))
    }
}

impl<D: Debuggee> Target for Stub<D> {
    type Arch = AArch64;
    type Error = DebugError;

    fn base_ops(&mut self) -> BaseOps<'_, Self::Arch, Self::Error> {
        BaseOps::MultiThread(self)
    }

    fn support_breakpoints(&mut self) -> Option<BreakpointsOps<'_, Self>> {
        Some(self)
    }
}

impl<D: Debuggee> MultiThreadBase for Stub<D> {
    fn read_registers(&mut self, regs: &mut AArch64CoreRegs, t: Tid) -> TargetResult<(), Self> {
        let v = self.vcpu(t).map_err(TargetError::Fatal)?;
        *regs = self.dbg.read_regs(v).map_err(TargetError::Fatal)?;
        Ok(())
    }

    fn write_registers(&mut self, regs: &AArch64CoreRegs, t: Tid) -> TargetResult<(), Self> {
        let v = self.vcpu(t).map_err(TargetError::Fatal)?;
        self.dbg.write_regs(v, regs).map_err(TargetError::Fatal)
    }

    fn read_addrs(&mut self, start: u64, data: &mut [u8], t: Tid) -> TargetResult<usize, Self> {
        let v = self.vcpu(t).map_err(TargetError::Fatal)?;
        let n = self.pieces(v, start, data.len(), |d, ipa, r| d.read_phys(ipa, &mut data[r])).map_err(TargetError::Fatal)?;
        if n == 0 && !data.is_empty() { Err(TargetError::Errno(EFAULT)) } else { Ok(n) }
    }

    fn write_addrs(&mut self, start: u64, data: &[u8], t: Tid) -> TargetResult<(), Self> {
        let v = self.vcpu(t).map_err(TargetError::Fatal)?;
        let n = self.pieces(v, start, data.len(), |d, ipa, r| d.write_phys(ipa, &data[r])).map_err(TargetError::Fatal)?;
        if n == data.len() { Ok(()) } else { Err(TargetError::Errno(EFAULT)) }
    }

    fn list_active_threads(&mut self, register: &mut dyn FnMut(Tid)) -> Result<(), Self::Error> {
        (0..self.dbg.vcpus()).for_each(|v| register(tid(v)));
        Ok(())
    }

    fn support_resume(&mut self) -> Option<MultiThreadResumeOps<'_, Self>> {
        Some(self)
    }
}

impl<D: Debuggee> MultiThreadResume for Stub<D> {
    fn resume(&mut self) -> Result<(), Self::Error> {
        // The run itself is `wait_for_stop_reason`'s: the plan is complete here, once the vCPUs
        // gdb didn't name are settled.
        if self.locked {
            for (run, named) in self.plan.iter_mut().zip(&self.named) {
                if !named {
                    *run = Run::Hold;
                }
            }
        }
        Ok(())
    }

    fn clear_resume_actions(&mut self) -> Result<(), Self::Error> {
        // gdb's default for a thread it doesn't name is to continue it.
        self.plan.fill(Run::Continue);
        self.named.fill(false);
        self.locked = false;
        Ok(())
    }

    fn set_resume_action_continue(&mut self, t: Tid, signal: Option<Signal>) -> Result<(), Self::Error> {
        if signal.is_some() {
            return Err(DebugError::Unavailable("continuing with a signal"));
        }
        let v = self.vcpu(t)?;
        self.plan[v] = Run::Continue;
        self.named[v] = true;
        Ok(())
    }

    fn support_single_step(&mut self) -> Option<MultiThreadSingleStepOps<'_, Self>> {
        Some(self)
    }

    fn support_scheduler_locking(&mut self) -> Option<MultiThreadSchedulerLockingOps<'_, Self>> {
        Some(self)
    }
}

impl<D: Debuggee> MultiThreadSchedulerLocking for Stub<D> {
    fn set_resume_action_scheduler_lock(&mut self) -> Result<(), Self::Error> {
        self.locked = true;
        Ok(())
    }
}

impl<D: Debuggee> MultiThreadSingleStep for Stub<D> {
    fn set_resume_action_step(&mut self, t: Tid, signal: Option<Signal>) -> Result<(), Self::Error> {
        if signal.is_some() {
            return Err(DebugError::Unavailable("stepping with a signal"));
        }
        let v = self.vcpu(t)?;
        self.plan[v] = Run::Step;
        self.named[v] = true;
        Ok(())
    }
}

impl<D: Debuggee> GdbBreakpoints for Stub<D> {
    fn support_sw_breakpoint(&mut self) -> Option<SwBreakpointOps<'_, Self>> {
        Some(self)
    }
}

impl<D: Debuggee> SwBreakpoint for Stub<D> {
    fn add_sw_breakpoint(&mut self, addr: u64, _kind: usize) -> TargetResult<bool, Self> {
        let ipa = self.translate(0, addr).map_err(TargetError::Fatal)?;
        // An address the guest has no mapping for can't take a breakpoint: gdb says "E22".
        Ok(ipa.is_some_and(|ipa| {
            self.bps.add(addr, ipa);
            true
        }))
    }

    fn remove_sw_breakpoint(&mut self, addr: u64, _kind: usize) -> TargetResult<bool, Self> {
        Ok(self.bps.remove(addr))
    }
}

/// Waits for a stop while the connection may carry a `^C`.
pub enum Loop {}

impl BlockingEventLoop for Loop {
    type Target = Stub<Box<dyn Debuggee + Send>>;
    type Connection = Box<dyn ConnectionExt<Error = io::Error>>;
    type StopReason = MultiThreadStopReason<u64>;

    fn wait_for_stop_reason(
        target: &mut Self::Target,
        conn: &mut Self::Connection,
    ) -> Result<run_blocking::Event<Self::StopReason>, WaitForStopReasonError<DebugError, io::Error>> {
        let mut poll = || conn.peek().map(|b| b.is_some()).unwrap_or(true);
        match target.run_until_stop(&mut poll).map_err(WaitForStopReasonError::Target)? {
            Outcome::Stop(s) => Ok(run_blocking::Event::TargetStopped(s)),
            Outcome::Incoming => {
                let byte = conn.read().map_err(WaitForStopReasonError::Connection)?;
                Ok(run_blocking::Event::IncomingData(byte))
            }
        }
    }

    fn on_interrupt(target: &mut Self::Target) -> Result<Option<Self::StopReason>, DebugError> {
        // `run` already held every vCPU when it saw the byte.
        let _ = target;
        Ok(Some(MultiThreadStopReason::Signal(Signal::SIGINT)))
    }
}

impl<D: Debuggee + ?Sized> GuestMem for Box<D>
where
    D: GuestMem,
{
    fn read_phys(&self, ipa: u64, buf: &mut [u8]) -> bool {
        (**self).read_phys(ipa, buf)
    }
    fn write_phys(&mut self, ipa: u64, data: &[u8]) -> bool {
        (**self).write_phys(ipa, data)
    }
}

impl Debuggee for Box<dyn Debuggee + Send> {
    fn vcpus(&self) -> usize {
        (**self).vcpus()
    }
    fn read_regs(&mut self, v: usize) -> Result<AArch64CoreRegs, DebugError> {
        (**self).read_regs(v)
    }
    fn write_regs(&mut self, v: usize, r: &AArch64CoreRegs) -> Result<(), DebugError> {
        (**self).write_regs(v, r)
    }
    fn translation(&mut self, v: usize) -> Result<Translation, DebugError> {
        (**self).translation(v)
    }
    fn run(&mut self, plan: &[Run], i: &mut dyn FnMut() -> bool) -> Result<Event, DebugError> {
        (**self).run(plan, i)
    }
    fn reinject(&mut self, v: usize, e: u64, f: u64) -> Result<(), DebugError> {
        (**self).reinject(v, e, f)
    }
    fn trap_debug_exceptions(&mut self, on: bool) -> Result<(), DebugError> {
        (**self).trap_debug_exceptions(on)
    }
}

/// Serves one gdb client on `conn` until it detaches, kills or drops the connection. The
/// breakpoints are gone and debug exceptions no longer trap (the guest's own `BRK`s, `WARN()` and
/// `BUG()`, stay the guest's) when this returns, and the vCPUs are held: the caller resumes the
/// guest.
pub fn serve(dbg: Box<dyn Debuggee + Send>, conn: Box<dyn ConnectionExt<Error = io::Error>>) -> Result<DisconnectReason, String> {
    let mut stub = Stub::new(dbg);
    let r = GdbStub::new(conn).run_blocking::<Loop>(&mut stub);
    let Stub { mut dbg, mut bps, trapping, .. } = stub;
    bps.clear(&mut dbg);
    if trapping && let Err(e) = dbg.trap_debug_exceptions(false) {
        return Err(format!("debug exceptions still trap: {e}"));
    }
    r.map_err(|e| e.to_string())
}
