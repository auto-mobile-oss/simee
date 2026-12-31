//! What can be said of the generated words without running them. `emu-a64run`'s tests run them
//! against the interpreter.

#![allow(clippy::unwrap_used)]

use std::vec::Vec;

use emu_a64dec::{Args, Op, decode};

use super::*;
use crate::map::{T0, T1, T2};

const MODE: Mode = Mode { view: 1, memory: true, check_sp: true, lse: true, crc32: true };

fn op(word: u32) -> Op {
    decode(word).unwrap_or_else(|| panic!("{word:#010x} isn't an instruction")).op
}

#[test]
fn the_instructions_written_here_are_what_they_say() {
    for (word, expected) in [
        (asm::ldr(1, 31, 256), Op::Ldr),
        (asm::str(1, 31, 256), Op::Str),
        (asm::ldp(1, 2, 3, 16), Op::Ldp),
        (asm::stp(1, 2, 31, -16), Op::Stp),
        (asm::push(29, 30, -96), Op::Stp),
        (asm::pop(29, 30, 96), Op::Ldp),
        (asm::add_imm(1, 31, 5, true), Op::Add),
        (asm::sub_imm(1, 2, 5, false), Op::Sub),
        (asm::add(1, 2, 3), Op::Add),
        (asm::add_extended(1, 31, 3, 3, 4), Op::Add),
        (asm::mov(1, 2), Op::Orr),
        (asm::eor(1, 2, 3), Op::Eor),
        (asm::orr(1, 2, 3), Op::Orr),
        (asm::bic(1, 2, 3), Op::Bic),
        (asm::and_low(1, 2, 4), Op::And),
        (asm::ubfx(1, 2, 12, 8), Op::Ubfm),
        (asm::lsr(1, 2, 12), Op::Ubfm),
        (asm::movz(1, 2, 16), Op::Movz),
        (asm::movn(1, 2, 32), Op::Movn),
        (asm::movk(1, 2, 48), Op::Movk),
        (asm::b(-1), Op::B),
        (asm::b_cond(3, 5), Op::Bcond),
        (asm::compare_branch(false, false, 1, 2), Op::Cbz),
        (asm::compare_branch(true, true, 1, 2), Op::Cbnz),
        (asm::test_branch(false, 1, 40, 2), Op::Tbz),
        (asm::test_branch(true, 1, 3, -2), Op::Tbnz),
        (asm::br(17), Op::Br),
        (asm::RET, Op::Ret),
        (asm::mrs_nzcv(1), Op::Mrs),
        (asm::msr_nzcv(1), Op::Msr),
        (asm::dmb(11), Op::Dmb),
        (asm::ISB, Op::Isb),
        (asm::access(3, 1, 1, 2), Op::Ldr),
        (asm::access(2, 0, 1, 2), Op::Str),
        (asm::access(0, 2, 1, 2), Op::Ldrs),
        (asm::ordered(3, true, 1, 2), Op::Ldar),
        (asm::ordered(0, false, 1, 2), Op::Stlr),
        (asm::pair(true, false, true, 1, 2, 3), Op::Ldp),
        (asm::pair(false, false, false, 1, 2, 3), Op::Stp),
        (asm::pair(false, true, true, 1, 2, 3), Op::Ldpsw),
    ] {
        assert_eq!(op(word), expected, "{word:#010x}");
    }
}

#[test]
fn the_register_map_leaves_the_translator_its_own() {
    let homes: Vec<u32> = (0..32).filter_map(map::home).collect();
    assert_eq!(homes.len(), 27);
    for reserved in [T0, T1, T2, 18, 31] {
        assert!(!homes.contains(&reserved), "x{reserved}");
    }
    let mut sorted = homes.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), homes.len());
}

#[test]
fn reasons_have_codes_of_their_own() {
    for code in 0..16 {
        if let Some(reason) = Reason::from_code(code) {
            assert_eq!(u64::from(reason.code()), code);
        }
    }
}

#[test]
fn a_block_ends_at_a_branch_or_before_what_it_cant_do() {
    // add x0, x0, #1; ret
    let block = block(0x1000, &[0x9100_0400, asm::RET, 0x9100_0400], MODE, 100, 80).unwrap();
    assert_eq!(block.instructions, 2);
    // add x0, x0, #1; svc #0
    let block = super::block(0x1000, &[0x9100_0400, 0xd400_0001], MODE, 100, 80).unwrap();
    assert_eq!(block.instructions, 1);
    assert!(super::block(0x1000, &[0xd400_0001], MODE, 100, 80).is_none());
    assert!(super::block(0x1000, &[], MODE, 100, 80).is_none());
}

/// Words from a small generator: what is one instruction of a kind the generator takes.
fn words(count: usize) -> impl Iterator<Item = u32> {
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    core::iter::from_fn(move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        Some(state as u32)
    })
    .take(count)
}

#[test]
fn whatever_the_words_every_instruction_written_is_one() {
    let mut translated = 0;
    for word in words(2_000_000) {
        for mode in [MODE, Mode { view: 0, memory: false, check_sp: false, lse: false, crc32: false }] {
            let Some(made) = block(0xffff_ffc0_0801_2340, &[word, word], mode, 4096, 80) else { continue };
            translated += 1;
            for &host in &made.code {
                assert!(decode(host).is_some(), "guest {word:#010x} made {host:#010x}");
            }
        }
    }
    assert!(translated > 100_000, "{translated}");
}

#[test]
fn a_copy_is_the_same_operation_on_the_guests_registers_homes() {
    for word in words(1_000_000) {
        let Some(guest) = decode(word) else { continue };
        if !matches!(guest.args, Args::Imm2 { .. } | Args::Shifted { .. } | Args::Extended { .. } | Args::Regs { .. }) {
            continue;
        }
        let Some(made) = block(0x1000, &[word], MODE, 4096, 80) else { continue };
        assert!(made.code.iter().any(|&host| decode(host).is_some_and(|h| h.op == guest.op)), "{word:#010x}");
    }
}

/// Every size generated code checks.
const SIZES: [u32; 6] = [1, 2, 4, 8, 16, 64];

#[test]
fn no_access_passes_an_empty_slot() {
    for slot in 0..area::PAGES {
        let tag = area::empty_page(slot);
        for size in SIZES {
            // Every address of this slot that could match: the tag's other bits, or their
            // complement, around the slot's number.
            for upper in [0, u64::MAX, tag, !tag] {
                for low in [0, 1, 0x800, 0xfc0, 0xff8, 0xfff] {
                    let address = (upper & !0xf_ffff) | (u64::from(slot) << 12) | low;
                    assert!(!area::passes(tag, address, size), "slot {slot}, size {size}, address {address:#x}");
                }
            }
        }
    }
}

#[test]
fn an_access_passes_its_own_page_only_when_it_ends_in_it() {
    for page in [0, 0x8_0000, 0x4012_7000, 0xffff_ffc0_0801_2000, 0xffff_ffff_ffff_f000u64] {
        for size in SIZES {
            for low in 0..4096u64 {
                assert_eq!(area::passes(page, page | low, size), low + u64::from(size) <= 4096, "{page:#x} {low:#x} {size}");
            }
            // No page that shares the slot, the complement among them.
            for other in [page ^ 0x10_0000, page ^ (1 << 63), !page & !0xfff] {
                if area::page_index(other) == area::page_index(page) {
                    assert!(!area::passes(page, other | 0xfff, size), "{page:#x} {other:#x} {size}");
                }
            }
        }
    }
}

#[test]
fn no_branch_matches_an_empty_jump() {
    for entry in 0..area::JUMPS {
        assert_ne!(area::jump_index(area::empty_jump(entry)), entry);
    }
}
