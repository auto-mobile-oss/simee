//! Floating point and Advanced SIMD, vector loads and stores among them, on the host's CPU and on
//! the interpreter from the same state: V0 to V31, X0 to X7, `FPCR`, `FPSR`, NZCV and memory.
//! Every bit has to match.
//!
//! The words aren't written by hand. Random words that decode are grouped by operation, shape and
//! size; each group then runs with its operand bits and the registers random, floating point values
//! at the edges often. A form whose feature the host lacks is left out and named (SM3 and SM4 on
//! Apple's CPUs; `emu-a64interp` tests those against their standards). The groups are the same every
//! time; `A64DIFF_SEED` changes each group's cases.
//!
//! `A64DIFF_ROUNDS` sets the runs for each group (default 200).
#![cfg(all(target_arch = "aarch64", unix))]
#![allow(unsafe_code)]

mod common;

use std::collections::BTreeSet;

use common::{BASE, CODE, Code, DATA, Guest, Random, TABLE, host_has, take_refused};
use emu_a64dec::decode;
use emu_a64interp::{CpuState, Mmu, Step, step};
use simee_emu_a64diff::State;
use simee_emu_a64diff::corpus::fp::{Values, either, element_bits, groups, memory, vary};

type Registers = State;

/// Runs the instruction at the start of the page on the host.
fn run(code: &Code, r: &mut Registers) {
    let (fpsr, nzcv): (u64, u64);
    // SAFETY: the page holds one data processing instruction or one load or store whose base
    // and offset registers the caller has pointed well inside its buffer, then `ret`. Every
    // register such an instruction can write here is an output or a clobber, and `FPCR` is put
    // back before the block ends.
    unsafe {
        core::arch::asm!(
            ".arch_extension fp16",
            "mrs {saved}, fpcr",
            "msr fpcr, {fpcr}",
            "msr fpsr, {fpsr_in}",
            "msr nzcv, {nzcv_in}",
            "ldp q0, q1, [x9, #0]", "ldp q2, q3, [x9, #32]", "ldp q4, q5, [x9, #64]", "ldp q6, q7, [x9, #96]",
            "ldp q8, q9, [x9, #128]", "ldp q10, q11, [x9, #160]", "ldp q12, q13, [x9, #192]", "ldp q14, q15, [x9, #224]",
            "ldp q16, q17, [x9, #256]", "ldp q18, q19, [x9, #288]", "ldp q20, q21, [x9, #320]", "ldp q22, q23, [x9, #352]",
            "ldp q24, q25, [x9, #384]", "ldp q26, q27, [x9, #416]", "ldp q28, q29, [x9, #448]", "ldp q30, q31, [x9, #480]",
            "blr x10",
            "stp q0, q1, [x9, #0]", "stp q2, q3, [x9, #32]", "stp q4, q5, [x9, #64]", "stp q6, q7, [x9, #96]",
            "stp q8, q9, [x9, #128]", "stp q10, q11, [x9, #160]", "stp q12, q13, [x9, #192]", "stp q14, q15, [x9, #224]",
            "stp q16, q17, [x9, #256]", "stp q18, q19, [x9, #288]", "stp q20, q21, [x9, #320]", "stp q22, q23, [x9, #352]",
            "stp q24, q25, [x9, #384]", "stp q26, q27, [x9, #416]", "stp q28, q29, [x9, #448]", "stp q30, q31, [x9, #480]",
            "mrs {fpsr_out}, fpsr",
            "mrs {nzcv_out}, nzcv",
            "msr fpcr, {saved}",
            saved = out(reg) _,
            fpcr = in(reg) r.fpcr,
            fpsr_in = in(reg) r.fpsr,
            nzcv_in = in(reg) r.nzcv,
            fpsr_out = lateout(reg) fpsr,
            nzcv_out = lateout(reg) nzcv,
            in("x9") r.v.as_mut_ptr(),
            in("x10") code.address(0),
            inout("x0") r.x[0], inout("x1") r.x[1], inout("x2") r.x[2], inout("x3") r.x[3],
            inout("x4") r.x[4], inout("x5") r.x[5], inout("x6") r.x[6], inout("x7") r.x[7],
            out("x30") _,
            out("v0") _, out("v1") _, out("v2") _, out("v3") _, out("v4") _, out("v5") _, out("v6") _, out("v7") _,
            out("v8") _, out("v9") _, out("v10") _, out("v11") _, out("v12") _, out("v13") _, out("v14") _, out("v15") _,
            out("v16") _, out("v17") _, out("v18") _, out("v19") _, out("v20") _, out("v21") _, out("v22") _, out("v23") _,
            out("v24") _, out("v25") _, out("v26") _, out("v27") _, out("v28") _, out("v29") _, out("v30") _, out("v31") _,
            options(nostack),
        );
    }
    r.fpsr = fpsr;
    r.nzcv = nzcv;
}

fn interpret(cpu: &mut CpuState, mmu: &mut Mmu, guest: &mut Guest, r: &mut Registers) -> Step {
    // EL0, as the host runs them; an exception leaves it at EL1.
    cpu.pstate.el = 0;
    cpu.pstate.sp_sel = false;
    cpu.pc = CODE;
    cpu.x[..8].copy_from_slice(&r.x);
    cpu.fp.v = r.v;
    cpu.fp.fpcr = r.fpcr;
    cpu.fp.fpsr = r.fpsr;
    cpu.pstate.nzcv = (r.nzcv >> 28) as u8;
    let ran = step(cpu, mmu, guest);
    r.x.copy_from_slice(&cpu.x[..8]);
    r.v = cpu.fp.v;
    r.fpsr = cpu.fp.fpsr;
    r.nzcv = u64::from(cpu.pstate.nzcv) << 28;
    ran
}

fn show(before: &Registers, host: &Registers, ours: &Registers, word: u32) -> String {
    let insn = decode(word);
    let mut out = format!("{word:08x} {insn:?}\n  fpcr={:08x} fpsr={:08x} nzcv={:x}\n", before.fpcr, before.fpsr, before.nzcv >> 28);
    let sources = [(word >> 5) & 31, (word >> 16) & 31, (word >> 10) & 31, word & 31];
    for n in sources.iter().collect::<BTreeSet<_>>() {
        out += &format!("  v{n} = {:032x}\n", before.v[*n as usize]);
    }
    for n in 0..32 {
        if host.v[n] != ours.v[n] {
            out += &format!("  v{n}: host {:032x}\n       ours {:032x}\n", host.v[n], ours.v[n]);
        }
    }
    for n in 0..8 {
        if host.x[n] != ours.x[n] {
            out += &format!("  x{n} from {:x}: host {:x}, ours {:x}\n", before.x[n], host.x[n], ours.x[n]);
        }
    }
    if host.fpsr != ours.fpsr {
        out += &format!("  fpsr: host {:08x}, ours {:08x}\n", host.fpsr, ours.fpsr);
    }
    if host.nzcv != ours.nzcv {
        out += &format!("  nzcv: host {:x}, ours {:x}\n", host.nzcv >> 28, ours.nzcv >> 28);
    }
    out
}

#[test]
fn floating_point_and_vectors_match_the_host() {
    let (seed, rounds) = common::run_of("floating point and vectors", 200);
    // The same groups whatever the seed.
    let groups = groups(&mut Random(0x6230));
    let mut code = Code::new();
    common::catch_undefined();
    let mut random = Random(seed);
    let host_memory = common::host_memory(&mut random);
    let mut guest = Guest::new(host_memory.to_vec());
    let mut cpu = CpuState::new(0);
    cpu.sys.cpacr = 3 << 20;
    // 4 KiB pages, a 39-bit space from TTBR0, Normal memory.
    cpu.sys.tcr = 25 | (1 << 23);
    cpu.sys.ttbr0 = TABLE;
    cpu.sys.mair = 0xff;
    cpu.sys.sctlr |= 1;
    let mut mmu = Mmu::new();

    let (mut ran, mut failures, mut left_out) = (0u64, Vec::new(), BTreeSet::new());
    for (name, &word) in &groups {
        let insn = decode(word).expect("grouped words decode");
        if !host_has(insn.feature()) {
            left_out.insert(format!("{:?}", insn.feature()));
            continue;
        }
        let loads_or_stores = memory(&insn);
        let mut random = Random::of(seed, name);
        let rounds = if loads_or_stores { rounds.div_ceil(4) } else { rounds };
        for _ in 0..rounds {
            let word = vary(&mut random, word, name);
            let insn = decode(word).expect("varied words decode");
            code.set(0, &[word, 0xd65f_03c0]); // ret
            guest.words = vec![word];
            let mut before = random.registers(element_bits(&insn));
            if loads_or_stores {
                before.x[1] = DATA + BASE as u64 + random.below(64);
                before.x[2] = random.below(256);
            }
            let mut ours = before.clone();
            let outcome = interpret(&mut cpu, &mut mmu, &mut guest, &mut ours);
            let mut host = before.clone();
            if loads_or_stores {
                // The host's X1 points at the same place in its own copy.
                host.x[1] = host_memory.as_mut_ptr() as u64 + (before.x[1] - DATA);
            }
            take_refused();
            run(&code, &mut host);
            let undefined = take_refused();
            if loads_or_stores {
                host.x[1] = DATA + (host.x[1].wrapping_sub(host_memory.as_ptr() as u64));
            }
            ran += 1;
            let memory_differs =
                loads_or_stores && guest.memory[BASE - 0x1_1000..BASE + 0x1_1000] != host_memory[BASE - 0x1_1000..BASE + 0x1_1000];
            // What the host doesn't have, the interpreter must not either.
            if undefined {
                if !matches!(outcome, Step::Exception(e) if e.syndrome >> 26 == 0) {
                    failures.push(format!("{name}: undefined on the host, {outcome:?} here: {word:08x} {insn:?}\n"));
                    guest.memory.copy_from_slice(host_memory);
                    break;
                }
                continue;
            }
            if outcome != Step::Next
                || host.v != ours.v
                || host.x != ours.x
                || host.fpsr != ours.fpsr
                || host.nzcv & !either(&insn, &before) != ours.nzcv & !either(&insn, &before)
                || memory_differs
            {
                failures.push(format!("{name}: {outcome:?} memory differs: {memory_differs}\n{}", show(&before, &host, &ours, word)));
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
    assert!(groups.len() > 2400, "{}", groups.len());
}
