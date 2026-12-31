//! The general instructions that name no address of their own: data processing, loads and stores in
//! every address form, ordered accesses, `CASP` and the other atomics. As in `host_fp.rs` the words
//! are random ones that decode, grouped by operation, shape and size; each group runs with its
//! operands, X0 to X7, NZCV and memory random. Registers, flags and memory have to match, both at
//! EL0.
//!
//! What the fields are limited to, because the two sides can't agree on more:
//! - registers are X0 to X7 and XZR, never SP, which the host's code needs;
//! - X1 is the base of every access and nothing else: its value is a host address there and a guest
//!   address here. X2 is the index register;
//! - an ordered or atomic access is aligned to its size. A host with FEAT_LSE2 allows more than the
//!   CPU offered, whose ID registers don't have it;
//! - no word the architecture leaves CONSTRAINED UNPREDICTABLE: a written-back base that is also
//!   transferred, a pair loaded into one register, "should be one" fields that aren't.
//!
//! Exclusives, branches, PC-relative and system instructions are in `host_flow.rs`, the integer
//! forms written as assembly in `host.rs`.
//!
//! `A64DIFF_ROUNDS` sets the runs for each group (default 200).
#![cfg(all(target_arch = "aarch64", unix))]
#![allow(unsafe_code)]

mod common;

use std::collections::BTreeSet;

use common::{BASE, CODE, Code, DATA, Guest, Random, TABLE, host_has, take_refused};
use emu_a64dec::decode;
use emu_a64interp::{CpuState, Mmu, Step, step};
use simee_emu_a64diff::corpus::general::{groups, is_memory, operands, vary};

/// X0 to X7 and NZCV in its register position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Registers {
    x: [u64; 8],
    nzcv: u64,
}

/// `br x17`, how the code comes back.
const BACK: u32 = 0xd61f_0220;

/// Runs the words at the start of the page, which end in [`BACK`].
fn run(code: &Code, r: &mut Registers) {
    // SAFETY: the page holds one data processing instruction, or one load or store whose base and
    // index the caller has pointed well inside its buffer, then `br x17` to the label after the
    // `br x10`. The instruction can write X0 to X7 and the flags, which are operands here.
    unsafe {
        core::arch::asm!(
            "adr x17, 2f",
            "msr nzcv, {flags}",
            "br x10",
            "2:",
            "mrs {flags}, nzcv",
            flags = inout(reg) r.nzcv,
            in("x10") code.address(0),
            out("x17") _,
            inout("x0") r.x[0], inout("x1") r.x[1], inout("x2") r.x[2], inout("x3") r.x[3],
            inout("x4") r.x[4], inout("x5") r.x[5], inout("x6") r.x[6], inout("x7") r.x[7],
            options(nostack),
        );
    }
}

fn interpret(mmu: &mut Mmu, guest: &mut Guest, r: &mut Registers) -> Step {
    let mut cpu = CpuState::new(0);
    cpu.pc = CODE;
    cpu.x[..8].copy_from_slice(&r.x);
    cpu.pstate.nzcv = (r.nzcv >> 28) as u8;
    cpu.pstate.el = 0;
    cpu.pstate.sp_sel = false;
    // 4 KiB pages, a 39-bit space from TTBR0, Normal memory.
    cpu.sys.tcr = 25 | (1 << 23);
    cpu.sys.ttbr0 = TABLE;
    cpu.sys.mair = 0xff;
    cpu.sys.sctlr |= 1;
    let ran = step(&mut cpu, mmu, guest);
    r.x.copy_from_slice(&cpu.x[..8]);
    r.nzcv = u64::from(cpu.pstate.nzcv) << 28;
    ran
}

#[test]
fn general_instructions_match_the_host() {
    let (seed, rounds) = common::run_of("general instructions", 200);
    let groups = groups();
    let mut code = Code::new();
    common::catch_undefined();
    let mut random = Random(seed);
    let host_memory = common::host_memory(&mut random);
    let mut guest = Guest::new(host_memory.to_vec());
    let mut mmu = Mmu::new();
    let window = BASE - 0x1_1000..BASE + 0x1_1000;

    let (mut ran, mut failures, mut left_out) = (0u64, Vec::new(), BTreeSet::new());
    for (name, &word) in &groups {
        let insn = decode(word).expect("grouped words decode");
        let offered = host_has(insn.feature());
        if !offered {
            left_out.insert(format!("{:?}", insn.feature()));
            continue;
        }
        let mut random = Random::of(seed, name);
        for _ in 0..rounds {
            let word = vary(&mut random, word, name);
            let insn = decode(word).expect("varied words decode");
            let is_memory = is_memory(&insn);
            code.set(0, &[word, BACK]);
            guest.words = vec![word];
            let before = operands(&mut random, &insn, host_memory);
            let before = Registers { x: before.x, nzcv: before.nzcv };
            let mut ours = before;
            let outcome = interpret(&mut mmu, &mut guest, &mut ours);
            let mut host = before;
            if is_memory {
                // The host's X1 points at the same place in its own copy.
                host.x[1] = (host_memory.as_mut_ptr() as u64).wrapping_add(before.x[1].wrapping_sub(DATA));
            }
            take_refused();
            run(&code, &mut host);
            let refused = take_refused();
            if is_memory {
                host.x[1] = DATA.wrapping_add(host.x[1].wrapping_sub(host_memory.as_ptr() as u64));
            }
            ran += 1;
            let memory_differs = is_memory && guest.memory[window.clone()] != host_memory[window.clone()];
            // What the host doesn't have, the interpreter must not either.
            let same = if refused {
                matches!(outcome, Step::Exception(e) if e.syndrome >> 26 == 0)
            } else {
                outcome == Step::Next && host == ours && !memory_differs
            };
            if !same {
                failures.push(format!(
                    "{name}: {word:08x} {insn:?}\n  refused by the host: {refused}, here {outcome:?}, memory differs: {memory_differs}\n  before {before:x?}\n  host   {host:x?}\n  ours   {ours:x?}\n"
                ));
                guest.memory.copy_from_slice(host_memory);
                break;
            }
        }
    }
    println!("A64DIFF_SEED={seed}: {} groups, {ran} instructions compared; host lacks {left_out:?}", groups.len());
    assert!(
        failures.is_empty(),
        "A64DIFF_SEED={seed} A64DIFF_ROUNDS={rounds}: {} groups differ:\n{}",
        failures.len(),
        failures.iter().take(40).cloned().collect::<String>()
    );
    assert!(groups.len() > 300, "{}", groups.len());
}
