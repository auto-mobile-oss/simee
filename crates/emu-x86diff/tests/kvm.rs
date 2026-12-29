//! The comparison on a real CPU: it agrees with itself, and finds and shrinks each kind of planted bug.
//! Needs x86-64 Linux with `/dev/kvm`; where there is none the tests say so and pass, unless
//! `EMU_X86DIFF_NEEDS_KVM` is set.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::time::{Duration, Instant};

use emu_x86cpu::{cr0, cr4, rflags};
use emu_x86dec::{Feature, Insn, Mode, Op, Operand};
use simee_emu_x86diff::campaign::{self, Failure, Plan};
use simee_emu_x86diff::case::{CR0, CR4, Case};
use simee_emu_x86diff::compare::compare;
use simee_emu_x86diff::engine::{Engine, Planted};
use simee_emu_x86diff::forms::{Group, offered};
use simee_emu_x86diff::interpreter::Interpreter;
use simee_emu_x86diff::kvm::{Kvm, host_cpu, is_amd};
use simee_emu_x86diff::leeway::{amd_itself, pointers_cut};
use simee_emu_x86diff::outcome::{End, Outcome};

fn kvm() -> Option<Kvm> {
    match Kvm::new() {
        Ok(kvm) => Some(kvm),
        Err(e) if std::env::var_os("EMU_X86DIFF_NEEDS_KVM").is_none() => {
            eprintln!("skipped: {e}");
            None
        }
        Err(e) => panic!("{e}"),
    }
}

fn real() -> Result<Box<dyn Engine>, String> {
    Kvm::new().map(|k| Box::new(k) as Box<dyn Engine>).map_err(|e| e.to_string())
}

fn vector(vector: u8, code: Option<u32>, address: Option<u64>) -> End {
    End::Vector { vector, code, address }
}

/// Cases whose answers the manual gives.
#[test]
fn the_cpu_answers_as_the_manual_says() {
    let Some(mut kvm) = kvm() else { return };
    let mut run = |text: &str| {
        let case: Case = text.parse().expect("a case");
        let together = kvm.run_one(&case);
        // In an entry of its own the answer is the same.
        let (alone, _) = kvm.alone(&case);
        assert_eq!(Outcome { system: None, ..alone }, Outcome { system: None, ..together.clone() }, "{text}");
        together
    };
    let ran = vector(3, None, None);
    // add rax, rcx
    let o = run("64 user code=4801c8 rax=7fffffffffffffff rcx=1");
    assert_eq!((o.end, o.gpr[0], o.rip), (ran.clone(), 1 << 63, 0x1404));
    assert_eq!(o.rflags & rflags::ARITHMETIC, rflags::OF | rflags::SF | rflags::AF | rflags::PF);
    // mov eax, ecx clears the upper half; mov ax, cx keeps the rest.
    assert_eq!(run("64 user code=89c8 rax=ffffffffffffffff rcx=1").gpr[0], 1);
    assert_eq!(run("64 user code=6689c8 rax=ffffffffffffffff rcx=1").gpr[0], 0xffff_ffff_ffff_0001);
    // mov [rax], ecx: across two data pages, then into the read-only one, one that isn't there, and the supervisor's.
    let o = run("64 user code=8908 rax=4ffe rcx=44332211 mem=4ffe:00000000");
    assert_eq!((o.end, o.writes), (ran.clone(), vec![(0x4ffe, vec![0x11, 0x22, 0x33, 0x44])]));
    assert_eq!(run("64 user code=8908 rax=5ffe rcx=44332211").end, vector(14, Some(7), Some(0x6000)));
    assert_eq!(run("64 kernel code=8908 rax=5ffe rcx=44332211").end, vector(14, Some(3), Some(0x6000)));
    assert_eq!(run("64 user code=8908 rax=7000").end, vector(14, Some(6), Some(0x7000)));
    assert_eq!(run("64 user code=8908 rax=8000").end, vector(14, Some(7), Some(0x8000)));
    assert_eq!(run("64 kernel code=8908 rax=8000 mem=8000:01").end, ran);
    assert_eq!(run("64 user code=8908 rax=800000000000").end, vector(13, Some(0), None));
    // The same through the stack: push rax at the bottom of what is mapped.
    assert_eq!(run("64 user code=50 rsp=4000").end, vector(14, Some(6), Some(0x3ff8)));
    assert_eq!(run("64 user code=50 rsp=8000000000000000").end, vector(12, Some(0), None));
    // div ecx by 0; ud2; a fetch off the end of the code, and of data.
    assert_eq!(run("64 user code=f7f1").end, vector(0, None, None));
    assert_eq!(run("64 user code=0f0b").end, vector(6, None, None));
    assert_eq!(run("64 user at=2ffe code=9090").end, vector(14, Some(0x14), Some(0x3000)));
    assert_eq!(run("64 user code=ffe0 rax=4000").end, vector(14, Some(0x15), Some(0x4000)));
    // hlt at CPL 3; a misaligned load with AC set; TF.
    assert_eq!(run("64 user code=f4").end, vector(13, Some(0), None));
    assert_eq!(run("64 user code=8b00 rax=4001 flags=40202").end, vector(17, Some(0), None));
    let o = run("64 user code=9090 flags=302");
    assert_eq!((o.end, o.rip), (vector(1, None, None), 0x1401));
    // 32-bit code: inc eax; push eax through ESP; a limit; an address that wraps.
    let o = run("32 user code=4050 rax=ffffffff");
    assert_eq!((o.end, o.gpr[0], o.gpr[4]), (vector(3, None, None), 0, 0x47fc));
    assert_eq!(run("32 user code=8b06 rsi=1ffd ds=6b").end, vector(13, Some(0), None));
    assert_eq!(run("32 user code=8b4604 rsi=fffffffc").end, vector(14, Some(4), Some(0)));
    // 16-bit code: push ax through SP.
    assert_eq!(run("16 user code=50 rax=1234").gpr[4] as u32, 0x47fe);
    // iret from a 16-bit stack that ends at 64 KiB, to 64-bit code and to 16-bit code: SP wraps only in the second.
    // Bits 32 to 63 are the monitor's on AMD's CPUs, whose IRET to the case loads only SP.
    assert_eq!(run("16 user code=cf rsp=fffa mem=fffa:801133000202").gpr[4] as u32, 0x1_0000);
    assert_eq!(run("16 user code=cf rsp=fffa mem=fffa:801153000202").gpr[4] as u32, 0);
    // rep stosb from the end of the data into the read-only page: as far as it got.
    let o = run("64 user code=f3aa rdi=5ffe rcx=8 rax=5a mem=5ffe:0000");
    assert_eq!((o.end, o.gpr[1], o.gpr[7], o.rip), (vector(14, Some(7), Some(0x6000)), 6, 0x6000, 0x1400));
    assert_eq!(o.writes, [(0x5ffe, vec![0x5a, 0x5a])]);
}

/// Cases that leave the guest or change what the next one would start from.
#[test]
fn a_case_that_breaks_the_machine_leaves_the_next_one_alone() {
    let Some(mut kvm) = kvm() else { return };
    let plain: Case = "64 user code=4801c8 rax=1 rcx=2".parse().unwrap();
    let want = Outcome { system: None, ..kvm.run_one(&plain) };
    for (text, end) in [
        ("64 kernel code=f4", Some(End::Halt)),
        // lidt [rax] of zeros, then ud2: nothing can deliver it.
        ("64 kernel code=0f01180f0b rax=4000 mem=4000:00000000000000000000", Some(End::Shutdown)),
        // The same after sti, whose hold on interrupts is still on then: with it and IF clear no Intel CPU enters a guest.
        ("64 kernel code=0f0118fb0f0b flags=2 rax=4000 mem=4000:00000000000000000000", Some(End::Shutdown)),
        // jmp to itself
        ("64 user code=ebfe", Some(End::Hang)),
        // cli; jmp to itself
        ("64 kernel code=faebfe", Some(End::Hang)),
        // swapgs; mov cr0 without WP; wrmsr LSTAR; in al, dx; out dx, eax
        ("64 kernel code=0f01f8 gsbase=4000", None),
        ("64 kernel code=0f22c0 rax=80000033", None),
        // mov cr0 without PG: the monitor's code runs as 32-bit code then, and may write anywhere
        ("32 kernel code=0f22c0 rax=13", None),
        ("32 kernel code=0f22c0 rax=13 rdi=1000", None),
        // mov cr0 with TS
        ("64 kernel code=0f22c0 rax=8005003b", Some(vector(3, None, None))),
        ("64 kernel code=0f30 rcx=c0000082 rax=5000", None),
        ("64 kernel code=ec rdx=60", None),
        ("64 kernel code=ef rdx=60 rax=1234", None),
        ("64 kernel code=0f22d8 rax=11000", None),
        ("64 user code=0f05", None),
    ] {
        let case: Case = text.parse().unwrap();
        let got: [Outcome; 3] = kvm.run(&[plain.clone(), case.clone(), plain.clone()]).try_into().unwrap();
        // After a batch that didn't come back each ran alone, with the system registers read too.
        let [first, second, third] = got.map(|o| Outcome { system: None, ..o });
        assert_eq!((&first, &third), (&want, &want), "{text}");
        assert!(!matches!(second.end, End::Unsupported(_)), "{text}: {second}");
        if let Some(end) = end {
            assert_eq!(second.end, end, "{text}");
        }
        assert_eq!(Outcome { system: None, ..kvm.run_one(&plain) }, want, "after {text}");
    }
    let mut system = |text: &str| kvm.alone(&text.parse().unwrap()).0;
    assert_eq!(system("64 kernel code=ef rdx=60 rax=12345678").ports, [(0x60, vec![0x78, 0x56, 0x34, 0x12])]);
    assert_eq!(system("64 kernel code=0f30 rcx=c0000082 rax=5000").system.unwrap().msrs[1], 0x5000);
    assert_eq!(system("64 kernel code=0f01f8 gsbase=4000").gs_base, 0x5100);
}

/// What decides on this host which instructions KVM has to run itself, for a log.
fn host() -> String {
    let read = |path: &str| std::fs::read_to_string(path).map_or_else(|_| "none".into(), |s| s.trim().to_string());
    let info = read("/proc/cpuinfo");
    let flags: Vec<&str> = info.lines().find(|l| l.starts_with("flags")).unwrap_or_default().split_whitespace().collect();
    // With SVM's decode assists an exit names the register of a MOV to a control register (APM 3, CPUID Fn8000_000A EDX bit 7).
    let has = ["hypervisor", "svm", "npt", "nrip_save", "decodeassists", "vmx"].map(|f| format!("{f} {}", flags.contains(&f)));
    let of = |module: &str, name: &str| format!("{module}.{name} {}", read(&format!("/sys/module/{module}/parameters/{name}")));
    let set = [("kvm_amd", "npt"), ("kvm_amd", "nested"), ("kvm_intel", "ept"), ("kvm_intel", "unrestricted_guest")];
    let set = set.map(|(module, name)| of(module, name));
    format!("{}, Linux {}: {}; {}", host_cpu(), read("/proc/sys/kernel/osrelease"), has.join(", "), set.join(", "))
}

/// The monitor saves the x87 and SSE state and the bases of FS and GS whatever a case left in CR0 and CR4, and shows those as they
/// were left. On some hosts KVM runs a MOV to CR0 or CR4 itself: that isn't the CPU's answer, so it isn't compared.
#[test]
fn a_case_may_leave_any_cr0_and_cr4() {
    let Some(mut kvm) = kvm() else { return };
    println!("{}", host());
    // The least and the most instructions that KVM counts in runs of the same case.
    let counted = |kvm: &mut Kvm, case: &Case| {
        let runs: Vec<u64> = (0..5).map(|_| kvm.alone(case).1.map_or(0, |c| c.emulated)).collect();
        (runs.iter().copied().min().unwrap(), runs.into_iter().max().unwrap())
    };
    // nop; mov rax, cr0; mov rax, cr4; mov cr0, rax; mov cr4, rcx
    let [nop, ..] = ["90", "0f20c0", "0f20e0", "0f22c0", "0f22e1"].map(|code| {
        let n = counted(&mut kvm, &format!("64 kernel code={code} rax={CR0:x} rcx={CR4:x}").parse().unwrap());
        println!("{code}: {} to {} instructions emulated", n.0, n.1);
        n.0
    });
    let mut interpreter = Interpreter::new(kvm.physical_bits).on_amd(is_amd());
    let state = "ftw=81 st0=0100000000000080ff3f xmm0=0102030405060708090a0b0c0d0e0f10 xmm15=112233445566778899aabbccddeeff00 fsbase=4123 gsbase=5123";
    let (usual, fxsr, bases) = (CR4, cr4::OSFXSR, cr4::FSGSBASE);
    for (cr0, cr4) in [
        (CR0, usual),
        (CR0 | cr0::TS, usual),
        (CR0 | cr0::EM, usual),
        (CR0 | cr0::TS | cr0::EM, usual),
        (CR0 & !cr0::MP | cr0::TS, usual),
        (CR0, usual & !bases),
        (CR0, usual & !fxsr),
        (CR0 | cr0::TS | cr0::EM, usual & !(bases | fxsr)),
    ] {
        // mov cr4, rcx; mov cr0, rax
        let case: Case = format!("64 kernel code=0f22e10f22c0 rax={cr0:x} rcx={cr4:x} {state}").parse().unwrap();
        let (real, ours) = (kvm.run_one(&case), interpreter.run_one(&case));
        assert_eq!(real.end, vector(3, None, None), "{case}");
        assert_eq!(real.system.as_ref().map(|s| (s.cr0, s.cr4)), Some((cr0, cr4)), "{case}");
        assert_eq!((real.fpu.0[160..176].to_vec(), real.fs_base, real.gs_base), (case.fpu.0[160..176].to_vec(), 0x4123, 0x5123), "{case}");
        if real.emulated {
            // What KVM does for an instruction of the case it does each time. Else the mark is wrong.
            let (least, most) = counted(&mut kvm, &case);
            println!("not compared, {least} to {most} instructions emulated: {case}");
            assert!(least > nop, "marked, but only at times emulated: {least} to {most}, a nop {nop}: {case}\n{}", host());
            continue;
        }
        assert_eq!(compare(&case, &real, &ours).iter().map(ToString::to_string).collect::<Vec<_>>(), Vec::<String>::new(), "{case}");
    }
}

/// `emu-x86run`, which the interpreter runs vector instructions with, blocks the kick's signal on its thread.
#[test]
fn a_case_that_never_ends_is_stopped_after_the_interpreter_ran_here() {
    let Some(mut kvm) = kvm() else { return };
    let mut interpreter = Interpreter::new(kvm.physical_bits);
    // addps xmm0, xmm1; then jmp to itself
    assert_eq!(interpreter.run_one(&"64 user code=0f58c1".parse().unwrap()).end, vector(3, None, None));
    assert_eq!(kvm.run_one(&"64 user code=ebfe".parse().unwrap()).end, End::Hang);
}

/// A vCPU that stays in the guest ends the run, which says which case it was in. This test runs itself again for that, with
/// less patience than a case that never ends is given.
#[test]
fn a_vcpu_that_stays_in_ends_the_run() {
    const AGAIN: &str = "EMU_X86DIFF_STAYS_IN";
    let Some(mut kvm) = kvm() else { return };
    if std::env::var_os(AGAIN).is_some() {
        kvm.set_patience(Duration::from_millis(40));
        kvm.begins("--seed 5 --shard 6/1000000", &[7]);
        // jmp to itself
        kvm.run_one(&"64 user code=ebfe".parse().unwrap());
        return;
    }
    drop(kvm);
    let me = std::env::current_exe().unwrap();
    let ran = std::process::Command::new(me).args(["--exact", "a_vcpu_that_stays_in_ends_the_run"]).env(AGAIN, "1").output().unwrap();
    let said = String::from_utf8_lossy(&ran.stderr);
    assert_eq!(ran.status.code(), Some(2), "{said}");
    for part in [
        "--seed 5 --shard 6/1000000, case 7",
        "State:",
        "SigPnd:",
        "ShdPnd:",
        "SigBlk:",
        "ticks outside the kernel",
        "rescheduling interrupts",
    ] {
        assert!(said.contains(part), "no {part} in {said}");
    }
}

/// What only a case of its own shows: CR8, and what a data segment register keeps of its descriptor.
#[test]
fn a_case_starts_from_its_own_cr8_and_shows_its_segments_whole() {
    let Some(mut kvm) = kvm() else { return };
    let mut run = |text: &str| kvm.alone(&text.parse().unwrap()).0;
    // mov cr8, rax; then mov rax, cr8 reads 0 again.
    assert_eq!(run("64 kernel code=440f22c0 rax=5").system.unwrap().cr8, 5);
    assert_eq!(run("64 kernel code=440f20c0 rax=9").gpr[0], 0);
    // mov ds, eax with the small segment, then the null one, whose rest nothing can read.
    let small = run("32 user code=8ed8 rax=6b").system.unwrap().data[0];
    assert_eq!((small.selector, small.base, small.limit, small.attrs), (0x6b, 0x4000, 0x1fff, 0x40f3));
    let null = run("32 user code=8ed8 rax=0").system.unwrap().data[0];
    assert_eq!((null.selector, null.base, null.limit, null.attrs), (0, 0, 0, 0));
}

/// KVM's own answers are marked, the CPU's aren't.
#[test]
fn an_instruction_kvm_emulates_is_marked() {
    let Some(mut kvm) = kvm() else { return };
    if !kvm.counts() {
        eprintln!("skipped: this kernel doesn't count what KVM emulates");
        return;
    }
    // add; ud2; nop, then ud0, which KVM looks at on some hosts; then insb and outsb, which it does itself.
    let user = ["64 user code=4801c8", "64 user code=0f0b", "64 user code=900fffc0"].map(|c| (c, false));
    let kernel = ["64 kernel code=6c rdx=60 rdi=4000", "64 kernel code=6e rdx=60 rsi=4000"].map(|c| (c, true));
    let all: Vec<(Case, bool)> = user.into_iter().chain(kernel).map(|(c, marked)| (c.parse().unwrap(), marked)).collect();
    let cases: Vec<Case> = all.iter().map(|(c, _)| c.clone()).collect();
    let together = kvm.run(&cases);
    for ((case, marked), together) in all.iter().zip(together) {
        let (alone, counters) = kvm.alone(case);
        assert_eq!((alone.emulated, together.emulated), (*marked, *marked), "{case}: {counters:?}");
    }
}

/// A case that ends the entry itself, so that nothing of the monitor runs after it, is marked as any other.
#[test]
fn an_emulated_instruction_before_a_halt_is_marked() {
    let Some(mut kvm) = kvm() else { return };
    if !kvm.counts() {
        eprintln!("skipped: this kernel doesn't count what KVM emulates");
        return;
    }
    println!("{}", host());
    let mut run = |code: &str| {
        let case: Case = format!("64 kernel code={code} rax={CR4:x} rdx=60 rdi=4000").parse().unwrap();
        let (o, counters) = kvm.alone(&case);
        println!("{code}: {:?}, {} instructions emulated", o.end, counters.unwrap().emulated);
        (o.end, o.emulated)
    };
    // hlt; then insb, which KVM does itself on every host, and mov cr4, rax, which it does on some, without hlt and with it
    assert_eq!(run("f4"), (End::Halt, false));
    assert_eq!(run("6cf4"), (End::Halt, true));
    let (end, marked) = run("0f22e0");
    assert_eq!(end, vector(3, None, None));
    assert_eq!(run("0f22e0f4"), (End::Halt, marked));
}

/// What KVM emulates of the monitor isn't a case's: a batch runs once.
#[test]
fn a_batch_of_plain_cases_runs_once() {
    const BATCHES: u64 = 20;
    let Some(mut kvm) = kvm() else { return };
    println!("{}", host());
    let cases: Vec<Case> = (0..64).map(|n| format!("64 user code=4801c8 rax={n:x} rcx=2").parse().unwrap()).collect();
    for _ in 0..BATCHES {
        let sums: Vec<(u64, bool)> = kvm.run(&cases).iter().map(|o| (o.gpr[0], o.emulated)).collect();
        assert_eq!(sums, (0..64).map(|n| (n + 2, false)).collect::<Vec<_>>());
    }
    println!("{} of {BATCHES} batches ran again", kvm.batches_repeated);
    // One that waits for the host's CPU does too, and one for which an EPYC counts an instruction that is nobody's.
    assert!(kvm.batches_repeated < BATCHES / 2, "{} of {BATCHES} batches ran again\n{}", kvm.batches_repeated, host());
}

/// The real CPU, asked after every batch whether it still runs a plain case as at first.
struct Checked {
    inner: Kvm,
    plain: Case,
    want: Outcome,
}

impl Checked {
    fn engine() -> Result<Box<dyn Engine>, String> {
        let mut inner = Kvm::new().map_err(|e| e.to_string())?;
        let plain: Case = "64 user code=4801c8 rax=1 rcx=2".parse()?;
        let want = Outcome { system: None, ..inner.run_one(&plain) };
        Ok(Box::new(Checked { inner, plain, want }))
    }
}

impl Engine for Checked {
    fn name(&self) -> String {
        self.inner.name()
    }

    fn run(&mut self, cases: &[Case]) -> Vec<Outcome> {
        let out = self.inner.run(cases);
        // The system registers are there only when it ran alone.
        let after = Outcome { system: None, ..self.inner.run_one(&self.plain) };
        if after != self.want {
            let all: Vec<String> = cases.iter().zip(&out).map(|(c, o)| format!("{c}\n    {o}")).collect();
            panic!("a plain case went another way: {after}\nafter one of:\n{}", all.join("\n"));
        }
        out
    }
}

/// Every form, in every mode, twice.
#[test]
fn a_cpu_agrees_with_itself() {
    if kvm().is_none() {
        return;
    }
    println!("{}", host_cpu());
    let mut wrong = 0;
    for mode in [Mode::Bits64, Mode::Bits32, Mode::Bits16] {
        let plan = Plan { modes: vec![mode], cases: 24, threads: 4, ..Plan::default() };
        let report = if is_amd() {
            campaign::run(&Plan { cut: pointers_cut, ..plan }, &Checked::engine, &real, &amd_itself)
        } else {
            campaign::run(&plan, &Checked::engine, &real, &campaign::all)
        };
        let report = report.expect("both engines");
        println!("{}-bit code:\n{report}", mode.bits());
        wrong += usize::from(!report.passed());
    }
    assert_eq!(wrong, 0);
}

/// What `bug` does to the CPU's answer is found, and shrunk to one instruction of `op`.
fn finds(op: Op, only: &str, bug: fn(&Insn, &Case, &mut Outcome)) -> Vec<Failure> {
    let planted = move || Kvm::new().map(|inner| Box::new(Planted { inner, bug }) as Box<dyn Engine>).map_err(|e| e.to_string());
    let plan = Plan {
        modes: vec![Mode::Bits64],
        groups: vec![Group::Integer],
        only: Some(only.into()),
        cases: 256,
        threads: 2,
        failures: 4,
        ..Plan::default()
    };
    let report = campaign::run(&plan, &real, &planted, &campaign::all).expect("both engines");
    assert!(!report.failures.is_empty(), "{only}: nothing found in {} cases", report.cases);
    for failure in &report.failures {
        println!("{failure}");
        let insns = failure.case.instructions();
        assert_eq!(insns.len(), 1, "{failure}");
        assert_eq!(insns[0].op(), op, "{failure}");
        // Its line of text shows the difference again.
        let again: Case = failure.case.to_string().parse().expect("the line reads back");
        let mut honest = Kvm::new().expect("KVM");
        let first = honest.run_one(&again);
        let second = Planted { inner: honest, bug }.run_one(&again);
        assert_eq!(compare(&again, &first, &second), failure.differences);
    }
    report.failures
}

/// Without a bug, one instruction at a time is the same as all at once: what the planted bugs rest on.
#[test]
fn one_instruction_at_a_time_is_the_same() {
    if kvm().is_none() {
        return;
    }
    let steps = || {
        Kvm::new()
            .map(|inner| Box::new(Planted { inner, bug: |_: &Insn, _: &Case, _: &mut Outcome| {} }) as Box<dyn Engine>)
            .map_err(|e| e.to_string())
    };
    // Not 16-bit code: each entry would clear the half of ESP above SP again.
    let modes = vec![Mode::Bits64, Mode::Bits32];
    let plan = Plan { modes, groups: vec![Group::Integer], cases: 12, threads: 4, ..Plan::default() };
    let report = campaign::run(&plan, &real, &steps, &campaign::all).expect("both engines");
    println!("{report}");
    // A case that jumps back may run more instructions than this engine takes one by one.
    let tired = |why: &String| why.contains("not one instruction after another");
    assert!(report.failures.is_empty() && report.missed.is_empty() && report.unanswered.keys().all(tired));
}

#[test]
fn a_wrong_flag_is_found() {
    if kvm().is_none() {
        return;
    }
    // ADC that forgets the carry in when it works out AF.
    let found = finds(Op::Adc, "Adc_r32_rm32", |insn, before, after| {
        if insn.op() == Op::Adc && before.rflags & rflags::CF != 0 && matches!(after.end, End::Vector { vector: 3, .. }) {
            after.rflags ^= rflags::AF;
        }
    });
    assert!(found.iter().all(|f| f.differences.len() == 1 && f.differences[0].what == "flags"));
}

#[test]
fn a_wrong_bit_scan_is_found() {
    if kvm().is_none() {
        return;
    }
    // BSF one bit off, whenever there was one to find.
    let found = finds(Op::Bsf, "Bsf_r32_rm32", |insn, _, after| {
        if let (Op::Bsf, Some(Operand::Reg(r)), End::Vector { vector: 3, .. }) = (insn.op(), insn.operand(0), &after.end)
            && after.rflags & rflags::ZF == 0
        {
            after.gpr[r.full_register().number()] ^= 1;
        }
    });
    assert!(found.iter().all(|f| f.differences.len() == 1));
}

#[test]
fn a_wrong_register_write_is_found() {
    if kvm().is_none() {
        return;
    }
    // XADD that leaves the source as it was.
    let found = finds(Op::Xadd, "Xadd_rm64_r64", |insn, before, after| {
        if let (Op::Xadd, Some(Operand::Reg(r)), Some(Operand::Mem(_))) = (insn.op(), insn.operand(1), insn.operand(0))
            && matches!(after.end, End::Vector { vector: 3, .. })
        {
            after.gpr[r.number()] = before.gpr[r.number()];
        }
    });
    assert!(found.iter().all(|f| f.differences.len() == 1));
}

#[test]
fn a_wrong_fault_code_is_found() {
    if kvm().is_none() {
        return;
    }
    // A locked read-modify-write that faults as a read.
    let found = finds(Op::Not, "Not_rm32", |insn, _, after| {
        if let (Op::Not, End::Vector { vector: 14, code: Some(code), .. }) = (insn.op(), &mut after.end)
            && after.rip == insn.pc()
        {
            *code &= !2;
        }
    });
    assert!(found.iter().all(|f| f.differences.len() == 1 && f.differences[0].what == "end"));
}

#[test]
fn a_missed_upper_half_clear_is_found() {
    if kvm().is_none() {
        return;
    }
    // CMOV whose condition is false still clears the upper half of a 32-bit destination (SDM 2A, CMOVcc).
    let found = finds(Op::Cmovb, "Cmovb_r32_rm32", |insn, before, after| {
        if let (Op::Cmovb, Some(Operand::Reg(r))) = (insn.op(), insn.operand(0))
            && r.size() == 4
            && before.rflags & rflags::CF == 0
            && matches!(after.end, End::Vector { vector: 3, .. })
        {
            after.gpr[r.full_register().number()] = before.gpr[r.full_register().number()];
        }
    });
    assert!(found.iter().all(|f| f.differences.len() == 1));
}

/// Cases a second, one thread and all of them, on one engine and on both.
#[test]
#[ignore = "a speed figure"]
fn speed_of_cases() {
    if kvm().is_none() {
        return;
    }
    println!("{}", host_cpu());
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    for (groups, name) in [(vec![Group::Integer], "integer"), (vec![Group::Sse, Group::X87, Group::Mmx], "sse, x87 and mmx")] {
        for threads in [1, threads] {
            let plan = Plan { groups: groups.clone(), cases: 256, threads, modes: vec![Mode::Bits64], ..Plan::default() };
            let start = Instant::now();
            let report = campaign::run(&plan, &real, &real, &campaign::all).expect("both engines");
            println!("{name}, {threads} threads, each case twice, {:.1} s:\n{report}\n", start.elapsed().as_secs_f64());
        }
    }
}

/// RDRAND and RDSEED on the CPU: what is around the number, and the prefixes with which there is none (SDM 2B, "NFx" and LOCK). F3 with
/// the second is RDPID, which a guest runs where the host has it, whatever its CPUID says.
#[test]
fn a_random_number_is_all_that_may_differ() {
    let Some(mut kvm) = kvm() else { return };
    println!("{}", host_cpu());
    let mut interpreter = Interpreter::new(40).on_amd(is_amd());
    for (feature, last) in [(Feature::RDRAND, "f0"), (Feature::RDSEED, "f8")] {
        if !offered().has(feature) {
            println!("no {feature:?} here");
            continue;
        }
        let old = 0x1111_2222_3333_4444u64;
        for (prefix, kept) in [("", 0), ("66", !0xffff), ("48", 0), ("6648", 0), ("67", 0)] {
            let case: Case = format!("64 user code={prefix}0fc7{last} rax={old:x} flags=8d7").parse().unwrap();
            let (mut numbers, mut none) = (Vec::new(), 0);
            for _ in 0..200 {
                for real in [kvm.run_one(&case), interpreter.run_one(&case)] {
                    assert_eq!((&real.end, real.rip), (&vector(3, None, None), case.end() + 1), "{case}");
                    assert_eq!(real.gpr[0] & kept, old & kept, "{case}: {real}");
                    assert!(prefix.contains("48") || kept != 0 || real.gpr[0] >> 32 == 0, "{case}: {real}");
                    assert_eq!(real.rflags & rflags::ARITHMETIC & !rflags::CF, 0, "{case}: {real}");
                    assert!(real.writes.is_empty(), "{case}: {real}");
                    if real.rflags & rflags::CF != 0 {
                        numbers.push(real.gpr[0] & !kept);
                    } else {
                        assert_eq!(real.gpr[0] & !kept, 0, "{case}: {real}");
                        none += 1;
                    }
                }
                let (a, b) = (kvm.run_one(&case), interpreter.run_one(&case));
                assert!(compare(&case, &a, &b).is_empty(), "{case}: {a} and {b}");
            }
            println!("{case}: {} numbers, and {none} times none", numbers.len());
            let different: std::collections::HashSet<_> = numbers.iter().collect();
            assert!(different.len() * 10 > numbers.len() * 9, "{case}: {numbers:x?}");
        }
        for prefix in ["f0", "f2", "66f2", "f3"].iter().filter(|p| (**p, last) != ("f3", "f8")) {
            let case: Case = format!("64 user code={prefix}0fc7{last} rax={old:x}").parse().unwrap();
            let (real, ours) = (kvm.run_one(&case), interpreter.run_one(&case));
            println!("{case}: {:?}", real.end);
            assert_eq!((&real.end, real.gpr[0]), (&vector(6, None, None), old), "{case}");
            assert_eq!((ours.end, ours.gpr[0]), (real.end, old), "{case}");
        }
    }
}
