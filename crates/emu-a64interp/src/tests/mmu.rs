//! A program that builds its own page tables and turns translation on.

use emu_a64walk::tlb::Tlbi;

use super::{CODE, Machine};
use crate::Step;

#[test]
fn a_program_turns_its_mmu_on() {
    // Tables at 0x20000: two 1 GiB blocks onto the same memory (T0SZ 25, the walk starts at level
    // 1), the second read-only. Attribute 0 is Normal write-back.
    let mut m = Machine::new(&[
        0xd2a00041, // mov x1, #0x20000 ; =131072
        0xd2808022, // mov x2, #0x401 ; =1025
        0xf9000022, // str x2, [x1]
        0xd2809022, // mov x2, #0x481 ; =1153
        0xf9000422, // str x2, [x1, #0x8]
        0xd2801fe3, // mov x3, #0xff ; =255
        0xd518a203, // msr MAIR_EL1, x3
        0xd2800323, // mov x3, #0x19 ; =25
        0xf2a01003, // movk x3, #0x80, lsl #16
        0xf2c00043, // movk x3, #0x2, lsl #32
        0xd5182043, // msr TCR_EL1, x3
        0xd5182001, // msr TTBR0_EL1, x1
        0xd5381003, // mrs x3, SCTLR_EL1
        0xb2400063, // orr x3, x3, #0x1
        0xd5181003, // msr SCTLR_EL1, x3
        0xd5033fdf, // isb
        0xd2920004, // mov x4, #0x9000 ; =36864
        0xd2824685, // mov x5, #0x1234 ; =4660
        0xf8001085, // stur x5, [x4, #0x1]
        0xd2a80006, // mov x6, #0x40000000 ; =1073741824
        0x8b0400c6, // add x6, x6, x4
        0xf84010c7, // ldur x7, [x6, #0x1]
        0xd5087824, // at s1e1w, x4
        0xd5387408, // mrs x8, PAR_EL1
        0xd5087826, // at s1e1w, x6
        0xd5387409, // mrs x9, PAR_EL1
        0xd50b7424, // dc zva, x4
        0xf840108a, // ldur x10, [x4, #0x1]
        0xd508832b, // tlbi vae1is, x11
        0xd508871f, // tlbi vmalle1
        0xd503379f, // dsb nsh
        0xd5033fdf, // isb
        0xf90000c5, // str x5, [x6]
        0xd4000002, // hvc #0
    ]);
    m.go();
    let x = m.cpu.x;
    assert_eq!((x[7], x[10]), (0x1234, 0));
    // PAR_EL1: the attribute, the physical address, SH 0, and then a level 1 permission fault.
    assert_eq!(x[8], 0xff00_0000_0000_9800);
    assert_eq!(x[9], 0x800 | (0x0d << 1) | 1);
    assert_eq!(m.syndrome(), Some((0x25, 0x0d)));
    assert_eq!((m.cpu.sys.far, m.cpu.sys.esr & (1 << 6)), (0x4000_9000, 1 << 6));
    assert_eq!(m.ram.tlbis, [(Tlbi::Address { va: 0, asid: 0 }, true), (Tlbi::All, false)]);
}

#[test]
fn the_tlb_holds_a_translation_until_it_is_invalidated() {
    let mut m = Machine::new(&[
        0xf9400041, // ldr x1, [x2]
        0xf900007f, // str xzr, [x3]
        0xf9400044, // ldr x4, [x2]
        0xd508871f, // tlbi vmalle1
        0xf9400045, // ldr x5, [x2]
    ]);
    // Identity map with one block; x3 is the block descriptor's own address.
    m.ram.poke(0x20000, 0x401);
    m.cpu.sys.tcr = 25 | (1 << 23) | (2 << 32);
    m.cpu.sys.ttbr0 = 0x20000;
    m.cpu.sys.mair = 0xff;
    m.cpu.sys.sctlr |= 1;
    (m.cpu.x[2], m.cpu.x[3]) = (CODE, 0x20000);
    assert_eq!([m.step(), m.step(), m.step(), m.step()], [Step::Next; 4]);
    assert_eq!(m.cpu.x[4], m.cpu.x[1]);
    m.step();
    // The fetch after the TLBI walks and finds nothing.
    assert_eq!(m.syndrome(), Some((0x21, 0x05)));
}

#[test]
fn e0pd_stops_an_unprivileged_access_the_tlb_holds() {
    let mut m = Machine::new(&[
        0xf8400841, // ldtr x1, [x2]
        0xf9400043, // ldr x3, [x2]
        0xf8400844, // ldtr x4, [x2]
        0xf8400845, // ldtr x5, [x2]
    ]);
    // Identity map with one block for the code, and the same memory again at 1 GiB, which EL0 may
    // read and write.
    m.ram.poke(0x20000, 0x401);
    m.ram.poke(0x20008, 0x441);
    m.cpu.sys.tcr = 25 | (1 << 23) | (2 << 32);
    m.cpu.sys.ttbr0 = 0x20000;
    m.cpu.sys.mair = 0xff;
    m.cpu.sys.sctlr |= 1;
    m.cpu.x[2] = 0x4000_0000 + CODE;
    assert_eq!([m.step(), m.step()], [Step::Next; 2]);
    // E0PD0 set: the entries stay in the TLB, and LDTR to the half is a level 0 translation fault;
    // an ordinary load is not.
    m.cpu.sys.tcr |= emu_a64walk::TCR_E0PD0;
    m.step();
    assert_eq!(m.syndrome(), Some((0x25, 0x04)));
    assert_eq!(m.cpu.x[4], 0);
}

#[test]
fn e0pd_stops_an_unprivileged_access_a_4_kib_entry_holds() {
    let mut m = Machine::new(&[
        0xf8400841, // ldtr x1, [x2]
        0xf8400843, // ldtr x3, [x2]
        0xf9400044, // ldr x4, [x2]
        0xf8400845, // ldtr x5, [x2]
    ]);
    // Level 3 pages: the code onto itself, and 0x30000 onto itself with EL0 access. A page is in
    // the TLB's slots, not its blocks.
    m.ram.poke(0x20000, 0x21003);
    m.ram.poke(0x21000, 0x22003);
    m.ram.poke(0x22008, 0x1403);
    m.ram.poke(0x22000 + 8 * 0x30, 0x30443);
    m.cpu.sys.tcr = 25 | (1 << 23) | (2 << 32);
    m.cpu.sys.ttbr0 = 0x20000;
    m.cpu.sys.mair = 0xff;
    m.cpu.sys.sctlr |= 1;
    m.cpu.x[2] = 0x30000;
    assert_eq!([m.step(), m.step(), m.step()], [Step::Next; 3]);
    // The entry is in the TLB for both; E0PD0 stops the unprivileged access alone.
    m.cpu.sys.tcr |= emu_a64walk::TCR_E0PD0;
    m.step();
    assert_eq!(m.syndrome(), Some((0x25, 0x04)));
    assert_eq!(m.cpu.x[5], 0);
}

#[test]
fn e0pd1_faults_a_load_at_el0_in_the_upper_half() {
    let mut m = Machine::new(&[
        0xf9400041, // ldr x1, [x2]
    ]);
    // Both halves are the first GiB's memory with EL0 access: the lower half's for the code, the upper
    // half's for the data.
    m.ram.poke(0x20000, 0x441);
    m.ram.poke(0x21000, 0x441);
    m.ram.poke(CODE + 0x1000, 0x1122_3344_5566_7788);
    m.cpu.sys.tcr = 25 | (25 << 16) | (2 << 30) | (2 << 32);
    m.cpu.sys.ttbr0 = 0x20000;
    m.cpu.sys.ttbr1 = 0x21000;
    m.cpu.sys.mair = 0xff;
    m.cpu.sys.sctlr |= 1;
    m.el0();
    m.cpu.x[2] = 0xffff_ff80_0000_0000 + CODE + 0x1000;
    assert_eq!(m.step(), Step::Next);
    assert_eq!(m.cpu.x[1], 0x1122_3344_5566_7788);
    // E0PD1 faults the same load, level 0, from EL0; the code in the lower half still runs.
    m.cpu.sys.tcr |= emu_a64walk::TCR_E0PD1;
    (m.cpu.pc, m.cpu.x[1]) = (CODE, 0);
    m.step();
    assert_eq!(m.syndrome(), Some((0x24, 0x04)));
    assert_eq!(m.cpu.x[1], 0);
}

#[test]
fn pan_keeps_the_kernel_off_user_pages() {
    let mut m = Machine::new(&[
        0xd2a80002, // mov x2, #0x40000000 ; =1073741824
        0xd500419f, // msr PAN, #0x1
        0xf8400841, // ldtr x1, [x2]
        0xf9400041, // ldr x1, [x2]
    ]);
    // The first GiB is the kernel's, the second the same memory with EL0 access.
    m.ram.poke(0x20000, 0x401);
    m.ram.poke(0x20008, 0x441);
    m.cpu.sys.tcr = 25 | (1 << 23) | (2 << 32);
    m.cpu.sys.ttbr0 = 0x20000;
    m.cpu.sys.mair = 0xff;
    m.cpu.sys.sctlr |= 1;
    m.go();
    assert_eq!(m.syndrome(), Some((0x25, 0x0d)));
    assert_eq!(m.cpu.sys.elr, CODE + 12);
}

#[test]
fn an_access_over_two_pages() {
    // Level 3 pages: 0x1000 (the code) and 0x30000 onto themselves, 0x31000 onto 0x33000.
    let mut m = Machine::new(&[
        0xf9000041, // str x1, [x2]
        0xf9400043, // ldr x3, [x2]
        0xd4000002, // hvc #0
    ]);
    m.ram.poke(0x20000, 0x21003);
    m.ram.poke(0x21000, 0x22003);
    m.ram.poke(0x22008, 0x1403);
    m.ram.poke(0x22000 + 8 * 0x30, 0x30403);
    m.ram.poke(0x22000 + 8 * 0x31, 0x33403);
    m.cpu.sys.tcr = 25 | (1 << 23) | (2 << 32);
    m.cpu.sys.ttbr0 = 0x20000;
    m.cpu.sys.mair = 0xff;
    m.cpu.sys.sctlr |= 1;
    (m.cpu.x[1], m.cpu.x[2]) = (0x1122_3344_5566_7788, 0x30ffc);
    m.go();
    assert_eq!(m.last, Step::Hypercall(0), "{:x}", m.cpu.sys.esr);
    assert_eq!(m.cpu.x[3], 0x1122_3344_5566_7788);
    assert_eq!(m.ram.peek(0x33000) & 0xffff_ffff, 0x1122_3344);
}

#[test]
fn pan_does_not_stop_cache_maintenance() {
    let mut m = Machine::new(&[
        0xd500419f, // msr PAN, #0x1
        0xd50b7e22, // dc civac, x2
        0xd50b7522, // ic ivau, x2
        0xd4000002, // hvc #0
    ]);
    m.ram.poke(0x20000, 0x401);
    m.ram.poke(0x20008, 0x441);
    m.cpu.sys.tcr = 25 | (1 << 23) | (2 << 32);
    m.cpu.sys.ttbr0 = 0x20000;
    m.cpu.sys.mair = 0xff;
    m.cpu.sys.sctlr |= 1;
    m.cpu.x[2] = 0x4000_9000;
    m.go();
    assert_eq!(m.last, Step::Hypercall(0), "{:x}", m.cpu.sys.esr);
    assert_eq!(m.ram.code, [Some(0x9000)]);
    assert!(m.cpu.pstate.pan);
}

#[test]
fn a_register_the_caller_writes_is_seen_by_the_next_access() {
    // Tables at 0x20000 and 0x21000: the second GiB is the first's memory in one, nothing in the
    // other.
    let mut m = Machine::new(&[
        0xf9400041, // ldr x1, [x2]
        0xf9400041, // ldr x1, [x2]
        0xf9400041, // ldr x1, [x2]
    ]);
    m.ram.poke(0x20000, 0x401);
    m.ram.poke(0x20008, 0x401);
    m.ram.poke(0x21000, 0x401);
    m.cpu.sys.tcr = 25 | (1 << 23) | (2 << 32);
    m.cpu.sys.ttbr0 = 0x20000;
    m.cpu.sys.mair = 0xff;
    m.cpu.sys.sctlr |= 1;
    // Not the code's TLB slot.
    m.cpu.x[2] = 0x4000_3000;
    assert_eq!([m.step(), m.step()], [Step::Next; 2]);
    m.cpu.sys.ttbr0 = 0x21000;
    // The TLB still holds it: no TLBI has said otherwise, and both have ASID 0.
    assert_eq!(m.step(), Step::Next);
    m.mmu.flush(Tlbi::All);
    m.cpu.pc = CODE;
    assert_ne!(m.step(), Step::Next);
    assert_eq!(m.syndrome(), Some((0x25, 0x05)));
}

#[test]
fn rewritten_code_is_what_runs() {
    let mut m = Machine::new(&[0xd2800021]); // mov x1, #1
    m.step();
    m.load(CODE, &[0xd2800041]); // mov x1, #2
    m.cpu.pc = CODE;
    m.step();
    assert_eq!(m.cpu.x[1], 2);
}

/// Tables for 4 KiB pages: 0x20000 (level 1), 0x21000 (level 2) and 0x22000 (level 3, which maps
/// the first 16 pages onto themselves).
fn small_pages(m: &mut Machine) {
    m.ram.poke(0x20000, 0x21000 | 3);
    m.ram.poke(0x21000, 0x22000 | 3);
    for page in 0..16u64 {
        m.ram.poke(0x22000 + 8 * page, (page << 12) | 0x403);
    }
    m.cpu.sys.tcr = 25 | (1 << 23) | (2 << 32);
    m.cpu.sys.ttbr0 = 0x20000;
    m.cpu.sys.mair = 0xff;
    m.cpu.sys.sctlr |= 1;
}

#[test]
fn a_tlbi_by_address_drops_that_page_and_leaves_the_others() {
    let mut m = Machine::new(&[
        0xf9400041, // ldr x1, [x2]
        0xf9400081, // ldr x1, [x4]
        0xd5088366, // tlbi vaae1is, x6
        0xf9400087, // ldr x7, [x4]
        0xf9400048, // ldr x8, [x2]
    ]);
    small_pages(&mut m);
    (m.cpu.x[2], m.cpu.x[4], m.cpu.x[6]) = (0x4000, 0x5000, 0x4);
    assert_eq!([m.step(), m.step()], [Step::Next; 2]);
    // Both pages unmapped in the tables: the TLB still has them.
    m.ram.poke(0x22000 + 8 * 4, 0);
    m.ram.poke(0x22000 + 8 * 5, 0);
    assert_eq!([m.step(), m.step()], [Step::Next; 2]);
    // The other page was kept, this one is walked again.
    m.step();
    assert_eq!(m.syndrome(), Some((0x25, 0x07)));
}

#[test]
fn a_tlbi_by_address_drops_a_block_from_any_address_in_it() {
    let mut m = Machine::new(&[
        0xf9400041, // ldr x1, [x2]
        0xf9400041, // ldr x1, [x2]
        0xd5088366, // tlbi vaae1is, x6
        0xf9400041, // ldr x1, [x2]
    ]);
    // One 1 GiB block, identity.
    m.ram.poke(0x20000, 0x401);
    m.cpu.sys.tcr = 25 | (1 << 23) | (2 << 32);
    m.cpu.sys.ttbr0 = 0x20000;
    m.cpu.sys.mair = 0xff;
    m.cpu.sys.sctlr |= 1;
    (m.cpu.x[2], m.cpu.x[6]) = (0x4000, 0x7_0000 >> 12);
    assert_eq!(m.step(), Step::Next);
    m.ram.poke(0x20000, 0);
    // A page of the block that nothing touched finds it too.
    m.cpu.x[2] = 0x8000;
    assert_eq!([m.step(), m.step()], [Step::Next; 2]);
    // Gone: the fetch walks the tables, which say nothing now.
    m.step();
    assert_eq!(m.syndrome(), Some((0x21, 0x05)));
}
