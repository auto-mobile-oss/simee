//! The comparison with the CPU.

use emu_x86cpu::rflags;
use emu_x86dec::{Insn, Mode};
use simee_emu_x86diff::campaign::{self, Plan};
use simee_emu_x86diff::case::Case;
use simee_emu_x86diff::engine::Engine;
use simee_emu_x86diff::forms::forms;
use simee_emu_x86diff::generate::never_made;
use simee_emu_x86diff::interpreter::{Interpreter, as_amd};
use simee_emu_x86diff::kvm::{Kvm, host_cpu, is_amd};
use simee_emu_x86diff::leeway::{amd_cut, intel_cut, leeway, on_amd};
use simee_emu_x86diff::outcome::{End, Outcome};

use crate::engine::Generated;
use crate::{GROUPS, LEFT, left, other_mode};

fn kvm() -> Option<Kvm> {
    match Kvm::new() {
        Ok(kvm) => Some(kvm),
        Err(e) => {
            assert!(std::env::var_os("EMU_X86DIFF_NEEDS_KVM").is_none(), "{e}");
            eprintln!("skipped: {e}");
            None
        }
    }
}

/// As far as the first instruction that is the interpreter's, or that an AMD CPU reads as another: the guest's is an Intel.
fn cut(case: &Case) -> Option<(usize, &'static str)> {
    if let Some(why) = other_mode(case) {
        return Some((0, why));
    }
    let insns = case.instructions();
    let of = |why: &dyn Fn(&Insn) -> Option<&'static str>| insns.iter().enumerate().find_map(|(n, i)| Some((n, why(i)?)));
    let reads = |i: &emu_x86dec::Insn| {
        let mut bytes = i.bytes().to_vec();
        as_amd(case.mode, &mut bytes);
        (bytes != i.bytes()).then_some("AMD: reads it as another instruction")
    };
    let own = if is_amd() { [amd_cut(case), of(&reads)] } else { [intel_cut(case), None] };
    own.into_iter().chain([of(&left)]).flatten().min_by_key(|(n, _)| *n)
}

/// Compares `cases` of each form and prints the report. Every form was compared, but those listed.
fn compare(cases: u64) {
    if kvm().is_none() {
        return;
    }
    // One by hand, to see that the engine runs anything: add rax, [rcx]; push rax.
    let o = Generated::new().run_one(&"64 user code=48030150 rax=1 rcx=4000 mem=4000:0200000000000000".parse().unwrap());
    assert_eq!((o.end, o.gpr[0], o.gpr[4]), (End::Vector { vector: 3, code: None, address: None }, 3, 0x47f8));
    assert_eq!(o.writes, [(0x47f8, vec![3, 0, 0, 0, 0, 0, 0, 0])]);

    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let plan = Plan { modes: vec![Mode::Bits64], groups: GROUPS.to_vec(), cases, threads, cut, ..Plan::default() };
    let real = || Kvm::new().map(|k| Box::new(k) as Box<dyn Engine>).map_err(|e| e.to_string());
    let generated = || Ok(Box::new(Generated::new()) as Box<dyn Engine>);
    let report = campaign::run(&plan, &real, &generated, if is_amd() { &on_amd } else { &leeway }).expect("both engines");
    println!("{}\n{report}", host_cpu());
    assert!(report.passed());
    // A case that is cut short excuses its form, so ask which were.
    let listed: Vec<&str> = LEFT.split_whitespace().collect();
    let excused = |name: &str| {
        let form = forms(Mode::Bits64).keys().find(|f| format!("{f:?}") == name).copied().expect("a form");
        // PREFETCHW with a register is undefined there.
        let undefined = is_amd() && name.starts_with("Reservednop") && name.ends_with("_0F0D");
        undefined || listed.contains(&name) || never_made(Mode::Bits64, form).is_some()
    };
    let names = report.never.iter().map(|line| line.split(' ').next().unwrap_or_default());
    let more: Vec<&str> = names.filter(|name| !excused(name)).collect();
    assert!(more.is_empty(), "nothing compared of {more:?}");
}

/// F3 90 with REX.B: `pause` to Intel's CPUs, `xchg r8, rax` to AMD's. The guest's CPU is an Intel, so the decoder says
/// `pause` on both: the interpreter runs it as one, and the generator leaves it to the interpreter.
#[test]
fn f3_90_with_rex_b_is_a_pause_as_on_intel() {
    let Some(mut kvm) = kvm() else { return };
    for code in ["f34190", "f34990"] {
        let case: Case = format!("64 user code={code} rax=1 r8=2").parse().unwrap();
        let real = kvm.run_one(&case);
        println!("{}: {code} leaves rax {} and r8 {}", host_cpu(), real.gpr[0], real.gpr[8]);
        assert_eq!((real.gpr[0], real.gpr[8]), if is_amd() { (2, 1) } else { (1, 2) }, "{code}");
        let ours = Interpreter::new(40).run_one(&case);
        assert_eq!((ours.end, ours.gpr[0], ours.gpr[8]), (real.end, 1, 2), "{code}");
        assert_eq!(Generated::new().run_one(&case).end, End::Unsupported("no generated code for Pause".into()), "{code}");
    }
}

/// An x87 exception that waits is raised by the MMX instructions, one that uses XMM registers as well among them. Whether by
/// a conversion from memory, which touches no MM register, is what the manual says of `cvtpi2pd` alone (SDM 2A); and what
/// comes first of it, an operand that isn't aligned and a page that is missing.
#[test]
fn an_x87_exception_that_waits_is_raised_where_the_cpu_raises_it() {
    let Some(mut kvm) = kvm() else { return };
    println!("{}", host_cpu());
    let (mut generated, mut interpreter) = (Generated::new(), Interpreter::new(40).on_amd(is_amd()));
    let codes = [
        ("cvtpi2ps xmm0, [rbx]", "0f2a03"),
        ("cvtpi2pd xmm0, [rbx]", "660f2a03"),
        ("cvtpi2ps xmm0, mm1", "0f2ac1"),
        ("cvtpi2pd xmm0, mm1", "660f2ac1"),
        ("cvtps2pi mm0, [rbx]", "0f2d03"),
        ("movq mm0, [rbx]", "0f6f03"),
        ("movq2dq xmm0, mm1", "f30fd6c1"),
        ("movdq2q mm0, xmm1", "f20fd6c1"),
        ("movaps xmm0, [rbx]", "0f2803"),
        ("fld dword ptr [rbx]", "d903"),
    ];
    let mut wrong = Vec::new();
    for (name, code) in codes {
        // Data, not aligned, and where nothing is.
        for at in ["4000", "4004", "40000000", "40000004"] {
            for waits in ["", " fcw=7b03 fsw=8480"] {
                let case: Case =
                    format!("64 user code={code} rbx={at} mem=4000:0100000002000000030000000400000005000000{waits}").parse().unwrap();
                let real = kvm.run_one(&case);
                let own = [generated.run_one(&case), interpreter.run_one(&case)];
                println!("{name} at {at}{waits}: {:?}", real.end);
                for (engine, own) in ["generated code", "the interpreter"].iter().zip(own) {
                    let tag = |o: &Outcome| (o.end.clone(), o.fpu.0[..5].to_vec(), o.fpu.0[160..176].to_vec());
                    if tag(&own) != tag(&real) {
                        wrong.push(format!("{name} at {at}{waits}: {:x?} by {engine}, not {:x?}", tag(&own), tag(&real)));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// What a compare leaves in the flags when its exception isn't masked, behind flags that the check of a memory access took from
/// the host. `fcomi` and its kind set none by the manual (SDM 2A, FCOMI); a Xeon 8573C and an EPYC 9V74 set them as if it were
/// masked. `comisd` and `ucomisd` fault, with the flags as they were.
#[test]
fn a_compare_whose_exception_is_not_masked_has_the_cpus_flags() {
    let Some(mut kvm) = kvm() else { return };
    println!("{}", host_cpu());
    let (mut generated, mut interpreter) = (Generated::new(), Interpreter::new(40).on_amd(is_amd()));
    let (nan, one, tiny) = ("00000000000000c0ff7f", "0000000000000080ff3f", "01000000000000000000");
    let x87 = [("fcomi", "dbf1"), ("fcomip", "dff1"), ("fucomi", "dbe9"), ("fucomip", "dfe9")];
    let sse = [("comisd", "660f2fc1"), ("ucomisd", "660f2ec1")];
    let mut operands = Vec::new();
    for (what, st0) in [("a NaN", nan), ("1", one), ("a denormal", tiny)] {
        // All masked, #I not, #D not.
        operands.extend(["7f03", "7e03", "7d03"].map(|fcw| (what, format!("fcw={fcw} ftw=03 st0={st0} st1={one}"))));
    }
    operands.extend(["7f03", "7e03"].map(|fcw| ("nothing", format!("fcw={fcw}"))));
    // A signaling NaN and a quiet one.
    let nans = ["010000000000f07f", "000000000000f87f"];
    let doubles: Vec<_> = nans
        .iter()
        .flat_map(|n| ["801f0000", "001f0000"].map(|mxcsr| ("a NaN", format!("mxcsr={mxcsr} xmm0={n}0000000000000000"))))
        .collect();
    let (mut wrong, mut seen) = (Vec::new(), 0);
    for (compares, operands) in [(&x87[..], &operands), (&sse[..], &doubles)] {
        for (name, code) in compares {
            for (what, state) in operands {
                // cmp rax, rbx; sbb rax, rbx, whose flags no register gives again: both set CF, and leave none undefined.
                // Then mov rcx, [rdx]; the compare; jc over 2 bytes.
                for flags in ["4839d8", "4819d8"] {
                    let case = format!("64 user code={flags}488b0a{code}720231c9 rax=1 rbx=2 rdx=4000 mem=4000:0700000000000000 {state}");
                    let case: Case = case.parse().unwrap();
                    let real = kvm.run_one(&case);
                    // RF is set in the frame of a fault, which these engines don't make.
                    let tag = |o: &Outcome| (o.end.clone(), o.rip, o.rflags & !rflags::RF, o.gpr[1], o.fpu.0[2..5].to_vec());
                    let waits = real.fpu.0[2] & 0x80 != 0;
                    seen += u32::from(waits);
                    println!("{name} of {what}, {flags}: {:?}, flags {:x}, an exception waits: {waits}", real.end, real.rflags);
                    for (engine, own) in [("generated code", generated.run_one(&case)), ("the interpreter", interpreter.run_one(&case))] {
                        if tag(&own) != tag(&real) {
                            wrong.push(format!("{case}: {:x?} by {engine}, not {:x?}", tag(&own), tag(&real)));
                        }
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert!(seen > 0, "no exception waited");
}

#[test]
fn generated_code_agrees_with_the_cpu() {
    compare(std::env::var("EMU_X86DIFF_CASES").ok().and_then(|n| n.parse().ok()).unwrap_or(100));
}

#[test]
#[ignore = "a longer comparison, whose report says how fast it goes"]
fn speed_of_a_long_comparison() {
    f3_90_with_rex_b_is_a_pause_as_on_intel();
    compare(2_000);
}
