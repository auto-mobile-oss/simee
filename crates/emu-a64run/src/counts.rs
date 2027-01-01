//! What a translator leaves to the interpreter, and why it drops what it made: the counts that
//! order what to translate next (#6235).

use std::collections::HashMap;
use std::fmt::Write as _;

/// What kind of instruction the interpreter ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// Floating point and Advanced SIMD, their loads and stores too.
    Simd,
    /// `LDXR`, `STXR`, their pairs, and `LDAR`/`STLR`.
    Exclusive,
    /// `LDADD`, `SWP` and the like.
    Atomic,
    Load,
    Store,
    Branch,
    /// `SVC`, `HVC`, `SMC`, `BRK`.
    Exception,
    Eret,
    /// `WFI`, `WFE`, `NOP` and the rest of the hint space.
    Hint,
    Barrier,
    /// `MRS` and `MSR` of a system register, by its number.
    Register(u16),
    /// `MSR` to a field of PSTATE.
    Pstate,
    /// `TLBI`, `IC`, `DC`, `AT`.
    Maintenance,
    Data,
}

const NAMES: [&str; 14] = [
    "simd",
    "exclusive",
    "atomic",
    "load",
    "store",
    "branch",
    "exception",
    "eret",
    "hint",
    "barrier",
    "register",
    "pstate",
    "maintenance",
    "data",
];

impl Class {
    pub fn of(word: u32) -> Class {
        let group = (word >> 25) & 0xf;
        if word == 0xd69f_03e0 {
            Class::Eret
        } else if word & 0xff00_0000 == 0xd400_0000 {
            Class::Exception
        } else if word & 0xffc0_0000 == 0xd500_0000 {
            system(word)
        } else if group & 0b0111 == 0b0111 {
            Class::Simd
        } else if group & 0b0101 == 0b0100 {
            memory(word)
        } else if group & 0b1110 == 0b1010 {
            Class::Branch
        } else {
            Class::Data
        }
    }

    fn index(self) -> usize {
        match self {
            Class::Simd => 0,
            Class::Exclusive => 1,
            Class::Atomic => 2,
            Class::Load => 3,
            Class::Store => 4,
            Class::Branch => 5,
            Class::Exception => 6,
            Class::Eret => 7,
            Class::Hint => 8,
            Class::Barrier => 9,
            Class::Register(_) => 10,
            Class::Pstate => 11,
            Class::Maintenance => 12,
            Class::Data => 13,
        }
    }
}

/// The instructions at `0xd500_0000`: `L op0 op1 CRn CRm op2 Rt`.
fn system(word: u32) -> Class {
    let op0 = (word >> 19) & 3;
    let crn = (word >> 12) & 0xf;
    match op0 {
        0 if crn == 2 => Class::Hint,
        0 if crn == 3 => Class::Barrier,
        0 => Class::Pstate,
        1 => Class::Maintenance,
        _ => Class::Register(((word >> 5) & 0xffff) as u16),
    }
}

/// The loads and stores.
fn memory(word: u32) -> Class {
    if word & (1 << 26) != 0 {
        return Class::Simd;
    }
    if word & 0x3f00_0000 == 0x0800_0000 {
        return Class::Exclusive;
    }
    if word & 0x3b20_0c00 == 0x3820_0000 {
        return Class::Atomic;
    }
    // Pairs say which by bit 22; the others by their `opc`, bits 23:22.
    let loads = if word & 0x3a00_0000 == 0x2800_0000 { word & (1 << 22) != 0 } else { word & (3 << 22) != 0 };
    if loads || word & 0x3b00_0000 == 0x1800_0000 { Class::Load } else { Class::Store }
}

/// Counts beside [`super::Stats`], for a report.
#[derive(Default)]
pub struct Counts {
    interpreted: [u64; NAMES.len()],
    registers: HashMap<u16, u64>,
    /// Instructions the interpreter ran in a state whose code isn't translated.
    pub untranslated_state: u64,
    /// Times the TLB and jump caches were emptied: the registers changed, this vCPU's `TLBI`,
    /// another's, and with the code cache.
    pub flushed_registers: u64,
    pub flushed_tlbi: u64,
    pub flushed_asked: u64,
    /// Pages whose lookups an address's `TLBI` dropped.
    pub flushed_pages: u64,
    /// Slots of the TLB a `TLBI` of an address emptied (the rest stayed), and the TLB's fills: into
    /// an empty slot, and over another page's.
    pub tlb_slots_dropped: u64,
    pub tlb_filled_empty: u64,
    pub tlb_filled_over: u64,
    /// Times the code cache was emptied: full, `IC IVAU` of a page with blocks, `IC IALLU`.
    pub code_full: u64,
    pub code_page: u64,
    pub code_all: u64,
    /// Nanoseconds spent making blocks.
    pub making_ns: u64,
    /// Misses that put no page in the TLB: a device, a fault.
    pub unfilled: u64,
    /// Lookups of a block: answered by the table in front of the block table, answered by the
    /// block table, and the sets of translation registers told apart.
    pub recent_hits: u64,
    pub found: u64,
    pub regimes: u64,
    /// Times a block was wanted and the cache had no chunk to give, blocks another vCPU made
    /// first, blocks refused because code changed or the region was evicted, and links made and
    /// left for later.
    pub no_chunk: u64,
    pub made_twice: u64,
    pub refused_dropped: u64,
    pub refused_evicted: u64,
    pub refused_full: u64,
    pub linked: u64,
    pub link_later: u64,
    /// Blocks found after an `IC IALLU` whose page was as it was, and whose page was not.
    /// Times translated code came out, by reason: next block (not linked), link, budget, the interpreter's, a TLB miss on a read, on a write.
    pub exits: [u64; 6],
    pub lookup_ticks: u64,
    pub enter_ticks: u64,
    pub link_ticks: u64,
    pub hash_ticks: u64,
    pub verified: u64,
    pub changed: u64,
}

impl Counts {
    pub(crate) fn note(&mut self, class: Class) {
        self.interpreted[class.index()] += 1;
        if let Class::Register(number) = class {
            *self.registers.entry(number).or_default() += 1;
        }
    }

    /// One line: the interpreter's instructions by class and the busiest system registers (as
    /// `op0:op1:CRn:CRm:op2`), then the flushes.
    pub(crate) fn report(&self) -> String {
        let mut classes: Vec<(u64, &str)> = self.interpreted.iter().copied().zip(NAMES).filter(|&(n, _)| n != 0).collect();
        classes.sort_unstable_by(|a, b| b.cmp(a));
        let mut out = String::from("interpreted");
        for (n, name) in classes {
            let _ = write!(out, " {name}={n}");
        }
        let mut registers: Vec<(u64, u16)> = self.registers.iter().map(|(&r, &n)| (n, r)).collect();
        registers.sort_unstable_by(|a, b| b.cmp(a));
        out.push_str("; registers");
        for (n, r) in registers.into_iter().take(12) {
            let _ = write!(out, " {}:{}:{}:{}:{}={n}", r >> 14, (r >> 11) & 7, (r >> 7) & 15, (r >> 3) & 15, r & 7);
        }
        let _ = write!(
            out,
            "; untranslated-state={}; tlb flushes: registers={} tlbi={} asked={} of an address={} (slots dropped {}); tlb fills: empty={} over={}; code flushes: full={} page={} all={}; \
             making blocks {:.1} s; unfilled misses={}; \
             lookups: recent={} table={} regimes={}; \
             no chunk={} made twice={} refused dropped={} evicted={} full={}; links made={} later={}; after IC IALLU: verified={} changed={}; exits next={} link={} budget={} interpret={} read miss={} write miss={}",
            self.untranslated_state,
            self.flushed_registers,
            self.flushed_tlbi,
            self.flushed_asked,
            self.flushed_pages,
            self.tlb_slots_dropped,
            self.tlb_filled_empty,
            self.tlb_filled_over,
            self.code_full,
            self.code_page,
            self.code_all,
            self.making_ns as f64 / 1e9,
            self.unfilled,
            self.recent_hits,
            self.found,
            self.regimes,
            self.no_chunk,
            self.made_twice,
            self.refused_dropped,
            self.refused_evicted,
            self.refused_full,
            self.linked,
            self.link_later,
            self.verified,
            self.changed,
            self.exits[0],
            self.exits[1],
            self.exits[2],
            self.exits[3],
            self.exits[4],
            self.exits[5],
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_classed() {
        for (word, class) in [
            (0xd503_201f, Class::Hint),             // nop
            (0xd503_203f, Class::Hint),             // yield
            (0xd503_3f9f, Class::Barrier),          // dsb sy
            (0xd508_871f, Class::Maintenance),      // tlbi vmalle1
            (0xd538_d080, Class::Register(0xc684)), // mrs x0, tpidr_el1
            (0xd503_4fdf, Class::Pstate),           // msr daifset, #15
            (0xd400_0001, Class::Exception),        // svc #0
            (0xd69f_03e0, Class::Eret),
            (0xc85f_7c20, Class::Exclusive), // ldxr x0, [x1]
            (0xf820_0041, Class::Atomic),    // ldadd x0, x1, [x2]
            (0xf940_0020, Class::Load),      // ldr x0, [x1]
            (0xf900_0020, Class::Store),     // str x0, [x1]
            (0xa940_0440, Class::Load),      // ldp x0, x1, [x2]
            (0xa900_0440, Class::Store),     // stp x0, x1, [x2]
            (0x5800_0000, Class::Load),      // ldr x0, literal
            (0x3dc0_0020, Class::Simd),      // ldr q0, [x1]
            (0x4e20_8400, Class::Simd),      // add v0.16b, v0.16b, v0.16b
            (0x1400_0001, Class::Branch),    // b
            (0xd65f_03c0, Class::Branch),    // ret
            (0x9100_0420, Class::Data),      // add x0, x1, #1
        ] {
            assert_eq!(Class::of(word), class, "{word:#010x}");
        }
    }
}
