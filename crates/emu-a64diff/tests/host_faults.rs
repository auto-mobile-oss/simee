//! Accesses that memory refuses, on the host's CPU and on the interpreter from the same state and
//! memory (`simee_emu_a64diff::corpus::faults`): pages that aren't mapped or may only be read,
//! accesses across them, misaligned accesses, an SP base. Both have to refuse the same accesses
//! with the same address, direction and kind, and leave the registers as they were.
//!
//! The host runs the words (`common::executor::Host`) with the signals they cause caught; what the
//! kernel says of a fault (its syndrome) is what is compared, so a host whose kernel doesn't pass
//! it on compares the signal and its code.
//!
//! Also here, because they reach the same signals: `BRK`, what EL0 may not run, a misaligned
//! exclusive and a misaligned SP, and the one system register EL0 can write, `TPIDR_EL0`.
//!
//! Not compared: `SVC` (it reaches the host's kernel), `WFI` and `WFE` (the kernel decides whether
//! EL0 may run them), the counters and ID registers (each CPU's own).
//!
//! `A64DIFF_ROUNDS` sets the runs for each group (default 40).
#![cfg(all(target_arch = "aarch64", unix))]
#![allow(unsafe_code)]

mod common;

use common::executor::Host;
use common::host_has;
use simee_emu_a64diff::corpus::{faults, stack};
use simee_emu_a64diff::{Allowed, DATA, Executor, Interpreter, Outcome, Random, Refusal, State, compare, run_of};

#[test]
fn refused_accesses_match_the_host() {
    let (seed, rounds) = run_of("refused accesses", 40);
    let report = faults::compare_all(&mut Host::new(), &mut Interpreter::new(), seed, rounds, &host_has);
    println!("A64DIFF_SEED={seed}: {} groups, {} accesses compared", report.groups, report.compared);
    report.assert_clean(seed, rounds);
    assert!(report.groups > 600, "{}", report.groups);
}

/// A case of one or more words from `state`, on memory that is read and write everywhere, or as
/// `faults::layout` says.
fn both(words: &[u32], state: &State, interpreter: &mut Interpreter) -> (Outcome, Option<String>) {
    run_both(words, state, interpreter, true)
}

fn run_both(words: &[u32], state: &State, interpreter: &mut Interpreter, writable: bool) -> (Outcome, Option<String>) {
    let mut random = Random(5);
    let mut image = faults::image(&mut random);
    if writable {
        image.access.fill(simee_emu_a64diff::Access::ReadWrite);
    }
    let mut host = Host::new();
    let first = simee_emu_a64diff::Executor::run(&mut host, words, state, &mut image.clone()).outcome;
    (first, compare(&mut host, interpreter, words, state, &image, &Allowed::default()))
}

#[test]
fn a_misaligned_exclusive_is_an_alignment_fault_on_both() {
    let (seed, rounds) = run_of("misaligned exclusives", 20);
    let mut random = Random(seed);
    let mut failures = String::new();
    // LDXR and LDAXR of 2 to 8 bytes, and LDXP and LDAXP of 8 and 16:
    // size in 31:30, a pair in bit 21, o0 in bit 15; Rt is X3, Rn X1.
    for size in 0..4u32 {
        for pair in [false, true] {
            // A store-exclusive whose monitor is open may fail instead of faulting: the architecture lets the CPU choose.
            for load in [true] {
                for o0 in [0u32, 1] {
                    // A byte is always aligned.
                    if size == 0 || pair && size < 2 {
                        continue;
                    }
                    let bytes = (1u64 << size) << u32::from(pair);
                    let word = (size << 30)
                        | (u32::from(pair) << 21)
                        | (u32::from(load) << 22)
                        | (o0 << 15)
                        | 0x0800_0000
                        | (if load { 0x001f_0000 } else { 0 })
                        | (if pair { 4 << 10 } else { 0x1f << 10 })
                        | (1 << 5)
                        | 3;
                    for _ in 0..rounds {
                        let mut state = State::new();
                        state.x = core::array::from_fn(|_| random.value());
                        // A misaligned address that crosses a 16-byte granule, so that a CPU with FEAT_LSE2
                        // (which lets the rest through) refuses it too, in a page that is there.
                        state.x[1] = DATA + 0x2_0000 + 16 * (1 + random.below(8)) - 1 - random.below(bytes - 1);
                        let (host, difference) = both(&[word], &state, &mut Interpreter::new());
                        if !matches!(host, Outcome::Fault { why: Refusal::Alignment, .. }) {
                            failures += &format!("{word:08x}: the host said {host:?} at {:x}\n", state.x[1]);
                        }
                        if let Some(difference) = difference {
                            failures += &format!("{word:08x}: {difference}\n");
                        }
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "A64DIFF_SEED={seed}: {failures}");
}

#[test]
fn breakpoints_and_what_el0_may_not_run_match_the_host() {
    let mut failures = String::new();
    let mut words = vec![0xd420_0000u32, 0xd43f_ffe0, 0xd420_1a40]; // brk #0, #0xffff, #0xd2
    // hlt #0, dcps1, dcps2, dcps3, udf #0 and #0xffff.
    words.extend([0xd440_0000, 0xd4a0_0001, 0xd4a0_0002, 0xd4a0_0003, 0x0000_0000, 0x0000_ffff]);
    for word in words {
        let mut state = State::new();
        state.x[1] = DATA + 0x2_0000;
        let (host, difference) = both(&[word], &state, &mut Interpreter::new());
        if let Some(difference) = difference {
            failures += &format!("{word:08x}: the host said {host:?}\n{difference}\n");
        }
    }
    assert!(failures.is_empty(), "{failures}");
}

#[test]
fn a_misaligned_stack_pointer_is_refused_as_the_host_refuses_it() {
    // ldr x0, [sp], str x0, [sp, #8], ldp x0, x2, [sp], ldr q0, [sp] and ld1 {v0.16b}, [sp].
    let words = [0xf940_03e0u32, 0xf900_07e0, 0xa940_0be0, 0x3dc0_03e0, 0x4c40_73e0];
    let mut state = State::new();
    state.sp = DATA + 0x2_0000 + 8;
    let mut failures = String::new();
    for word in words {
        let (host, _) = both(&[word], &state, &mut Interpreter::new());
        // The kernel may or may not check the alignment of an SP base (SCTLR_EL1.SA0).
        let mut interpreter = Interpreter::new();
        interpreter.sctlr = if matches!(host, Outcome::Trap { class: 0x26, .. }) { 1 << 4 } else { 0 };
        if let (_, Some(difference)) = both(&[word], &state, &mut interpreter) {
            failures += &format!("{word:08x}: the host said {host:?}\n{difference}\n");
        }
    }
    println!("{failures}");
    assert!(failures.is_empty(), "{failures}");
}

#[test]
fn the_thread_pointer_reads_back_what_was_written() {
    // mrs x4, tpidr_el0; msr tpidr_el0, x3; mrs x0, tpidr_el0; msr tpidr_el0, x4; mov x4, xzr.
    // The thread pointer is the host's thread local storage, so it is put back, and X4 cleared.
    let words = [0xd53b_d044u32, 0xd51b_d043, 0xd53b_d040, 0xd51b_d044, 0xaa1f_03e4];
    let mut random = Random(9);
    for _ in 0..20 {
        let mut state = State::new();
        state.x = core::array::from_fn(|_| random.value());
        state.x[1] = DATA + 0x2_0000;
        let (host, difference) = both(&words, &state, &mut Interpreter::new());
        assert_eq!(host, Outcome::Done);
        assert_eq!(difference, None);
    }
}

#[test]
fn a_store_exclusive_to_a_read_only_page_faults_after_its_load_ran() {
    let (seed, rounds) = run_of("exclusives on a read only page", 20);
    let mut random = Random(seed);
    let mut failures = String::new();
    // LDXR then STXR, and LDXP then STXP, as in `host_flow.rs`: Rs is W0, Rt X3 (and X4) loaded and X5 (and X6) stored.
    for size in 0..4u32 {
        for pair in [false, true] {
            if pair && size < 2 {
                continue;
            }
            let bytes = (1u64 << size) << u32::from(pair);
            let rt2 = |r: u32| if pair { r } else { 31 };
            let load = 0x085f_0000 | (size << 30) | (u32::from(pair) << 21) | (rt2(4) << 10) | (1 << 5) | 3;
            let store = 0x0800_0000 | (size << 30) | (u32::from(pair) << 21) | (rt2(6) << 10) | (1 << 5) | 5;
            for _ in 0..rounds {
                let mut state = State::new();
                state.x = core::array::from_fn(|_| random.value());
                // Aligned, in block 8, the one that may only be read.
                state.x[1] = DATA + 8 * faults::BLOCK as u64 + 16 * random.below(8) + bytes * random.below(16 / bytes);
                let (host, difference) = run_both(&[load, store], &state, &mut Interpreter::new(), false);
                if !matches!(host, Outcome::Fault { write: true, why: Refusal::Denied, .. }) {
                    failures += &format!("{load:08x} {store:08x}: the host said {host:?} at {:x}\n", state.x[1]);
                }
                if let Some(difference) = difference {
                    failures += &format!("{difference}\n");
                }
            }
        }
    }
    assert!(failures.is_empty(), "A64DIFF_SEED={seed}: {failures}");
}

#[test]
fn cache_maintenance_by_address_on_pages_that_refuse_it_matches_the_host() {
    // dc zva, dc cvac, dc cvau, dc civac and ic ivau, all of X1.
    let words = [0xd50b_7421u32, 0xd50b_7a21, 0xd50b_7b21, 0xd50b_7e21, 0xd50b_7521];
    let (seed, rounds) = run_of("cache maintenance on refused pages", 20);
    let mut random = Random(seed);
    let mut failures = String::new();
    let mut unchecked = 0;
    let zva: u64;
    // SAFETY: reads a register EL0 may read.
    unsafe { core::arch::asm!("mrs {}, dczid_el0", out(reg) zva, options(nomem, nostack)) };
    // Linux lets EL0 read CTR_EL0; macOS isn't known to, and Apple's CPUs refuse these like the interpreter.
    #[cfg(target_os = "linux")]
    let ctr: u64 = {
        let ctr: u64;
        // SAFETY: reads a register Linux lets EL0 read.
        unsafe { core::arch::asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack)) };
        ctr
    };
    #[cfg(not(target_os = "linux"))]
    let ctr = 0u64;
    for word in words {
        // With CTR_EL0.IDC the host's `DC CVAU`, and with DIC its `IC IVAU`, ask for nothing, and a CPU
        // may not check the page either.
        if (word == 0xd50b_7b21 && ctr & (1 << 28) != 0) || (word == 0xd50b_7521 && ctr & (1 << 29) != 0) {
            println!("left out: {word:08x}, the host's CTR_EL0 ({ctr:#x}) needs no maintenance for it");
            continue;
        }
        // The host's block is its own; the CPU offered has 64 bytes.
        if word == 0xd50b_7421 && zva & 0x1f != emu_a64cpu::id::DCZID & 0x1f {
            println!("left out: dc zva, the host's block differs");
            continue;
        }
        for block in [5u64, 6, 7, 8, 9, 10, 11] {
            for _ in 0..rounds {
                let mut state = State::new();
                state.x[1] = DATA + block * faults::BLOCK as u64 + random.below(faults::BLOCK as u64);
                let image = faults::image(&mut Random(3));
                let mut host = Host::new();
                let mut interpreter = Interpreter::new();
                // A CPU may not check what a cache maintenance instruction reaches (Neoverse's `DC CVAC`
                // doesn't fault on a page that isn't there, Apple's does): if it didn't, the interpreter
                // may have. What the CPU refuses, and what it does with a page that is there, is compared.
                let ours = Executor::run(&mut interpreter, &[word], &state, &mut image.clone()).outcome;
                let theirs = Executor::run(&mut host, &[word], &state, &mut image.clone()).outcome;
                if theirs == Outcome::Done && matches!(ours, Outcome::Fault { .. }) {
                    unchecked += 1;
                    continue;
                }
                let found = compare(&mut host, &mut interpreter, &[word], &state, &image, &Allowed::default());
                if let Some(difference) = found {
                    failures += &format!("block {block}: {difference}\n");
                    break;
                }
            }
        }
    }
    println!("{unchecked} accesses the host didn't refuse, which it needn't");
    assert!(failures.is_empty(), "A64DIFF_SEED={seed}: {failures}");
}

#[test]
fn stack_pointer_operands_match_the_host() {
    let (seed, rounds) = run_of("stack pointer operands", 200);
    let report = stack::compare_all(&mut Host::new(), &mut Interpreter::new(), seed, rounds, &host_has);
    println!("A64DIFF_SEED={seed}: {} groups, {} instructions compared", report.groups, report.compared);
    report.assert_clean(seed, rounds);
    assert!(report.groups > 40, "{}", report.groups);
}
