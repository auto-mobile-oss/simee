//! What comes before an SSE, MMX or x87 instruction's own work, against the real CPU: CR0's and CR4's bits that forbid
//! it, an x87 exception that waits, and SSE's exceptions without the system's say-so. The cases of a campaign have
//! none of these.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeMap;

use emu_x86cpu::{cr0, cr4};
use emu_x86dec::{Mode, Op};
use simee_emu_x86diff::case::{CODE, CR0, CR4, Case, FCW, FSW, FTW, MXCSR, ST, STACK, XMM};
use simee_emu_x86diff::compare::compare;
use simee_emu_x86diff::forms::{Encoding, Group, ModRm, decode_alike, forms, group};
use simee_emu_x86diff::interpreter::Interpreter;
use simee_emu_x86diff::kvm::{Kvm, host_cpu, is_amd};
use simee_emu_x86diff::layout::{self, selector};
use simee_emu_x86diff::leeway;
use simee_emu_x86diff::outcome::End;

/// The case has the machine that way only around the instruction: the monitor saves the FPU, and would fault in turn.
/// lidt [rsi]; mov cr0, rax; mov cr4, rcx
const BEFORE: [u8; 9] = [0x0f, 0x01, 0x1e, 0x0f, 0x22, 0xc0, 0x0f, 0x22, 0xe1];
/// mov cr0, r8; mov cr4, r9; lidt [rsi + 16]; int3
const AFTER: [u8; 13] = [0x41, 0x0f, 0x22, 0xc0, 0x41, 0x0f, 0x22, 0xe1, 0x0f, 0x01, 0x5e, 0x10, 0xcc];
/// Where the instruction is.
const AT: u64 = CODE + BEFORE.len() as u64;
/// A handler for each vector, that says which it was in R15, what it was at in R14 and its code in R13.
const HANDLERS: u64 = CODE + 0x100;
const HANDLER: u64 = 32;
const VECTORS: u64 = 20;
const IDT: u64 = 0x5000;
/// The two values for `lidt`.
const TABLES: u64 = 0x5800;
/// The operand, on a line of 64 bytes.
const OPERAND: u64 = 0x4100;

fn has_code(vector: u64) -> bool {
    matches!(vector, 8 | 10..=14 | 17)
}

/// The instruction in what surrounds it.
fn surrounded(insn: &[u8]) -> Vec<u8> {
    let mut code = [&BEFORE[..], insn, &AFTER].concat();
    let after = AT + insn.len() as u64;
    code.resize((HANDLERS - CODE) as usize, 0xcc);
    for vector in 0..VECTORS {
        // mov r15d, vector; mov r14, [rsp], or with a code mov r13, [rsp]; mov r14, [rsp + 8]; jmp after
        code.extend([0x41, 0xbf, vector as u8, 0, 0, 0]);
        code.extend(if has_code(vector) { &[0x4c, 0x8b, 0x2c, 0x24, 0x4c, 0x8b, 0x74, 0x24, 8][..] } else { &[0x4c, 0x8b, 0x34, 0x24] });
        let next = CODE + code.len() as u64 + 5;
        code.push(0xe9);
        code.extend((after.wrapping_sub(next) as u32).to_le_bytes());
        code.resize((HANDLERS - CODE + (vector + 1) * HANDLER) as usize, 0xcc);
    }
    code
}

/// The memory the surroundings need: interrupt gates (SDM 3A figure 6-8), and the tables' addresses.
fn tables() -> Vec<(u64, Vec<u8>)> {
    let gate = |vector: u64| {
        let to = HANDLERS + vector * HANDLER;
        let low = to & 0xffff | u64::from(selector::KERNEL_64) << 16 | 0x8e00 << 32 | (to >> 16 & 0xffff) << 48;
        [low.to_le_bytes(), (to >> 32).to_le_bytes()].concat()
    };
    let table = |base: u64, limit: u16| [&limit.to_le_bytes()[..], &base.to_le_bytes(), &[0; 6]].concat();
    let own = layout::idtr();
    vec![
        (IDT, (0..VECTORS).flat_map(gate).collect()),
        (TABLES, [table(IDT, VECTORS as u16 * 16 - 1), table(own.base, own.limit as u16)].concat()),
    ]
}

/// The instruction with its operand at `[rdx]`, or registers.
fn encode(e: &Encoding) -> Option<Vec<u8>> {
    let mut code = e.start(0);
    match e.modrm {
        ModRm::None => {}
        ModRm::Memory(regs) => code.push((regs.trailing_zeros() as u8) << 3 | 2),
        ModRm::Register(all) => code.push(0xc0 | all.trailing_zeros() as u8),
    }
    let insn = decode_alike(Mode::Bits64, &code, AT)?;
    code.resize(insn.len(), 0);
    Some(code)
}

/// A way for the machine to be when the instruction comes.
struct Way {
    name: &'static str,
    cr0: u64,
    cr4: u64,
    /// Unmasked SSE exceptions, and an operand of 1/3s and signaling NaNs that raises them.
    raises: bool,
    /// An unmasked x87 exception that nothing has taken yet.
    waits: bool,
    misaligned: bool,
}

const PLAIN: Way = Way { name: "plain", cr0: CR0, cr4: CR4, raises: false, waits: false, misaligned: false };

const WAYS: [Way; 14] = [
    PLAIN,
    Way { name: "TS", cr0: CR0 | cr0::TS, ..PLAIN },
    Way { name: "TS without MP", cr0: (CR0 | cr0::TS) & !cr0::MP, ..PLAIN },
    Way { name: "EM", cr0: CR0 | cr0::EM, ..PLAIN },
    Way { name: "EM and TS", cr0: CR0 | cr0::EM | cr0::TS, ..PLAIN },
    Way { name: "no OSFXSR", cr4: CR4 & !cr4::OSFXSR, ..PLAIN },
    Way { name: "no OSFXSR, and TS", cr0: CR0 | cr0::TS, cr4: CR4 & !cr4::OSFXSR, ..PLAIN },
    Way { name: "raises", raises: true, ..PLAIN },
    Way { name: "raises without OSXMMEXCPT", cr4: CR4 & !cr4::OSXMMEXCPT, raises: true, ..PLAIN },
    Way { name: "waits", waits: true, ..PLAIN },
    Way { name: "waits, and TS", cr0: CR0 | cr0::TS, waits: true, ..PLAIN },
    Way { name: "misaligned", misaligned: true, ..PLAIN },
    Way { name: "misaligned, waits", waits: true, misaligned: true, ..PLAIN },
    Way { name: "misaligned, and TS", cr0: CR0 | cr0::TS, misaligned: true, ..PLAIN },
];

fn case(way: &Way, code: Vec<u8>) -> Case {
    let mut case = Case::new(Mode::Bits64, true);
    (case.at, case.code) = (AT, code);
    case.gpr[0] = way.cr0;
    case.gpr[1] = way.cr4;
    case.gpr[2] = OPERAND + if way.misaligned { 4 } else { 0 };
    case.gpr[6] = TABLES;
    // maskmovq's and maskmovdqu's operand.
    case.gpr[7] = OPERAND + 0x200;
    (case.gpr[8], case.gpr[9]) = (CR0, CR4);
    let image = &mut case.fpu.0;
    // 1.0 and pi in the x87's registers.
    image[FTW] = 0xff;
    for n in 0..8 {
        let value: [u8; 10] =
            if n % 2 == 0 { [0, 0, 0, 0, 0, 0, 0, 0x80, 0xff, 0x3f] } else { [0x35, 0xc2, 0x68, 0x21, 0xa2, 0xda, 0x0f, 0xc9, 0, 0x40] };
        image[ST + 16 * n..][..10].copy_from_slice(&value);
    }
    let quiet = [0x3f80_0000u32, 0x4049_0fdb, 0x3eaa_aaab, 0x4049_0fdb];
    let signaling = [0x7f80_0001u32, 0x7ff0_0001, 0x7f80_0001, 0x7ff0_0001];
    let bytes: Vec<u8> = if way.raises { signaling } else { quiet }.iter().flat_map(|v| v.to_le_bytes()).collect();
    for n in 0..16 {
        image[XMM + 16 * n..][..16].copy_from_slice(&bytes);
    }
    if way.raises {
        image[MXCSR..MXCSR + 4].copy_from_slice(&0u32.to_le_bytes());
    }
    if way.waits {
        // Division by zero, unmasked, with ES and B.
        image[FCW..FCW + 2].copy_from_slice(&0x37bu16.to_le_bytes());
        image[FSW..FSW + 2].copy_from_slice(&0x8084u16.to_le_bytes());
    }
    // fldcw, ldmxcsr and the ones that load it all find values they take.
    let sane = [0x7f, 0x03, 0, 0];
    let operand = if way.raises { bytes } else { [sane, [0; 4], [0; 4], [0; 4]].concat() };
    case.memory = tables();
    case.memory.extend([(OPERAND, vec![0; 0x240]), (case.gpr[2], operand)]);
    case
}

#[test]
fn what_comes_before_an_instruction_is_the_cpus() {
    let mut kvm = match Kvm::new() {
        Ok(kvm) => kvm,
        Err(e) => {
            assert!(std::env::var_os("EMU_X86DIFF_NEEDS_KVM").is_none(), "{e}");
            eprintln!("skipped: {e}");
            return;
        }
    };
    println!("{}", host_cpu());
    let mut interpreter = Interpreter::new(40);
    let mut wrong: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let (mut ran, mut ends) = (0, BTreeMap::<String, u32>::new());
    for (form, encodings) in forms(Mode::Bits64) {
        // With an operand in memory and with registers only: `cvtpi2pd` checks less with the first.
        let one = |memory: bool| encodings.iter().filter(|e| matches!(e.modrm, ModRm::Memory(_)) == memory).find_map(encode);
        let codes = [one(true), one(false)].into_iter().flatten();
        for (code, way) in codes.flat_map(|code| WAYS.iter().map(move |way| (code.clone(), way))) {
            let insn = decode_alike(Mode::Bits64, &code, AT).unwrap();
            if !matches!(group(&insn), Group::Mmx | Group::X87 | Group::Sse) {
                break;
            }
            let case = case(way, code.clone());
            let own = interpreter.run_from(&case, |s| (s.cr0, s.cr4) = (way.cr0, way.cr4));
            let mut real = kvm.alone(&Case { at: CODE, code: surrounded(&case.code), ..case.clone() }).0;
            assert_eq!(real.end, End::Vector { vector: 3, code: None, address: None }, "{form:?}, {}: {real}", way.name);
            // What the surroundings changed: R13 to R15, RSP and the stack for a fault, and the flags, which are
            // undefined after a move to CR0 (the campaign compares them).
            let [code, at, vector] = [13, 14, 15].map(|n| real.gpr[n]);
            real.rip = own.rip;
            if vector != 0 {
                real.end = End::Vector { vector: vector as u8, code: has_code(vector).then_some(code as u32), address: None };
                assert_eq!(at, AT, "{form:?}, {}", way.name);
            }
            (real.gpr[4], real.rflags, real.system) = (own.gpr[4], own.rflags, None);
            real.gpr[13..].fill(0);
            real.writes.retain(|w| !(STACK - 0x100..STACK).contains(&w.0));
            if way.name == "waits" && matches!(insn.op(), Op::Cvtpi2ps | Op::Cvtpi2pd) {
                println!("{:?} with an exception that waits: {:?} on the CPU, {:?} here", insn.bytes(), real.end, own.end);
            }
            ran += 1;
            *ends.entry(format!("{}: {:?}", way.name, real.end)).or_default() += 1;
            // Whether fxsave has the XMM registers without CR4.OSFXSR is the CPU's choice (SDM 2A, FXSAVE).
            if way.cr4 & cr4::OSFXSR == 0
                && real.end == own.end
                && matches!(insn.op(), Op::Fxsave | Op::Fxsave64 | Op::Fxrstor | Op::Fxrstor64)
            {
                continue;
            }
            let different = compare(&case, &real, &own);
            let skip = if is_amd() { leeway::on_amd } else { leeway::leeway };
            if skip(&case, &real, &own, &different).is_some() {
                continue;
            }
            if !different.is_empty() {
                let why = different.iter().map(|d| format!("{d:?}")).collect::<Vec<_>>().join("; ");
                wrong.entry(format!("{}: {why}", way.name)).or_default().push(format!("{form:?}"));
            }
        }
    }
    println!("{ran} cases\n{ends:#?}");
    for (why, forms) in &wrong {
        println!("{why}\n    {} forms: {}", forms.len(), forms.join(" "));
    }
    assert!(ran > 7000 && wrong.is_empty(), "{} kinds of difference", wrong.len());
}
