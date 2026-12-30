//! Every encoding of every instruction form the guest's CPU model has, found by asking the decoder about
//! each opcode, and how a form is to be run.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use emu_x86cpu::CpuModel;
use emu_x86dec::{Feature, Form, Insn, Mode, Model, Op, decode};

/// What the guest is offered here: SHA, AES and PCLMULQDQ, RDRAND, and RDSEED only on a CPU that has them. Where no guest runs, everything, for
/// the tests.
pub fn offered() -> Model {
    let runs = cfg!(all(target_os = "linux", target_arch = "x86_64"));
    let mut model = if !runs || emu_x86run::sha_aes() { Model::ANDROID_SHA_AES } else { Model::ANDROID };
    for (has, feature) in [(emu_x86run::has_rdrand(), Feature::RDRAND), (emu_x86run::has_rdseed(), Feature::RDSEED)] {
        if !runs || has {
            model = model.with(&[feature]);
        }
    }
    model
}

/// The CPU model whose CPUID says the same.
pub fn cpu_model(physical_bits: u8) -> CpuModel {
    let (offered, mut model) = (offered(), CpuModel::android(physical_bits, None));
    if offered.has(Feature::SHA) {
        model = model.with_sha_aes();
    }
    if offered.has(Feature::RDRAND) {
        model = model.with_rdrand();
    }
    if offered.has(Feature::RDSEED) {
        model = model.with_rdseed();
    }
    model
}

/// One way to encode a form: everything up to the ModRM byte, and which ModRM bytes mean this form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Encoding {
    /// Operand size, mandatory and address size prefixes, in order.
    pub prefix: &'static [u8],
    /// REX.W, in 64-bit code.
    pub wide: bool,
    /// The escape bytes before the opcode.
    pub map: &'static [u8],
    pub opcode: u8,
    pub modrm: ModRm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModRm {
    None,
    /// A memory operand: a bit for each value of the reg field.
    Memory(u8),
    /// Mod is 3: a bit for each value of the other six.
    Register(u64),
}

/// The forms that have an encoding in `mode`, with all of them.
pub fn forms(mode: Mode) -> &'static BTreeMap<Form, Vec<Encoding>> {
    static FORMS: [OnceLock<BTreeMap<Form, Vec<Encoding>>>; 3] = [const { OnceLock::new() }; 3];
    let n = match mode {
        Mode::Bits16 => 0,
        Mode::Bits32 => 1,
        Mode::Bits64 => 2,
    };
    FORMS[n].get_or_init(|| find(mode))
}

const PREFIXES: [&[u8]; 8] = [&[], &[0x66], &[0xf3], &[0xf2], &[0x67], &[0x66, 0xf3], &[0x66, 0xf2], &[0x66, 0x67]];
const MAPS: [&[u8]; 4] = [&[], &[0x0f], &[0x0f, 0x38], &[0x0f, 0x3a]];

fn find(mode: Mode) -> BTreeMap<Form, Vec<Encoding>> {
    let mut out: BTreeMap<Form, Vec<Encoding>> = BTreeMap::new();
    let rex: &[bool] = if mode == Mode::Bits64 { &[false, true] } else { &[false] };
    for prefix in PREFIXES {
        for &wide in rex {
            for map in MAPS {
                for opcode in 0..=255u8 {
                    if map.is_empty() && is_prefix(mode, opcode) || map == [0x0f] && matches!(opcode, 0x38 | 0x3a) {
                        continue;
                    }
                    let encoding = Encoding { prefix, wide, map, opcode, modrm: ModRm::None };
                    for (form, modrm) in modrms(mode, &encoding) {
                        out.entry(form).or_default().push(Encoding { modrm, ..encoding });
                    }
                }
            }
        }
    }
    out
}

/// Bytes that aren't an opcode: prefixes, REX, the escape byte.
fn is_prefix(mode: Mode, byte: u8) -> bool {
    matches!(byte, 0x0f | 0x26 | 0x2e | 0x36 | 0x3e | 0x64..=0x67 | 0xf0 | 0xf2 | 0xf3)
        || mode == Mode::Bits64 && matches!(byte, 0x40..=0x4f)
}

impl Encoding {
    /// The bytes before the ModRM byte, with `rex` added to REX.W's.
    pub fn start(&self, rex: u8) -> Vec<u8> {
        let mut bytes = self.prefix.to_vec();
        let rex = rex | if self.wide { 0x48 } else { 0 };
        if rex != 0 {
            bytes.push(rex | 0x40);
        }
        bytes.extend(self.map);
        bytes.push(self.opcode);
        bytes
    }
}

/// Decodes `bytes`, followed by zeros, if every CPU with the model's instructions reads them alike:
/// not when a newer feature gave them another meaning, since the real CPU has it.
pub fn decode_alike(mode: Mode, bytes: &[u8], pc: u64) -> Option<Insn> {
    let mut whole = [0; 15];
    let len = bytes.len().min(15);
    whole[..len].copy_from_slice(&bytes[..len]);
    let insn = decode(&offered(), mode, &whole, pc).ok()?;
    let newer = decode(&Model::EVERY, mode, &whole, pc).ok()?;
    (insn.form() == newer.form()).then_some(insn)
}

/// The forms of one opcode, by its ModRM byte.
fn modrms(mode: Mode, encoding: &Encoding) -> Vec<(Form, ModRm)> {
    let start = encoding.start(0);
    let at = |modrm: u8| {
        let mut bytes = start.clone();
        bytes.push(modrm);
        decode_alike(mode, &bytes, 0x1400)
    };
    // Mod 2 has a displacement and mod 3 none: an opcode with a ModRM byte is longer with the first, or
    // valid with only one of them.
    let (memory, register) = (at(0x80), at(0xc0));
    let always_register = encoding.map == [0x0f] && matches!(encoding.opcode, 0x20..=0x23);
    if !always_register
        && let (Some(a), Some(b)) = (memory, register)
        && a.len() == b.len()
    {
        return vec![(a.form(), ModRm::None)];
    }
    let mut out: Vec<(Form, ModRm)> = Vec::new();
    if !always_register {
        for reg in 0..8u8 {
            let Some(insn) = at(0x80 | reg << 3) else { continue };
            match out.iter_mut().find(|(form, _)| *form == insn.form()) {
                Some((_, ModRm::Memory(regs))) => *regs |= 1 << reg,
                _ => out.push((insn.form(), ModRm::Memory(1 << reg))),
            }
        }
    }
    let memories = out.len();
    for low in 0..64u8 {
        let Some(insn) = at(0xc0 | low) else { continue };
        match out[memories..].iter_mut().find(|(form, _)| *form == insn.form()) {
            Some((_, ModRm::Register(all))) => *all |= 1 << low,
            _ => out.push((insn.form(), ModRm::Register(1 << low))),
        }
    }
    out
}

/// Which piece of the translator an instruction belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Group {
    /// Moves, arithmetic, control flow, strings and atomics.
    Integer,
    /// Segment loads and far transfers.
    Segment,
    /// What changes or reads the CPU's own state.
    System,
    Mmx,
    X87,
    Sse,
}

impl Group {
    pub const ALL: [Group; 6] = [Group::Integer, Group::Segment, Group::System, Group::Mmx, Group::X87, Group::Sse];

    pub const fn name(self) -> &'static str {
        match self {
            Group::Integer => "integer",
            Group::Segment => "segment",
            Group::System => "system",
            Group::Mmx => "mmx",
            Group::X87 => "x87",
            Group::Sse => "sse",
        }
    }
}

pub fn group(insn: &Insn) -> Group {
    use Feature as F;
    match insn.op() {
        // It waits for the x87's pending exceptions.
        Op::Wait => return Group::X87,
        Op::Crc32 | Op::Popcnt | Op::Movnti | Op::Lfence | Op::Mfence | Op::Sfence | Op::Pause | Op::Clflush => return Group::Integer,
        Op::Prefetchnta | Op::Prefetcht0 | Op::Prefetcht1 | Op::Prefetcht2 => return Group::Integer,
        Op::Lds | Op::Les | Op::Lfs | Op::Lgs | Op::Lss | Op::Lar | Op::Lsl | Op::Verr | Op::Verw | Op::Arpl | Op::Retf => {
            return Group::Segment;
        }
        op if is_system(op) => return Group::System,
        _ => {}
    }
    if insn.operands().any(|o| matches!(o, emu_x86dec::Operand::Reg(r) if r.is_segment_register()) || is_far(insn)) {
        return Group::Segment;
    }
    if insn.operands().any(|o| matches!(o, emu_x86dec::Operand::Reg(r) if r.is_cr() || r.is_dr() || r.is_tr())) {
        return Group::System;
    }
    let features = insn.form().cpuid_features();
    let has = |f: F| features.contains(&f);
    if has(F::MMX) || insn.operands().any(|o| matches!(o, emu_x86dec::Operand::Reg(r) if r.is_mm())) {
        Group::Mmx
    } else if has(F::FPU) || has(F::FPU287) || has(F::FPU387) {
        Group::X87
    } else if [F::SSE, F::SSE2, F::SSE3, F::SSSE3, F::SSE4_1, F::SSE4_2, F::FXSR, F::SHA, F::AES, F::PCLMULQDQ].into_iter().any(has) {
        Group::Sse
    } else {
        Group::Integer
    }
}

/// A far jump or call: its operand is a selector and an offset.
pub fn is_far(insn: &Insn) -> bool {
    use Form as C;
    matches!(
        insn.form(),
        C::Call_ptr1616
            | C::Call_ptr1632
            | C::Call_m1616
            | C::Call_m1632
            | C::Call_m1664
            | C::Jmp_ptr1616
            | C::Jmp_ptr1632
            | C::Jmp_m1616
            | C::Jmp_m1632
            | C::Jmp_m1664
    )
}

fn is_system(op: Op) -> bool {
    changes_the_machine(op)
        || matches!(
            op,
            Op::Cpuid | Op::Rdtsc | Op::Rdtscp | Op::Rdpmc | Op::Sgdt | Op::Sidt | Op::Sldt | Op::Str | Op::Smsw | Op::Cli | Op::Sti
        )
        || matches!(op, Op::Int | Op::Int1 | Op::Into | Op::Rdfsbase | Op::Rdgsbase | Op::Wrfsbase | Op::Wrgsbase | Op::Clac | Op::Stac)
}

/// Instructions that change what the next case of the same VM entry would start from, or that leave the
/// guest for good. They run with the vCPU set up again before and after.
fn changes_the_machine(op: Op) -> bool {
    matches!(
        op,
        Op::Lgdt
            | Op::Lidt
            | Op::Lldt
            | Op::Ltr
            | Op::Lmsw
            | Op::Clts
            | Op::Wrmsr
            | Op::Rdmsr
            | Op::Swapgs
            | Op::Hlt
            | Op::Invd
            | Op::Wbinvd
            | Op::Invlpg
            | Op::Invpcid
            | Op::In
            | Op::Out
            | Op::Insb
            | Op::Insw
            | Op::Insd
            | Op::Outsb
            | Op::Outsw
            | Op::Outsd
            | Op::Syscall
            | Op::Sysret
            | Op::Sysretq
            | Op::Sysenter
            | Op::Sysexit
            | Op::Sysexitq
            | Op::Iret
            | Op::Iretd
            | Op::Iretq
            | Op::Rsm
    )
}

/// Whether `insn` has to run alone in its VM entry.
pub fn runs_alone(insn: &Insn) -> bool {
    changes_the_machine(insn.op())
        || is_far(insn)
        || insn.op() == Op::Retf
        // What the CPU keeps of the descriptor is only read there ([`crate::outcome::System`]).
        || loads_data_segment(insn)
        || insn.operands().any(|o| matches!(o, emu_x86dec::Operand::Reg(r) if r.is_cr() || r.is_dr() || r.is_tr()))
}

fn loads_data_segment(insn: &Insn) -> bool {
    match insn.op() {
        Op::Lds | Op::Les | Op::Lfs | Op::Lgs => true,
        Op::Mov | Op::Pop => matches!(insn.operand(0), Some(emu_x86dec::Operand::Reg(r)) if r.is_segment_register()),
        _ => false,
    }
}

/// Why two runs of `insn` on one CPU may differ, or it can't be run at all.
pub fn no_answer(insn: &Insn) -> Option<&'static str> {
    match insn.op() {
        Op::Rdtsc | Op::Rdtscp | Op::Rdpmc => Some("reads a counter that never stops"),
        Op::Int3 => Some("ends every case: the engines answer it themselves"),
        Op::Rsm => Some("leaves system management mode, which no case is in: #UD, and KVM emulates it"),
        _ => None,
    }
}

/// What an engine of generated code says before the form of an instruction it has no code for.
pub const NOT_GENERATED: &str = "no generated code for ";

/// What it says when the page tables, or a page they map, are where it has no memory.
pub const NO_TABLES: &str = "tables outside the guest's memory";

/// What an engine with one slot says when a case reached a later one, or what is after them, through the monitor's view of
/// physical memory. It takes no special instruction: any register may come out as such an address.
pub const OTHER_SLOTS: &str = "another case's memory, in the monitor's view";

/// Whether an engine is known not to run a case with these `insns`, by its own words. Anything else that has no answer
/// fails a run: it would compare nothing.
pub fn cannot_run(insns: &[Insn], why: &str) -> bool {
    let has = |ops: &[Op]| insns.iter().any(|i| ops.contains(&i.op()));
    // AMD's CPUs refuse SYSENTER in long mode, and KVM then emulates it, but not for a guest told it has Intel's.
    let sysenter = has(&[Op::Sysenter]) && why.contains("couldn't emulate");
    // Once a case has turned paging off or taken other tables it runs what is at that address in physical memory, or
    // outside it, and a fault there finds no IDT. It finds none after an LGDT or LIDT of anything else either.
    let loads = |i: &Insn| matches!(i.op(), Op::Lgdt | Op::Lidt);
    let moves = |i: &Insn| loads(i) || i.op() == Op::Mov && i.operands().any(|o| matches!(o, emu_x86dec::Operand::Reg(r) if r.is_cr()));
    let outside = ["couldn't emulate", "MmioRead", "MmioWrite", "an exit while delivering an event", NO_TABLES];
    // A jump into the middle of an instruction finds another one, of any group. One that is the case's own is no excuse.
    let named = why.strip_prefix(NOT_GENERATED);
    let strays = named.is_some_and(|form| insns.iter().any(Insn::ends_block) && insns.iter().all(|i| format!("{:?}", i.form()) != form));
    why == OTHER_SLOTS || strays || sysenter || insns.iter().any(moves) && outside.iter().any(|w| why.contains(w))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every form the model offers and the decoder can produce has an encoding here, but for those listed.
    #[test]
    fn every_form_of_the_model_has_an_encoding() {
        let all: Vec<Form> = [Mode::Bits16, Mode::Bits32, Mode::Bits64].iter().flat_map(|&m| forms(m).keys().copied()).collect();
        let missing: Vec<Form> = Form::values()
            .filter(|&form| offered().missing(form).is_none() && !all.contains(&form))
            .filter(|form| {
                let name = format!("{form:?}");
                // iced's directives and what it only encodes.
                !(name.starts_with("Declare") || matches!(*form, Form::INVALID | Form::Zero_bytes))
            })
            .collect();
        let known = include_str!("missing-forms.txt");
        let known: Vec<&str> = known.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split_whitespace().next()).collect();
        let names: Vec<String> = missing.iter().map(|f| format!("{f:?}")).collect();
        assert_eq!(names, known);
    }

    #[test]
    fn an_encoding_decodes_as_its_form() {
        for mode in [Mode::Bits16, Mode::Bits32, Mode::Bits64] {
            for (&form, encodings) in forms(mode) {
                for e in encodings {
                    let mut bytes = e.start(0);
                    match e.modrm {
                        ModRm::None => {}
                        ModRm::Memory(regs) => bytes.push((regs.trailing_zeros() as u8) << 3),
                        ModRm::Register(all) => bytes.push(0xc0 | all.trailing_zeros() as u8),
                    }
                    assert_eq!(decode_alike(mode, &bytes, 0).map(|i| i.form()), Some(form), "{mode:?} {bytes:x?}");
                }
            }
        }
    }

    #[test]
    fn groups_are_what_their_names_say() {
        let of = |mode, bytes: &[u8]| group(&decode_alike(mode, bytes, 0).expect("an instruction"));
        assert_eq!(of(Mode::Bits64, &[0x48, 0x01, 0xc8]), Group::Integer);
        assert_eq!(of(Mode::Bits64, &[0x8e, 0xd8]), Group::Segment);
        assert_eq!(of(Mode::Bits32, &[0x06]), Group::Segment, "push es");
        assert_eq!(of(Mode::Bits64, &[0xff, 0x28]), Group::Segment, "jmp far [rax]");
        assert_eq!(of(Mode::Bits64, &[0x0f, 0x22, 0xc0]), Group::System);
        assert_eq!(of(Mode::Bits64, &[0x0f, 0x6e, 0xc0]), Group::Mmx);
        assert_eq!(of(Mode::Bits64, &[0xd8, 0xc1]), Group::X87);
        assert_eq!(of(Mode::Bits64, &[0x0f, 0x58, 0xc1]), Group::Sse);
        if offered().has(Feature::PCLMULQDQ) {
            assert_eq!(of(Mode::Bits64, &[0x66, 0x0f, 0x3a, 0x44, 0xc1, 0]), Group::Sse, "pclmulqdq");
        }
        assert_eq!(of(Mode::Bits64, &[0xf2, 0x0f, 0x38, 0xf0, 0xc1]), Group::Integer, "crc32");
        if offered().has(Feature::RDRAND) {
            assert_eq!(of(Mode::Bits64, &[0x0f, 0xc7, 0xf0]), Group::Integer, "rdrand");
        }
    }
    #[test]
    fn only_what_is_listed_may_have_no_answer() {
        let insns = |bytes: &[u8]| vec![decode_alike(Mode::Bits64, bytes, 0).expect("an instruction")];
        let why = "KVM internal error 1: it couldn't emulate an instruction (data [])";
        assert!(cannot_run(&insns(&[0x0f, 0x34]), why) && !cannot_run(&insns(&[0x0f, 0x34]), "a triple fault"));
        assert!(cannot_run(&insns(&[0x0f, 0x22, 0xc0]), why) && !cannot_run(&insns(&[0x0f, 0x23, 0xc0]), why));
        let no_idt = "KVM internal error 3: an exit while delivering an event";
        assert!(cannot_run(&insns(&[0x0f, 0x22, 0xc0]), no_idt) && !cannot_run(&insns(&[0x90]), no_idt));
        // lidt [rax], and sidt [rax]
        assert!(cannot_run(&insns(&[0x0f, 0x01, 0x18]), no_idt) && !cannot_run(&insns(&[0x0f, 0x01, 0x08]), no_idt));
        // jmp 1; then hlt, and an instruction without generated code that isn't in the case.
        let stray = |code: &[u8], form: &str| cannot_run(&insns(code), &format!("{NOT_GENERATED}{form}"));
        assert!(stray(&[0xeb, 1, 0xf4], "Addps_xmm_xmmm128") && !stray(&[0xeb, 1, 0xf4], "Jmp_rel8_64"));
        assert!(cannot_run(&insns(&[0x0f, 0x22, 0xd8]), NO_TABLES) && !cannot_run(&insns(&[0x90]), NO_TABLES));
        assert!(cannot_run(&insns(&[0x90]), OTHER_SLOTS), "whatever ran");
        assert!(!stray(&[0x90, 0xf4], "Addps_xmm_xmmm128"), "no jump");
        assert!(!cannot_run(&insns(&[0x90]), why) && !stray(&[0x0f, 0x58, 0xc1], "Addps_xmm_xmmm128"));
    }

    #[test]
    fn a_data_segments_load_runs_alone() {
        let alone = |bytes: &[u8]| runs_alone(&decode_alike(Mode::Bits32, bytes, 0).expect("an instruction"));
        assert!(alone(&[0x8e, 0xd8]) && alone(&[0x1f]) && alone(&[0x0f, 0xb4, 0x00]), "mov ds, ax; pop ds; lfs");
        assert!(!alone(&[0x8c, 0xd8]) && !alone(&[0x1e]), "mov ax, ds; push ds");
    }
}
