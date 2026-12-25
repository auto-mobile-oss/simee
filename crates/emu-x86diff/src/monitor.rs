//! The program that runs cases on a real CPU: 64-bit ring 0 code that enters one case after another and
//! writes down how each ended, so that one VM entry runs many.
//!
//! For each slot (`layout.rs`) it loads CR3, points IST1 of the TSS at the slot's record, loads the
//! registers and enters the case with `iretq`. Every vector of the IDT leads back to it on that stack, so
//! the CPU itself writes the frame into the record, whatever the case did to RSP; the stub adds the
//! vector and the general registers. After the last slot it writes [`DONE`] to a port, which is the
//! only exit.
//!
//! The bytes were assembled with clang from the text beside them; a test decodes them again.

use crate::layout::{MONITOR, STUBS};

/// The port the monitor writes [`DONE`] to when every slot has run.
pub const DONE_PORT: u16 = 0x5e1;
pub const DONE: u32 = u32::from_le_bytes(*b"DONE");

/// Offset of [`LEAVE`] from [`ENTER`].
const LEAVE_AT: u64 = 0x100;

/// The next slot's control page, as a linear address.
pub const CURRENT: u64 = MONITOR + 0x800;
/// Slots still to run.
pub const LEFT: u64 = MONITOR + 0x808;
pub const TSS: u64 = MONITOR + 0x900;

/// Enters the slot at `cur`. The offsets from r15 are `layout::control`'s, and RSP is `layout::FRAME`.
#[rustfmt::skip]
const ENTER: &[(&[u8], &str)] = &[
    (&[0x4c, 0x8b, 0x3d, 0xf9, 0x07, 0x00, 0x00], "mov r15, [cur]"),
    (&[0x48, 0xff, 0x0d, 0xfa, 0x07, 0x00, 0x00], "dec [left]"),
    (&[0x0f, 0x88, 0x6a, 0x01, 0x00, 0x00], "js done"),
    (&[0x49, 0x8b, 0x07], "mov rax, [r15]"),
    (&[0x0f, 0x22, 0xd8], "mov cr3, rax"),
    (&[0x49, 0x8d, 0x87, 0x00, 0x08, 0x00, 0x00], "lea rax, [r15+0x800]"),
    (&[0x48, 0x89, 0x05, 0xfc, 0x08, 0x00, 0x00], "mov [ist1], rax"),
    (&[0x49, 0x0f, 0xae, 0x8f, 0x00, 0x02, 0x00, 0x00], "fxrstor64 [r15+0x200]"),
    (&[0x41, 0x8e, 0x5f, 0x18], "mov ds, [r15+0x18]"),
    (&[0x41, 0x8e, 0x47, 0x1a], "mov es, [r15+0x1a]"),
    (&[0x41, 0x8e, 0x67, 0x1c], "mov fs, [r15+0x1c]"),
    (&[0x41, 0x8e, 0x6f, 0x1e], "mov gs, [r15+0x1e]"),
    (&[0x49, 0x8b, 0x47, 0x08], "mov rax, [r15+0x8]"),
    (&[0xf3, 0x48, 0x0f, 0xae, 0xd0], "wrfsbase rax"),
    (&[0x49, 0x8b, 0x47, 0x10], "mov rax, [r15+0x10]"),
    (&[0xf3, 0x48, 0x0f, 0xae, 0xd8], "wrgsbase rax"),
    (&[0x48, 0xbc, 0x20, 0x00, 0x00, 0x00, 0x80, 0x80, 0xff, 0xff], "mov rsp, 0xffff808000000020"),
    (&[0x49, 0x8b, 0x87, 0x80, 0x00, 0x00, 0x00], "mov rax, [r15+0x80]"),
    (&[0x49, 0x8b, 0x8f, 0x88, 0x00, 0x00, 0x00], "mov rcx, [r15+0x88]"),
    (&[0x49, 0x8b, 0x97, 0x90, 0x00, 0x00, 0x00], "mov rdx, [r15+0x90]"),
    (&[0x49, 0x8b, 0x9f, 0x98, 0x00, 0x00, 0x00], "mov rbx, [r15+0x98]"),
    (&[0x49, 0x8b, 0xaf, 0xa8, 0x00, 0x00, 0x00], "mov rbp, [r15+0xa8]"),
    (&[0x49, 0x8b, 0xb7, 0xb0, 0x00, 0x00, 0x00], "mov rsi, [r15+0xb0]"),
    (&[0x49, 0x8b, 0xbf, 0xb8, 0x00, 0x00, 0x00], "mov rdi, [r15+0xb8]"),
    (&[0x4d, 0x8b, 0x87, 0xc0, 0x00, 0x00, 0x00], "mov r8, [r15+0xc0]"),
    (&[0x4d, 0x8b, 0x8f, 0xc8, 0x00, 0x00, 0x00], "mov r9, [r15+0xc8]"),
    (&[0x4d, 0x8b, 0x97, 0xd0, 0x00, 0x00, 0x00], "mov r10, [r15+0xd0]"),
    (&[0x4d, 0x8b, 0x9f, 0xd8, 0x00, 0x00, 0x00], "mov r11, [r15+0xd8]"),
    (&[0x4d, 0x8b, 0xa7, 0xe0, 0x00, 0x00, 0x00], "mov r12, [r15+0xe0]"),
    (&[0x4d, 0x8b, 0xaf, 0xe8, 0x00, 0x00, 0x00], "mov r13, [r15+0xe8]"),
    (&[0x4d, 0x8b, 0xb7, 0xf0, 0x00, 0x00, 0x00], "mov r14, [r15+0xf0]"),
    (&[0x4d, 0x8b, 0xbf, 0xf8, 0x00, 0x00, 0x00], "mov r15, [r15+0xf8]"),
    (&[0x48, 0xcf], "iretq"),
];

/// Where the stubs jump, with the vector pushed.
#[rustfmt::skip]
const LEAVE: &[(&[u8], &str)] = &[
    (&[0x41, 0x57], "push r15"),
    (&[0x41, 0x56], "push r14"),
    (&[0x41, 0x55], "push r13"),
    (&[0x41, 0x54], "push r12"),
    (&[0x41, 0x53], "push r11"),
    (&[0x41, 0x52], "push r10"),
    (&[0x41, 0x51], "push r9"),
    (&[0x41, 0x50], "push r8"),
    (&[0x57], "push rdi"),
    (&[0x56], "push rsi"),
    (&[0x55], "push rbp"),
    (&[0x53], "push rbx"),
    (&[0x52], "push rdx"),
    (&[0x51], "push rcx"),
    (&[0x50], "push rax"),
    (&[0x4c, 0x8b, 0x3d, 0xe2, 0x06, 0x00, 0x00], "mov r15, [cur]"),
    (&[0x49, 0x89, 0xa7, 0x00, 0x06, 0x00, 0x00], "mov [r15+0x600], rsp"),
    (&[0x0f, 0x20, 0xd0], "mov rax, cr2"),
    (&[0x49, 0x89, 0x87, 0x08, 0x06, 0x00, 0x00], "mov [r15+0x608], rax"),
    (&[0x49, 0x0f, 0xae, 0x87, 0x00, 0x04, 0x00, 0x00], "fxsave64 [r15+0x400]"),
    (&[0xf3, 0x48, 0x0f, 0xae, 0xc0], "rdfsbase rax"),
    (&[0x49, 0x89, 0x87, 0x10, 0x06, 0x00, 0x00], "mov [r15+0x610], rax"),
    (&[0xf3, 0x48, 0x0f, 0xae, 0xc8], "rdgsbase rax"),
    (&[0x49, 0x89, 0x87, 0x18, 0x06, 0x00, 0x00], "mov [r15+0x618], rax"),
    (&[0x41, 0x8c, 0x9f, 0x20, 0x06, 0x00, 0x00], "mov [r15+0x620], ds"),
    (&[0x41, 0x8c, 0x87, 0x22, 0x06, 0x00, 0x00], "mov [r15+0x622], es"),
    (&[0x41, 0x8c, 0xa7, 0x24, 0x06, 0x00, 0x00], "mov [r15+0x624], fs"),
    (&[0x41, 0x8c, 0xaf, 0x26, 0x06, 0x00, 0x00], "mov [r15+0x626], gs"),
    (&[0x49, 0x81, 0xc7, 0x00, 0x00, 0x01, 0x00], "add r15, 0x10000"),
    (&[0x4c, 0x89, 0x3d, 0x87, 0x06, 0x00, 0x00], "mov [rip+0x687], r15 # 0x800 <cur>"),
    (&[0xe9, 0x82, 0xfe, 0xff, 0xff], "jmp again"),
    // done:
    (&[0xb8, 0x44, 0x4f, 0x4e, 0x45], "mov eax, 0x454e4f44"),
    (&[0xba, 0xe1, 0x05, 0x00, 0x00], "mov edx, 0x5e1"),
    (&[0xef], "out dx, eax"),
    (&[0xe9, 0x72, 0xfe, 0xff, 0xff], "jmp again"),
    (&[0x00, 0x00], "add byte ptr [rax], al"),
];

/// The length of one vector's stub: `push vector; jmp leave`, and padding.
pub const STUB_LEN: u64 = 16;

/// The monitor's code by linear address.
pub fn code() -> Vec<(u64, Vec<u8>)> {
    let bytes = |rows: &[(&[u8], &str)]| rows.iter().flat_map(|(b, _)| b.iter().copied()).collect::<Vec<u8>>();
    let mut stubs = Vec::new();
    for vector in 0..256u64 {
        let at = STUBS + vector * STUB_LEN;
        stubs.push(0x68);
        stubs.extend((vector as u32).to_le_bytes());
        stubs.push(0xe9);
        stubs.extend(((MONITOR + LEAVE_AT).wrapping_sub(at + 10) as u32).to_le_bytes());
        stubs.extend([0xcc; STUB_LEN as usize - 10]);
    }
    vec![(MONITOR, bytes(ENTER)), (MONITOR + LEAVE_AT, bytes(LEAVE)), (STUBS, stubs)]
}

#[cfg(test)]
mod tests {
    use emu_x86dec::{Mode, Model, Operand, decode};

    use super::*;

    /// Every row is one instruction, and the rip-relative ones name what their text says.
    #[test]
    fn each_row_is_the_one_instruction_it_says() {
        for (start, rows) in [(MONITOR, ENTER), (MONITOR + LEAVE_AT, LEAVE)] {
            let mut pc = start;
            for (bytes, text) in rows {
                let insn = decode(&Model::ANDROID, Mode::Bits64, bytes, pc).unwrap_or_else(|e| panic!("{text}: {e:?}"));
                assert_eq!(insn.len(), bytes.len(), "{text}");
                let op = format!("{:?}", insn.op()).to_lowercase();
                assert_eq!(text.split(' ').next(), Some(op.as_str()));
                for (label, at) in [("[cur]", CURRENT), ("[left]", LEFT), ("[ist1]", TSS + 0x24)] {
                    if text.contains(label) {
                        assert_eq!(insn.mem().map(|m| m.disp), Some(at), "{text}");
                    }
                }
                for operand in insn.operands() {
                    if let Operand::Near(target) = operand {
                        assert!(target == MONITOR || text.contains("done"), "{text}: {target:#x}");
                    }
                }
                pc += bytes.len() as u64;
            }
            assert!(pc < if start == MONITOR { MONITOR + LEAVE_AT } else { CURRENT });
        }
    }

    #[test]
    fn each_stub_pushes_its_vector_and_leaves() {
        let (at, stubs) = code().pop().expect("the stubs are last");
        for vector in 0..256u64 {
            let pc = at + vector * STUB_LEN;
            let bytes = &stubs[(vector * STUB_LEN) as usize..];
            let push = decode(&Model::ANDROID, Mode::Bits64, bytes, pc).expect("push");
            assert_eq!(push.operand(0), Some(Operand::Imm(vector)));
            let jump = decode(&Model::ANDROID, Mode::Bits64, &bytes[push.len()..], push.next_pc()).expect("jmp");
            assert_eq!(jump.operand(0), Some(Operand::Near(MONITOR + LEAVE_AT)));
        }
    }
}
