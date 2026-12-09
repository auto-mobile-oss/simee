//! A fake hypervisor backend: a flat RAM, a register file per vCPU and a tiny instruction model,
//! so the protocol is tested without a hypervisor. Every instruction is four bytes and takes one
//! step; `brk #imm` (and nothing else) is a debug exit.
#![allow(clippy::unwrap_used)]

use gdbstub_arch::aarch64::reg::AArch64CoreRegs;

use super::esr;
use super::stub::{DebugError, Debuggee, Event, Run, Stop};
use super::swbp::GuestMem;
use crate::profile::mmu::Translation;

pub const NOP: u32 = 0xd503_201f;
/// `b .`
pub const B_SELF: u32 = 0x1400_0000;

pub fn brk(imm: u16) -> u32 {
    0xd420_0000 | (imm as u32) << 5
}

pub struct Fake {
    pub ram: Vec<u8>,
    pub regs: Vec<AArch64CoreRegs>,
    /// `(vcpu, esr)` of each exception handed back to the guest.
    pub reinjected: Vec<(usize, u64)>,
    pub trapping: bool,
    /// Steps the vCPUs took, by `run` call: for checking who ran.
    pub ran: Vec<Vec<Run>>,
    /// Bound on a `Continue` that nothing stops.
    pub spin_limit: u64,
    /// Rounds the guest runs before `interrupt` is looked at, so a queued `^C` lands after it
    /// made progress.
    pub interrupt_after: u64,
}

impl Fake {
    /// `vcpus` vCPUs at PC 0 over `words` instructions of NOP, MMU off.
    pub fn new(vcpus: usize, words: usize) -> Fake {
        let mut ram = Vec::new();
        for _ in 0..words {
            ram.extend_from_slice(&NOP.to_le_bytes());
        }
        Fake {
            ram,
            regs: vec![AArch64CoreRegs::default(); vcpus],
            reinjected: Vec::new(),
            trapping: false,
            ran: Vec::new(),
            spin_limit: u64::MAX,
            interrupt_after: 0,
        }
    }

    pub fn put(&mut self, addr: usize, word: u32) {
        self.ram[addr..addr + 4].copy_from_slice(&word.to_le_bytes());
    }

    fn fetch(&self, pc: u64) -> Option<u32> {
        let a = pc as usize;
        self.ram.get(a..a + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    }
}

impl GuestMem for Fake {
    fn read_phys(&self, ipa: u64, buf: &mut [u8]) -> bool {
        let a = ipa as usize;
        self.ram.get(a..a + buf.len()).map(|s| buf.copy_from_slice(s)).is_some()
    }
    fn write_phys(&mut self, ipa: u64, data: &[u8]) -> bool {
        let a = ipa as usize;
        self.ram.get_mut(a..a + data.len()).map(|s| s.copy_from_slice(data)).is_some()
    }
}

impl Debuggee for Fake {
    fn vcpus(&self) -> usize {
        self.regs.len()
    }
    fn read_regs(&mut self, v: usize) -> Result<AArch64CoreRegs, DebugError> {
        self.regs.get(v).cloned().ok_or(DebugError::NoVcpu(v))
    }
    fn write_regs(&mut self, v: usize, r: &AArch64CoreRegs) -> Result<(), DebugError> {
        *self.regs.get_mut(v).ok_or(DebugError::NoVcpu(v))? = r.clone();
        Ok(())
    }
    fn translation(&mut self, _v: usize) -> Result<Translation, DebugError> {
        Ok(Translation::default())
    }
    fn run(&mut self, plan: &[Run], interrupt: &mut dyn FnMut() -> bool) -> Result<Event, DebugError> {
        self.ran.push(plan.to_vec());
        let mut spun = 0u64;
        loop {
            for (v, run) in plan.iter().enumerate() {
                if *run == Run::Hold {
                    continue;
                }
                let pc = self.regs[v].pc;
                let word = self.fetch(pc).ok_or(DebugError::Unreadable)?;
                if word & 0xffe0_001f == 0xd420_0000 {
                    let imm = (word >> 5 & 0xffff) as u16;
                    return Ok(Event::Stopped(Stop { vcpu: v, esr: esr::brk_esr(imm), far: 0 }));
                }
                // `b .` spins in place.
                if word != B_SELF {
                    self.regs[v].pc = pc + 4;
                }
                if *run == Run::Step {
                    return Ok(Event::Stopped(Stop { vcpu: v, esr: 0x32 << 26 | 1 << 25, far: 0 }));
                }
            }
            spun += 1;
            if spun > self.interrupt_after && interrupt() {
                return Ok(Event::Interrupted);
            }
            if spun > self.spin_limit {
                return Err(DebugError::Unreadable);
            }
        }
    }
    fn reinject(&mut self, v: usize, esr: u64, _far: u64) -> Result<(), DebugError> {
        self.reinjected.push((v, esr));
        // The guest's handler returns past the instruction.
        self.regs[v].pc += 4;
        Ok(())
    }
    fn trap_debug_exceptions(&mut self, on: bool) -> Result<(), DebugError> {
        self.trapping = on;
        Ok(())
    }
}
