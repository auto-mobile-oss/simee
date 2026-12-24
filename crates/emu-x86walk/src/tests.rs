//! "SDM" is Intel's volume 3A, 325384-093; "APM" is AMD's volume 2, 24593 revision 3.38.
extern crate std;

use super::tlb::*;
use super::*;
use std::collections::BTreeMap;
use std::vec::Vec;

const P: u64 = PRESENT;
const W: u64 = WRITABLE;
const U: u64 = USER;
const A: u64 = ACCESSED;
const D: u64 = DIRTY;
const PS: u64 = PAGE_SIZE;
const G: u64 = GLOBAL;
const XD: u64 = NO_EXECUTE;
/// Present, writable, user, accessed: an entry that refuses nothing and needs no update.
const OPEN: u64 = P | W | U | A;

const PML5: u64 = 0x5000;
const PML4: u64 = 0x4000;
const PDPT: u64 = 0x3000;
const PD: u64 = 0x2000;
const PT: u64 = 0x1000;

/// PML4 index 0x1ff, PDPT index 0x102, PD index 0x083, PT index 0x145, offset 0x678.
const VA: u64 = 0xffff_0000_0000_0000 | 0x1ff << 39 | 0x102 << 30 | 0x083 << 21 | 0x145 << 12 | 0x678;

#[derive(Clone, Default)]
struct Ram {
    words: BTreeMap<u64, u64>,
    reads: Vec<u64>,
    swaps: Vec<(u64, u64, u64)>,
    /// What another vCPU stores just before the compare-and-swap at an address.
    race: Option<(u64, u64)>,
}

impl Memory for Ram {
    fn read(&mut self, address: u64) -> Option<u64> {
        assert_eq!(address % 8, 0);
        self.reads.push(address);
        self.words.get(&address).copied()
    }

    fn compare_exchange(&mut self, address: u64, old: u64, new: u64) -> bool {
        self.swaps.push((address, old, new));
        if let Some((at, word)) = self.race
            && at == address
        {
            self.words.insert(at, word);
            self.race = None;
        }
        let word = self.words.get_mut(&address).expect("a word that was read");
        let same = *word == old;
        if same {
            *word = new;
        }
        same
    }
}

/// Where `VA`'s entry is at each level, 1 to 5.
fn slot(level: usize) -> u64 {
    [PT + 8 * 0x145, PD + 8 * 0x083, PDPT + 8 * 0x102, PML4 + 8 * 0x1ff, PML5 + 8 * 0x1ff][level - 1]
}

/// Tables that map `VA` to 0x7_7777_7000 with a 4 KiB page, refusing nothing.
fn small() -> Ram {
    let mut ram = Ram::default();
    ram.words.insert(slot(5), PML4 | OPEN);
    ram.words.insert(slot(4), PDPT | OPEN);
    ram.words.insert(slot(3), PD | OPEN);
    ram.words.insert(slot(2), PT | OPEN);
    ram.words.insert(slot(1), 0x7_7777_7000 | OPEN);
    ram
}

/// [`small`] with `bits` set and cleared in the entry of one level.
fn with(level: usize, set: u64, clear: u64) -> Ram {
    let mut ram = small();
    let word = ram.words.get_mut(&slot(level)).expect("a table");
    *word = *word & !clear | set;
    ram
}

const CPU: Cpu = Cpu { physical_bits: 40, huge_pages: true };

/// Linux's setting: WP, NXE, SMEP, SMAP and PGE on.
fn strict() -> Paging {
    Paging::new(CPU, CR0_WP | CR0_PG, PML4, CR4_PAE | CR4_PGE | CR4_SMEP | CR4_SMAP, EFER_NXE, 0)
}

/// Every protection off.
fn lax() -> Paging {
    Paging::new(CPU, CR0_PG, PML4, CR4_PAE, 0, 0)
}

fn access(kind: Operation, by: By) -> Access {
    Access { kind, by }
}

const READ: Access = Access { kind: Operation::Read, by: By::User };
const WRITE: Access = Access { kind: Operation::Write, by: By::User };
const FETCH: Access = Access { kind: Operation::Fetch, by: By::User };

fn page(outcome: Outcome) -> Page {
    match outcome {
        Outcome::Mapped(page) => page,
        other => panic!("{other:x?}"),
    }
}

fn mapped(ram: &Ram, paging: &Paging, access: Access) -> bool {
    match walk(&mut ram.clone(), paging, VA, access) {
        Outcome::Mapped(_) => true,
        Outcome::Fault(code) => {
            assert_eq!(code & (FAULT_PRESENT | FAULT_RESERVED), FAULT_PRESENT, "a rights fault");
            false
        }
        other => panic!("{other:x?}"),
    }
}

// SDM 5.1.3: which register bits modify paging.
#[test]
fn the_registers_are_decoded() {
    let off = Paging::new(CPU, !CR0_WP, 7, !(CR4_LA57 | CR4_SMEP | CR4_SMAP | CR4_PGE), !EFER_NXE, !RFLAGS_AC);
    let none = Paging {
        cpu: CPU,
        cr3: 7,
        la57: false,
        write_protect: false,
        no_execute: false,
        smep: false,
        smap: false,
        global_pages: false,
        alignment_check: false,
    };
    assert_eq!(off, none);
    let on = Paging::new(CPU, 1 << 16, 7, 1 << 12 | 1 << 20 | 1 << 21 | 1 << 7, 1 << 11, 1 << 18);
    let all = Paging {
        la57: true,
        write_protect: true,
        no_execute: true,
        smep: true,
        smap: true,
        global_pages: true,
        alignment_check: true,
        ..none
    };
    assert_eq!(on, all);
}

// SDM 4.5: 48-bit canonical is bits 63:47 equal, 57-bit is bits 63:56 equal. SDM 4.5.1: #GP, no walk.
#[test]
fn only_canonical_addresses_are_walked() {
    for (va, four, five) in [
        (0, true, true),
        (0x0000_7fff_ffff_ffff, true, true),
        (0x0000_8000_0000_0000, false, true),
        (0xffff_7fff_ffff_ffff, false, true),
        (0xffff_8000_0000_0000, true, true),
        (0x00ff_ffff_ffff_ffff, false, true),
        (0x0100_0000_0000_0000, false, false),
        (0xfeff_ffff_ffff_ffff, false, false),
        (0xff00_0000_0000_0000, false, true),
        (u64::MAX, true, true),
    ] {
        assert_eq!((is_canonical(va, false), is_canonical(va, true)), (four, five), "{va:#x}");
    }
    let mut ram = small();
    assert_eq!(walk(&mut ram, &strict(), 0x0000_8000_0000_0000, READ), Outcome::NotCanonical);
    assert!(ram.reads.is_empty());
}

// SDM 5.5.4: each level's index, the three page sizes and their addresses.
#[test]
fn the_three_page_sizes_translate() {
    let mut ram = small();
    let found = page(walk(&mut ram, &strict(), VA, READ));
    assert_eq!((found.size, found.frame, physical(found, VA)), (Size::Small, 0x7_7777_7000, 0x7_7777_7678));
    assert_eq!(ram.reads, [slot(4), slot(3), slot(2), slot(1)]);
    assert!(ram.swaps.is_empty(), "accessed bits already set");

    let mut ram = small();
    ram.words.insert(slot(2), 0x12_3460_0000 | OPEN | PS);
    let found = page(walk(&mut ram, &strict(), VA, READ));
    assert_eq!((found.size, physical(found, VA)), (Size::Large, 0x12_3460_0000 | (VA & 0x1f_ffff)));
    assert_eq!(ram.reads.len(), 3);

    let mut ram = small();
    ram.words.insert(slot(3), 0x12_4000_0000 | OPEN | PS);
    let found = page(walk(&mut ram, &strict(), VA, READ));
    assert_eq!((found.size, physical(found, VA)), (Size::Huge, 0x12_4000_0000 | (VA & 0x3fff_ffff)));
    assert_eq!(ram.reads.len(), 2);
}

// SDM 5.5.4: with CR4.LA57 the walk starts at a PML5, indexed by bits 56:48.
#[test]
fn five_levels_start_at_the_pml5() {
    let five = Paging { la57: true, cr3: PML5 | 0xfff, ..strict() };
    let mut ram = small();
    assert_eq!(physical(page(walk(&mut ram, &five, VA, READ)), VA), 0x7_7777_7678);
    assert_eq!(ram.reads, [slot(5), slot(4), slot(3), slot(2), slot(1)]);
    // An address only 5 levels reach: PML5 index 1.
    let va = 0x0001_0000_0000_0000 | (VA & 0xffff_ffff_ffff);
    let mut ram = small();
    ram.words.insert(PML5 + 8, PML4 | OPEN);
    assert_eq!(physical(page(walk(&mut ram, &five, va, READ)), va), 0x7_7777_7678);
}

// SDM 5.5.2, tables 5-12 and 5-13: CR3's low 12 bits (PWT and PCD, or the PCID) and its top bits
// (LAM) aren't part of the table's address.
#[test]
fn cr3_flags_are_not_address() {
    let paging = Paging { cr3: PML4 | 0xfff | 3 << 61, ..strict() };
    assert_eq!(root(&paging).table, PML4);
}

// SDM 5.7: P is 0 only for an entry that isn't present, whose reserved bits aren't checked.
// APM 5.4.2: A and D are never set in one.
#[test]
fn a_missing_entry_faults_without_the_present_bit() {
    for level in 1..=4 {
        let mut ram = with(level, 0, P);
        *ram.words.get_mut(&slot(level)).expect("entry") |= 1 << 45 | PS;
        assert_eq!(walk(&mut ram, &strict(), VA, WRITE), Outcome::Fault(FAULT_WRITE | FAULT_USER), "level {level}");
        assert!(ram.swaps.is_empty());
        assert_eq!(ram.reads.len(), 5 - level);
    }
}

// SDM 5.5.4's list of reserved bits; SDM 5.7: RSVD comes with P.
#[test]
fn reserved_bits_fault() {
    let reserved = |ram: &Ram, paging: &Paging| {
        let mut ram = ram.clone();
        let outcome = walk(&mut ram, paging, VA, READ);
        assert!(ram.swaps.is_empty());
        outcome == Outcome::Fault(FAULT_PRESENT | FAULT_RESERVED | FAULT_USER)
    };
    // Bits 51:M in every entry.
    for level in 1..=4 {
        for bit in 40..52 {
            assert!(reserved(&with(level, 1 << bit, 0), &strict()), "level {level} bit {bit}");
        }
        // Bits 62:52 and 11:9 are ignored, and 6 and 8 above the last level.
        assert!(!reserved(&with(level, 0x7ff << 52 | 7 << 9 | D | G, 0), &strict()));
        // XD, only while NXE is 0.
        assert!(reserved(&with(level, XD, 0), &Paging { no_execute: false, ..strict() }));
        assert!(!reserved(&with(level, XD, 0), &strict()));
    }
    // PS in a PML5E and a PML4E; in a PDPTE only without 1 GiB pages; in a PTE it is PAT.
    let five = Paging { la57: true, cr3: PML5, ..strict() };
    assert!(reserved(&with(5, PS, 0), &five));
    assert!(reserved(&with(4, PS, 0), &strict()));
    let no_huge = Paging { cpu: Cpu { huge_pages: false, ..CPU }, ..strict() };
    let huge = with(3, PS, 0x3fff_f000);
    assert!(reserved(&huge, &no_huge) && !reserved(&huge, &strict()));
    assert!(!reserved(&with(1, PS, 0), &strict()));
    // Address bits inside a large page, but for PAT at bit 12.
    for (level, end) in [(3, 30), (2, 21)] {
        let large = with(level, PS, 0x3fff_f000);
        for bit in 12..end {
            let mut ram = large.clone();
            *ram.words.get_mut(&slot(level)).expect("entry") |= 1 << bit;
            assert_eq!(reserved(&ram, &strict()), bit != 12, "level {level} bit {bit}");
        }
        // PAT isn't part of the frame.
        let mut ram = large.clone();
        *ram.words.get_mut(&slot(level)).expect("entry") |= 1 << 12;
        assert_eq!(page(walk(&mut ram, &strict(), VA, READ)).frame & 0xf_ffff, 0);
    }
}

// SDM 5.1.4: MAXPHYADDR is at most 52.
#[test]
fn physical_width_sets_the_reserved_bits() {
    for bits in 0..=u8::MAX {
        let want: u64 = (12..52).filter(|i| *i >= u32::from(bits)).map(|i| 1u64 << i).sum();
        assert_eq!(address_beyond(bits), want, "{bits}");
    }
}

// SDM 5.6.1 in full, against its text written out as a table of its own: every page, access and
// setting. One entry at a time takes the right away.
#[test]
fn rights_follow_the_manual() {
    for level in 1..=4 {
        for n in 0..8u32 {
            let bit = |i: u32| n >> i & 1 != 0;
            let (writable, user, xd) = (bit(0), bit(1), bit(2));
            let clear = if writable { 0 } else { W } | if user { 0 } else { U };
            let ram = with(level, if xd { XD } else { 0 }, clear);
            for m in 0..32u32 {
                let on = |i: u32| m >> i & 1 != 0;
                let (wp, nxe, smep, smap, ac) = (on(0), on(1), on(2), on(3), on(4));
                if xd && !nxe {
                    continue; // XD is reserved then.
                }
                let paging = Paging { write_protect: wp, no_execute: nxe, smep, smap, alignment_check: ac, ..lax() };
                // User-mode accesses.
                assert_eq!(mapped(&ram, &paging, READ), user);
                assert_eq!(mapped(&ram, &paging, WRITE), user && writable);
                assert_eq!(mapped(&ram, &paging, FETCH), user && !xd);
                // Supervisor-mode accesses, explicit and implicit.
                for by in [By::Supervisor, By::Implicit] {
                    let data = !user || !smap || (ac && by == By::Supervisor);
                    assert_eq!(mapped(&ram, &paging, access(Operation::Read, by)), data);
                    assert_eq!(mapped(&ram, &paging, access(Operation::Write, by)), data && (writable || !wp));
                }
                let runs = if user { !smep && !xd } else { !xd };
                assert_eq!(mapped(&ram, &paging, access(Operation::Fetch, By::Supervisor)), runs);
            }
        }
    }
}

// SDM 5.7: W/R and U/S describe the access; I/D needs SMEP or NXE.
#[test]
fn fault_codes_describe_the_access() {
    let supervisor = |kind| access(kind, By::Supervisor);
    let none = with(1, 0, P);
    let code = |ram: &Ram, paging: &Paging, access| match walk(&mut ram.clone(), paging, VA, access) {
        Outcome::Fault(code) => code,
        other => panic!("{other:x?}"),
    };
    for (access, want) in [
        (READ, 0b00100),
        (WRITE, 0b00110),
        (FETCH, 0b10100),
        (supervisor(Operation::Read), 0),
        (supervisor(Operation::Write), 0b00010),
        (supervisor(Operation::Fetch), 0b10000),
        (access(Operation::Write, By::Implicit), 0b00010),
    ] {
        assert_eq!(code(&none, &strict(), access), want, "{access:?}");
    }
    let nxe = Paging { smep: false, ..strict() };
    let smep = Paging { no_execute: false, ..strict() };
    assert_eq!((code(&none, &nxe, FETCH), code(&none, &smep, FETCH), code(&none, &lax(), FETCH)), (0b10100, 0b10100, 0b00100));
    // A refused access has P set.
    assert_eq!(code(&with(3, 0, U), &strict(), READ), 0b00101);
    assert_eq!(code(&with(4, 0, W), &strict(), WRITE), 0b00111);
    assert_eq!(code(&with(2, XD, 0), &strict(), FETCH), 0b10101);
    assert_eq!(code(&small(), &strict(), supervisor(Operation::Read)), 0b00001, "SMAP");
    assert_eq!(code(&small(), &strict(), supervisor(Operation::Fetch)), 0b10001, "SMEP");
}

// SDM 5.8: A in every entry used, D only in the one that maps the page and only for a write.
#[test]
fn accessed_and_dirty_bits_are_set() {
    for (level, set) in [(1, 0), (2, PS), (3, PS)] {
        for access in [READ, WRITE, FETCH] {
            let mut ram = with(level, set, if level > 1 { 0x3fff_f000 } else { 0 });
            for word in ram.words.values_mut() {
                *word &= !A;
            }
            let before = ram.words.clone();
            let found = page(walk(&mut ram, &strict(), VA, access));
            assert_eq!(found.dirty, access.kind == Operation::Write);
            for l in 1..=5 {
                let added = ram.words[&slot(l)] ^ before[&slot(l)];
                let want = if l > 4 || l < level {
                    0
                } else if l == level && access.kind == Operation::Write {
                    A | D
                } else {
                    A
                };
                assert_eq!(added, want, "level {l}");
            }
            // A second walk has nothing to set.
            ram.swaps.clear();
            page(walk(&mut ram, &strict(), VA, access));
            assert!(ram.swaps.is_empty());
        }
    }
    // A read of a dirty page says so.
    assert!(page(walk(&mut with(1, D, 0), &strict(), VA, READ)).dirty);
}

// SDM 5.8: D is for writes that happen. A refused write leaves the last entry alone.
#[test]
fn a_refused_write_sets_no_dirty_bit() {
    let mut ram = with(1, 0, W | A);
    assert_eq!(walk(&mut ram, &strict(), VA, WRITE), Outcome::Fault(0b00111));
    assert!(ram.swaps.is_empty());
}

// SDM 5.8's note: a CPU with CET never sets D in an entry whose R/W another CPU just cleared.
#[test]
fn a_change_by_another_vcpu_is_kept() {
    for level in 1..=4 {
        let mut ram = with(level, 0, A);
        ram.race = Some((slot(level), 0));
        assert_eq!(walk(&mut ram, &strict(), VA, WRITE), Outcome::Again, "level {level}");
        assert_eq!(ram.words[&slot(level)], 0);
        assert_eq!(walk(&mut ram, &strict(), VA, WRITE), Outcome::Fault(0b00110));
    }
    let mut ram = small();
    let read_only = ram.words[&slot(1)] & !W;
    ram.race = Some((slot(1), read_only));
    assert_eq!(walk(&mut ram, &strict(), VA, WRITE), Outcome::Again);
    assert_eq!(walk(&mut ram, &strict(), VA, WRITE), Outcome::Fault(0b00111));
    assert_eq!(ram.words[&slot(1)], read_only);
}

#[test]
fn a_table_outside_memory_is_named() {
    let mut ram = small();
    ram.words.insert(slot(3), 0x99_0000_0000 | OPEN);
    assert_eq!(walk(&mut ram, &strict(), VA, READ), Outcome::NoMemory(0x99_0000_0000 + 8 * 0x083));
}

/// A PML4 whose last entry names itself: the walk ends, and each level sees what the one above set.
#[test]
fn a_table_that_names_itself_ends() {
    let mut ram = Ram::default();
    ram.words.insert(PML4 + 8 * 0x1ff, PML4 | P | W | U);
    let found = page(walk(&mut ram, &strict(), u64::MAX, WRITE));
    assert_eq!((found.frame, ram.reads.len(), ram.swaps.len()), (PML4, 4, 2));
    assert_eq!(ram.words[&(PML4 + 8 * 0x1ff)], PML4 | OPEN | D);
}

// SDM 5.10.2.4: G counts in the entry that maps the page, while CR4.PGE is 1.
#[test]
fn global_needs_pge_and_the_last_entry() {
    let global = |ram: &Ram, paging: &Paging| page(walk(&mut ram.clone(), paging, VA, READ)).global;
    assert!(global(&with(1, G, 0), &strict()));
    assert!(!global(&with(1, G, 0), &Paging { global_pages: false, ..strict() }));
    for level in 2..=4 {
        assert!(!global(&with(level, G, 0), &strict()));
    }
}

fn cached(va: u64, size: Size, pcid: u16, global: bool) -> Entry {
    entry(va, pcid, Page { frame: 0x4000_0000, size, writable: true, user: true, no_execute: false, global, dirty: false })
}

/// One entry of each size, PCID 1 or 2, global or not, 4 GiB apart per size.
fn full() -> Vec<Option<Entry>> {
    let mut slots = Vec::new();
    for (i, size) in [Size::Small, Size::Large, Size::Huge].into_iter().enumerate() {
        for pcid in [1, 2] {
            for global in [false, true] {
                slots.push(Some(cached((i as u64) << 32 | 0x2345, size, pcid, global)));
            }
        }
    }
    slots
}

/// What `what` leaves of [`full`], checked against `keeps`.
fn check(what: Flush, keeps: impl Fn(Entry) -> bool) {
    let mut slots = full();
    flush(&mut slots, what);
    for (before, after) in full().into_iter().zip(slots) {
        let before = before.expect("full");
        assert_eq!(after, keeps(before).then_some(before), "{what:?}");
    }
}

// SDM 5.10.1 and 5.10.2.4: entries answer under their own PCID, global ones under every one.
#[test]
fn lookups_respect_pcids() {
    let mut slots = [None; 3];
    slots[1] = Some(cached(0x1000, Size::Small, 1, false));
    slots[2] = Some(cached(0x2000, Size::Small, 1, true));
    assert_eq!(lookup(&slots, 0x1fff, 1), slots[1]);
    assert_eq!(lookup(&slots, 0x1fff, 2), None);
    assert_eq!(lookup(&slots, 0x2000, 2), slots[2]);
    assert_eq!(lookup(&slots, 0x3000, 1), None);
    // SDM 5.10.2.1: a large page's number leaves out more of the address.
    slots[0] = Some(cached(0xffff_8000_4567_8901, Size::Large, 3, false));
    assert_eq!(lookup(&slots, 0xffff_8000_4560_0000, 3), slots[0]);
    assert_eq!(lookup(&slots, 0xffff_8000_457f_ffff, 3), slots[0]);
    assert_eq!(lookup(&slots, 0xffff_8000_4580_0000, 3), None);
}

// SDM 5.10.1: the PCID is CR3's bits 11:0, or 0 without CR4.PCIDE.
#[test]
fn the_current_pcid() {
    assert_eq!(current_pcid(0x1fff, CR4_PCIDE), 0xfff);
    assert_eq!(current_pcid(0x1fff, !CR4_PCIDE), 0);
}

// SDM 5.10.4.1, INVLPG: the page of any size, for the current PCID, and global entries of any.
#[test]
fn invlpg_drops_the_page_and_its_global_entries() {
    for (i, size) in [Size::Small, Size::Large, Size::Huge].into_iter().enumerate() {
        let start = (i as u64) << 32 | (0x2345 & !offset_mask(size));
        for va in [start, start + offset_mask(size)] {
            check(invlpg(va, 1), |e| !(e.page.size == size && (e.page.global || e.pcid == 1)));
        }
        check(invlpg(start + offset_mask(size) + 1, 1), |_| true);
    }
}

// SDM 5.10.4.1, INVPCID's four types; SDM volume 2A for what raises #GP.
#[test]
fn invpcid_types() {
    let on = CR4_PCIDE;
    let invpcid = |kind, low, va, cr4| invpcid(kind, low, va, cr4, false);
    check(invpcid(0, 2, 0x2000, on).expect("type 0"), |e| !(e.page.size == Size::Small && e.pcid == 2 && !e.page.global));
    check(invpcid(1, 2, 0, on).expect("type 1"), |e| e.pcid != 2 || e.page.global);
    check(invpcid(2, 2, 0, on).expect("type 2"), |_| false);
    check(invpcid(3, 2, 0, on).expect("type 3"), |e| e.page.global);
    assert_eq!(invpcid(4, 0, 0, on), None);
    for kind in 0..4 {
        assert_eq!(invpcid(kind, 0x1000, 0, on), None, "reserved descriptor bits");
        // Without PCIDE only PCID 0 can be named, by the types that name one.
        assert_eq!(invpcid(kind, 1, 0, 0).is_none(), kind < 2);
        assert!(invpcid(kind, 0, 0, 0).is_some());
        // Only type 0 reads the address.
        assert_eq!(invpcid(kind, 1, 1 << 47, on).is_none(), kind == 0);
    }
    // SDM 4.5.4: canonical for the widest address the CPU has, whatever mode is on.
    assert!(tlb::invpcid(0, 1, 1 << 47, on, true).is_some());
}

// SDM 5.10.4.1, MOV to CR3.
#[test]
fn mov_cr3_drops_the_new_pcid() {
    check(mov_cr3(0x5002, CR4_PCIDE), |e| e.pcid != 2 || e.page.global);
    check(mov_cr3(1 << 63 | 0x5002, CR4_PCIDE), |_| true);
    // Without PCIDs the low bits are cache flags and everything cached is PCID 0's.
    assert_eq!(mov_cr3(0x5018, 0), Flush::Pcid(0));
}

// SDM 5.10.4.1, MOV to CR4; APM 5.5.3, "Implicit Invalidations".
#[test]
fn mov_cr4_and_cr0() {
    for bit in 0..64 {
        let mask = 1u64 << bit;
        let set = mov_cr4(!mask, u64::MAX) == Flush::All;
        let cleared = mov_cr4(mask, 0) == Flush::All;
        let want = match mask {
            CR4_PGE | CR4_PAE | CR4_PSE => (true, true),
            CR4_PCIDE => (false, true),
            CR4_SMEP | CR4_PKE => (true, false),
            _ => (false, false),
        };
        assert_eq!((set, cleared), want, "CR4 bit {bit}");
        assert_eq!(mov_cr0(mask, 0) == Flush::All, mask == CR0_PG);
        assert_eq!(mov_cr0(0, mask) == Flush::All, mask == CR0_PG);
        // Any other write drops nothing.
        assert_eq!(mov_cr4(mask, mask), Flush::Nothing);
    }
}

// SDM 5.10.4.1: a page fault drops what INVLPG would. APM 5.5.3: so a cached refusal is walked again.
#[test]
fn a_cached_page_that_refuses_is_not_the_last_word() {
    let clean = page(walk(&mut small(), &strict(), VA, READ));
    assert!(usable(&strict(), clean, READ) && usable(&strict(), clean, FETCH));
    assert!(!usable(&strict(), clean, WRITE), "the walk sets D");
    let dirty = page(walk(&mut small(), &strict(), VA, WRITE));
    assert!(usable(&strict(), dirty, WRITE));
    assert!(!usable(&strict(), dirty, access(Operation::Read, By::Supervisor)), "SMAP is checked on every access");
}
