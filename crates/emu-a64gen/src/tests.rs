//! What can be said of the generated words without running them. `emu-a64run`'s tests run them
//! against the interpreter.

#![allow(clippy::unwrap_used)]

use std::vec::Vec;

use emu_a64dec::{Args, Op, decode};

use super::*;
use crate::map::{T0, T1, T2};

const EVERY: [Feature; 24] = {
    use Feature::*;
    [
        Base, Simd, Fp16, Crc32, Aes, Pmull, Sha1, Sha256, Sha512, Sha3, Sm3, Sm4, Lse, Rdm, DotProd, Fhm, Fcma, Jscvt, Frintts, Lrcpc,
        Lrcpc2, I8mm, Bf16, Sb,
    ]
};

const fn every() -> Features {
    let (mut features, mut i) = (Features::NONE, 0);
    while i < EVERY.len() {
        features = features.with(EVERY[i]);
        i += 1;
    }
    features
}

const MODE: Mode = Mode { view: 1, memory: true, check_sp: true, host: every(), el0_zva: false, el0_cache: false };

fn gate_at_the_start() -> Gate {
    Gate { code: Vec::new(), exit: 80, load: 40 }
}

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
        (asm::sub(1, 2, 3), Op::Sub),
        (asm::add_shifted(1, 2, 3, 2), Op::Add),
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
        (asm::and(1, 2, 3), Op::And),
        (asm::adr(17, 2), Op::Adr),
        (asm::mrs_fpcr(1), Op::Mrs),
        (asm::msr_fpcr(1), Op::Msr),
        (asm::mrs_fpsr(1), Op::Mrs),
        (asm::msr_fpsr(1), Op::Msr),
        (asm::ldp_q(0, 1, 15, 32), Op::Ldp),
        (asm::stp_q(30, 31, 15, 480), Op::Stp),
        (asm::ldp_d(8, 9, 31, 400), Op::Ldp),
        (asm::stp_d(14, 15, 31, 448), Op::Stp),
        (asm::access_v(4, true, 1, 15), Op::Ldr),
        (asm::access_v(0, false, 1, 15), Op::Str),
        (asm::pair_v(4, true, 1, 2, 15), Op::Ldp),
        (asm::pair_v(2, false, 1, 2, 15), Op::Stp),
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
    let block = block(0x1000, &[0x9100_0400, asm::RET, 0x9100_0400], MODE, 100, &gate_at_the_start()).unwrap();
    assert_eq!(block.instructions, 2);
    // add x0, x0, #1; svc #0
    let block = super::block(0x1000, &[0x9100_0400, 0xd400_0001], MODE, 100, &gate_at_the_start()).unwrap();
    assert_eq!(block.instructions, 1);
    assert!(super::block(0x1000, &[0xd400_0001], MODE, 100, &gate_at_the_start()).is_none());
    assert!(super::block(0x1000, &[], MODE, 100, &gate_at_the_start()).is_none());
}

#[test]
fn a_block_goes_on_past_a_branch_forward_and_ends_at_one_back() {
    // cbz x0, +8; add x0, x0, #1; ret
    let block = block(0x1000, &[0xb400_0040, 0x9100_0400, asm::RET], MODE, 100, &gate_at_the_start()).unwrap();
    assert_eq!(block.instructions, 3);
    // b.eq +8, tbnz x1, #3, +12, and a branch back
    let forward = [0x5400_0040, 0x3718_0061, 0x9100_0400, 0x9100_0400];
    assert_eq!(
        super::block(0x1000, &[forward[0], forward[1], forward[2], forward[3], 0x54ff_ff81], MODE, 100, &gate_at_the_start())
            .unwrap()
            .instructions,
        5
    );
    assert_eq!(super::block(0x1000, &[0x9100_0400, 0x54ff_ffc1, 0x9100_0400], MODE, 100, &gate_at_the_start()).unwrap().instructions, 2);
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
        for mode in [MODE, Mode { view: 0, memory: false, check_sp: false, host: Features::NONE, el0_zva: true, el0_cache: true }] {
            let Some(made) = block(0xffff_ffc0_0801_2340, &[word, word], mode, 4096, &gate_at_the_start()) else { continue };
            translated += 1;
            for &host in &made.code {
                assert!(decode(host).is_some(), "guest {word:#010x} made {host:#010x}");
            }
        }
    }
    assert!(translated > 100_000, "{translated}");
}

/// Each branch and `adr` of a block lands on a word of it or of the gate, whatever the block.
#[test]
fn every_branch_reaches_a_word_of_its_block_or_the_gate() {
    const START: i64 = 4096;
    let gate = gate_at_the_start();
    let mut checked = 0;
    for pair in words(400_000).collect::<Vec<_>>().chunks(2) {
        for mode in [MODE, Mode { view: 0, memory: true, check_sp: true, host: every(), el0_zva: true, el0_cache: true }] {
            // Branches forward and back, so that the block has stubs and links of every kind.
            let program = [pair[0], 0xb400_0040, pair[1], 0x5400_0040, pair[0], 0x3618_0061, pair[1], 0xd65f_03c0];
            let Some(made) = block(0x1000, &program, mode, START as u32, &gate) else { continue };
            for (i, &host) in made.code.iter().enumerate() {
                let Some(insn) = decode(host) else { continue };
                let offset = match insn.args {
                    Args::Branch { offset }
                    | Args::CondBranch { offset, .. }
                    | Args::CompareBranch { offset, .. }
                    | Args::TestBranch { offset, .. } => offset,
                    Args::Adr { offset, .. } if insn.op == Op::Adr => offset,
                    _ => continue,
                };
                let target = i as i64 + offset / 4;
                let cache = START + target;
                let inside = (0..made.code.len() as i64).contains(&target);
                assert!(
                    inside || cache == i64::from(gate.exit) || cache == i64::from(gate.load),
                    "word {i} of {:#x} goes to {target}",
                    pair[0]
                );
                checked += 1;
            }
        }
    }
    assert!(checked > 100_000, "{checked}");
}

#[test]
fn a_copy_is_the_same_operation_on_the_guests_registers_homes() {
    for word in words(1_000_000) {
        let Some(guest) = decode(word) else { continue };
        if !matches!(guest.args, Args::Imm2 { .. } | Args::Shifted { .. } | Args::Extended { .. } | Args::Regs { .. }) {
            continue;
        }
        let Some(made) = block(0x1000, &[word], MODE, 4096, &gate_at_the_start()) else { continue };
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
