//! The code that runs at EL1: the vector table, a handler that records each exception and returns
//! past what raised it, the services `SVC` calls (each a few operations on page tables, TLBs, caches
//! and the return state), and the second vCPU's steps.
//!
//! The handler leaves a record of 32 bytes for each exception in [`LOG`], the cursor in
//! `TPIDR_EL1`: `ESR_EL1`, `FAR_EL1`, `ELR_EL1` and `SPSR_EL1`; for an interrupt, a marker, the
//! `ELR_EL1` and `SPSR_EL1`. A fault skips its instruction, an instruction abort stops the vCPU
//! where it is, an `SVC` runs the service its number names. X16 to X23 are the kernel's.

use super::asm::{self, Tlbi};
use super::layout::*;

/// How an instruction cache is brought up to date after a word is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeSync {
    /// `IC IVAU` on the address written.
    Address,
    /// `IC IALLUIS`.
    AllBroadcast,
    /// `IC IALLU`.
    All,
    /// Nothing: the reader is the one vCPU and the next instruction is another block.
    Nothing,
}

/// One thing a service or a step of the second vCPU does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Writes a level 3 entry.
    Pte {
        table: u64,
        index: u64,
        value: u64,
    },
    /// A `TLBI` for each of `asids` on the page of `va` (the operation's own operand), between the
    /// barriers that complete the writes before and the invalidation after.
    Tlbi {
        what: Tlbi,
        broadcast: bool,
        va: u64,
        asids: Vec<u64>,
    },
    Ttbr0(u64),
    Ttbr1(u64),
    Tcr(u64),
    /// Writes a word of code at physical address `pa` through the kernel's own name for it.
    Write {
        pa: u64,
        word: u32,
        sync: CodeSync,
    },
    /// `DSB ISH; ISB`.
    Barrier,
    /// What `ERET` returns to: `SPSR_EL1` and `keep`, or `set`.
    Spsr {
        keep: u64,
        set: u64,
    },
}

/// The words of an operation.
pub fn emit(op: &Op) -> Vec<u32> {
    let mut w = Vec::new();
    match op {
        Op::Pte { table, index, value } => {
            w.extend(asm::mov(16, *value));
            w.extend(asm::mov(17, table + 8 * index));
            w.push(asm::str_x(16, 17, 0));
        }
        Op::Tlbi { what, broadcast, va, asids } => {
            w.push(asm::DSB_ISHST);
            if *what == Tlbi::All {
                w.push(asm::tlbi(*what, *broadcast, 16));
            } else {
                for asid in asids {
                    w.extend(asm::mov(16, ((va >> 12) & 0xfff_ffff_ffff) | (asid << 48)));
                    w.push(asm::tlbi(*what, *broadcast, 16));
                }
            }
            w.extend([asm::DSB_ISH, asm::ISB]);
        }
        Op::Ttbr0(v) | Op::Ttbr1(v) | Op::Tcr(v) => {
            w.extend(asm::mov(16, *v));
            let register = match op {
                Op::Ttbr0(_) => asm::TTBR0_EL1,
                Op::Ttbr1(_) => asm::TTBR1_EL1,
                _ => asm::TCR_EL1,
            };
            w.extend([asm::write(register, 16), asm::ISB]);
        }
        Op::Write { pa, word, sync } => {
            w.extend(asm::mov32(16, *word));
            w.extend(asm::mov(17, *pa));
            w.extend([asm::str_w(16, 17), asm::dc_cvau(17), asm::DSB_ISH]);
            match sync {
                CodeSync::Address => w.push(asm::ic_ivau(17)),
                CodeSync::AllBroadcast => w.push(asm::IC_IALLUIS),
                CodeSync::All => w.push(asm::IC_IALLU),
                CodeSync::Nothing => {}
            }
            w.extend([asm::DSB_ISH, asm::ISB]);
        }
        Op::Barrier => w.extend([asm::DSB_ISH, asm::ISB]),
        Op::Spsr { keep, set } => {
            w.push(asm::read(asm::SPSR_EL1, 16));
            w.extend(asm::mov(17, *keep));
            w.push(asm::and_reg(16, 16, 17));
            w.extend(asm::mov(17, *set));
            w.push(asm::orr_reg(16, 16, 17));
            w.push(asm::write(asm::SPSR_EL1, 16));
        }
    }
    w
}

/// The words of a service: its operations, then `ERET`.
pub fn service(ops: &[Op]) -> Vec<u32> {
    let mut words: Vec<u32> = ops.iter().flat_map(emit).collect();
    words.push(asm::ERET);
    assert!(words.len() as u64 * 4 <= SERVICE_BYTES, "a service of {} words", words.len());
    words
}

/// Whether the operations fit a service (or a step), as they will be emitted.
pub fn fits(ops: &[Op]) -> bool {
    ops.iter().map(|op| emit(op).len()).sum::<usize>() < (SERVICE_BYTES / 4) as usize
}

fn put(ram: &mut [u8], at: u64, words: &[u32]) {
    for (i, word) in words.iter().enumerate() {
        ram[at as usize + 4 * i..][..4].copy_from_slice(&word.to_le_bytes());
    }
}

/// `TBZ Xt, #bit, .+words`.
fn tbz(rt: u32, bit: u32, words: i64) -> u32 {
    0x3600_0000 | ((bit >> 5) << 31) | ((bit & 31) << 19) | ((words as u32 & 0x3fff) << 5) | rt
}

/// The log cursor's wrap: past `LOG_END` (bit 15 set) it goes back to `LOG`.
fn wrap() -> Vec<u32> {
    let mut w = vec![tbz(20, 15, 3)];
    w.extend(asm::mov(20, LOG));
    w.push(asm::write(asm::TPIDR_EL1, 20));
    w
}

/// The vector table, the handlers and the services into `ram`.
pub fn install(ram: &mut [u8], services: &[Vec<Op>]) {
    let sync = HANDLERS;
    let irq = HANDLERS + 0x100;
    for entry in 0..16u64 {
        let at = VBAR + 0x80 * entry;
        let target = match entry {
            0 | 4 | 8 => Some(sync),
            1 | 5 | 9 => Some(irq),
            _ => None,
        };
        put(ram, at, &[target.map_or(asm::b(0), |t| asm::b((t as i64 - at as i64) / 4))]);
    }
    // Synchronous.
    let mut h = vec![
        asm::read(asm::ESR_EL1, 16),
        asm::read(asm::FAR_EL1, 17),
        asm::read(asm::ELR_EL1, 18),
        asm::read(asm::SPSR_EL1, 19),
        asm::read(asm::TPIDR_EL1, 20),
        asm::stp_post16(16, 17, 20),
        asm::stp_post16(18, 19, 20),
    ];
    // The log cursor, wrapped, and written back.
    h.push(tbz(20, 15, 3));
    h.extend(asm::mov(20, LOG));
    h.push(asm::write(asm::TPIDR_EL1, 20));
    h.push(asm::lsr(21, 16, 26));
    h.push(asm::cmp_imm(21, 0x15));
    let to_svc = h.len();
    h.push(0);
    h.push(asm::cmp_imm(21, 0x20));
    let to_park_one = h.len();
    h.push(0);
    h.push(asm::cmp_imm(21, 0x21));
    let to_park_two = h.len();
    h.push(0);
    // Skip what raised it, and clear the illegal state bit: return to the next instruction.
    h.push(asm::add_imm(18, 18, 4));
    h.push(asm::write(asm::ELR_EL1, 18));
    h.push(0xd2a0_0000 | (0x10 << 5) | 21);
    h.push(asm::bic_reg(19, 19, 21));
    h.push(asm::write(asm::SPSR_EL1, 19));
    h.push(asm::ERET);
    let park = h.len();
    h.push(asm::b(0));
    let svc = h.len();
    h.push(0x9200_1000 | (16 << 5) | 22);
    let adr_at = h.len();
    h.push(0);
    h.push(asm::add_shifted(23, 23, 22, 7));
    h.push(asm::br(23));
    h[adr_at] = asm::adr(23, SERVICES as i64 - (sync as i64 + 4 * adr_at as i64));
    h[to_svc] = asm::b_cond(0, (svc - to_svc) as i64);
    h[to_park_one] = asm::b_cond(0, (park - to_park_one) as i64);
    h[to_park_two] = asm::b_cond(0, (park - to_park_two) as i64);
    put(ram, sync, &h);
    // Interrupts: the marker, where it came from and what it was doing.
    let mut h = vec![
        asm::read(asm::ELR_EL1, 16),
        asm::read(asm::SPSR_EL1, 17),
        asm::read(asm::TPIDR_EL1, 20),
        0xd280_0000 | (0x1ee7 << 5) | 18,
        asm::stp_post16(18, 16, 20),
        asm::stp_post16(17, 31, 20),
    ];
    h.extend(wrap());
    h.push(asm::ERET);
    put(ram, irq, &h);
    // The services: the ones the programs call, and the two that invalidate the instruction cache.
    for slot in 0..SERVICE_SLOTS {
        let words = match slot as u32 {
            super::program::IC_IALLU_SERVICE => vec![asm::IC_IALLU, asm::DSB_ISH, asm::ISB, asm::ERET],
            super::program::IC_IALLUIS_SERVICE => vec![asm::IC_IALLUIS, asm::DSB_ISH, asm::ISB, asm::ERET],
            n => services.get(n as usize).map_or_else(|| vec![asm::ERET], |ops| service(ops)),
        };
        put(ram, SERVICES + slot * SERVICE_BYTES, &words);
    }
}

/// The second vCPU's code: each step's operations, then `WFI` (the step is over), and at the end
/// a loop.
pub fn install_steps(ram: &mut [u8], steps: &[Vec<Op>]) {
    let mut words = Vec::new();
    for step in steps {
        words.extend(step.iter().flat_map(emit));
        words.push(asm::WFI);
    }
    words.push(asm::b(0));
    assert!(MODIFIER + 4 * words.len() as u64 <= MODIFIER_END, "the second vCPU's steps are {} words", words.len());
    put(ram, MODIFIER, &words);
}
