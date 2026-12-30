//! Exceptions to EL1: their syndromes (Arm ARM D24.2, "ESR_EL1"), entry (D1.3) and `ERET` (D1.4).

use crate::{CpuState, Pstate, sctlr};

/// Exception classes, `ESR_EL1.EC`.
pub mod class {
    pub const UNKNOWN: u32 = 0x00;
    pub const WFX: u32 = 0x01;
    /// Floating point or Advanced SIMD that `CPACR_EL1.FPEN` traps.
    pub const FP_ACCESS: u32 = 0x07;
    pub const ILLEGAL_STATE: u32 = 0x0e;
    pub const SVC: u32 = 0x15;
    pub const SYSTEM: u32 = 0x18;
    pub const INSTRUCTION_ABORT_LOWER: u32 = 0x20;
    pub const INSTRUCTION_ABORT: u32 = 0x21;
    pub const PC_ALIGNMENT: u32 = 0x22;
    pub const DATA_ABORT_LOWER: u32 = 0x24;
    pub const DATA_ABORT: u32 = 0x25;
    pub const SP_ALIGNMENT: u32 = 0x26;
    pub const BRK: u32 = 0x3c;
}

/// `ESR_EL1.IL`: every A64 instruction is 32 bits.
const IL: u32 = 1 << 25;

/// Which of a table's four entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vector {
    Synchronous,
    Irq,
    Fiq,
}

/// A synchronous exception an instruction raises.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exception {
    /// `ESR_EL1`.
    pub syndrome: u32,
    /// `FAR_EL1`, for those that set it.
    pub address: Option<u64>,
    /// The handler returns past the instruction (`SVC`), not to it.
    pub completed: bool,
}

impl Exception {
    pub const fn new(class: u32, iss: u32) -> Exception {
        Exception { syndrome: (class << 26) | IL | (iss & 0x01ff_ffff), address: None, completed: false }
    }

    /// The undefined instruction.
    pub const fn undefined() -> Exception {
        Exception::new(class::UNKNOWN, 0)
    }

    pub const fn supervisor_call(immediate: u32) -> Exception {
        let mut e = Exception::new(class::SVC, immediate & 0xffff);
        e.completed = true;
        e
    }

    pub const fn breakpoint(immediate: u32) -> Exception {
        Exception::new(class::BRK, immediate & 0xffff)
    }

    /// A trapped `MRS`, `MSR` or system instruction: register `number`, `rt` and the direction.
    pub const fn system(number: u16, rt: u8, read: bool) -> Exception {
        let (op0, op1, crn, crm, op2) = crate::reg::fields(number);
        let iss = ((op0 as u32) << 20)
            | ((op2 as u32) << 17)
            | ((op1 as u32) << 14)
            | ((crn as u32) << 10)
            | (((rt & 31) as u32) << 5)
            | ((crm as u32) << 1)
            | read as u32;
        Exception::new(class::SYSTEM, iss)
    }

    /// A trapped `WFI` or `WFE` from AArch64: CV set and COND always.
    pub const fn wait(event: bool) -> Exception {
        Exception::new(class::WFX, (1 << 24) | (0xe << 20) | event as u32)
    }

    pub const fn at(mut self, address: u64) -> Exception {
        self.address = Some(address);
        self
    }
}

impl CpuState {
    /// Takes `exception`, raised by the instruction at the PC.
    pub fn take(&mut self, exception: Exception) {
        let back = if exception.completed { self.pc.wrapping_add(4) } else { self.pc };
        self.sys.esr = u64::from(exception.syndrome);
        if let Some(address) = exception.address {
            self.sys.far = address;
        }
        self.enter(Vector::Synchronous, back);
    }

    /// Takes an IRQ or FIQ before the instruction at the PC, unless PSTATE masks it.
    pub fn interrupt(&mut self, vector: Vector) -> bool {
        let mask = match vector {
            Vector::Irq => 2,
            Vector::Fiq => 1,
            Vector::Synchronous => return false,
        };
        if self.pstate.daif & mask != 0 {
            return false;
        }
        self.enter(vector, self.pc);
        true
    }

    fn enter(&mut self, vector: Vector, back: u64) {
        let from = self.pstate;
        let table: u64 = if from.el == 0 {
            0x400
        } else if from.sp_sel {
            0x200
        } else {
            0
        };
        let entry: u64 = match vector {
            Vector::Synchronous => 0,
            Vector::Irq => 0x80,
            Vector::Fiq => 0x100,
        };
        self.sys.spsr = from.spsr();
        self.sys.elr = back;
        let pan = from.pan || self.sys.sctlr & sctlr::SPAN == 0;
        self.pstate = Pstate { nzcv: from.nzcv, daif: 0xf, el: 1, sp_sel: true, pan, il: false };
        self.pc = (self.sys.vbar & !0x7ff).wrapping_add(table + entry);
    }

    /// `ERET` at EL1. A saved state this CPU can't return to (EL2, EL3, AArch32) is an illegal
    /// return: the exception level and stack stay, and the next instruction faults.
    pub fn exception_return(&mut self) {
        let spsr = self.sys.spsr;
        let (el, sp_sel, illegal) = match spsr & 0x1f {
            0b00000 => (0, false, false),
            0b00100 => (1, false, false),
            0b00101 => (1, true, false),
            _ => (self.pstate.el, self.pstate.sp_sel, true),
        };
        self.pstate = Pstate {
            nzcv: ((spsr >> 28) & 15) as u8,
            daif: ((spsr >> 6) & 15) as u8,
            el,
            sp_sel,
            pan: spsr & (1 << 22) != 0,
            il: illegal || spsr & (1 << 20) != 0,
        };
        self.monitor = None;
        let target = self.sys.elr;
        self.branch_to(target);
    }
}
