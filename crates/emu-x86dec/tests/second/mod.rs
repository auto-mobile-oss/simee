//! The same instruction from a second decoder (yaxpeax-x86, written apart from iced-x86), and whether
//! the two agree on its length, operation and operands. Shared by tests/agree.rs and the
//! `x86_coverage` example, which compares every instruction a guest ran.

use simee_emu_x86dec::{Fault, Form, Insn, Mode, Model, Op, Operand, Reg, decode};

/// An operand reduced to what both decoders say the same way.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Shape {
    Reg(String),
    Mem { base: String, index: String, scale: u8, disp: i64 },
    Imm(i64),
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

/// Differences looked at one by one against the manuals. None is about what a guest was seen to run.
fn known(_mode: Mode, _bytes: &[u8], _ours: Option<&Insn>, _theirs: Option<&Second>) -> Option<&'static str> {
    None
}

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
                O::ImmediateI8 { imm } => Shape::Imm(imm.into()),
                O::ImmediateU8 { imm } => Shape::Imm(imm.into()),
                O::ImmediateI16 { imm } => Shape::Imm(imm.into()),
                O::ImmediateU16 { imm } => Shape::Imm(imm.into()),
                O::ImmediateI32 { imm } => Shape::Imm(imm.into()),
                O::ImmediateU32 { imm } => Shape::Imm(imm.into()),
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
            O::ImmediateI64 { imm } => Shape::Imm(imm),
            O::ImmediateU64 { imm } => Shape::Imm(imm as i64),
            O::AbsoluteU64 { addr } => Shape::Mem { base: none(), index: none(), scale: 1, disp: addr as i64 },
        ),
        Mode::Bits32 => second!(protected_mode, Disp, none, bytes,
            O::AbsoluteU16 { addr } => Shape::Mem { base: none(), index: none(), scale: 1, disp: i64::from(addr as i16) },
            O::AbsoluteFarAddress { segment, address } => Shape::Imm(i64::from(segment) << 32 | i64::from(address)),
        ),
        Mode::Bits16 => second!(real_mode, MemDisp, none, bytes,
            O::AbsoluteU16 { addr } => Shape::Mem { base: none(), index: none(), scale: 1, disp: i64::from(addr as i16) },
            O::AbsoluteFarAddress { segment, address } => Shape::Imm(i64::from(segment) << 32 | i64::from(address)),
        ),
    }
}

/// Our operation under the second decoder's name for it.
fn name(i: &Insn) -> String {
    format!("{:?}", i.op()).to_lowercase()
}

/// The second decoder's name under ours.
fn alias(name: &str) -> &str {
    name
}

fn shapes(i: &Insn) -> Vec<Shape> {
    let reg = |r: Reg| format!("{r:?}").to_lowercase();
    i.operands()
        .map(|o| match o {
            Operand::Reg(r) => Shape::Reg(reg(r)),
            Operand::Imm(v) => Shape::Imm(v as i64),
            // The second decoder leaves a relative branch relative.
            Operand::Near(to) => Shape::Imm(to.wrapping_sub(i.next_pc()) as i64),
            Operand::Far { selector, offset } => Shape::Imm(i64::from(selector) << 32 | i64::from(offset)),
            Operand::Mem(m) => {
                let disp = match m.addr_size {
                    2 => i64::from(m.disp as i16),
                    4 => i64::from(m.disp as i32),
                    _ => m.disp as i64,
                };
                let (base, disp) = match (m.rip_relative, m.addr_size) {
                    (true, 4) => ("eip".into(), i64::from((m.disp.wrapping_sub(i.next_pc())) as i32)),
                    (true, _) => ("rip".into(), m.disp.wrapping_sub(i.next_pc()) as i64),
                    _ => (m.base.map(reg).unwrap_or_default(), disp),
                };
                Shape::Mem { base, index: m.index.map(reg).unwrap_or_default(), scale: m.scale, disp }
            }
        })
        .collect()
}

/// Whether the operands are the same. Immediates compare as far as the narrower side goes: one
/// decoder sign-extends where the other keeps the encoding's width.
fn same(ours: &[Shape], theirs: &[Shape]) -> bool {
    ours.len() == theirs.len()
        && ours.iter().zip(theirs).all(|(a, b)| match (a, b) {
            (Shape::Imm(a), Shape::Imm(b)) => a == b || *a as u32 == *b as u32 && (i32::try_from(*b).is_ok() || u32::try_from(*b).is_ok()),
            _ => a == b,
        })
}
