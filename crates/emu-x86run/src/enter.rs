//! Into translated code and out again: the entry, and the stubs a block calls.
//!
//! `emu_x86gen`'s crate description is the contract. A stub that goes out to Rust stores the guest's registers in
//! the area, takes the host's back and returns from the entry; [`Area::run`] then makes the state exact
//! with the block's points and says why.

use std::cell::Cell;
use std::ffi::c_void;

use emu_x86cache::Block;
use emu_x86cpu::{CpuState, Msrs, offset, rflags, seg};
use emu_x86gen::area;
use emu_x86walk::{Access, By, Operation};

use crate::area::{Area, Resume, own};
use crate::code::Mark;
use crate::{Blocks, CodeMemory, Filled, Left, Memory, fault, flags, second, sys};

/// Which way translated code was left.
pub(crate) mod reason {
    pub const MISS: u32 = 1;
    pub const POLL: u32 = 2;
    pub const INTERPRET: u32 = 3;
    pub const EXIT: u32 = 4;
    /// An indirect jump to an address the jump cache doesn't have.
    pub const INDIRECT: u32 = 5;
    /// The poll of an indirect jump.
    pub const INDIRECT_POLL: u32 = 6;
    /// An exception of the host's CPU.
    pub const FAULT: u32 = 7;
    /// An access through a kept entry that holds nothing.
    pub const KEPT: u32 = 8;
    /// The interpreter's turn, at the address in r11.
    pub const LEAVE: u32 = 9;
    /// A `call` that found the return stack full. It is empty now, and the call hasn't happened.
    pub const FULL: u32 = 10;
    /// A shared block asks for one of its own address, which is in r11.
    pub const OWN: u32 = 11;
}

unsafe extern "C" {
    fn simee_x86run_enter();
    fn simee_x86run_reenter();
    static simee_x86run_miss: u8;
    static simee_x86run_poll: u8;
    static simee_x86run_interpret: u8;
    static simee_x86run_exit: u8;
    static simee_x86run_indirect: u8;
    static simee_x86run_underflow: u8;
    static simee_x86run_landing: u8;
    static simee_x86run_x87: u8;
    static simee_x86run_x87_here: u8;
    static simee_x86run_syscall: u8;
    static simee_x86run_sysret: u8;
    static simee_x86run_string: u8;
    static simee_x86run_leave: u8;
    static simee_x86run_compare: u8;
    static simee_x86run_own: u8;
}

/// The addresses that go in the area, and where.
pub(crate) fn stubs() -> [(usize, usize); 11] {
    [
        (area::stub::MISS, (&raw const simee_x86run_miss).addr()),
        (area::stub::POLL, (&raw const simee_x86run_poll).addr()),
        (area::stub::INTERPRET, (&raw const simee_x86run_interpret).addr()),
        (area::stub::EXIT, (&raw const simee_x86run_exit).addr()),
        (area::stub::INDIRECT, (&raw const simee_x86run_indirect).addr()),
        (area::stub::SYSCALL, (&raw const simee_x86run_syscall).addr()),
        (area::stub::SYSRET, (&raw const simee_x86run_sysret).addr()),
        (area::stub::STRING, (&raw const simee_x86run_string).addr()),
        (area::stub::LEAVE, (&raw const simee_x86run_leave).addr()),
        (area::stub::COMPARE, (&raw const simee_x86run_compare).addr()),
        (area::stub::OWN, (&raw const simee_x86run_own).addr()),
    ]
}

/// What a block calls before it uses the x87 registers, when the CPU has the guest's and when not.
fn x87_stub(here: bool) -> usize {
    if here { (&raw const simee_x86run_x87_here).addr() } else { (&raw const simee_x86run_x87).addr() }
}

/// What the bottom of the return stack returns to.
pub(crate) fn underflow() -> usize {
    (&raw const simee_x86run_underflow).addr()
}

/// Where the fault handler sends a thread.
pub(crate) fn landing() -> usize {
    (&raw const simee_x86run_landing).addr()
}

// Everything in here addresses the area through GS. The first byte of `STATE` is the area's.
std::arch::global_asm!(
    ".pushsection .text.simee_x86run,\"ax\",@progbits",
    ".p2align 6",
    ".irp name,enter,reenter,miss,poll,interpret,exit,indirect,underflow,landing,x87,x87_here,syscall,sysret,string,leave,compare,own",
    ".globl simee_x86run_\\name",
    ".hidden simee_x86run_\\name",
    // So that a profile names them.
    ".type simee_x86run_\\name, @function",
    ".endr",
    // extern "C" fn(): GS base is a view of the area. Loads the guest and jumps to ENTER_AT. Returns when a stub
    // leaves, with the registers the ABI has a callee keep (SysV x86-64 3.2.1) as they were, MXCSR included.
    "simee_x86run_enter:",
    "push rbp",
    "push rbx",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    "stmxcsr gs:[{HOST_MXCSR}]",
    "mov gs:[{HOST_RSP}], rsp",
    // Back into a block that had the x87 registers: with SSE's in one.
    "cmp dword ptr gs:[{X87}], 0",
    "je 15f",
    "fnstcw gs:[{HOST_CW}]",
    "fxrstor64 gs:[{FPU}]",
    "jmp 17f",
    "15:",
    // Loading MXCSR is slow, so only one that isn't there already.
    "mov eax, gs:[{HOST_MXCSR}]",
    "cmp eax, gs:[{FPU} + 24]",
    "je 13f",
    "ldmxcsr gs:[{FPU} + 24]",
    "13:",
    ".irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15",
    "movaps xmm\\n, gs:[{FPU} + 160 + 16 * \\n]",
    ".endr",
    "17:",
    "mov rsp, gs:[{RETURN_SP}]",
    "mov rcx, gs:[{GPR} + 8 * 1]",
    "mov rdx, gs:[{GPR} + 8 * 2]",
    "mov rbx, gs:[{GPR} + 8 * 3]",
    "mov r13, gs:[{GPR} + 8 * 4]",
    "mov rbp, gs:[{GPR} + 8 * 5]",
    "mov rsi, gs:[{GPR} + 8 * 6]",
    "mov rdi, gs:[{GPR} + 8 * 7]",
    "mov r8, gs:[{GPR} + 8 * 8]",
    "mov r9, gs:[{GPR} + 8 * 9]",
    "mov r12, gs:[{GPR} + 8 * 12]",
    "mov r14, gs:[{GPR} + 8 * 14]",
    "mov r15, gs:[{GPR} + 8 * 15]",
    "mov r10, gs:[{R10}]",
    "mov r11, gs:[{R11}]",
    // AL is 0 or 1: adding 7fh overflows for 1. SAHF then loads the others and leaves OF.
    "movzx eax, word ptr gs:[{FLAGS}]",
    "add al, 0x7f",
    "sahf",
    "mov rax, gs:[{GPR}]",
    "jmp qword ptr gs:[{ENTER_AT}]",
    // The entry to go on in the miss stub, whose `ret` takes out of the CPU's list of returns what this puts in.
    "simee_x86run_reenter:",
    "call 14f",
    "ud2",
    "14:",
    "lea rsp, [rsp + 8]",
    "jmp simee_x86run_enter",
    // Called by a block whose TLB check failed. r10: the address, r11d: area::access. Finds the page in the
    // second table, copies it to the first and returns the offset in the page in r10 and the host's page in r11.
    ".p2align 6",
    "simee_x86run_miss:",
    "mov gs:[{SAVE}], rax",
    "lahf",
    "seto al",
    "mov gs:[{FLAGS}], ax",
    "mov gs:[{SAVE} + 8], rcx",
    "mov gs:[{SAVE} + 16], rdx",
    "inc qword ptr gs:[{MISSES}]",
    // Does it cross the page's end?
    "mov eax, r10d",
    "and eax, 0xfff",
    "movzx ecx, r11w",
    "add eax, ecx",
    "cmp eax, 0x1000",
    "ja 80f",
    // rax: the tag to look for. rcx: the set, 128 bytes each.
    "mov rax, r10",
    "and rax, -0x1000",
    "or rax, gs:[{SPACE}]",
    "mov ecx, r10d",
    "shr ecx, 5",
    "and ecx, 0x1ff80",
    "test r10, r10",
    "js 21f",
    "xor rcx, gs:[{TURN}]",
    "21:",
    "add rcx, gs:[{SECOND}]",
    "test r11d, {WRITE}",
    "jnz 20f",
    ".irp n,0,1,2,3",
    "mov rdx, [rcx + 32 * \\n]",
    "xor rdx, rax",
    "test rdx, [rcx + 32 * \\n + 24]",
    "jz 3\\n\\()f",
    ".endr",
    "jmp 81f",
    "20:",
    ".irp n,0,1,2,3",
    "mov rdx, [rcx + 32 * \\n + 8]",
    "xor rdx, rax",
    "test rdx, [rcx + 32 * \\n + 24]",
    "jz 3\\n\\()f",
    ".endr",
    "jmp 81f",
    "33:",
    "add rcx, 32",
    "32:",
    "add rcx, 32",
    "31:",
    "add rcx, 32",
    "30:",
    // rdx: the host's page and its flags. May this code use such a page?
    "mov rdx, [rcx + 16]",
    "mov eax, r11d",
    "shr eax, 16",
    "and eax, edx",
    "test al, {KERNEL} | {USER}",
    "jz 81f",
    // rax: the first table's slot. rsi: its read tag. rcx: its write tag, or an empty one: all ones in slot 0, else 0.
    "mov gs:[{SAVE} + 24], rsi",
    "mov rsi, r10",
    "and rsi, -0x1000",
    "mov eax, r10d",
    "shr eax, 7",
    "and eax, {TLB_MASK}",
    "cmp eax, 1",
    "sbb rcx, rcx",
    "test dl, {WRITABLE}",
    "cmovnz rcx, rsi",
    // Which table: by what the code may use, not by the page.
    "test r11d, {ACCESS_USER}",
    "jz 40f",
    "add eax, {USER_TLB} - {KERNEL_TLB}",
    "test r11d, {ACCESS_KERNEL}",
    "jz 40f",
    "add eax, {BOTH_TLB} - {USER_TLB}",
    "mov byte ptr gs:[{BOTH}], 1",
    "40:",
    "mov gs:[rax + {KERNEL_TLB}], rsi",
    "mov gs:[rax + {KERNEL_TLB} + 8], rcx",
    "mov rcx, rdx",
    "and rcx, -0x1000",
    "mov gs:[rax + {KERNEL_TLB} + 16], rcx",
    "test r11d, {KEPT}",
    "jnz 60f",
    "50:",
    "mov r11, rcx",
    "and r10d, 0xfff",
    "mov rsi, gs:[{SAVE} + 24]",
    "mov rdx, gs:[{SAVE} + 16]",
    "mov rcx, gs:[{SAVE} + 8]",
    "mov rax, gs:[{SAVE}]",
    "ret",
    // Keep the page for the stack, if it may be written and is of the code's own kind: a user page that the
    // kernel reached with AC set would stay within its reach after `clac`.
    "60:",
    "test dl, {WRITABLE}",
    "jz 50b",
    "test dl, {USER}",
    "jnz 61f",
    "mov gs:[{STACK_KERNEL}], rsi",
    "mov gs:[{STACK_KERNEL} + 8], rsi",
    "mov gs:[{STACK_KERNEL} + 16], rcx",
    "jmp 50b",
    "61:",
    "test r11d, {ACCESS_KERNEL}",
    "jnz 50b",
    "mov gs:[{STACK_USER}], rsi",
    "mov gs:[{STACK_USER} + 8], rsi",
    "mov gs:[{STACK_USER} + 16], rcx",
    "jmp 50b",
    "80:",
    "mov dword ptr gs:[{REASON}], {INTERPRET}",
    "jmp 82f",
    "81:",
    "mov dword ptr gs:[{REASON}], {MISS}",
    "82:",
    "mov rdx, gs:[{SAVE} + 16]",
    "mov rcx, gs:[{SAVE} + 8]",
    "mov rax, gs:[{SAVE}]",
    "mov gs:[{GPR}], rax",
    "mov gs:[{R10}], r10",
    "mov r10, [rsp]",
    "mov gs:[{SITE}], r10",
    "lea r10, [rip + 83f]",
    "mov [rsp], r10",
    "mov r10, gs:[{R10}]",
    "ret",
    "83:",
    "jmp 95f",
    // Called by a block before its first x87 or MMX instruction. `Area::go` has this in the area for a guest whose registers aren't
    // in the CPU, and the `ret` after it otherwise. FXRSTOR loads SSE's too, so the image has to have them first. Keeps every
    // register and the flags.
    ".p2align 4",
    "simee_x86run_x87:",
    ".irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15",
    "movaps gs:[{FPU} + 160 + 16 * \\n], xmm\\n",
    ".endr",
    "stmxcsr gs:[{FPU} + 24]",
    "fnstcw gs:[{HOST_CW}]",
    "fxrstor64 gs:[{FPU}]",
    "mov gs:[{R10}], r10",
    "lea r10, [rip + simee_x86run_x87_here]",
    "mov gs:[{X87_STUB}], r10",
    "mov r10, gs:[{R10}]",
    "mov dword ptr gs:[{X87}], 1",
    ".p2align 4",
    "simee_x86run_x87_here:",
    "ret",
    // Called; never return to the block, but for poll's, through `Area::go`.
    "simee_x86run_poll:",
    "mov dword ptr gs:[{REASON}], {POLL}",
    "jmp 90f",
    "simee_x86run_interpret:",
    "mov dword ptr gs:[{REASON}], {INTERPRET}",
    "jmp 90f",
    "simee_x86run_exit:",
    "mov gs:[{GPR}], rax",
    "lahf",
    "seto al",
    "mov gs:[{FLAGS}], ax",
    // Of a user's block: does the jump cache have one of the other kind, shared or not? There will be no link to that.
    "mov eax, r10d",
    "shr eax, 16",
    "jz 92f",
    "cmp dword ptr gs:[{REQUEST}], 0",
    "jne 92f",
    "mov gs:[{SAVE} + 8], rcx",
    "mov rax, r11",
    "shr rax, 12",
    "xor eax, r11d",
    "and eax, {JUMPS_MASK}",
    "cmp gs:[rax + {USER_JUMPS}], r11",
    "je 67f",
    "xor eax, 16",
    "cmp gs:[rax + {USER_JUMPS}], r11",
    "je 67f",
    "xor eax, 48",
    "cmp gs:[rax + {USER_JUMPS}], r11",
    "je 67f",
    "xor eax, 16",
    "cmp gs:[rax + {USER_JUMPS}], r11",
    "jne 91f",
    "67:",
    "mov rcx, gs:[rax + {USER_JUMPS} + 8]",
    "mov eax, r10d",
    "shr eax, 16",
    "and eax, 0x7fff",
    "cmp ecx, eax",
    "jne 91f",
    "shr rcx, 32",
    "add rcx, gs:[{CODE_BASE}]",
    // How shared ones begin, and no other.
    "mov eax, [rcx]",
    "and eax, 0xffffff",
    "cmp eax, {SHARED_START}",
    "sete al",
    "bt r10d, 31",
    "adc al, 0",
    "cmp al, 1",
    "jne 91f",
    // Instead of the landing's call, which the CPU's own list of returns has.
    "mov [rsp], rcx",
    "mov rcx, gs:[{SAVE} + 8]",
    "movzx eax, word ptr gs:[{FLAGS}]",
    "add al, 0x7f",
    "sahf",
    "mov rax, gs:[{GPR}]",
    "ret",
    "91:",
    "mov rcx, gs:[{SAVE} + 8]",
    "92:",
    "movzx eax, word ptr gs:[{FLAGS}]",
    "add al, 0x7f",
    "sahf",
    "mov rax, gs:[{GPR}]",
    "mov dword ptr gs:[{REASON}], {EXIT}",
    "90:",
    // The block's call stays in the CPU's own list of returns until a `ret` takes it out: this one does, and is the only one
    // that is guessed wrong. Without it each one after it in Rust would be.
    "mov gs:[{R10}], r10",
    "mov r10, [rsp]",
    "mov gs:[{SITE}], r10",
    "lea r10, [rip + simee_x86run_landing]",
    "mov [rsp], r10",
    "mov r10, gs:[{R10}]",
    "ret",
    // Jumped to. r11: the guest address.
    "simee_x86run_own:",
    "mov dword ptr gs:[{REASON}], {OWN}",
    "jmp simee_x86run_landing",
    "simee_x86run_leave:",
    "mov dword ptr gs:[{REASON}], {LEAVE}",
    // The fault handler's landing: it has stored REASON and SITE.
    "simee_x86run_landing:",
    "mov gs:[{GPR}], rax",
    "lahf",
    "seto al",
    "mov gs:[{FLAGS}], ax",
    // Out: rax and the flags are stored, everything else is the guest's still.
    "95:",
    "mov gs:[{R10}], r10",
    "mov gs:[{R11}], r11",
    "mov gs:[{GPR} + 8 * 1], rcx",
    "mov gs:[{GPR} + 8 * 2], rdx",
    "mov gs:[{GPR} + 8 * 3], rbx",
    "mov gs:[{GPR} + 8 * 4], r13",
    "mov gs:[{GPR} + 8 * 5], rbp",
    "mov gs:[{GPR} + 8 * 6], rsi",
    "mov gs:[{GPR} + 8 * 7], rdi",
    "mov gs:[{GPR} + 8 * 8], r8",
    "mov gs:[{GPR} + 8 * 9], r9",
    "mov gs:[{GPR} + 8 * 12], r12",
    "mov gs:[{GPR} + 8 * 14], r14",
    "mov gs:[{GPR} + 8 * 15], r15",
    ".irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15",
    "movaps gs:[{FPU} + 160 + 16 * \\n], xmm\\n",
    ".endr",
    "stmxcsr gs:[{FPU} + 24]",
    // Bits 5:0 are flags, which a function may leave as it likes (SysV x86-64 3.2.1).
    "mov eax, gs:[{FPU} + 24]",
    "xor eax, gs:[{HOST_MXCSR}]",
    "test eax, 0xffc0",
    "jz 96f",
    "ldmxcsr gs:[{HOST_MXCSR}]",
    "96:",
    // The x87 registers, which are MMX's too, if a block had them loaded. Outside they are the host's: the control word as it was,
    // and nothing in use, as a function finds them (SysV x86-64 3.2.1). None of this raises an exception that is pending in them.
    "cmp dword ptr gs:[{X87}], 0",
    "je 22f",
    "fxsave64 gs:[{X87_IMAGE}]",
    "cmp dword ptr gs:[{X87_TRACKED}], 0",
    "je 18f",
    // In their initial state for the CPU too, which then needs no time to switch threads (XINUSE: SDM volume 1, 13.6). RFBM is
    // x87 alone, so MXCSR and XMM stay.
    "mov eax, 1",
    "xor edx, edx",
    "xrstor64 gs:[{X87_INITIAL}]",
    "jmp 19f",
    "18:",
    "fninit",
    "19:",
    "cmp word ptr gs:[{HOST_CW}], 0x37f",
    "je 22f",
    "fldcw gs:[{HOST_CW}]",
    "22:",
    "mov gs:[{RETURN_SP}], rsp",
    "mov rsp, gs:[{HOST_RSP}]",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    "ret",
    // A `ret` with no call left, r10 and r11 as for the next. Puts rsp back, so that the next one gets here too.
    ".p2align 4",
    "simee_x86run_underflow:",
    "lea rsp, [rsp - 8]",
    // Jumped to. r11: the guest address, r10d: the mode. Keeps every register and the flags.
    "simee_x86run_indirect:",
    "mov gs:[{GPR}], rax",
    "lahf",
    "seto al",
    "mov gs:[{FLAGS}], ax",
    // rax and the flags are stored.
    "73:",
    "cmp dword ptr gs:[{REQUEST}], 0",
    "jne 71f",
    "mov gs:[{SAVE} + 8], rcx",
    // rax: area::jump_offset, in the table for the CPL, bits 3:2 of the mode.
    "mov rax, r11",
    "shr rax, 12",
    "xor eax, r11d",
    "and eax, {JUMPS_MASK}",
    "mov ecx, r10d",
    "and ecx, 12",
    "cmp ecx, 12",
    "jne 72f",
    "add eax, {USER_JUMPS} - {KERNEL_JUMPS}",
    "72:",
    "mov rcx, gs:[rax + {KERNEL_JUMPS} + 8]",
    "cmp gs:[rax + {KERNEL_JUMPS}], r11",
    "jne 65f",
    "cmp ecx, r10d",
    "jne 70f",
    "64:",
    "shr rcx, 32",
    "add rcx, gs:[{CODE_BASE}]",
    "mov r10, rcx",
    "mov rcx, gs:[{SAVE} + 8]",
    "movzx eax, word ptr gs:[{FLAGS}]",
    "add al, 0x7f",
    "sahf",
    "mov rax, gs:[{GPR}]",
    "jmp r10",
    // Another address is in its first place. It may be in the others of that line.
    "65:",
    "xor eax, 16",
    "cmp gs:[rax + {KERNEL_JUMPS}], r11",
    "je 66f",
    "xor eax, 48",
    "cmp gs:[rax + {KERNEL_JUMPS}], r11",
    "je 66f",
    "xor eax, 16",
    "cmp gs:[rax + {KERNEL_JUMPS}], r11",
    "jne 70f",
    "66:",
    "mov rcx, gs:[rax + {KERNEL_JUMPS} + 8]",
    "cmp ecx, r10d",
    "je 64b",
    "70:",
    "mov rcx, gs:[{SAVE} + 8]",
    "mov dword ptr gs:[{REASON}], {INDIRECT}",
    "jmp 95b",
    "71:",
    "mov dword ptr gs:[{REASON}], {INDIRECT_POLL}",
    "jmp 95b",
    // Jumped to by a guest's SYSCALL (SDM 2B), with rcx written and the flags in the CPU. `Area::learn_calls` has worked out what
    // doesn't change from one to the next.
    ".p2align 4",
    "simee_x86run_syscall:",
    "mov gs:[{GPR}], rax",
    "lahf",
    "seto al",
    // LAHF's AH is RFLAGS' low byte. OF is bit 11.
    "movzx r10d, al",
    "shl r10d, 11",
    "movzx eax, ah",
    "or r10d, eax",
    "mov rax, gs:[{RFLAGS}]",
    "and rax, {OTHER_FLAGS}",
    "or rax, r10",
    "mov gs:[{GPR} + 8 * 11], rax",
    "and rax, gs:[{SYSCALL_KEEPS}]",
    "mov r10, gs:[{SYSCALL_CS}]",
    "mov gs:[{CS}], r10",
    "mov r10, gs:[{SYSCALL_SS}]",
    "mov gs:[{SS}], r10",
    "mov r11, gs:[{LSTAR}]",
    "mov r10, gs:[{SYSCALL_MODE}]",
    "jmp 74f",
    // The same for a SYSRET with 64-bit operands. r11: guest rcx.
    ".p2align 4",
    "simee_x86run_sysret:",
    "mov gs:[{GPR}], rax",
    "mov r10, gs:[{SYSRET_CS}]",
    "mov gs:[{CS}], r10",
    "mov r10, gs:[{SYSRET_SS}]",
    "mov gs:[{SS}], r10",
    "mov rax, gs:[{GPR} + 8 * 11]",
    "and rax, {SYSRET_KEEPS}",
    "mov r10, gs:[{SYSRET_MODE}]",
    // rax: the new flags. Both segments start at 0.
    "74:",
    "or rax, 2",
    "mov gs:[{RFLAGS}], rax",
    "mov qword ptr gs:[{CS} + {BASE}], 0",
    "mov qword ptr gs:[{SS} + {BASE}], 0",
    // The six flags as the way out and the jump below take them: the low byte in AH, OF in AL.
    "bt eax, 11",
    "mov ah, al",
    "setc al",
    "mov gs:[{FLAGS}], ax",
    "jmp 73b",
    // Called for a guest's `rep movs` or `rep stos`. r10: the first-level TLB's offset, r11d: area::access for an element. Each round does
    // what is in one page on both sides, and has the guest's rcx, rsi and rdi right after it.
    ".p2align 6",
    "simee_x86run_string:",
    "mov gs:[{KEEP}], rax",
    "mov gs:[{KEEP} + 8], rdx",
    "mov gs:[{KEEP} + 16], rbx",
    "mov gs:[{KEEP} + 24], r8",
    "mov gs:[{KEEP} + 32], r9",
    "test dword ptr gs:[{RFLAGS}], {DF}",
    "jnz 48f",
    "41:",
    "test rcx, rcx",
    "jz 49f",
    "cmp dword ptr gs:[{REQUEST}], 0",
    "jne 48f",
    // rax: the offset in the page at rdi, then its host address. edx: how much of the page is left there.
    "mov rax, rdi",
    "mov r8d, edi",
    "shr r8d, 7",
    "and r8d, {TLB_MASK}",
    "add r8d, r10d",
    "xor rax, gs:[r8 + 8]",
    "cmp rax, 0x1000",
    "jae 46f",
    "mov edx, 0x1000",
    "sub edx, eax",
    "add rax, gs:[r8 + 16]",
    // rbx: the same for rsi.
    "test r11d, {MOVES}",
    "jz 42f",
    "mov rbx, rsi",
    "mov r8d, esi",
    "shr r8d, 7",
    "and r8d, {TLB_MASK}",
    "add r8d, r10d",
    "xor rbx, gs:[r8]",
    "cmp rbx, 0x1000",
    "jae 47f",
    "mov r9d, 0x1000",
    "sub r9d, ebx",
    "cmp r9d, edx",
    "cmovb edx, r9d",
    "add rbx, gs:[r8 + 16]",
    "42:",
    // rdx: the elements of this round, at least one. r8: their bytes. r9: how many are left after it.
    "mov r9, rcx",
    "bsf ecx, r11d",
    "shr edx, cl",
    "jz 45f",
    "cmp r9, rdx",
    "cmovb rdx, r9",
    "sub r9, rdx",
    "mov r8, rdx",
    "shl r8, cl",
    "mov ecx, edx",
    "mov gs:[{KEEP} + 40], rdi",
    "mov rdi, rax",
    // The size of an element decides what is atomic, and for overlapping operands the result.
    "test r11d, {MOVES}",
    "jz 43f",
    "mov gs:[{KEEP} + 48], rsi",
    "mov rsi, rbx",
    "cmp r11w, 2",
    "ja 35f",
    "je 34f",
    "rep movsb",
    "jmp 38f",
    "34:",
    "rep movsw",
    "jmp 38f",
    "35:",
    "cmp r11w, 4",
    "ja 36f",
    "rep movsd",
    "jmp 38f",
    "36:",
    "rep movsq",
    "38:",
    "mov rsi, gs:[{KEEP} + 48]",
    "add rsi, r8",
    "jmp 44f",
    "43:",
    "mov rax, gs:[{KEEP}]",
    "cmp r11w, 2",
    "ja 55f",
    "je 54f",
    "rep stosb",
    "jmp 44f",
    "54:",
    "rep stosw",
    "jmp 44f",
    "55:",
    "cmp r11w, 4",
    "ja 56f",
    "rep stosd",
    "jmp 44f",
    "56:",
    "rep stosq",
    "44:",
    "mov rdi, gs:[{KEEP} + 40]",
    "add rdi, r8",
    "mov rcx, r9",
    "jmp 41b",
    // An element across the page's end.
    "45:",
    "mov rcx, r9",
    "jmp 48f",
    "46:",
    "mov r10, rdi",
    "or r11d, {WRITE}",
    "jmp 57f",
    "47:",
    "mov r10, rsi",
    "57:",
    // The miss stub's caller learns by this that the pages are looked up again after it.
    "or r11d, {MOVES}",
    "jmp 49f",
    "48:",
    "xor r11d, r11d",
    "cmp r11d, 1",
    "49:",
    "mov r9, gs:[{KEEP} + 32]",
    "mov r8, gs:[{KEEP} + 24]",
    "mov rbx, gs:[{KEEP} + 16]",
    "mov rdx, gs:[{KEEP} + 8]",
    "mov rax, gs:[{KEEP}]",
    "ret",
    // Called for a guest's `repe cmps` or `repne scas`, with its flags in the CPU. r10 and r11d are as for `simee_x86run_string`. Each round
    // does what is in one page on both sides. The guest's flags change only when all is done.
    ".p2align 6",
    "simee_x86run_compare:",
    "mov gs:[{KEEP}], rax",
    "lahf",
    "seto al",
    "mov gs:[{KEEP} + 40], ax",
    "mov gs:[{KEEP} + 8], rdx",
    "mov gs:[{KEEP} + 16], rbx",
    "mov gs:[{KEEP} + 24], r8",
    "mov gs:[{KEEP} + 32], r9",
    "test rcx, rcx",
    "jz 68f",
    "test dword ptr gs:[{RFLAGS}], {DF}",
    "jnz 67f",
    "61:",
    "cmp dword ptr gs:[{REQUEST}], 0",
    "jne 67f",
    // rax: the offset in the page at rdi, then its host address less rdi. edx: how much of the page is left there.
    "mov rax, rdi",
    "mov r8d, edi",
    "shr r8d, 7",
    "and r8d, {TLB_MASK}",
    "add r8d, r10d",
    "xor rax, gs:[r8]",
    "cmp rax, 0x1000",
    "jae 65f",
    "mov edx, 0x1000",
    "sub edx, eax",
    "add rax, gs:[r8 + 16]",
    "sub rax, rdi",
    "mov gs:[{KEEP} + 48], rax",
    // rbx: the same for rsi.
    "test r11d, {MOVES}",
    "jz 62f",
    "mov rbx, rsi",
    "mov r8d, esi",
    "shr r8d, 7",
    "and r8d, {TLB_MASK}",
    "add r8d, r10d",
    "xor rbx, gs:[r8]",
    "cmp rbx, 0x1000",
    "jae 66f",
    "mov r9d, 0x1000",
    "sub r9d, ebx",
    "cmp r9d, edx",
    "cmovb edx, r9d",
    "add rbx, gs:[r8 + 16]",
    "sub rbx, rsi",
    "62:",
    // rdx: the elements of this round, at least one. r9: the guest's count.
    "mov r9, rcx",
    "bsf ecx, r11d",
    "shr edx, cl",
    "mov rcx, r9",
    "jz 67f",
    "cmp r9, rdx",
    "cmovb rdx, r9",
    "sub r9, rdx",
    "mov rcx, rdx",
    "add rdi, rax",
    "test r11d, {MOVES}",
    "jz 63f",
    "add rsi, rbx",
    "cmp r11w, 2",
    "ja 71f",
    "je 70f",
    "repe cmpsb",
    "jmp 64f",
    "70:",
    "repe cmpsw",
    "jmp 64f",
    "71:",
    "cmp r11w, 4",
    "ja 72f",
    "repe cmpsd",
    "jmp 64f",
    "72:",
    "repe cmpsq",
    "jmp 64f",
    "63:",
    "mov rax, gs:[{KEEP}]",
    "cmp r11w, 2",
    "ja 74f",
    "je 73f",
    "repne scasb",
    "jmp 64f",
    "73:",
    "repne scasw",
    "jmp 64f",
    "74:",
    "cmp r11w, 4",
    "ja 75f",
    "repne scasd",
    "jmp 64f",
    "75:",
    "repne scasq",
    "64:",
    // The last comparison's flags, in r8w. ZF is bit 14.
    "lahf",
    "seto al",
    "mov r8d, eax",
    "sub rdi, gs:[{KEEP} + 48]",
    "add rcx, r9",
    // MOVES is bit 20: it is over when a comparison differed, or a scan found it.
    "shl eax, 6",
    "xor eax, r11d",
    "test r11d, {MOVES}",
    "jz 76f",
    "sub rsi, rbx",
    "76:",
    "test eax, {MOVES}",
    "jnz 77f",
    "test rcx, rcx",
    "jnz 61b",
    "77:",
    "mov gs:[{KEEP} + 40], r8w",
    "68:",
    "xor r11d, r11d",
    "jmp 69f",
    "65:",
    "mov r10, rdi",
    "and r11d, ~{MOVES}",
    "jmp 69f",
    "66:",
    "mov r10, rsi",
    "and r11d, ~{MOVES}",
    "jmp 69f",
    // DF is on, an element crosses a page's end, or somebody wants the vCPU.
    "67:",
    "mov r11d, 1",
    "69:",
    "mov r9, gs:[{KEEP} + 32]",
    "mov r8, gs:[{KEEP} + 24]",
    "mov rbx, gs:[{KEEP} + 16]",
    "mov rdx, gs:[{KEEP} + 8]",
    "movzx eax, word ptr gs:[{KEEP} + 40]",
    "add al, 0x7f",
    "sahf",
    "mov rax, gs:[{KEEP}]",
    "ret",
    ".popsection",
    HOST_MXCSR = const own::HOST_MXCSR,
    HOST_RSP = const own::HOST_RSP,
    RETURN_SP = const own::RETURN_SP,
    REASON = const own::REASON,
    R10 = const own::R10,
    R11 = const own::R11,
    FLAGS = const own::FLAGS,
    SITE = const own::SITE,
    SECOND = const own::SECOND,
    SPACE = const own::SPACE,
    TURN = const own::TURN,
    SAVE = const own::SAVE,
    ENTER_AT = const own::ENTER_AT,
    X87 = const own::X87,
    X87_STUB = const area::stub::X87,
    X87_TRACKED = const own::X87_TRACKED,
    X87_IMAGE = const own::X87_IMAGE,
    X87_INITIAL = const own::X87_INITIAL,
    HOST_CW = const own::HOST_CW,
    MISSES = const own::MISSES,
    GPR = const area::STATE + offset::GPR,
    FPU = const area::STATE + offset::FPU,
    REQUEST = const area::REQUEST,
    RFLAGS = const area::STATE + offset::RFLAGS,
    OTHER_FLAGS = const !((rflags::ARITHMETIC | rflags::RF) as i32),
    LSTAR = const area::STATE + offset::MSR + std::mem::offset_of!(Msrs, lstar),
    CS = const area::STATE + offset::SEG + seg::CS * offset::SEGMENT_SIZE,
    SS = const area::STATE + offset::SEG + seg::SS * offset::SEGMENT_SIZE,
    BASE = const offset::SEGMENT_BASE,
    SYSCALL_MODE = const area::SYSCALL_MODE,
    SYSCALL_KEEPS = const own::SYSCALL_KEEPS,
    SYSCALL_CS = const own::SYSCALL_CS,
    SYSCALL_SS = const own::SYSCALL_CS + 8,
    SYSRET_MODE = const area::SYSRET_MODE,
    SYSRET_KEEPS = const (rflags::DEFINED & !(rflags::RF | rflags::VM)) as i32,
    SYSRET_CS = const own::SYSRET_CS,
    SYSRET_SS = const own::SYSRET_CS + 8,
    CODE_BASE = const area::CODE_BASE,
    KERNEL_TLB = const area::KERNEL_TLB,
    USER_TLB = const area::USER_TLB,
    BOTH_TLB = const area::BOTH_TLB,
    BOTH = const own::BOTH,
    KEEP = const own::KEEP,
    MOVES = const area::ACCESS_MOVES,
    DF = const rflags::DF,
    ACCESS_USER = const area::ACCESS_USER,
    JUMPS_MASK = const (area::JUMPS - 1) << 4,
    KERNEL_JUMPS = const area::KERNEL_JUMPS,
    USER_JUMPS = const area::USER_JUMPS,
    // lea r11, [r11 + disp32]
    SHARED_START = const 0x9b_8d4d,
    STACK_KERNEL = const area::STACK_ENTRY[0],
    STACK_USER = const area::STACK_ENTRY[1],
    TLB_MASK = const (area::TLB_ENTRIES - 1) * emu_x86math::ENTRY,
    WRITE = const area::ACCESS_WRITE,
    KEPT = const area::ACCESS_KEPT,
    ACCESS_KERNEL = const area::ACCESS_KERNEL,
    KERNEL = const second::flag::KERNEL,
    USER = const second::flag::USER,
    WRITABLE = const second::flag::WRITABLE,
    MISS = const reason::MISS,
    POLL = const reason::POLL,
    INTERPRET = const reason::INTERPRET,
    EXIT = const reason::EXIT,
    INDIRECT = const reason::INDIRECT,
    LEAVE = const reason::LEAVE,
    OWN = const reason::OWN,
    INDIRECT_POLL = const reason::INDIRECT_POLL,
);

const _: () = {
    assert!(second::flag::KERNEL == (area::ACCESS_KERNEL >> 16) as u64 && second::flag::USER == (area::ACCESS_USER >> 16) as u64);
    assert!(second::SETS == 1024 && second::WAYS == 4, "the miss stub has these built in");
};

/// arch_prctl(2)'s operation, which the libc crate doesn't have.
const ARCH_SET_GS: libc::c_long = 0x1001;

/// Points this thread's GS at a view.
pub(crate) fn set_gs(view: *mut u8) {
    static FAST: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *FAST.get_or_init(sys::has_fsgsbase) {
        // Asks the register: whatever a library did to it, translated code finds its area.
        // SAFETY: the kernel says that programs may use the instructions, and `Area`'s description that GS base is this crate's.
        unsafe {
            let now: usize;
            std::arch::asm!("rdgsbase {}", out(reg) now, options(nomem, nostack, preserves_flags));
            if now != view.addr() {
                std::arch::asm!("wrgsbase {}", in(reg) view, options(nostack, preserves_flags));
            }
        }
        return;
    }
    thread_local! {
        /// What this thread's GS base was last set to: here only a system call could tell.
        static GS: Cell<usize> = const { Cell::new(0) };
    }
    if GS.get() != view.addr() {
        // SAFETY: as above, by a system call.
        let r = unsafe { libc::syscall(libc::SYS_arch_prctl, ARCH_SET_GS, view.cast::<c_void>()) };
        assert!(r == 0, "arch_prctl(ARCH_SET_GS): {}", std::io::Error::last_os_error());
        GS.set(view.addr());
    }
}

/// The FXSAVE image's x87 part: the bytes before MXCSR, and the registers (SDM volume 1, table 10-2).
const X87_HEAD: std::ops::Range<usize> = 0..24;
const X87_REGISTERS: std::ops::Range<usize> = 32..160;
/// The last instruction's opcode and addresses, in the head.
const X87_POINTERS: std::ops::Range<usize> = 6..24;

impl Area {
    /// Runs from `at` until generated code needs something. The state is exact when it returns, and every register is the host's
    /// again but GS base.
    ///
    /// Panics when a stub was called or a fault happened where `blocks` has no point: that is a mistake of the generator, and
    /// the guest's state is lost.
    pub fn run(&mut self, code: &CodeMemory, memory: &Memory, blocks: &dyn Blocks, at: Block) -> Left {
        self.adopt_code(code);
        self.mark.found(at.id);
        self.resume = None;
        let ax = flags::to_ax(self.registers().rflags);
        self.put(own::FLAGS, ax.into());
        self.put(own::R11, self.registers().rip);
        self.learn_calls();
        self.obey(memory);
        self.go(code, memory, blocks, code.address(at.entry), false, simee_x86run_enter)
    }

    /// [`Area::run`] from the block that the jump cache has for RIP. `None` when it has none, or somebody wants the vCPU.
    pub fn run_known(&mut self, code: &CodeMemory, memory: &Memory, blocks: &dyn Blocks) -> Option<Left> {
        self.adopt_code(code);
        self.learn_calls();
        // Before the look: it may be to forget the jump cache.
        if self.obey(memory) {
            return None;
        }
        let s = self.registers();
        let entry = self.jump(s.rip, s.code_mode())?;
        self.resume = None;
        let ax = flags::to_ax(self.registers().rflags);
        self.put(own::FLAGS, ax.into());
        self.put(own::R11, self.registers().rip);
        Some(self.go(code, memory, blocks, code.address(entry), false, simee_x86run_enter))
    }

    /// Goes on after [`Left::Miss`] where the block was: the access is made if [`Area::insert`] has allowed it by now,
    /// and is a miss again if not.
    ///
    /// `None` when there is no such place: the registers were changed ([`Area::registers_mut`]), another PCID selected, or
    /// the code replaced. RIP is exact, so look its block up. The block may have been forgotten, so not after the vCPU left
    /// or polled as far as `emu_x86cache::Grace` is concerned.
    pub fn resume(&mut self, code: &CodeMemory, memory: &Memory, blocks: &dyn Blocks) -> Option<Left> {
        // Drops where the miss was when it was in another.
        self.adopt_code(code);
        let resume = self.resume.take()?;
        let offset = code.offset(resume.site as usize)?;
        if code.begun(offset) != resume.begun {
            return None;
        }
        self.obey(memory);
        // Through the stub, as if the block had called it again: r10 and r11 are still in the area.
        self.push_return(resume.site);
        Some(self.go(code, memory, blocks, stubs()[0].1, resume.x87, simee_x86run_reenter))
    }

    /// `x87`: `at` is in a block that expects its x87 registers in the CPU.
    fn go(
        &mut self,
        code: &CodeMemory,
        memory: &Memory,
        blocks: &dyn Blocks,
        mut at: usize,
        mut x87: bool,
        mut enter: unsafe extern "C" fn(),
    ) -> Left {
        self.ready();
        let mut last = None;
        loop {
            self.put32(own::X87, x87.into());
            self.put(area::stub::X87, x87_stub(x87) as u64);
            self.put(own::ENTER_AT, at as u64);
            code.entering(&self.pages, &mut self.mark);
            fault::guarded(&self.here, || {
                // SAFETY: GS base is this area's current view, which `ready` set, and the entry keeps the ABI's registers. The
                // rest nothing here checks, and is the promise of whoever wrote the code (`CodeMemory::write`) and named the
                // block: that `at` is a block's entry (or one of the stubs, which are ours), and that translated code reaches only
                // the area, the return stack and host pages a `HostPage` named, whose owner is still there (`Memory::unmap`).
                unsafe { enter() }
            });
            enter = simee_x86run_enter;
            code.left(&self.pages, &mut self.mark);
            x87 = self.used_x87();
            if x87 {
                self.x87_out();
            }
            match self.get32(own::REASON) {
                reason::POLL if !self.obey(memory) => {
                    // Only the runtime's own business: on, as if nothing had been.
                    at = self.get(own::SITE) as usize;
                }
                // The signal's handler came back by a system call, maybe on another CPU: so through `entering`, as from any.
                reason::FULL => at = self.get(own::SITE) as usize,
                reason::INDIRECT_POLL if !self.obey(memory) => at = stubs()[4].1,
                reason::MISS => match self.filled(code, blocks, &mut last) {
                    Filled::No => return self.left(code, blocks, reason::MISS),
                    Filled::Entry => {
                        self.obey(memory);
                        self.push_return(self.get(own::SITE));
                        at = stubs()[0].1;
                        enter = simee_x86run_reenter;
                    }
                    // What the stub returns with. It has taken its return address off the stack already.
                    Filled::Once(page) => {
                        self.obey(memory);
                        // Unmapped meanwhile. No entry of a table has it, so nothing else would tell.
                        if page.stamp != memory.stamp() {
                            return self.left(code, blocks, reason::MISS);
                        }
                        self.put(own::R10, self.get(own::R10) & 0xfff);
                        self.put(own::R11, page.address as u64);
                        at = self.get(own::SITE) as usize;
                    }
                },
                why => return self.left(code, blocks, why),
            }
        }
    }

    /// The access that missed: the stub has left the address in r10 and `area::access` in r11.
    fn missed(&self) -> (u64, Access) {
        let word = self.get(own::R11) as u32;
        let kind = if word & area::ACCESS_WRITE != 0 { Operation::Write } else { Operation::Read };
        let by = if word & area::ACCESS_KERNEL != 0 { By::Supervisor } else { By::User };
        (self.get(own::R10), Access { kind, by })
    }

    /// Whether to make the access that missed again. Not when it was the last to be filled too: what was inserted doesn't
    /// allow it.
    fn filled(&mut self, code: &CodeMemory, blocks: &dyn Blocks, last: &mut Option<(u64, Access)>) -> Filled {
        let (va, access) = self.missed();
        let word = self.get(own::R11) as u32;
        let len = (word & area::ACCESS_MOVES == 0).then_some(word as u16);
        // The call ends before the address it returns to.
        let Some(host) = code.offset(self.get(own::SITE) as usize - 1) else { return Filled::No };
        if last.replace((va, access)) == Some((va, access)) {
            return Filled::No;
        }
        let filled = blocks.fill(self, host, va, access, len);
        if let Filled::Once(_) = filled {
            // It is made, and the next one may be to the same address.
            *last = None;
        }
        filled
    }

    /// Makes the state exact and says why the block was left.
    fn left(&mut self, code: &CodeMemory, blocks: &dyn Blocks, why: u32) -> Left {
        let site = self.get(own::SITE) as usize;
        let (r10, r11) = (self.get(own::R10), self.get(own::R11));
        let host = self.get_flags(own::FLAGS);
        // Where the host's flags are the guest's, and r11 is where it goes.
        let jump = |area: &mut Area| {
            let s = area.registers_mut();
            s.rip = r11;
            s.rflags = (s.rflags & !rflags::ARITHMETIC) | flags::from_ax(host);
        };
        match why {
            reason::EXIT => {
                jump(self);
                let from = code.offset(site - 1).and_then(|o| blocks.block(o)).map(|id| (id, r10 as u16));
                return Left::NoBlock { from };
            }
            reason::INDIRECT => {
                jump(self);
                return Left::NoBlock { from: None };
            }
            reason::INDIRECT_POLL => {
                jump(self);
                return Left::Request;
            }
            reason::LEAVE => {
                jump(self);
                return Left::Interpret;
            }
            reason::OWN => {
                jump(self);
                return Left::Own;
            }
            _ => {}
        }
        // A fault names its instruction; a call the one after it.
        let at = if matches!(why, reason::FAULT | reason::KEPT) { site } else { site - 1 };
        let offset = code.offset(at).unwrap_or_else(|| panic!("left translated code from {at:#x}, which isn't any"));
        let (key, point) = blocks.point(offset).unwrap_or_else(|| panic!("no point for the code at {offset:#x} (reason {why})"));
        let saved = self.get_flags(area::SAVED_FLAGS);
        let x87 = self.used_x87();
        // A shared block's key doesn't say where it is.
        let shared = key.mode.has(emu_x86cpu::CodeMode::SHARED);
        let pc = if shared { self.get(area::PAGE_BASE) + key.pc % sys::PAGE as u64 } else { key.pc };
        let s = self.registers_mut();
        s.rip = pc.wrapping_add(point.guest.into());
        s.rflags = (s.rflags & !rflags::ARITHMETIC) | flags::at(point.flags, host, saved, &s.gpr);
        match why {
            reason::MISS => {
                self.resume = Some(Resume { site: site as u64, begun: code.begun(offset), x87 });
                let (va, access) = self.missed();
                Left::Miss { va, access }
            }
            reason::POLL => Left::Request,
            reason::FAULT => Left::Exception(fault::exception(self.get(own::TRAP), self.registers())),
            _ => Left::Interpret,
        }
    }

    /// Forgets the code memory it ran from before, if this is another.
    fn adopt_code(&mut self, code: &CodeMemory) {
        if self.code == code.stamp() {
            return;
        }
        self.forget_code();
        self.code = code.stamp();
        let done = self.mark.done;
        self.mark = Mark::new();
        self.mark.done = done;
        self.here.code = code.range();
        self.put(area::CODE_BASE, code.range().start as u64);
        code.add_vcpu(&self.pages);
    }

    /// What has to be so before translated code runs on this thread.
    fn ready(&mut self) {
        set_gs(self.base());
        fault::ready_thread();
        // `ldmxcsr` faults for a bit that doesn't exist.
        let mxcsr = area::STATE + offset::FPU + 24;
        if self.get32(mxcsr) & 0xffff_0000 != 0 {
            let word = self.get(mxcsr);
            self.put(mxcsr, word & !0xffff_0000);
        }
    }

    /// Whether the last run left with the guest's x87 registers in the CPU. They are in the state by now.
    fn used_x87(&self) -> bool {
        self.get32(own::X87) != 0
    }

    /// Takes the guest's x87 registers from where the way out left them.
    fn x87_out(&mut self) {
        let image = *self.x87_image();
        // SAFETY: the state, as in `registers_mut`, which would drop where a miss was.
        let to = unsafe { &mut (*self.base().add(area::STATE).cast::<CpuState>()).fpu.0 };
        // The pointers to the last instruction stay when translated code ran none. When it did they are the host's addresses, and the
        // guest gets zeros, as it does from CPUs that store them only with an exception pending.
        let same = to[8..16] == image[8..16];
        to[X87_HEAD.start..X87_POINTERS.start].copy_from_slice(&image[X87_HEAD.start..X87_POINTERS.start]);
        if !same {
            to[X87_POINTERS].fill(0);
        }
        to[X87_REGISTERS].copy_from_slice(&image[X87_REGISTERS]);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use emu_x86dec::Model;

    use super::*;

    /// The entry loads no x87 registers and asks nothing about them, whatever the guest's are and whichever way the way out puts
    /// them in their initial state. A block that calls the stub has them, and only then does the way out store them.
    #[test]
    fn the_x87_registers_are_loaded_for_a_block_that_asks() {
        // jmp qword ptr gs:[INDIRECT], and call qword ptr gs:[X87] before it
        let through = |op: u8, stub: usize| {
            let mut b = [0x65, 0xff, op, 0x25, 0, 0, 0, 0];
            b[4..].copy_from_slice(&(stub as u32).to_le_bytes());
            b
        };
        let leave = through(0x24, area::stub::INDIRECT);
        let code = CodeMemory::new(1 << 16).expect("code memory");
        code.write(0, &leave);
        code.write(16, &[through(0x14, area::stub::X87), leave].concat());
        for (area, xrstor) in [(Area::new(&Model::ANDROID), sys::tracks_x87()), (Area::new_without_xrstor(&Model::ANDROID), false)] {
            let mut area = area.expect("an area");
            assert_eq!(area.get32(own::X87_TRACKED), xrstor.into());
            area.adopt_code(&code);
            // As FNINIT leaves them, and with another precision and something in a register.
            for (control, mantissa) in [([0x7f, 3], 0), ([0x7f, 2], 1 << 63)] {
                let mut head = [0; X87_HEAD.end];
                head[..2].copy_from_slice(&control);
                let mut registers = [0; X87_REGISTERS.end - X87_REGISTERS.start];
                registers[..8].copy_from_slice(&u64::to_le_bytes(mantissa));
                let fpu = &mut area.registers_mut().fpu.0;
                fpu[X87_HEAD].copy_from_slice(&head);
                fpu[X87_REGISTERS].copy_from_slice(&registers);
                for (at, asks) in [(0, false), (16, true)] {
                    *area.x87_image() = [0xa5; 512];
                    area.ready();
                    area.put32(own::X87, 0);
                    area.put(area::stub::X87, x87_stub(false) as u64);
                    area.put(own::ENTER_AT, code.address(at) as u64);
                    // SAFETY: as in `go`: `ready` ran, and the block only calls a stub that returns and jumps to one that leaves.
                    unsafe { simee_x86run_enter() };
                    assert_eq!((area.get32(own::REASON), area.used_x87()), (reason::INDIRECT, asks));
                    let image = area.x87_image();
                    if asks {
                        assert_eq!((&image[..5], &image[X87_REGISTERS]), (&head[..5], &registers[..]));
                    } else {
                        assert_eq!(*image, [0xa5; 512], "nothing was stored");
                    }
                }
            }
        }
    }

    /// How much of "in and out" is the stubs, in cycles of a chain of adds. The rest is `run` around them.
    #[test]
    #[ignore = "a measurement"]
    fn speed_of_the_bare_entry() {
        let mut area = Area::new(&Model::ANDROID).expect("an area");
        let code = CodeMemory::new(1 << 16).expect("code memory");
        // jmp qword ptr gs:[INDIRECT]
        let mut block = [0x65, 0xff, 0x24, 0x25, 0, 0, 0, 0];
        block[4..].copy_from_slice(&(area::stub::INDIRECT as u32).to_le_bytes());
        code.write(0, &block);
        area.adopt_code(&code);
        area.ready();
        area.put(own::ENTER_AT, code.address(0) as u64);
        let mut rounds: Vec<f64> = (0..15)
            .map(|_| {
                let start = Instant::now();
                // SAFETY: registers only.
                unsafe { std::arch::asm!("2:", ".rept 100", "add rax, rdx", ".endr", "dec rcx", "jnz 2b", inout("rcx") 10_000u64 => _, out("rax") _, in("rdx") 1u64) };
                let cycle = start.elapsed().as_nanos() as f64 / 1e6;
                let start = Instant::now();
                for _ in 0..100_000 {
                    // SAFETY: as in `go`: `ready` ran, and the block only jumps to a stub, which leaves.
                    unsafe { simee_x86run_enter() };
                }
                start.elapsed().as_nanos() as f64 / 1e5 / cycle
            })
            .collect();
        rounds.sort_by(f64::total_cmp);
        assert_eq!(area.get32(own::REASON), reason::INDIRECT);
        println!("the entry, a jump to a stub and out, without Rust\t{:.1} cycles", rounds[7]);
    }
}
