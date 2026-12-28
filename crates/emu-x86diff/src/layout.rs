//! The machine every case runs on, as bytes in guest physical memory: page tables, GDT, IDT, TSS, the
//! monitor, and a slot for each case of a VM entry. A real CPU and the software engines run on the same
//! image, so that whatever a case reads of it is the same for both.
//!
//! A case sees the same linear addresses in every slot, because each slot has its own page tables:
//!
//! | Linear | What |
//! |---|---|
//! | `0x1000` to `0x2fff` | code: read-only, filled with `int3`, which ends a case |
//! | `0x4000` to `0x5fff` | data |
//! | `0x6000` | data, read-only |
//! | `0x8000` | data, supervisor only |
//! | `0xf000` | data, before the end of what 16 bits address |
//! | `0x7fff_ffff_f000` | data, before the end of the canonical addresses |
//! | `0xffff_9000_0000_0000` up | all physical memory, supervisor only: the monitor's view |
//! | `0xffff_8080_0000_0000` | the slot's control page, supervisor only ([`FRAME`]) |
//!
//! The two ends of the lower half go through the same three tables, so that each page is also where another address
//! has the same last part ([`home`]). Nothing else is mapped, and only code can be executed.

use std::sync::OnceLock;

use emu_x86cpu::{Segment, Table};
use emu_x86walk::{ACCESSED, DIRTY, NO_EXECUTE, PAGE_SIZE, PRESENT, USER, WRITABLE};

use crate::monitor;
use crate::rng::Rng;

/// Guest physical memory, one engine's own.
pub trait Ram {
    /// Both panic outside the memory: only the image's own addresses are given.
    fn read(&self, at: u64, into: &mut [u8]);
    fn write(&mut self, at: u64, from: &[u8]);

    fn word(&self, at: u64) -> u64 {
        let mut b = [0; 8];
        self.read(at, &mut b);
        u64::from_le_bytes(b)
    }

    fn set_word(&mut self, at: u64, value: u64) {
        self.write(at, &value.to_le_bytes());
    }
}

impl Ram for Vec<u8> {
    fn read(&self, at: u64, into: &mut [u8]) {
        into.copy_from_slice(&self[at as usize..][..into.len()]);
    }

    fn write(&mut self, at: u64, from: &[u8]) {
        self[at as usize..][..from.len()].copy_from_slice(from);
    }
}

pub const PAGE: u64 = 0x1000;
/// Where physical address 0 is for the monitor. Not at the first canonical address of the upper half, which
/// cases like to reach.
pub const HIGH: u64 = 0xffff_9000_0000_0000;
pub const MONITOR: u64 = HIGH + 0x1000;
pub const STUBS: u64 = HIGH + 0x2000;
const IDT: u64 = HIGH + 0x3000;
const GDT: u64 = HIGH + 0x4000;
/// Where each slot's own tables map its control page again. `iret` to a 16-bit stack segment loads only the low
/// half of ESP and leaves the rest of RSP as the monitor had it, which a case can read: popping the frame from
/// here, bits 16 to 31 are 0 in every slot.
pub const FRAME: u64 = 0xffff_8080_0000_0000 + control::FRAME;
const HIGH_PDPT: u64 = 0x5000;
const HIGH_PD: u64 = 0x6000;
/// The first slot. A slot is this long too.
pub const SLOT: u64 = 0x1_0000;

/// The bytes of physical memory `slots` slots take.
pub const fn ram_len(slots: u64) -> u64 {
    SLOT + slots * SLOT
}

pub const fn slot(n: u64) -> u64 {
    SLOT + n * SLOT
}

/// Offsets in a slot's first page: what the monitor loads, then the record of how the case ended.
pub mod control {
    pub const CR3: u64 = 0;
    pub const FS_BASE: u64 = 8;
    pub const GS_BASE: u64 = 0x10;
    /// ds, es, fs and gs, 2 bytes each.
    pub const SELECTORS: u64 = 0x18;
    /// What `iretq` pops: RIP, CS, RFLAGS, RSP and SS.
    pub const FRAME: u64 = 0x20;
    pub const GPR: u64 = 0x80;
    pub const FPU: u64 = 0x200;

    pub const END_FPU: u64 = 0x400;
    /// RSP after the monitor pushed the registers: it says whether the CPU pushed an error code.
    pub const END_RSP: u64 = 0x600;
    pub const END_CR2: u64 = 0x608;
    pub const END_FS_BASE: u64 = 0x610;
    pub const END_GS_BASE: u64 = 0x618;
    pub const END_SELECTORS: u64 = 0x620;
    /// As the case left them, before the monitor made them usable for itself.
    pub const END_CR0: u64 = 0x628;
    pub const END_CR4: u64 = 0x630;
    /// IST1: the frame is pushed down from here.
    pub const TOP: u64 = 0x800;
}

const PML4: u64 = 0x1000;
const PDPT: u64 = 0x2000;
const PD: u64 = 0x3000;
const PT: u64 = 0x4000;
/// The three tables that map [`FRAME`].
const FRAME_TABLES: [u64; 3] = [0xd000, 0xe000, 0xf000];

/// A page a case can reach.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Page {
    pub linear: u64,
    /// In the slot.
    pub frame: u64,
    pub rights: Rights,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rights {
    Code,
    Data,
    ReadOnly,
    Supervisor,
}

const fn page(linear: u64, frame: u64, rights: Rights) -> Page {
    Page { linear, frame, rights }
}

pub const PAGES: [Page; 8] = [
    page(0x1000, 0x5000, Rights::Code),
    page(0x2000, 0x6000, Rights::Code),
    page(0x4000, 0x7000, Rights::Data),
    page(0x5000, 0x8000, Rights::Data),
    page(0x6000, 0x9000, Rights::ReadOnly),
    page(0x8000, 0xa000, Rights::Supervisor),
    page(0xf000, 0xb000, Rights::Data),
    page(TOP_PAGE, 0xc000, Rights::Data),
];

/// The last page of the lower canonical half.
pub const TOP_PAGE: u64 = 0x7fff_ffff_f000;
/// Where [`PAGES`] has the byte at `linear`, which the first and the last entry of each table lead to alike; `linear`
/// itself where nothing is mapped.
pub fn home(linear: u64) -> u64 {
    let ends = |shift: u32, last: u64| matches!(linear >> shift & 511, n if n == 0 || n == last);
    let mapped = linear >> 47 == 0 && ends(39, 255) && ends(30, 511) && ends(21, 511);
    let page = PAGES.iter().find(|p| mapped && p.number() == linear / PAGE % 512);
    page.map_or(linear, |p| p.linear + linear % PAGE)
}

/// The byte that fills the code pages: `int3`.
pub const FILL: u8 = 0xcc;

impl Page {
    /// The page holding `linear`.
    pub fn at(linear: u64) -> Option<(usize, Page)> {
        let page = home(linear) & !(PAGE - 1);
        PAGES.iter().copied().enumerate().find(|(_, p)| p.linear == page)
    }

    pub fn writable(&self) -> bool {
        matches!(self.rights, Rights::Data | Rights::Supervisor)
    }

    fn number(&self) -> u64 {
        self.linear / PAGE % 512
    }

    /// The page table entry, with neither accessed nor dirty.
    fn entry(&self, slot: u64) -> u64 {
        let rights = match self.rights {
            Rights::Code => USER,
            Rights::Data => USER | WRITABLE | NO_EXECUTE,
            Rights::ReadOnly => USER | NO_EXECUTE,
            Rights::Supervisor => WRITABLE | NO_EXECUTE,
        };
        (slot + self.frame) | rights | PRESENT
    }

    /// Whether something wrote the page since [`Page::clean`]: the dirty bit.
    pub fn dirty<R: Ram>(&self, ram: &R, slot: u64) -> bool {
        ram.word(slot + PT + 8 * self.number()) & DIRTY != 0
    }

    pub fn clean<R: Ram>(&self, ram: &mut R, slot: u64) {
        ram.set_word(slot + PT + 8 * self.number(), self.entry(slot));
    }

    /// What the page holds before a case changes it.
    pub fn initial(&self, n: usize) -> &'static [u8; PAGE as usize] {
        static CONTENTS: OnceLock<Vec<[u8; PAGE as usize]>> = OnceLock::new();
        &CONTENTS.get_or_init(|| PAGES.iter().enumerate().map(contents).collect())[n]
    }
}

/// Data is a mix of random numbers and those at the edges, the same in every run.
fn contents((n, page): (usize, &Page)) -> [u8; PAGE as usize] {
    if page.rights == Rights::Code {
        return [FILL; PAGE as usize];
    }
    let mut rng = Rng::new(n as u64);
    let mut bytes = [0; PAGE as usize];
    for word in bytes.as_chunks_mut::<8>().0 {
        word.copy_from_slice(&crate::values::number(&mut rng).to_le_bytes());
    }
    bytes
}

/// Selectors in the GDT. The user ones have RPL 3.
pub mod selector {
    pub const KERNEL_64: u16 = 0x08;
    pub const KERNEL_DATA: u16 = 0x10;
    pub const KERNEL_32: u16 = 0x18;
    pub const USER_32: u16 = 0x23;
    pub const USER_DATA: u16 = 0x2b;
    pub const USER_64: u16 = 0x33;
    pub const TSS: u16 = 0x38;
    pub const KERNEL_16: u16 = 0x48;
    pub const USER_16: u16 = 0x53;
    /// 16-bit stack segments: they push through SP.
    pub const KERNEL_STACK_16: u16 = 0x58;
    pub const USER_STACK_16: u16 = 0x63;
    /// Base 4000H, limit 1FFFH: exactly the two data pages.
    pub const USER_SMALL: u16 = 0x6b;
    /// Grows down: offsets 5000H and up are in it.
    pub const USER_DOWN: u16 = 0x73;
    pub const USER_READ_ONLY: u16 = 0x7b;
    pub const USER_ABSENT: u16 = 0x83;
    pub const USER_EXECUTE_ONLY: u16 = 0x8b;
    pub const CONFORMING_64: u16 = 0x90;
    /// A 64-bit call gate for CPL 3, to KERNEL_64 at [`super::GATE_TARGET`].
    pub const CALL_GATE: u16 = 0x98;
    pub const LDT: u16 = 0xa8;
    /// The same TSS, not busy: `ltr` takes it once, and then the image is written again.
    pub const TSS_FREE: u16 = 0xb8;
    /// Entries of the LDT, for a case that loaded it.
    pub const LOCAL_DATA: u16 = 0x07;
    pub const LOCAL_64: u16 = 0x0c;
}

/// Where the call gate leads: the fill.
pub const GATE_TARGET: u64 = 0x1180;
/// The stack for a change to CPL 0 by a call gate, in the supervisor page. The IDT's gates have their own.
pub const RSP0: u64 = 0x8800;
const LDT: u64 = GDT + 0x800;

/// Past the last descriptor.
const GDT_LEN: usize = 0xc8;

const fn descriptor(base: u32, limit: u32, attrs: u16) -> u64 {
    let (base, limit, attrs) = (base as u64, limit as u64, attrs as u64);
    limit & 0xffff | (base & 0xff_ffff) << 16 | (attrs & 0xff) << 40 | (limit >> 16 & 0xf) << 48 | (attrs >> 12) << 52 | (base >> 24) << 56
}

/// The GDT. Every descriptor has its accessed bit set, so that loading one changes nothing.
const fn gdt() -> [u64; GDT_LEN / 8] {
    const FLAT: u32 = 0xf_ffff;
    let mut t = [0; GDT_LEN / 8];
    t[(selector::KERNEL_64 / 8) as usize] = descriptor(0, FLAT, 0xa09b);
    t[(selector::KERNEL_DATA / 8) as usize] = descriptor(0, FLAT, 0xc093);
    t[(selector::KERNEL_32 / 8) as usize] = descriptor(0, FLAT, 0xc09b);
    t[(selector::USER_32 / 8) as usize] = descriptor(0, FLAT, 0xc0fb);
    t[(selector::USER_DATA / 8) as usize] = descriptor(0, FLAT, 0xc0f3);
    t[(selector::USER_64 / 8) as usize] = descriptor(0, FLAT, 0xa0fb);
    // A 64-bit TSS, busy, as it is once loaded. The next entry is its base's upper half.
    t[(selector::TSS / 8) as usize] = descriptor(monitor::TSS as u32, TSS_LIMIT, 0x008b);
    t[(selector::TSS / 8) as usize + 1] = monitor::TSS >> 32;
    t[(selector::KERNEL_16 / 8) as usize] = descriptor(0, 0xffff, 0x009b);
    t[(selector::USER_16 / 8) as usize] = descriptor(0, 0xffff, 0x00fb);
    t[(selector::KERNEL_STACK_16 / 8) as usize] = descriptor(0, 0xffff, 0x0093);
    t[(selector::USER_STACK_16 / 8) as usize] = descriptor(0, 0xffff, 0x00f3);
    t[(selector::USER_SMALL / 8) as usize] = descriptor(0x4000, 0x1fff, 0x40f3);
    t[(selector::USER_DOWN / 8) as usize] = descriptor(0, 0x4fff, 0x40f7);
    t[(selector::USER_READ_ONLY / 8) as usize] = descriptor(0, FLAT, 0xc0f1);
    t[(selector::USER_ABSENT / 8) as usize] = descriptor(0, FLAT, 0xc073);
    t[(selector::USER_EXECUTE_ONLY / 8) as usize] = descriptor(0, FLAT, 0xc0f9);
    t[(selector::CONFORMING_64 / 8) as usize] = descriptor(0, FLAT, 0xa09f);
    t[(selector::CALL_GATE / 8) as usize] = GATE_TARGET | (selector::KERNEL_64 as u64) << 16 | 0xec << 40;
    t[(selector::LDT / 8) as usize] = descriptor(LDT as u32, 15, 0x0082);
    t[(selector::LDT / 8) as usize + 1] = LDT >> 32;
    t[(selector::TSS_FREE / 8) as usize] = descriptor(monitor::TSS as u32, TSS_LIMIT, 0x0089);
    t[(selector::TSS_FREE / 8) as usize + 1] = monitor::TSS >> 32;
    t
}

/// A 64-bit TSS without an I/O permission map.
const TSS_LIMIT: u32 = 0x67;

pub const fn gdtr() -> Table {
    Table { base: GDT, limit: GDT_LEN as u16 - 1 }
}

pub const fn idtr() -> Table {
    Table { base: IDT, limit: 256 * 16 - 1 }
}

/// The task register, with the TSS loaded.
pub const fn tr() -> Segment {
    Segment { selector: selector::TSS, attrs: 0x8b, limit: TSS_LIMIT, base: monitor::TSS }
}

/// A segment register loaded with `selector` from the GDT; all zero for a null selector.
pub fn segment(selector: u16) -> Segment {
    described(selector, gdt().get(usize::from(selector >> 3)).copied().unwrap_or(0))
}

/// A segment register loaded with `selector`, whose descriptor is `d`.
pub fn described(selector: u16, d: u64) -> Segment {
    let attrs = (d >> 40 & 0xff | d >> 52 << 12) as u16 & 0xf0ff;
    let limit = (d & 0xffff | d >> 32 & 0xf_0000) as u32;
    let limit = if attrs & 1 << 15 != 0 { limit << 12 | 0xfff } else { limit };
    Segment { selector, attrs, limit, base: d >> 16 & 0xff_ffff | d >> 56 << 24 }
}

/// The vectors user code may raise with `int n`: the breakpoint, the overflow trap and 80H.
pub const USER_GATES: [u64; 3] = [3, 4, 0x80];

/// Writes everything but what a case brings.
pub fn build<R: Ram>(ram: &mut R, slots: u64) {
    for (linear, code) in monitor::code() {
        ram.write(linear - HIGH, &code);
    }
    for vector in 0..256 {
        let to = STUBS + vector * monitor::STUB_LEN;
        let dpl = if USER_GATES.contains(&vector) { 3 } else { 0 };
        // An interrupt gate (type 14) through IST1 (SDM figure 7-8).
        let low = to & 0xffff | u64::from(selector::KERNEL_64) << 16 | 1 << 32 | (0x8e | dpl << 5) << 40 | (to >> 16 & 0xffff) << 48;
        ram.set_word(IDT - HIGH + 16 * vector, low);
        ram.set_word(IDT - HIGH + 16 * vector + 8, to >> 32);
    }
    for (n, d) in gdt().iter().enumerate() {
        ram.set_word(GDT - HIGH + 8 * n as u64, *d);
    }
    ram.set_word(LDT - HIGH, descriptor(0, 0xf_ffff, 0xc0f3));
    ram.set_word(LDT - HIGH + 8, descriptor(0, 0xf_ffff, 0xa09b));
    ram.set_word(monitor::TSS - HIGH + 4, RSP0);
    // No I/O permission map: its offset is past the limit.
    ram.write(monitor::TSS - HIGH + 0x66, &(TSS_LIMIT as u16 + 1).to_le_bytes());

    let table = PRESENT | WRITABLE | USER | ACCESSED;
    // The tables the monitor's view goes through are never written by a walk: accessed and dirty already.
    ram.set_word(HIGH_PDPT, HIGH_PD | PRESENT | WRITABLE | ACCESSED);
    for n in 0..512 {
        ram.set_word(HIGH_PD + 8 * n, n << 21 | PRESENT | WRITABLE | PAGE_SIZE | ACCESSED | DIRTY);
    }
    for slot in (0..slots).map(slot) {
        ram.set_word(slot + control::CR3, slot + PML4);
        ram.set_word(slot + PML4, (slot + PDPT) | table);
        ram.set_word(slot + PDPT, (slot + PD) | table);
        ram.set_word(slot + PD, (slot + PT) | table);
        // The top of the lower half goes through the same three tables, by their last entries.
        ram.set_word(slot + PML4 + 8 * 255, (slot + PDPT) | table);
        ram.set_word(slot + PDPT + 8 * 511, (slot + PD) | table);
        ram.set_word(slot + PD + 8 * 511, (slot + PT) | table);
        ram.set_word(slot + PML4 + 8 * (HIGH >> 39 & 511), HIGH_PDPT | PRESENT | WRITABLE | ACCESSED);
        let [pdpt, pd, pt] = FRAME_TABLES.map(|t| slot + t);
        for (entry, to) in [(slot + PML4 + 8 * (FRAME >> 39 & 511), pdpt), (pdpt, pd), (pd, pt)] {
            ram.set_word(entry, to | PRESENT | WRITABLE | ACCESSED);
        }
        ram.set_word(pt, slot | PRESENT | ACCESSED);
        for (n, page) in PAGES.iter().enumerate() {
            page.clean(ram, slot);
            ram.write(slot + page.frame, page.initial(n));
        }
    }
}

/// The page tables' root for a slot.
pub const fn cr3(slot: u64) -> u64 {
    slot + PML4
}

#[cfg(test)]
mod tests {
    use emu_x86cpu::{CpuModel, CpuState, cr0, cr4, efer};
    use emu_x86walk::{Access, By, Memory, Operation, Outcome, physical, walk};

    use super::*;

    struct Walked(Vec<u8>);

    impl Memory for Walked {
        fn read(&mut self, at: u64) -> Option<u64> {
            (at + 8 <= self.0.len() as u64).then(|| self.0.word(at))
        }

        fn compare_exchange(&mut self, at: u64, old: u64, new: u64) -> bool {
            assert_eq!(self.0.word(at), old);
            self.0.set_word(at, new);
            true
        }
    }

    #[test]
    fn each_slot_maps_the_pages_with_their_rights_and_nothing_else() {
        let mut memory = Walked(vec![0; ram_len(2) as usize]);
        build(&mut memory.0, 2);
        let mut state = CpuState::reset(true);
        state.cr0 = cr0::PE | cr0::PG | cr0::WP;
        state.cr4 = cr4::PAE;
        state.msr.efer = efer::LME | efer::LMA | efer::NXE;
        let model = CpuModel::android(40, None);
        for slot in [slot(0), slot(1)] {
            state.cr3 = cr3(slot);
            let mut mapped = |va, kind, by| match walk(&mut memory, &state.paging(&model), va, Access { kind, by }) {
                Outcome::Mapped(page) => Some(physical(page, va)),
                _ => None,
            };
            // By the first entry of one table and the last of another, and by one in between.
            let again = [0x1f_f000, 0x3fff_f000, 0x3fe0_4000, 0x7f_c000_5000, 0x7f80_0000_6000, 0x20_4000, 0x7fff_ffe0_7000];
            for va in (0..0x20).map(|n| n * PAGE).chain([TOP_PAGE, TOP_PAGE - PAGE, 0xffff_f000, 1 << 32]).chain(again) {
                let page = Page::at(va).map(|(_, p)| p);
                let at = page.map(|p| slot + p.frame);
                let is = |rights: &[Rights]| at.filter(|_| page.is_some_and(|p| rights.contains(&p.rights)));
                use Rights::*;
                assert_eq!(mapped(va, Operation::Read, By::User), is(&[Code, Data, ReadOnly]), "{va:#x}");
                assert_eq!(mapped(va, Operation::Write, By::User), is(&[Data]), "{va:#x}");
                assert_eq!(mapped(va, Operation::Fetch, By::User), is(&[Code]), "{va:#x}");
                assert_eq!(mapped(va, Operation::Read, By::Supervisor), at, "{va:#x}");
                assert_eq!(mapped(va, Operation::Write, By::Supervisor), is(&[Data, Supervisor]), "{va:#x}");
            }
            assert_eq!(mapped(MONITOR, Operation::Fetch, By::Supervisor), Some(MONITOR - HIGH));
            assert_eq!(mapped(MONITOR, Operation::Read, By::User), None);
            assert_eq!(mapped(FRAME, Operation::Read, By::Supervisor), Some(slot + control::FRAME));
            assert_eq!(mapped(FRAME, Operation::Read, By::User), None);
        }
        let page = PAGES[2];
        assert!(page.dirty(&memory.0, slot(1)));
        page.clean(&mut memory.0, slot(1));
        assert!(!page.dirty(&memory.0, slot(1)));
    }

    #[test]
    fn a_descriptor_reads_back_as_the_segment_it_describes() {
        assert_eq!(segment(selector::USER_64), Segment { selector: 0x33, attrs: 0xa0fb, limit: u32::MAX, base: 0 });
        assert_eq!(segment(selector::USER_SMALL), Segment { selector: 0x6b, attrs: 0x40f3, limit: 0x1fff, base: 0x4000 });
        assert_eq!(segment(0), Segment::default());
        // The bytes a manual's example gives: a flat 32-bit code segment.
        assert_eq!(gdt()[(selector::KERNEL_32 / 8) as usize], 0x00cf_9b00_0000_ffff);
    }
}
