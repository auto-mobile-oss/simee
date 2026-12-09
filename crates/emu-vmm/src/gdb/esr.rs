//! Decoding the syndrome of a debug exit (ESR_EL2 as the hypervisor reports it).

/// Exception classes a debug exit carries (Arm ARM D17.2).
const EC_BREAKPOINT_LOWER: u32 = 0x30;
const EC_STEP_LOWER: u32 = 0x32;
const EC_WATCHPOINT_LOWER: u32 = 0x34;
const EC_BRK64: u32 = 0x3c;

/// What a debug exit was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DebugExit {
    /// `BRK #imm` in A64 code.
    Brk { imm: u16 },
    /// A hardware breakpoint matched.
    HwBreakpoint,
    /// A software step completed.
    Step,
    /// A hardware watchpoint matched; `write` is WnR.
    Watchpoint { write: bool },
    /// Not a debug exception.
    Other { class: u32 },
}

/// Decodes `esr`.
pub fn decode(esr: u64) -> DebugExit {
    let class = (esr >> 26 & 0x3f) as u32;
    match class {
        EC_BRK64 => DebugExit::Brk { imm: (esr & 0xffff) as u16 },
        EC_BREAKPOINT_LOWER => DebugExit::HwBreakpoint,
        EC_STEP_LOWER => DebugExit::Step,
        EC_WATCHPOINT_LOWER => DebugExit::Watchpoint { write: esr >> 6 & 1 != 0 },
        class => DebugExit::Other { class },
    }
}

/// The syndrome of `BRK #imm` from a lower EL (class 0x3c, IL set).
pub fn brk_esr(imm: u16) -> u64 {
    (EC_BRK64 as u64) << 26 | 1 << 25 | imm as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_each_debug_class() {
        assert_eq!(decode(brk_esr(0x800)), DebugExit::Brk { imm: 0x800 });
        assert_eq!(decode(0x30 << 26), DebugExit::HwBreakpoint);
        assert_eq!(decode(0x32 << 26 | 1 << 25), DebugExit::Step);
        assert_eq!(decode(0x34 << 26 | 1 << 6), DebugExit::Watchpoint { write: true });
        assert_eq!(decode(0x34 << 26), DebugExit::Watchpoint { write: false });
    }

    #[test]
    fn other_classes_are_not_debug_exits() {
        // A data abort from a lower EL.
        assert_eq!(decode(0x24 << 26), DebugExit::Other { class: 0x24 });
    }
}
