//! Section numbers are the Arm ARM's (DDI 0487).
extern crate std;

use super::stale::*;
use super::tlb::*;
use super::*;
use std::collections::BTreeMap;
use std::vec::Vec;

#[derive(Default)]
struct Ram {
    words: BTreeMap<u64, u64>,
    reads: Vec<u64>,
}

impl Memory for Ram {
    fn read(&mut self, address: u64) -> Option<u64> {
        assert_eq!(address % 8, 0);
        self.reads.push(address);
        self.words.get(&address).copied()
    }
}

const TABLE: u64 = VALID | TABLE_OR_PAGE;
/// A page at level 3 that EL0 may read and write.
const LEAF: u64 = VALID | TABLE_OR_PAGE | AF | AP_EL0;
const BLOCK: u64 = VALID | AF | AP_EL0;
const L0: u64 = 0x10000;
const L1: u64 = 0x20000;
const L2: u64 = 0x30000;
const L3: u64 = 0x40000;
const FRAME: u64 = 0x7_7777_0000;

/// T0SZ = T1SZ = 16, 4 KiB granules, a 48-bit output.
const TCR: u64 = 16 | 16 << 16 | 2 << 30 | 5 << 32;
/// The same with 16 KiB granules.
const TCR16: u64 = 16 | 16 << 16 | 2 << 14 | 1 << 30 | 5 << 32;

fn regs(tcr: u64) -> Translation {
    Translation::new(48, tcr, L0, L0, 0, false)
}

const READ: Access = Access { reach: Reach::Read, unprivileged: true };

/// Index 1 at level 0, 2 at level 1, 3 at level 2 and 4 at level 3 with 4 KiB pages, offset 0x567.
const VA: u64 = 1 << 39 | 2 << 30 | 3 << 21 | 4 << 12 | 0x567;

fn small() -> Ram {
    let mut ram = Ram::default();
    ram.words.insert(L0 + 8, L1 | TABLE);
    ram.words.insert(L1 + 16, L2 | TABLE);
    ram.words.insert(L2 + 24, L3 | TABLE);
    ram.words.insert(L3 + 32, FRAME | LEAF);
    ram
}

fn slot(level: u8) -> u64 {
    [L0 + 8, L1 + 16, L2 + 24, L3 + 32][level as usize]
}

fn mapped(ram: &mut Ram, translation: &Translation, va: u64, access: Access) -> Page {
    match walk(ram, translation, va, access) {
        Walked::Mapped(page) => page,
        other => panic!("{other:?}"),
    }
}

fn abort(ram: &mut Ram, translation: &Translation, va: u64, access: Access) -> (Cause, u8) {
    match walk(ram, translation, va, access) {
        Walked::Fault(a) => (a.cause, a.level),
        other => panic!("{other:?}"),
    }
}

#[test]
fn four_levels_of_4k_pages_read_one_descriptor_each() {
    let mut ram = small();
    let page = mapped(&mut ram, &regs(TCR), VA, READ);
    assert_eq!((page.frame, page.shift, page.level), (FRAME, 12, 3));
    assert_eq!(physical(page, VA), FRAME | 0x567);
    assert_eq!(ram.reads, [slot(0), slot(1), slot(2), slot(3)]);
}

#[test]
fn four_levels_of_16k_pages() {
    // D8.2: 16 KiB granules resolve bit 47, 46:36, 35:25 and 24:14.
    let va = 1 << 46 | 1 << 36 | 2 << 25 | 3 << 14 | 0x1234;
    let mut ram = Ram::default();
    ram.words.insert(L0, L1 | TABLE);
    ram.words.insert(L1 + 8 * (1 << 10 | 1), L2 | TABLE);
    ram.words.insert(L2 + 16, L3 | TABLE);
    ram.words.insert(L3 + 24, 0x7_7777_4000 | LEAF);
    let page = mapped(&mut ram, &regs(TCR16), va, READ);
    assert_eq!((page.frame, page.shift), (0x7_7777_4000, 14));
    assert_eq!(physical(page, va), 0x7_7777_5234);
    assert_eq!(ram.reads.len(), 4);
}

#[test]
fn the_region_size_picks_the_first_level() {
    let level = |tcr: u64| start(&regs(tcr), 0).map(|c| (c.level, c.width));
    for (size, four, sixteen) in
        [(16, (0, 9), (0, 1)), (17, (0, 8), (1, 11)), (25, (1, 9), (1, 3)), (28, (1, 6), (2, 11)), (39, (2, 4), (3, 11))]
    {
        assert_eq!(level(TCR & !0x3f | size), Ok(four), "4 KiB, T0SZ {size}");
        assert_eq!(level(TCR16 & !0x3f | size), Ok(sixteen), "16 KiB, T0SZ {size}");
    }
    // Out of range sizes read as the nearest allowed one.
    assert_eq!(level(TCR & !0x3f), level(TCR));
    assert_eq!(level(TCR & !0x3f | 63), level(TCR & !0x3f | 39));
}

#[test]
fn the_first_table_is_aligned_to_its_size() {
    // T0SZ 25: a 512 entry table at level 1. The bits below 4 KiB, and the ASID, are ignored.
    let t = Translation::new(48, TCR & !0x3f | 25, 0x00aa_0000_0001_2ff1, 0, 0, false);
    assert_eq!(start(&t, 0).map(|c| c.table), Ok(0x1_2000));
}

#[test]
fn blocks() {
    let mut ram = small();
    ram.words.insert(slot(2), 0x4020_0000 | BLOCK);
    let page = mapped(&mut ram, &regs(TCR), VA, READ);
    assert_eq!((page.frame, page.shift, page.level), (0x4020_0000, 21, 2));
    ram.words.insert(slot(1), 0x4000_0000 | BLOCK);
    assert_eq!(mapped(&mut ram, &regs(TCR), VA, READ).shift, 30);
    // No block at level 0, and 0b01 is not a page at level 3.
    ram.words.insert(slot(0), BLOCK);
    assert_eq!(abort(&mut ram, &regs(TCR), VA, READ), (Cause::Translation, 0));
    let mut ram = small();
    ram.words.insert(slot(3), FRAME | BLOCK);
    assert_eq!(abort(&mut ram, &regs(TCR), VA, READ), (Cause::Translation, 3));
    // 16 KiB granules have blocks at level 2 only.
    assert!(has_blocks(Granule::Medium, 2));
    assert!(!has_blocks(Granule::Medium, 1));
}

#[test]
fn faults_name_their_level() {
    for level in 0..4 {
        let mut ram = small();
        ram.words.insert(slot(level), 0);
        assert_eq!(abort(&mut ram, &regs(TCR), VA, READ), (Cause::Translation, level));
        ram.words.remove(&slot(level));
        assert_eq!(walk(&mut ram, &regs(TCR), VA, READ), Walked::NoMemory { address: slot(level), level });
    }
    let mut ram = small();
    ram.words.insert(slot(3), FRAME | (LEAF & !AF));
    assert_eq!(abort(&mut ram, &regs(TCR), VA, READ), (Cause::AccessFlag, 3));
}

#[test]
fn an_output_address_past_the_output_size() {
    // IPS 0b000: 32 bits.
    let t = regs(TCR & !(7 << 32));
    let mut ram = small();
    assert_eq!(abort(&mut ram, &t, VA, READ), (Cause::AddressSize, 3));
    // It comes before the access flag, and after validity.
    ram.words.insert(slot(3), FRAME | (LEAF & !AF));
    assert_eq!(abort(&mut ram, &t, VA, READ), (Cause::AddressSize, 3));
    ram.words.insert(slot(3), FRAME);
    assert_eq!(abort(&mut ram, &t, VA, READ), (Cause::Translation, 3));
    ram.words.insert(slot(1), 1 << 40 | TABLE);
    assert_eq!(abort(&mut ram, &t, VA, READ), (Cause::AddressSize, 1));
    let t = Translation::new(40, TCR, 1 << 40, 0, 0, false);
    assert_eq!(abort(&mut ram, &t, VA, READ), (Cause::AddressSize, 0));
}

#[test]
fn bit_55_picks_the_half_and_the_bits_above_must_match() {
    let mut ram = small();
    let t = Translation::new(48, TCR, 0x9000, L0, 0, false);
    let high = VA | 0xffff_0000_0000_0000;
    assert_eq!(mapped(&mut ram, &t, high, READ).frame, FRAME);
    for bad in [VA | 1 << 48, high & !(1 << 63), VA | 0xab << 56, VA | 1 << 55] {
        assert!(!in_range(&t, bad), "{bad:x}");
        assert_eq!(abort(&mut ram, &t, bad, READ), (Cause::Translation, 0));
    }
    // TBI0 and TBI1 ignore the top byte of their half alone.
    let t = Translation::new(48, TCR | TCR_TBI0, L0, L0, 0, false);
    assert!(in_range(&t, VA | 0xab << 56));
    assert!(!in_range(&t, high & !(1 << 63)));
    assert!(!in_range(&t, VA | 1 << 48));
    let t = Translation::new(48, TCR | TCR_TBI1, L0, L0, 0, false);
    assert!(in_range(&t, high & !(1 << 63)));
    assert!(!in_range(&t, VA | 0xab << 56));
    // EPD0 and EPD1.
    let t = Translation::new(48, TCR | TCR_EPD0, L0, L0, 0, false);
    assert_eq!(abort(&mut ram, &t, VA, READ), (Cause::Translation, 0));
    assert_eq!(mapped(&mut ram, &t, high, READ).frame, FRAME);
    let t = Translation::new(48, TCR | TCR_EPD1, L0, L0, 0, false);
    assert_eq!(abort(&mut ram, &t, high, READ), (Cause::Translation, 0));
}

#[test]
fn e0pd_faults_unprivileged_accesses_to_its_half_alone() {
    let mut ram = small();
    let high = VA | 0xffff_0000_0000_0000;
    let user = Access { reach: Reach::Read, unprivileged: true };
    let kernel = Access { reach: Reach::Read, unprivileged: false };
    let t = Translation::new(48, TCR | TCR_E0PD1, L0, L0, 0, false);
    // A level 0 translation fault, with the tables as they are, for every kind of reach.
    for reach in [Reach::Read, Reach::Write, Reach::Atomic, Reach::Fetch] {
        let access = Access { reach, unprivileged: true };
        assert!(el0_blocked(&t, high, access));
        ram.reads.clear();
        assert_eq!(abort(&mut ram, &t, high, access), (Cause::Translation, 0));
        assert!(ram.reads.is_empty(), "no walk");
    }
    // The other half, and privileged accesses to this one, are as before.
    assert!(!el0_blocked(&t, VA, user));
    assert!(!el0_blocked(&t, high, kernel));
    assert_eq!(mapped(&mut ram, &t, VA, user).frame, FRAME);
    let t = Translation::new(48, TCR | TCR_E0PD0, L0, L0, 0, false);
    assert!(el0_blocked(&t, VA, user));
    assert!(!el0_blocked(&t, high, user));
    assert_eq!(abort(&mut ram, &t, VA, user), (Cause::Translation, 0));
    assert_eq!(mapped(&mut ram, &t, high, user).frame, FRAME);
    // Neither bit set: nothing is blocked.
    assert!(!el0_blocked(&regs(TCR), high, user));
}

fn page(el0: bool, read_only: bool, uxn: bool, pxn: bool) -> Page {
    Page { frame: 0, shift: 12, level: 3, el0, read_only, uxn, pxn, global: true, attribute: 0, shareability: 0 }
}

/// D8.4: for each AP[2:1], which of EL1 read, write and EL0 read, write are allowed.
#[test]
fn data_permissions() {
    let t = regs(TCR);
    let may = |p, reach, unprivileged| allows(&t, p, Access { reach, unprivileged });
    for (el0, read_only, want) in [
        (false, false, [true, true, false, false]),
        (true, false, [true, true, true, true]),
        (false, true, [true, false, false, false]),
        (true, true, [true, false, true, false]),
    ] {
        let p = page(el0, read_only, false, false);
        let got = [may(p, Reach::Read, false), may(p, Reach::Write, false), may(p, Reach::Read, true), may(p, Reach::Write, true)];
        assert_eq!(got, want, "el0 {el0} read_only {read_only}");
        assert_eq!(may(p, Reach::Atomic, false), want[1]);
    }
}

#[test]
fn execute_permissions_wxn_and_pan() {
    let fetch0 = Access { reach: Reach::Fetch, unprivileged: true };
    let fetch1 = Access { reach: Reach::Fetch, unprivileged: false };
    let read1 = Access { reach: Reach::Read, unprivileged: false };
    let plain = regs(TCR);
    // Execute-only at EL0.
    assert!(allows(&plain, page(false, true, false, false), fetch0));
    assert!(!allows(&plain, page(true, true, true, false), fetch0));
    // What EL0 can write, EL1 doesn't execute.
    assert!(!allows(&plain, page(true, false, false, false), fetch1));
    assert!(allows(&plain, page(false, false, false, false), fetch1));
    assert!(!allows(&plain, page(false, true, false, true), fetch1));
    let wxn = Translation::new(48, TCR, L0, L0, SCTLR_WXN, false);
    assert!(!allows(&wxn, page(true, false, false, false), fetch0));
    assert!(!allows(&wxn, page(false, false, false, false), fetch1));
    assert!(allows(&wxn, page(true, true, false, false), fetch0));
    let pan = Translation::new(48, TCR, L0, L0, 0, true);
    assert!(!allows(&pan, page(true, true, false, false), read1));
    assert!(allows(&pan, page(false, true, false, false), read1));
    // LDTR at EL1 and fetches are not PAN's.
    assert!(allows(&pan, page(true, true, false, false), READ));
    assert!(allows(&pan, page(true, true, false, false), fetch1));
}

#[test]
fn table_descriptors_limit_every_level_below() {
    for (bits, access, level) in [
        (AP_TABLE_NO_EL0, READ, 3),
        (AP_TABLE_READ_ONLY, Access { reach: Reach::Write, unprivileged: true }, 3),
        (UXN_TABLE, Access { reach: Reach::Fetch, unprivileged: true }, 3),
    ] {
        for at in 0..3 {
            let mut ram = small();
            *ram.words.get_mut(&slot(at)).expect("a descriptor") |= bits;
            assert_eq!(abort(&mut ram, &regs(TCR), VA, access), (Cause::Permission, level));
        }
    }
    let mut ram = small();
    ram.words.insert(slot(3), FRAME | (LEAF & !AP_EL0));
    let fetch1 = Access { reach: Reach::Fetch, unprivileged: false };
    mapped(&mut ram, &regs(TCR), VA, fetch1);
    *ram.words.get_mut(&slot(0)).expect("a descriptor") |= PXN_TABLE;
    assert_eq!(abort(&mut ram, &regs(TCR), VA, fetch1), (Cause::Permission, 3));
}

#[test]
fn leaf_fields() {
    let mut ram = small();
    ram.words.insert(slot(3), FRAME | LEAF | NOT_GLOBAL | UXN | PXN | AP_READ_ONLY | 5 << 2 | 3 << 8);
    let p = mapped(&mut ram, &regs(TCR), VA, READ);
    assert_eq!((p.el0, p.read_only, p.uxn, p.pxn, p.global, p.attribute, p.shareability), (true, true, true, true, false, 5, 3));
}

#[test]
fn status_codes_and_syndromes() {
    assert_eq!(status(Cause::AddressSize, 0), 0x00);
    assert_eq!(status(Cause::Translation, 3), 0x07);
    assert_eq!(status(Cause::AccessFlag, 1), 0x09);
    assert_eq!(status(Cause::Permission, 2), 0x0e);
    assert_eq!(external_status(1), 0x15);
    let write = Access { reach: Reach::Write, unprivileged: true };
    assert_eq!(syndrome(0x07, write, true, true), 0x9200_0047);
    assert_eq!(syndrome(0x07, write, true, false), 0x9600_0047);
    let fetch = Access { reach: Reach::Fetch, unprivileged: true };
    assert_eq!(syndrome(0x0f, fetch, false, true), 0x8200_000f);
    assert_eq!(syndrome(0x0f, fetch, false, false), 0x8600_000f);
}

/// D24.2, WnR: an atomic reports a write only where its read would not have faulted.
#[test]
fn an_atomic_reports_a_write_only_where_reading_is_allowed() {
    let atomic = Access { reach: Reach::Atomic, unprivileged: true };
    let t = regs(TCR);
    let mut ram = small();
    ram.words.insert(slot(3), FRAME | LEAF | AP_READ_ONLY);
    assert!(matches!(walk(&mut ram, &t, VA, atomic), Walked::Fault(a) if a.write));
    ram.words.insert(slot(3), FRAME | (LEAF & !AP_EL0));
    assert!(matches!(walk(&mut ram, &t, VA, atomic), Walked::Fault(a) if !a.write));
    ram.words.insert(slot(3), 0);
    assert!(matches!(walk(&mut ram, &t, VA, atomic), Walked::Fault(a) if !a.write));
}

#[test]
fn registers() {
    let t = Translation::new(48, TCR, 0x1234 << 48, 0xabcd << 48, 0, false);
    assert_eq!(t.asid, 0x34);
    let t = Translation::new(48, TCR | TCR_A1 | TCR_AS, 0x1234 << 48, 0xabcd << 48, 0, false);
    assert_eq!(t.asid, 0xabcd);
    // The 64 KiB and reserved granule encodings read as 4 KiB.
    let t = regs(TCR & !(3 << 30) | 1 << 14 | 3 << 30);
    assert_eq!((t.lower.granule, t.upper.granule), (Granule::Small, Granule::Small));
    for (ips, bits) in [(0, 32), (1, 36), (2, 40), (3, 42), (4, 44), (5, 48), (6, 48), (7, 48)] {
        assert_eq!(regs(TCR & !(7 << 32) | ips << 32).physical_bits, bits);
    }
}

#[test]
fn tlbi() {
    let va = 0xffff_0000_4020_3000u64;
    let own = entry(va, 7, Page { global: false, ..page(true, false, false, false) });
    let global = entry(va, 7, page(true, false, false, false));
    let block = entry(va, 9, Page { global: false, shift: 21, ..page(true, false, false, false) });
    assert_eq!(operand(va >> 12 & 0x0000_0fff_ffff_ffff | 0x0107 << 48, false), (va & COMPARED, 7));
    assert_eq!(operand(0x0107 << 48, true).1, 0x107);
    // The TTL hint, bits 47:44, is not part of the address.
    assert_eq!(operand(0xf << 44, false).0, 0);
    for (what, gone) in [
        (Tlbi::All, [true, true, true]),
        (Tlbi::Asid(7), [true, false, false]),
        (Tlbi::Address { va, asid: 7 }, [true, true, false]),
        (Tlbi::Address { va, asid: 9 }, [false, true, true]),
        (Tlbi::EveryAsid { va }, [true, true, true]),
        (Tlbi::EveryAsid { va: va + 0x1000 }, [false, false, true]),
    ] {
        let mut slots = [Some(own), Some(global), Some(block), None];
        flush(&mut slots, what);
        assert_eq!([slots[0].is_none(), slots[1].is_none(), slots[2].is_none()], gone, "{what:?}");
    }
    assert_eq!(lookup(&[None, Some(own)], va, 7), Some(own));
    assert_eq!(lookup(&[Some(own)], va, 8), None);
    assert_eq!(lookup(&[Some(global)], va & COMPARED | 0xab << 56, 8), Some(global));
}

/// The claims `verify/` proves, on sampled registers and descriptors.
#[test]
fn any_register_and_descriptor_ends_within_four_reads() {
    struct Noise(u64, u32);
    impl Noise {
        fn word(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            self.0 ^ self.0 >> 29
        }
    }
    impl Memory for Noise {
        fn read(&mut self, address: u64) -> Option<u64> {
            assert_eq!(address % 8, 0);
            self.1 += 1;
            Some(self.word() | VALID)
        }
    }
    let mut noise = Noise(1, 0);
    for i in 0..100_000u32 {
        let tcr = noise.word();
        let t = Translation::new(noise.word() as u8, tcr, noise.word(), noise.word(), noise.word(), i % 2 == 0);
        let va = if i % 3 == 0 { noise.word() } else { noise.word() >> 30 };
        let reach = [Reach::Read, Reach::Write, Reach::Atomic, Reach::Fetch][(i % 4) as usize];
        noise.1 = 0;
        if let Walked::Mapped(p) = walk(&mut noise, &t, va, Access { reach, unprivileged: i % 5 == 0 }) {
            let _ = physical(p, va);
        }
        assert!(noise.1 <= 4);
    }
}

#[test]
fn a_batch_keeps_every_operation_or_drops_everything() {
    let address = |i: u64| Tlbi::Address { va: i << 12, asid: 1 };
    let mut batch = Batch::new();
    assert_eq!(batch.len, 0);
    for i in 0..BATCH as u64 {
        batch.push(address(i));
    }
    assert_eq!(batch.items[..batch.len], (0..BATCH as u64).map(address).collect::<Vec<_>>());
    batch.push(address(99));
    assert_eq!(batch.items[..batch.len], [Tlbi::All]);
    batch.push(address(100));
    assert_eq!(batch.items[..batch.len], [Tlbi::All], "it covers everything already");
    let mut batch = Batch::new();
    batch.push(address(0));
    batch.push(Tlbi::All);
    assert_eq!(batch.items[..batch.len], [Tlbi::All]);
}

fn spans(stale: &Stale) -> Vec<(u32, u64, u64)> {
    stale.spans[..stale.len].iter().map(|s| (s.asid, s.first, s.last)).collect()
}

#[test]
fn a_range_invalidation_is_one_stale_range_and_the_kernels_half_none() {
    let mut stale = Stale::new();
    stale.push(Tlbi::EveryAsid { va: 0xffff_8000_0000_0000 });
    assert!(stale.is_empty());
    // A guest's range flush, for its user ASID and its kernel one in turn.
    for i in 0..512u64 {
        stale.push(Tlbi::Address { va: 0x4000_0000 + i * 0x1000, asid: 7 });
        stale.push(Tlbi::Address { va: 0x4000_0000 + i * 0x1000, asid: 6 });
    }
    assert_eq!(spans(&stale), [(7, 0x4000_0000, 0x401f_f000), (6, 0x4000_0000, 0x401f_f000)]);
    stale.push(Tlbi::Asid(7));
    assert_eq!(spans(&stale)[0], (7, 0, COMPARED));
    stale.push(Tlbi::All);
    assert!(stale.all && stale.len == 0 && !stale.is_empty());
}

#[test]
fn a_full_stale_set_widens_a_range() {
    let mut stale = Stale::new();
    for asid in 0..SPANS as u16 {
        stale.push(Tlbi::Address { va: 0x1000, asid });
    }
    assert_eq!(stale.len, SPANS);
    // Far from ASID 3's range: it grows to hold both.
    stale.push(Tlbi::Address { va: 0x9000_0000, asid: 3 });
    assert_eq!(spans(&stale)[3], (3, 0x1000, 0x9000_0000));
    // An ASID with no range takes in the first, for every ASID.
    stale.push(Tlbi::Address { va: 0x5000_0000, asid: 100 });
    assert_eq!((stale.len, spans(&stale)[0]), (SPANS, (EVERY, 0x1000, 0x5000_0000)));

    let mut merged = Stale::new();
    merged.merge(&stale);
    assert_eq!(spans(&merged), spans(&stale));
    let mut all = Stale::new();
    all.push(Tlbi::All);
    merged.merge(&all);
    assert!(merged.all);
}

#[test]
fn a_range_concerns_its_asid_and_every_space_with_global_pages() {
    let span = Span { asid: 7, first: 0, last: 0 };
    assert!(concerns(span, 7, false));
    assert!(!concerns(span, 8, false));
    assert!(concerns(span, 8, true));
    assert!(concerns(Span { asid: EVERY, ..span }, 8, false));
}
