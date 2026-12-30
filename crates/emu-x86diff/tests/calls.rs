//! What the manuals leave open or CPUs do otherwise about SYSCALL and SYSRET: when the #DB comes for RFLAGS.TF, and which selectors
//! they load. The guest's CPU is one of Intel's, and so the interpreter does as those should, on every host. A real CPU is asked on
//! x86-64 Linux with `/dev/kvm`; where there is none that test says so and passes, unless `EMU_X86DIFF_NEEDS_KVM` is set.
//!
//! EPYC 7763 and 9V74 did all that is here for AMD's. None of Intel's had been asked when this was written: their selectors are from
//! the manual, and that their steps are as AMD's is an assumption. On an Intel host the last test decides it: where it fails, change
//! `turn` and these tables to what it printed.
//!
//! LSTAR is 1100H, where a case may have code; `int3` is all around it, and ends a case behind itself.
#![allow(clippy::expect_used, clippy::panic)]

use emu_x86cpu::vector::{BP, DB};
use simee_emu_x86diff::case::{CR0, Case, STACK};
use simee_emu_x86diff::layout::selector;
use simee_emu_x86diff::outcome::{End, Outcome};

/// `int3` or `#DB`, and the RIP in its frame.
type Stop = (u8, u64);
/// The RIP and the flags that an `iretq` at the start loads.
type Frame = Option<(u64, u64)>;
/// A call or a return, the RIP behind the `int3` it ends at, and CS and SS then on Intel's CPUs and on AMD's.
type Call = (&'static str, Case, u64, [u16; 2], [u16; 2]);

/// What each step comes to. An IRET or a POPF that loads TF has its trap after the next instruction (SDM 3B
/// 20.3.1.4: "The processor will not generate this exception after the instruction that sets the TF flag"). A SYSRET has it at once,
/// of which neither that section nor its own page (SDM 2B) says anything.
const STEPS: [(&str, &str, Frame, Stop); 12] = [
    ("nop with TF", "64 user code=9090 flags=302", None, (DB, 0x1401)),
    ("iretq loads TF", "64 kernel code=48cf9090", Some((0x1402, 0x302)), (DB, 0x1403)),
    ("iretq with TF loads none", "64 kernel code=48cf9090 flags=302", Some((0x1402, 0x202)), (DB, 0x1402)),
    ("sysretq loads TF", "64 kernel code=480f079090 rcx=1403 r11=302", None, (DB, 0x1403)),
    ("sysretq with TF loads it", "64 kernel code=480f079090 flags=302 rcx=1403 r11=302", None, (DB, 0x1403)),
    ("sysretq with TF loads none", "64 kernel code=480f079090 flags=302 rcx=1403 r11=202", None, (BP, 0x1406)),
    ("sysretl loads TF", "64 kernel code=0f079090 rcx=1402 r11=302", None, (DB, 0x1402)),
    ("sysretl with TF loads none", "64 kernel code=0f079090 flags=302 rcx=1402 r11=202", None, (BP, 0x1405)),
    ("syscall with TF, which FMASK has", "64 user code=0f05 flags=302", None, (BP, 0x1101)),
    ("the same in the kernel", "64 kernel code=0f05 flags=302", None, (BP, 0x1101)),
    // wrmsr to FMASK; popfq with TF; syscall; at LSTAR nop; nop
    (
        "syscall with TF, which FMASK leaves",
        "64 kernel at=10fb code=0f309d0f059090 rcx=c0000084 mem=4800:0203000000000000",
        None,
        (DB, 0x1100),
    ),
    // wrmsr to FMASK; iretq with TF to the user's syscall; at LSTAR nop; nop
    ("the same from the user", "64 kernel at=10fa code=0f3048cf0f059090 rcx=c0000084", Some((0x10fe, 0x302)), (DB, 0x1100)),
];

/// The case, with a frame at RSP that leads to the user's 64-bit code.
fn case(text: &str, frame: Frame) -> Case {
    let mut case: Case = text.parse().expect("a case");
    if let Some((rip, flags)) = frame {
        let words = [rip, selector::USER_64.into(), flags, STACK + 0x100, selector::USER_DATA.into()];
        case.memory.push((STACK, words.iter().flat_map(|w: &u64| w.to_le_bytes()).collect()));
    }
    case
}

/// With these RPLs in both selectors of STAR (8 for SYSCALL and 20H for SYSRET): what each loads. SYSCALL leaves the RPL in SS
/// on both. SYSRET makes it 3 in SS on Intel's (SDM 2B), and leaves it on AMD's: the guest gets Intel's.
fn selectors(rpl: u16) -> [Call; 3] {
    let star = u64::from(0x20 | rpl) << 16 | u64::from(8 | rpl);
    let with = |text: &str, frame| case(&format!("{text} rcx=c0000081 rdx={star:x}"), frame);
    [
        // wrmsr to STAR; iretq to the user's syscall; at LSTAR mov rax, cr0, which only CPL 0 may
        ("syscall", with("64 kernel at=10fa code=0f3048cf0f050f20c0", Some((0x10fe, 0x202))), 0x1104, [8, 0x10 | rpl], [8, 0x10 | rpl]),
        // wrmsr; mov rcx, rsi; sysretq
        ("sysretq", with("64 kernel code=0f304889f1480f07 rsi=1408 r11=202", None), 0x1409, [0x33, 0x2b], [0x33, 0x28 | rpl]),
        // wrmsr; mov rcx, rsi; sysretl
        ("sysretl", with("64 kernel code=0f304889f10f07 rsi=1407 r11=202", None), 0x1408, [0x23, 0x2b], [0x23, 0x28 | rpl]),
    ]
}

/// Asks `run` for each case, prints what it did, and fails if any of it is something else.
fn asks(amd: bool, bs: bool, mut run: impl FnMut(&Case) -> Outcome) {
    let mut wrong = Vec::new();
    for (what, text, frame, want) in STEPS {
        let o = run(&case(text, frame));
        let single = o.system.as_ref().map(|s| s.dr[4] >> 14 & 1 != 0);
        let End::Vector { vector, .. } = o.end else { panic!("{what}: {o}") };
        let line = format!("{what}: vector {vector} at {:x}, DR6.BS {single:?}", o.rip);
        println!("{line}");
        if (vector, o.rip) != want || o.emulated || bs && single != Some(vector == DB) {
            wrong.push(line);
        }
    }
    for rpl in 0..4 {
        for (what, case, end, intel, amds) in selectors(rpl) {
            let o = run(&case);
            let got = [o.selectors[1], o.selectors[2]];
            let line = format!("{what} with RPL {rpl} in STAR: cs {:x}, ss {:x}; {:?} at {:x}", got[0], got[1], o.end, o.rip);
            println!("{line}");
            let ended = matches!(o.end, End::Vector { vector: BP, .. }) && o.rip == end && (what != "syscall" || o.gpr[0] == CR0);
            if !ended || o.emulated || got != if amd { amds } else { intel } {
                wrong.push(line);
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn the_interpreter_does_what_an_intel_cpu_should() {
    let mut interpreter = simee_emu_x86diff::interpreter::Interpreter::new(40);
    // Its DR6 is the interpreter's own tests' to look at.
    asks(false, false, |case| interpreter.run_from(case, |_| {}));
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn a_real_cpu_does_so() {
    use simee_emu_x86diff::kvm::{Kvm, host_cpu, is_amd};
    let mut kvm = match Kvm::new() {
        Ok(kvm) => kvm,
        Err(e) if std::env::var_os("EMU_X86DIFF_NEEDS_KVM").is_none() => {
            eprintln!("skipped: {e}");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    println!("{}", host_cpu());
    asks(is_amd(), true, |case| kvm.alone(case).0);
}
