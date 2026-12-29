//! The comparison with the CPU.

use emu_x86cpu::rflags;
use emu_x86dec::{Insn, Mode};
use simee_emu_x86diff::campaign::{self, Plan};
use simee_emu_x86diff::case::Case;
use simee_emu_x86diff::compare::{Difference, compare as differences};
use simee_emu_x86diff::engine::Engine;
use simee_emu_x86diff::forms::forms;
use simee_emu_x86diff::generate::never_made;
use simee_emu_x86diff::interpreter::{Interpreter, as_amd};
use simee_emu_x86diff::kvm::{Kvm, host_cpu, is_amd};
use simee_emu_x86diff::layout;
use simee_emu_x86diff::leeway::{amd_cut, intel_cut, leeway, on_amd};
use simee_emu_x86diff::outcome::{End, Outcome};
use simee_emu_x86diff::rng::Rng;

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

/// A number from the environment: the nightly run asks for more cases, and for other ones each night.
fn asked(name: &str, otherwise: u64) -> u64 {
    std::env::var(name).map_or(otherwise, |n| n.parse().unwrap_or_else(|e| panic!("{name}={n}: {e}")))
}

fn cases_asked() -> u64 {
    asked("EMU_X86DIFF_CASES", 100)
}

fn seed_asked() -> u64 {
    asked("EMU_X86DIFF_SEED", 1)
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
    let seed = seed_asked();
    let plan = Plan { modes: vec![Mode::Bits64], groups: GROUPS.to_vec(), cases, seed, threads, cut, ..Plan::default() };
    let real = || Kvm::new().map(|k| Box::new(k) as Box<dyn Engine>).map_err(|e| e.to_string());
    let generated = || Ok(Box::new(Generated::new()) as Box<dyn Engine>);
    let report = campaign::run(&plan, &real, &generated, if is_amd() { &on_amd } else { &leeway }).expect("both engines");
    println!("{}, EMU_X86DIFF_SEED={seed}\n{report}", host_cpu());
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
                    let tag = |o: &Outcome| (o.end.clone(), o.rip, o.rflags, o.gpr[1], o.fpu.0[2..5].to_vec());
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

/// What a store to memory writes, which decides what it can raise.
#[derive(Clone, Copy, PartialEq)]
enum Stores {
    /// `fst` and `fstp` to 32 or 64 bits.
    Float,
    Integer,
    /// `fstp` to 80 bits, which raises nothing but for an empty register.
    Extended,
    Bcd,
    /// An MM register.
    Mmx,
    /// The same, byte by byte: it has marked every register as in use by the time it faults.
    Masked,
    /// An XMM register, which has nothing to do with the x87.
    Xmm,
}

/// What an AMD CPU did in its own way. An Intel CPU has to agree without it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Own {
    /// It looks for the page of an x87 store that an unmasked exception holds back. The manuals say only that nothing is
    /// stored (SDM 1, 8.5.1, 8.5.4 and 8.5.5).
    ChecksAHeldStore,
    /// A fault of an MMX store leaves TOP and the tags as they were, as a fault leaves everything else (SDM 3A 6.5). Not
    /// that of a `maskmovq`: an EPYC 7763 and a 9V74 have set both by then, as Intel's do.
    KeepsTheTop,
}

/// Stores to a page that can be written, one that can only be read and one that isn't there: which of them fault, and what is
/// left of the x87's state. The CPU has to do what is written here for its maker, and the engines what an Intel CPU does.
#[test]
fn a_store_faults_unless_an_exception_holds_it_back() {
    const FLOAT: Stores = Stores::Float;
    const INTEGER: Stores = Stores::Integer;
    let Some(mut kvm) = kvm() else { return };
    println!("{}", host_cpu());
    let amd = is_amd();
    let (mut generated, mut interpreter) = (Generated::new(), Interpreter::new(40).on_amd(amd));
    let x87 = [
        ("fst dword ptr [rbx]", "d913", FLOAT),
        ("fst qword ptr [rbx]", "dd13", FLOAT),
        ("fstp dword ptr [rbx]", "d91b", FLOAT),
        ("fstp qword ptr [rbx]", "dd1b", FLOAT),
        ("fstp tbyte ptr [rbx]", "db3b", Stores::Extended),
        ("fist word ptr [rbx]", "df13", INTEGER),
        ("fist dword ptr [rbx]", "db13", INTEGER),
        ("fistp word ptr [rbx]", "df1b", INTEGER),
        ("fistp dword ptr [rbx]", "db1b", INTEGER),
        ("fistp qword ptr [rbx]", "df3b", INTEGER),
        ("fisttp word ptr [rbx]", "df0b", INTEGER),
        ("fisttp dword ptr [rbx]", "db0b", INTEGER),
        ("fisttp qword ptr [rbx]", "dd0b", INTEGER),
        ("fbstp [rbx]", "df33", Stores::Bcd),
    ];
    // One and a half and a bit, which only 80 bits hold; the largest power of 2; the smallest; a signaling NaN.
    let (inexact, huge, tiny, nan) = ("01000000000000c0ff3f", "0000000000000080fe7f", "00000000000000800100", "0100000000000080ff7f");
    // The control word, the tags and ST(0), and whether the store then is held back.
    type Holds = fn(Stores) -> bool;
    let none: Holds = |_| false;
    let states: [(&str, &str, &str, &str, Holds); 11] = [
        ("masked", "7f03", "ff", inexact, none),
        ("masked, empty", "7f03", "00", inexact, none),
        ("masked, too large", "7f03", "ff", huge, none),
        ("masked, tiny", "7f03", "ff", tiny, none),
        ("masked, a NaN", "7f03", "ff", nan, none),
        ("#IS", "7e03", "00", inexact, |_| true),
        ("#IA, a NaN", "7e03", "ff", nan, |s| s != Stores::Extended),
        ("#IA, too large", "7e03", "ff", huge, |s| matches!(s, Stores::Integer | Stores::Bcd)),
        ("#O", "7703", "ff", huge, |s| s == Stores::Float),
        ("#U", "6f03", "ff", tiny, |s| s == Stores::Float),
        // Raised by the next instruction, and stored (SDM 1, 8.5.6).
        ("#P", "5f03", "ff", inexact, none),
    ];
    let mut cases = Vec::new();
    for (name, code, stores) in x87 {
        for (state, fcw, ftw, st0, holds) in states {
            cases.push((format!("{name}, {state}"), stores, holds(stores), format!("code={code} fcw={fcw} ftw={ftw} st0={st0}")));
        }
    }
    // TOP is 6, so that ST(2) is MM0, ST(3) MM1. Two registers are empty.
    for (name, code, stores) in [
        ("movd [rbx], mm0", "0f7e03", Stores::Mmx),
        ("movq [rbx], mm0, as movd", "480f7e03", Stores::Mmx),
        ("movq [rbx], mm0", "0f7f03", Stores::Mmx),
        ("movntq [rbx], mm0", "0fe703", Stores::Mmx),
        ("maskmovq mm0, mm1", "0ff7c1", Stores::Masked),
        ("pextrw [rbx], xmm0, 1", "660f3a150301", Stores::Xmm),
        ("movq [rbx], xmm0", "660fd603", Stores::Xmm),
    ] {
        let registers = "fsw=0030 ftw=7e st2=1122334455667788ffff st3=8080808080808080ffff xmm0=0102030405060708090a0b0c0d0e0f10";
        cases.push((name.to_string(), stores, false, format!("code={code} {registers}")));
    }

    let mut wrong = Vec::new();
    let top = |o: &Outcome| o.fpu.0[3] >> 3 & 7;
    let pending = |o: &Outcome| o.fpu.0[2] & 0x80 != 0;
    // A register by its number, not by where TOP has it.
    let mm = |o: &Outcome, n: u8| o.fpu.0[32 + 16 * usize::from((n + 8 - top(o)) % 8)..][..10].to_vec();
    for (name, stores, held, fields) in &cases {
        for (page, code) in [(0x4000, None), (0x6000, Some(7)), (0x7000, Some(6))] {
            let case: Case = format!("64 user rbx={page:x} rdi={page:x} {fields}").parse().unwrap();
            let real = kvm.run_one(&case);
            println!("{name} at {page:x}: {:x?} fsw {:02x}{:02x} ftw {:02x}", real.end, real.fpu.0[3], real.fpu.0[2], real.fpu.0[4]);

            // What this maker's CPU is known to do.
            let faults = code.is_some();
            let own = match stores {
                _ if !amd || !faults => None,
                Stores::Mmx => Some(Own::KeepsTheTop),
                _ if *held => Some(Own::ChecksAHeldStore),
                _ => None,
            };
            let raises = code.filter(|_| !held || own == Some(Own::ChecksAHeldStore));
            let end = match raises {
                Some(_) => End::Vector { vector: 14, code: raises, address: Some(page) },
                None => End::Vector { vector: 3, code: None, address: None },
            };
            let mut is = |what: &str, is: bool| {
                if !is {
                    wrong.push(format!(
                        "{name} at {page:x}: the CPU's {what} isn't as expected: {:x?}, {:02x?}",
                        real.end,
                        &real.fpu.0[..5]
                    ));
                }
            };
            is("end", real.end == end);
            is("pending exception", pending(&real) == (raises.is_none() && (*held || name.contains("#P") && *stores != Stores::Extended)));
            match stores {
                Stores::Mmx | Stores::Masked => {
                    is("TOP", top(&real) == if own.is_some() { 6 } else { 0 });
                    let used = !faults || *stores == Stores::Masked;
                    is("tags", real.fpu.0[4] == if used { 0xff } else { 0x7e });
                }
                Stores::Xmm => is("x87", (top(&real), real.fpu.0[4]) == (6, 0x7e)),
                _ => {}
            }

            let mut engines = vec![("the interpreter", interpreter.run_one(&case))];
            if case.instructions().iter().all(|i| left(i).is_none()) {
                engines.push(("generated code", generated.run_one(&case)));
            }
            for (engine, ours) in engines {
                let mut all = differences(&case, &real, &ours);
                match own {
                    // It went on, with the exception that the next instruction raises.
                    Some(Own::ChecksAHeldStore) if ours.end == (End::Vector { vector: 3, code: None, address: None }) && pending(&ours) => {
                        all.clear();
                    }
                    Some(Own::KeepsTheTop) if top(&ours) == 0 && (0..8).all(|n| mm(&ours, n) == mm(&real, n)) => {
                        all.retain(|d| !(d.what == "fsw" || d.what.starts_with("st")));
                    }
                    _ => {}
                }
                if !all.is_empty() {
                    let all: Vec<String> = all.iter().map(ToString::to_string).collect();
                    wrong.push(format!("{name} at {page:x} by {engine}: {}\n  {case}", all.join("; ")));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn generated_code_agrees_with_the_cpu() {
    compare(cases_asked());
}

#[test]
#[ignore = "a longer comparison, whose report says how fast it goes"]
fn speed_of_a_long_comparison() {
    f3_90_with_rex_b_is_a_pause_as_on_intel();
    compare(2_000);
}

/// Several accesses off one register, or to the stack, which one check may stand for: near a page's end more often than not, behind which
/// is a page that is there, one that can only be read, one for the kernel alone, or none.
fn near_each_other(rng: &mut Rng) -> Case {
    // rbx, rsp, rbp and r12
    let base = rng.pick(&[3usize, 4, 4, 5, 12]);
    let reach = rng.pick(&[40, 300, 700]);
    let mut case = Case::new(Mode::Bits64, rng.chance(30));
    case.gpr = std::array::from_fn(|_| rng.u64());
    case.gpr[4] = 0x4000 + (rng.below(0x2000) & !7);
    case.gpr[base] = rng.pick(&[0x5000, 0x5000, 0x6000, 0x7000, 0x8000, 0x9000]) - 16 * rng.below(reach / 16 + 4) + 16 * rng.below(8);
    case.rflags |= rng.u64() & rflags::ARITHMETIC;
    for n in 0..16 {
        rng.fill(case.xmm_mut(n));
    }
    // mov, movzx, add, cmp, xadd, adc, cmovc, movups and movaps, with memory read, written, or both.
    const ACCESSES: [&[u8]; 15] = [
        &[0x48, 0x8b],
        &[0x48, 0x8b],
        &[0x48, 0x89],
        &[0x48, 0x89],
        &[0x48, 0x89],
        &[0x40, 0x88],
        &[0x48, 0x0f, 0xb7],
        &[0x48, 0x01],
        &[0x48, 0x39],
        &[0x48, 0x0f, 0xc1],
        &[0x48, 0x13],
        &[0x48, 0x0f, 0x42],
        &[0x40, 0x0f, 0x10],
        &[0x40, 0x0f, 0x11],
        &[0x40, 0x0f, 0x28],
    ];
    for _ in 0..3 + rng.below(12) {
        let part: Vec<u8> = match rng.below(12) {
            // cmp rax, rcx; setb al; adc eax, 1; add rbx, 8
            0 => rng.pick::<&[u8]>(&[&[0x48, 0x39, 0xc8], &[0x0f, 0x92, 0xc0], &[0x83, 0xd0, 1], &[0x48, 0x83, 0xc3, 8]]).to_vec(),
            // push and pop of rax to rdi, sub rsp, 24, add rsp, 24, lea rsp, [rsp + 16]
            1 => vec![0x50 | rng.below(8) as u8],
            2 => vec![0x58 | rng.below(8) as u8],
            3 => rng.pick::<&[u8]>(&[&[0x48, 0x83, 0xec, 24], &[0x48, 0x83, 0xc4, 24], &[0x48, 0x8d, 0x64, 0x24, 16]]).to_vec(),
            _ => {
                let mut code = rng.pick(&ACCESSES).to_vec();
                code[0] |= u8::from(base > 7);
                code.push(0x80 | (rng.below(8) as u8) << 3 | base as u8 & 7);
                if base & 7 == 4 {
                    code.push(0x24);
                }
                let disp = rng.below(reach) as i32 - if rng.chance(33) { reach as i32 / 2 } else { 0 };
                code.extend((disp & if rng.chance(75) { !15 } else { !0 }).to_le_bytes());
                code
            }
        };
        case.code.extend(part);
    }
    case
}

/// What differs between `own`, which ran in the first slot as all of generated code's do, and the CPU there.
fn compared_in_the_first_slot(kvm: &mut Kvm, case: &Case, own: &Outcome) -> Vec<Difference> {
    differences(case, &kvm.run_one(case), own)
}

/// A case that reads its own slot's CR3, off a pointer it found in memory: other answers in other slots, and all of them right.
#[test]
fn a_case_that_reads_its_slot_is_compared_in_the_first() {
    let Some(mut kvm) = kvm() else { return };
    // xadd [rbx + 10BH], rsp; pop rsp
    let case: Case = "64 kernel code=480fc1a30b0100005c rbx=8010 rsp=4958".parse().unwrap();
    let real = kvm.run(&vec![case.clone(); 20]);
    let own = Generated::new().run_one(&case);
    assert_eq!((real[0].gpr[4], real[19].gpr[4]), (layout::cr3(layout::slot(0)), layout::cr3(layout::slot(19))));
    assert!(!differences(&case, &real[19], &own).is_empty());
    assert_eq!(compared_in_the_first_slot(&mut kvm, &case, &own), []);
}

/// One check for several accesses: the CPU makes each by itself, and what every one read, wrote or faulted with has to be the same.
#[test]
fn accesses_with_one_check_agree_with_the_cpu() {
    let Some(mut kvm) = kvm() else { return };
    let mut generated = Generated::new();
    let (times, seed) = (cases_asked(), seed_asked());
    let (mut faults, mut elsewhere, mut wrong) = (0, 0, Vec::new());
    for n in 0..times * 10 {
        let mut rng = Rng::new(Rng::derive(4839 + seed, n));
        let cases: Vec<Case> = (0..64).map(|_| near_each_other(&mut rng)).collect();
        for ((case, real), own) in cases.iter().zip(kvm.run(&cases)).zip(generated.run(&cases)) {
            faults += u64::from(matches!(real.end, End::Vector { vector, .. } if vector != 3));
            let mut differences = differences(case, &real, &own);
            if !differences.is_empty() {
                // The CPU had it in one of 64 slots, generated code in the first: it may have read which.
                differences = compared_in_the_first_slot(&mut kvm, case, &own);
                elsewhere += u64::from(differences.is_empty());
            }
            if !differences.is_empty() {
                wrong.push(format!("{case}\n    {}", differences.iter().map(|d| d.to_string()).collect::<Vec<_>>().join("\n    ")));
            }
        }
    }
    let (covered, alone) = (generated.counts.covered, generated.alone);
    println!(
        "{}: {} cases, {faults} faults, {covered} accesses without a check, {alone} checks that failed for good, {elsewhere} that read their slot",
        host_cpu(),
        times * 640
    );
    assert!(wrong.is_empty(), "{} wrong, the first:\n{}", wrong.len(), wrong[..wrong.len().min(5)].join("\n"));
    assert!(covered > times * 1000 && alone > times * 50 && faults > times * 50, "{covered} {alone} {faults}");
}
