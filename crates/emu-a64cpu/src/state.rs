//! The registers.

use emu_a64walk::Translation;

use crate::id;

/// `SCTLR_EL1` bits (Arm ARM D24.2).
pub mod sctlr {
    /// Stage 1 translation.
    pub const M: u64 = 1 << 0;
    /// Every unaligned data access faults.
    pub const A: u64 = 1 << 1;
    /// SP alignment check at EL1, and at EL0.
    pub const SA: u64 = 1 << 3;
    pub const SA0: u64 = 1 << 4;
    /// EL0 may mask interrupts.
    pub const UMA: u64 = 1 << 9;
    /// EL0 may run `DC ZVA`.
    pub const DZE: u64 = 1 << 14;
    /// EL0 may read `CTR_EL0`.
    pub const UCT: u64 = 1 << 15;
    /// WFI and WFE at EL0 don't trap.
    pub const NTWI: u64 = 1 << 16;
    pub const NTWE: u64 = 1 << 18;
    /// PSTATE.PAN is left alone on an exception.
    pub const SPAN: u64 = 1 << 23;
    /// EL0 may maintain caches by address.
    pub const UCI: u64 = 1 << 26;
    /// The bits that read as one without the features that give them a meaning.
    pub const RESET: u64 = (1 << 11) | (1 << 20) | (1 << 22) | (1 << 23) | (1 << 28) | (1 << 29);
}

/// The parts of PSTATE this CPU has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pstate {
    /// N, Z, C and V in bits 3 to 0.
    pub nzcv: u8,
    /// D, A, I and F in bits 3 to 0: set is masked.
    pub daif: u8,
    /// 0 or 1.
    pub el: u8,
    /// SP is `SP_EL1` rather than `SP_EL0`. Always false at EL0.
    pub sp_sel: bool,
    pub pan: bool,
    /// Illegal execution state: the next instruction faults.
    pub il: bool,
}

impl Pstate {
    /// The layout `SPSR_EL1` holds it in (Arm ARM C5.2, "SPSR_EL1").
    pub fn spsr(self) -> u64 {
        let mode = if self.el == 0 { 0 } else { 0b0100 | u64::from(self.sp_sel) };
        (u64::from(self.nzcv & 15) << 28)
            | (u64::from(self.pan) << 22)
            | (u64::from(self.il) << 20)
            | (u64::from(self.daif & 15) << 6)
            | mode
    }
}

/// What a load-exclusive left for the store-exclusive: the physical address, the bytes and what
/// they held. The store succeeds when they still hold it, so a write of the same value in between
/// goes unseen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Monitor {
    pub address: u64,
    pub size: u8,
    pub value: u128,
}

/// The floating point and Advanced SIMD registers. Nothing reads or writes them yet: a later change
/// of the interpreter does.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fp {
    pub v: [u128; 32],
    pub fpcr: u64,
    pub fpsr: u64,
}

/// The system registers the CPU itself holds. The GIC's and the timers' are outside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemRegisters {
    pub sctlr: u64,
    pub actlr: u64,
    pub cpacr: u64,
    pub ttbr0: u64,
    pub ttbr1: u64,
    pub tcr: u64,
    pub mair: u64,
    pub amair: u64,
    pub vbar: u64,
    pub esr: u64,
    pub far: u64,
    pub afsr0: u64,
    pub afsr1: u64,
    pub elr: u64,
    pub spsr: u64,
    pub par: u64,
    pub contextidr: u64,
    pub tpidr_el0: u64,
    pub tpidrro_el0: u64,
    pub tpidr_el1: u64,
    pub cntkctl: u64,
    pub csselr: u64,
    pub mdscr: u64,
    pub mdccint: u64,
    pub osdlr: u64,
    /// The OS Lock, which `OSLAR_EL1` sets.
    pub oslock: bool,
    /// `DBGBVR<n>`, `DBGBCR<n>`, `DBGWVR<n>`, `DBGWCR<n>` of the two breakpoints and watchpoints.
    pub debug: [[u64; 4]; 2],
}

/// One vCPU's registers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CpuState {
    /// X0 to X30.
    pub x: [u64; 31],
    pub sp_el0: u64,
    pub sp_el1: u64,
    pub pc: u64,
    pub pstate: Pstate,
    pub sys: SystemRegisters,
    pub monitor: Option<Monitor>,
    pub fp: Fp,
    /// `MPIDR_EL1`'s affinity fields, `Aff3` in bits 39:32.
    pub affinity: u64,
}

impl CpuState {
    /// A vCPU after reset: EL1 with its own stack, everything masked, translation off.
    pub fn new(affinity: u64) -> CpuState {
        CpuState {
            x: [0; 31],
            sp_el0: 0,
            sp_el1: 0,
            pc: 0,
            pstate: Pstate { nzcv: 0, daif: 0xf, el: 1, sp_sel: true, pan: false, il: false },
            sys: SystemRegisters {
                sctlr: sctlr::RESET,
                actlr: 0,
                cpacr: 0,
                ttbr0: 0,
                ttbr1: 0,
                tcr: 0,
                mair: 0,
                amair: 0,
                vbar: 0,
                esr: 0,
                far: 0,
                afsr0: 0,
                afsr1: 0,
                elr: 0,
                spsr: 0,
                par: 0,
                contextidr: 0,
                tpidr_el0: 0,
                tpidrro_el0: 0,
                tpidr_el1: 0,
                cntkctl: 0,
                csselr: 0,
                mdscr: 0,
                mdccint: 0,
                osdlr: 0,
                oslock: true,
                debug: [[0; 4]; 2],
            },
            monitor: None,
            fp: Fp::default(),
            affinity,
        }
    }

    /// The stack pointer in use.
    pub fn sp(&self) -> u64 {
        if self.pstate.sp_sel { self.sp_el1 } else { self.sp_el0 }
    }

    pub fn set_sp(&mut self, value: u64) {
        if self.pstate.sp_sel {
            self.sp_el1 = value;
        } else {
            self.sp_el0 = value;
        }
    }

    /// What the page walk needs of the registers.
    pub fn translation(&self) -> Translation {
        let s = &self.sys;
        Translation::new(id::PHYSICAL_BITS, s.tcr, s.ttbr0, s.ttbr1, s.sctlr, self.pstate.pan)
    }

    /// Sets the PC to a branch's or a return's target: with the top byte ignored (`TCR_EL1.TBI0`,
    /// `TBI1`), bits 63:56 become copies of bit 55 (Arm ARM D8.9).
    pub fn branch_to(&mut self, target: u64) {
        let upper = target & (1 << 55) != 0;
        let ignored = self.sys.tcr & if upper { emu_a64walk::TCR_TBI1 } else { emu_a64walk::TCR_TBI0 } != 0;
        self.pc = if !ignored {
            target
        } else if upper {
            target | (0xff << 56)
        } else {
            target & !(0xff << 56)
        };
    }
}
