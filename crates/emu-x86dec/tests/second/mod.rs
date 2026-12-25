//! The same instruction from a second decoder (yaxpeax-x86, written apart from iced-x86), and whether
//! the two agree on its length, operation and operands. Shared by tests/agree.rs and the
//! `x86_coverage` example, which compares every instruction a guest ran.

use simee_emu_x86dec::{Fault, Insn, Mode, Model, Operand, Reg, decode};

/// An operand reduced to what both decoders say the same way.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Shape {
    Reg(String),
    Mem {
        base: String,
        index: String,
        scale: u8,
        disp: i64,
    },
    /// The value, and the bits of it that mean something.
    Imm(i64, u32),
}

/// How a pair of answers for the same bytes compares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The same instruction, or both say there is none.
    Same,
    /// They differ in a way looked at before: what the second decoder does.
    Known(&'static str),
    /// They differ.
    Differ(String),
}

/// Compares the decoders on the instruction at the start of `bytes`.
pub fn compare(model: &Model, mode: Mode, bytes: &[u8], pc: u64) -> Verdict {
    let ours = decode(model, mode, bytes, pc);
    let theirs = second(mode, bytes);
    match (&ours, &theirs) {
        // Cut short, not in the model, or no instruction to either.
        (Err(Fault::NeedMore | Fault::NotOffered(..)), _) | (Err(_), Err(_)) => Verdict::Same,
        (Err(_), Ok(s)) if s.name.starts_with('v') || EXTENSIONS.contains(&s.name.as_str()) => {
            Verdict::Known("has an extension's instruction with a prefix or registers it doesn't take")
        }
        (Err(e), Ok(s)) => Verdict::Differ(format!("{e:?}, the second decoder has {} ({} bytes)", s.name, s.len)),
        (Ok(i), Err(e)) => match format!("{:?}", i.form()) {
            f if f.ends_with("_82") => Verdict::Known("lacks opcode 82, which is 80 outside 64-bit mode"),
            f if f.starts_with("Jmp_ptr16") => Verdict::Known("lacks the direct far jump"),
            f if f.starts_with("Mov_") && f.contains("Sreg") => Verdict::Known("refuses REX.R on a segment register, which has no use"),
            f if f.ends_with("_0F0D") => Verdict::Known("refuses 0F 0D on a register, a NOP"),
            // SDM 2A, ARPL: #UD in real-address and virtual-8086 mode, but not in a 16-bit protected
            // segment, which this decoder has no mode for. Which it is, the caller knows, not the bytes.
            f if mode == Mode::Bits16 && f.starts_with("Arpl_") => Verdict::Known("knows 16-bit code in real mode only, where ARPL is #UD"),
            f => Verdict::Differ(format!("{f}, the second decoder has {e}")),
        },
        (Ok(i), Ok(s)) => both(mode, i, s),
    }
}

/// Compares two instructions, and names the differences looked at one by one against Intel's manual.
/// Where only the width of a register differs, src/tests.rs checks ours.
fn both(mode: Mode, i: &Insn, s: &Second) -> Verdict {
    let (form, name) = (format!("{:?}", i.form()), name(i));
    // The second decoder leaves REX.W out of xsave's name; and a model with the feature needs no alias.
    let theirs = if name == s.name || name.strip_suffix("64") == Some(&s.name) { name.as_str() } else { alias(&s.name) };
    if i.len() != s.len {
        return match mode {
            Mode::Bits32 if form.contains("_rel16") => Verdict::Known("reads a 32-bit displacement after 66 in 32-bit code"),
            Mode::Bits16 if form.ends_with("_rel32_32") => Verdict::Known("reads a 16-bit displacement after 66 in 16-bit code"),
            _ => Verdict::Differ(format!("{form}: {} bytes, the second decoder {} ({})", i.len(), s.len, s.name)),
        };
    }
    if name != theirs {
        return match (form.as_str(), theirs) {
            ("Pause", "xchg") => Verdict::Known("reads F3 90 with REX.B as xchg; the manual doesn't say"),
            _ => Verdict::Differ(format!("{form}: {name}, the second decoder {}", s.name)),
        };
    }
    let (mut a, mut b) = (shapes(i), s.shapes.clone());
    // What one lists and the other takes as understood: the x87 stack's top, a NOP's operands, INT3's
    // number, and the memory of xlat and maskmov.
    match name.as_str() {
        n if n.starts_with('f') => [&mut a, &mut b].into_iter().for_each(|x| x.retain(|o| *o != Shape::Reg("st(0)".into()))),
        "nop" | "int" | "xlat" if a.is_empty() || b.is_empty() || name == "nop" => return Verdict::Same,
        "maskmovq" | "maskmovdqu" => a.retain(|o| !matches!(o, Shape::Mem { .. })),
        // Operands an exchange or a comparison of strings can list either way round.
        "xchg" | "scas" | "cmps" => b.reverse(),
        _ => {}
    }
    if same(&a, &b) || name == "xchg" && same(&a, &s.shapes) {
        return Verdict::Same;
    }
    let whole = |list: &[Shape]| -> Vec<Shape> { list.iter().map(whole).collect() };
    if same(&whole(&a), &whole(&b)) && WIDTHS.iter().any(|w| form.starts_with(w)) {
        return Verdict::Known("names a register by another width");
    }
    let either_way = || same(&whole(&a), &whole(&b)) || name == "xchg" && same(&whole(&a), &whole(&s.shapes));
    if mode == Mode::Bits16 && either_way() {
        return Verdict::Known("names a 32-bit index by 16 bits in 16-bit code");
    }
    match name.as_str() {
        "ins" | "outs" => Verdict::Known("ignores 67 on ins and outs, or names DX by the data's width"),
        "movss" if matches!(b.first(), Some(Shape::Reg(r)) if !r.starts_with("xmm")) => {
            Verdict::Known("names movss's destination XMM register as a general one")
        }
        "fnstsw" => Verdict::Known("applies REX.B to fnstsw's fixed AX"),
        _ => Verdict::Differ(format!("{form}: {a:?}, the second decoder {b:?}")),
    }
}

/// The forms whose register the second decoder names by another width.
const WIDTHS: &[&str] = &[
    "Arpl_",
    "Bt_",
    "Btc_",
    "Btr_",
    "Bts_",
    "Crc32_",
    "Cvts",
    "Cvtts",
    "Extractps_",
    "Lldt_",
    "Lmsw_",
    "Lsl_",
    "Ltr_",
    "Mov_Sreg_",
    "Mov_r64m16_Sreg",
    "Mov_rm16_Sreg",
    "Movmskp",
    "Movsxd_",
    "Pextr",
    "Pinsr",
    "Pmovmskb_",
    "Pop_r",
    "Push_r",
    "Rdrand_",
    "Rdseed_",
    "Sldt_",
    "Smsw_",
    "Str_",
    "Ud0_",
    "Verr_",
    "Verw_",
];

/// The operand with each general register as the 64-bit one it is part of.
fn whole(shape: &Shape) -> Shape {
    let full = |name: &String| {
        let r = Reg::values().find(|r| r.is_gpr() && reg_name(*r) == *name);
        r.map_or_else(|| name.clone(), |r| reg_name(r.full_register()))
    };
    match shape {
        Shape::Reg(name) => Shape::Reg(full(name)),
        Shape::Mem { base, index, scale, disp } => Shape::Mem { base: full(base), index: full(index), scale: *scale, disp: *disp },
        _ => shape.clone(),
    }
}

/// Extensions no Android guest is offered, whose prefix rules the two decoders read differently.
const EXTENSIONS: &[&str] = &["xbegin", "xabort", "hreset", "monitorx", "mwaitx", "rdpru", "rdrand", "psmash", "rmpadjust", "rmpupdate"];

/// What the second decoder says.
struct Second {
    len: usize,
    name: String,
    shapes: Vec<Shape>,
}

macro_rules! second {
    ($module:ident, $disp:ident, $none:ident, $bytes:expr, $($wide:tt)*) => {{
        use yaxpeax_arch::LengthedInstruction;
        use yaxpeax_x86::$module::{InstDecoder, Operand as O};
        let i = InstDecoder::default().decode_slice($bytes).map_err(|e| format!("{e:?}"))?;
        let $none = String::new;
        let mut shapes = Vec::new();
        for n in 0..i.operand_count() {
            shapes.push(match i.operand(n) {
                O::ImmediateI8 { imm } => Shape::Imm(imm.into(), 8),
                O::ImmediateU8 { imm } => Shape::Imm(imm.into(), 8),
                O::ImmediateI16 { imm } => Shape::Imm(imm.into(), 16),
                O::ImmediateU16 { imm } => Shape::Imm(imm.into(), 16),
                O::ImmediateI32 { imm } => Shape::Imm(imm.into(), 32),
                O::ImmediateU32 { imm } => Shape::Imm(imm.into(), 32),
                O::Register { reg } => Shape::Reg(reg.name().into()),
                O::AbsoluteU32 { addr } => Shape::Mem { base: $none(), index: $none(), scale: 1, disp: i64::from(addr as i32) },
                O::MemDeref { base } => Shape::Mem { base: base.name().into(), index: $none(), scale: 1, disp: 0 },
                O::$disp { base, disp } => Shape::Mem { base: base.name().into(), index: $none(), scale: 1, disp: disp.into() },
                O::MemIndexScale { index, scale } => Shape::Mem { base: $none(), index: index.name().into(), scale, disp: 0 },
                O::MemIndexScaleDisp { index, scale, disp } => {
                    Shape::Mem { base: $none(), index: index.name().into(), scale, disp: disp.into() }
                }
                O::MemBaseIndexScale { base, index, scale } => {
                    Shape::Mem { base: base.name().into(), index: index.name().into(), scale, disp: 0 }
                }
                O::MemBaseIndexScaleDisp { base, index, scale, disp } => {
                    Shape::Mem { base: base.name().into(), index: index.name().into(), scale, disp: disp.into() }
                }
                $($wide)*
                other => return Err(format!("an operand this test doesn't know: {other:?}")),
            });
        }
        Ok(Second { len: i.len().to_const() as usize, name: i.opcode().to_string(), shapes })
    }};
}

fn second(mode: Mode, bytes: &[u8]) -> Result<Second, String> {
    let bytes = &bytes[..bytes.len().min(15)];
    match mode {
        Mode::Bits64 => second!(long_mode, Disp, none, bytes,
            O::ImmediateI64 { imm } => Shape::Imm(imm, 64),
            O::ImmediateU64 { imm } => Shape::Imm(imm as i64, 64),
            O::AbsoluteU64 { addr } => Shape::Mem { base: none(), index: none(), scale: 1, disp: addr as i64 },
        ),
        Mode::Bits32 => second!(protected_mode, Disp, none, bytes,
            O::AbsoluteU16 { addr } => Shape::Mem { base: none(), index: none(), scale: 1, disp: i64::from(addr as i16) },
            O::AbsoluteFarAddress { segment, address } => Shape::Imm(i64::from(segment) << 32 | i64::from(address), 48),
        ),
        Mode::Bits16 => second!(real_mode, MemDisp, none, bytes,
            O::AbsoluteU16 { addr } => Shape::Mem { base: none(), index: none(), scale: 1, disp: i64::from(addr as i16) },
            O::AbsoluteFarAddress { segment, address } => Shape::Imm(i64::from(segment) << 32 | i64::from(address), 48),
        ),
    }
}

/// Our operation under the second decoder's name for it, which has one name for a string operation's
/// sizes and for the 32- and 64-bit forms of some system ones.
fn name(i: &Insn) -> String {
    let form = format!("{:?}", i.form());
    let name = format!("{:?}", i.op()).to_lowercase();
    let string =
        ["movs", "cmps", "scas", "stos", "lods", "ins", "outs"].into_iter().find(|s| name.len() == s.len() + 1 && name.starts_with(s));
    let name = match (string, name.as_str()) {
        (Some(s), _) if form.contains("_m") && !form.contains("xmm") => s,
        (_, "call" | "jmp") if form.contains("16") && !form.contains("rm16") && !form.contains("rel") => {
            return format!("{name}f");
        }
        (_, "cmovae") => "cmovnb",
        (_, "cmovbe") => "cmovna",
        (_, "cmove") => "cmovz",
        (_, "cmovne") => "cmovnz",
        (_, "jae") => "jnb",
        (_, "jbe") => "jna",
        (_, "je") => "jz",
        (_, "jne") => "jnz",
        (_, "sete") => "setz",
        (_, "setne") => "setnz",
        (_, "loope") => "loopz",
        (_, "loopne") => "loopnz",
        (_, "int1" | "int3") => "int",
        (_, "fxsave64") => "fxsave",
        (_, "fxrstor64") => "fxrstor",
        (_, "pcmpestri64") => "pcmpestri",
        (_, "pcmpestrm64") => "pcmpestrm",
        (_, "popfd" | "popfq") => "popf",
        (_, "pushfd" | "pushfq") => "pushf",
        (_, "sysexitq") => "sysexit",
        (_, "sysretq") => "sysret",
        (_, "xlatb") => "xlat",
        (_, "fndisi") => "fdisi8087_nop",
        (_, "fneni") => "feni8087_nop",
        (_, "fnsetpm") => "fsetpm287_nop",
        (_, "movq") if form == "Movq_mm_rm64" || form == "Movq_rm64_mm" => "movd",
        // NOP under its other names, and a REX.B xchg that F3 doesn't make a pause to one of them.
        (_, "reservednop" | "pause") => "nop",
        (_, other) => other,
    };
    name.into()
}

/// The second decoder's name, with what the model makes of an instruction it lacks.
fn alias(name: &str) -> &str {
    match name {
        "tzcnt" => "bsf",
        "lzcnt" => "bsr",
        "endbr32" | "endbr64" | "prefetchw" => "nop",
        _ => name,
    }
}

/// The register under the second decoder's name.
fn reg_name(r: Reg) -> String {
    let name = format!("{r:?}").to_lowercase();
    match (name.strip_prefix("st"), name.strip_suffix('l')) {
        (Some(n), _) if r.is_st() => format!("st({n})"),
        // iced's r8l is Intel's r8b.
        (_, Some(r8)) if r8.starts_with('r') => format!("{r8}b"),
        _ => name,
    }
}

fn shapes(i: &Insn) -> Vec<Shape> {
    // A 16-bit branch wraps in 64 KiB.
    let near16 = format!("{:?}", i.form()).ends_with("_rel16");
    i.operands()
        .map(|o| match o {
            Operand::Reg(r) => Shape::Reg(reg_name(r)),
            Operand::Imm(v) => Shape::Imm(v as i64, 64),
            // The second decoder leaves a relative branch relative.
            Operand::Near(to) if near16 => Shape::Imm(i64::from(to.wrapping_sub(i.next_pc()) as i16), 64),
            Operand::Near(to) => Shape::Imm(to.wrapping_sub(i.next_pc()) as i64, 64),
            Operand::Far { selector, offset } => Shape::Imm(i64::from(selector) << 32 | i64::from(offset), 48),
            Operand::Mem(m) => {
                let disp = match m.addr_size {
                    2 => i64::from(m.disp as i16),
                    4 => i64::from(m.disp as i32),
                    _ => m.disp as i64,
                };
                let (base, disp) = match (m.rip_relative, m.addr_size) {
                    (true, 4) => ("eip".into(), i64::from((m.disp.wrapping_sub(i.next_pc())) as i32)),
                    (true, _) => ("rip".into(), m.disp.wrapping_sub(i.next_pc()) as i64),
                    _ => (m.base.map(reg_name).unwrap_or_default(), disp),
                };
                Shape::Mem { base, index: m.index.map(reg_name).unwrap_or_default(), scale: m.scale, disp }
            }
        })
        .collect()
}

/// Whether the operands are the same. An immediate counts as wide as its encoding: how far it is
/// extended is ours to say (src/tests.rs).
fn same(ours: &[Shape], theirs: &[Shape]) -> bool {
    ours.len() == theirs.len()
        && ours.iter().zip(theirs).all(|(a, b)| match (a, b) {
            (Shape::Imm(a, _), Shape::Imm(b, bits)) => (a ^ b) << (64 - bits) == 0,
            _ => a == b,
        })
}
