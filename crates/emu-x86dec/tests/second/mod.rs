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
    /// They differ and [`known`] says which is right.
    Known(&'static str),
    /// They differ.
    Differ(String),
}

/// Compares the decoders on the instruction at the start of `bytes`.
pub fn compare(model: &Model, mode: Mode, bytes: &[u8], pc: u64) -> Verdict {
    let ours = decode(model, mode, bytes, pc);
    let theirs = second(mode, bytes);
    let why = match (&ours, &theirs) {
        (Err(Fault::NeedMore), _) => return Verdict::Same,
        // Not in the model: there is nothing to check it against.
        (Err(Fault::NotOffered(..)), _) | (Err(_), Err(_)) => return Verdict::Same,
        (Err(e), Ok(s)) => format!("{e:?}, the second decoder has {} ({} bytes)", s.name, s.len),
        (Ok(i), Err(e)) => format!("{:?}, the second decoder has {e}", i.form()),
        (Ok(i), Ok(s)) => {
            let (name, shapes) = (name(i), shapes(i));
            if i.len() != s.len {
                format!("{:?}: {} bytes, the second decoder {} ({})", i.form(), i.len(), s.len, s.name)
            } else if name != alias(&s.name) {
                format!("{:?}: {name}, the second decoder {}", i.form(), s.name)
            } else if !same(&shapes, &s.shapes) {
                format!("{:?}: {shapes:?}, the second decoder {:?}", i.form(), s.shapes)
            } else {
                return Verdict::Same;
            }
        }
    };
    match known(mode, bytes, ours.ok().as_ref(), theirs.ok().as_ref()) {
        Some(reason) => Verdict::Known(reason),
        None => Verdict::Differ(why),
    }
}

/// Differences looked at one by one against Intel's manual, by what the second decoder does.
fn known(mode: Mode, _bytes: &[u8], ours: Option<&Insn>, theirs: Option<&Second>) -> Option<&'static str> {
    let form = ours.map(|i| format!("{:?}", i.form())).unwrap_or_default();
    let name = theirs.map(|s| s.name.as_str()).unwrap_or_default();
    match (ours, theirs) {
        (Some(_), Some(_)) if mode == Mode::Bits32 && form.contains("_rel16") => {
            Some("reads a 32-bit displacement after 66 in 32-bit code")
        }
        (Some(_), None) if form.ends_with("_82") => Some("lacks opcode 82, which is 80 outside 64-bit mode"),
        (Some(_), None) if form.starts_with("Jmp_ptr16") => Some("lacks the direct far jump"),
        (Some(_), None) if form.starts_with("Mov_") && form.contains("Sreg") => {
            Some("refuses REX.R on a segment register, which the CPU ignores")
        }
        (None, Some(_)) if name.starts_with('v') || EXTENSIONS.contains(&name) => {
            Some("has an instruction of an extension that is left out here, with a prefix it doesn't take or registers it can't")
        }
        _ => None,
    }
}

/// Extensions no Android guest is offered, whose stricter prefix rules the two decoders read differently.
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
        (_, "call" | "jmp") if form.contains("16") && !form.contains("rm16") && !form.contains("rel16") => {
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

fn shapes(i: &Insn) -> Vec<Shape> {
    let reg = |r: Reg| {
        let name = format!("{r:?}").to_lowercase();
        match (name.strip_prefix("st"), name.strip_suffix('l')) {
            (Some(n), _) if r.is_st() => format!("st({n})"),
            // iced's r8l is Intel's r8b.
            (_, Some(r8)) if r8.starts_with('r') => format!("{r8}b"),
            _ => name,
        }
    };
    i.operands()
        .map(|o| match o {
            Operand::Reg(r) => Shape::Reg(reg(r)),
            Operand::Imm(v) => Shape::Imm(v as i64, 64),
            // The second decoder leaves a relative branch relative.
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
                    (true, _) => ("rip".into(), m.disp.wrapping_sub(i.next_pc()) as i64, 64),
                    _ => (m.base.map(reg).unwrap_or_default(), disp),
                };
                Shape::Mem { base, index: m.index.map(reg).unwrap_or_default(), scale: m.scale, disp }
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
