//! Instructions as text, for reports: the operation, then the operands in Intel's order.

use std::fmt::Write as _;

use emu_x86dec::{Insn, Mem, Operand, Reg};

use crate::case::Case;

/// One line for each instruction: address, bytes, text and form.
pub fn listing(case: &Case) -> String {
    let mut out = String::new();
    for insn in case.instructions() {
        let start = (insn.pc() - case.at) as usize;
        let bytes = crate::case::hex(&case.code[start..(start + insn.len()).min(case.code.len())]);
        let _ = writeln!(out, "  {:x}  {bytes:<22} {:<36} {:?}", insn.pc(), text(&insn), insn.form());
    }
    out
}

pub fn text(insn: &Insn) -> String {
    let mut out = String::new();
    for (on, name) in [(insn.lock(), "lock "), (insn.rep(), "rep "), (insn.repne(), "repne ")] {
        if on {
            out += name;
        }
    }
    out += &format!("{:?}", insn.op()).to_lowercase();
    for (n, operand) in insn.operands().enumerate() {
        out += if n == 0 { " " } else { ", " };
        out += &match operand {
            Operand::Reg(r) => name(r),
            Operand::Imm(n) | Operand::Near(n) => format!("{n:#x}"),
            Operand::Far { selector, offset } => format!("{selector:#x}:{offset:#x}"),
            Operand::Mem(m) => memory(&m),
        };
    }
    out
}

fn name(r: Reg) -> String {
    format!("{r:?}").to_lowercase()
}

fn memory(m: &Mem) -> String {
    let mut parts: Vec<String> = m.base.map(name).into_iter().collect();
    if let Some(index) = m.index {
        parts.push(if m.scale == 1 { name(index) } else { format!("{}*{}", name(index), m.scale) });
    }
    if m.disp != 0 || parts.is_empty() {
        parts.push(format!("{:#x}", m.disp));
    }
    format!("{}:[{}]", name(m.seg), parts.join("+"))
}

#[cfg(test)]
mod tests {
    use emu_x86dec::Mode;

    use super::*;

    #[test]
    fn an_instruction_reads_as_one_would_write_it() {
        let code = vec![0xf0, 0x48, 0x01, 0x44, 0x8b, 0x10, 0xf3, 0xa4];
        let case = Case { code, ..Case::new(Mode::Bits64, false) };
        let insns = case.instructions();
        assert_eq!(text(&insns[0]), "lock add ds:[rbx+rcx*4+0x10], rax");
        assert_eq!(text(&insns[1]), "rep movsb es:[rdi], ds:[rsi]");
        assert!(listing(&case).contains("1400  f04801448b10           lock add"));
    }
}
