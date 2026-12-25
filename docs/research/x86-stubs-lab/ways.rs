//! Question 2 of the stubs lab: the miss stub's second table and the indirect stub's jump cache, with other layouts and compares.
//!
//!   rustc -O --edition 2024 ways.rs && ./ways [window files that a counted boot wrote with EMU_X86_TRACE_DUMP]
//!
//! `now` and `jump` are `simee_x86run_miss` and `simee_x86run_indirect` of `crates/emu-x86run/src/enter.rs` at e5c61868a, without the
//! ways out to Rust. Every other miss stub begins and ends as `now` does and differs in what its name says, so differences are the
//! probe's. Each arm adds up what the stubs answer and compares the sum with the table's.
#![allow(function_casts_as_integer, suspicious_runtime_symbol_definitions)]
#[path = "rig.rs"]
mod rig;

use std::arch::{asm, global_asm, is_x86_feature_detected as detected};
use std::collections::HashMap;
use std::hint::black_box;
use std::time::Instant;

use rig::{Arm, arm, compare};

// The area's offsets, as in the crates.
const RUNTIME: usize = 0x8f0;
const FLAGS: usize = RUNTIME + 0x28;
const SECOND: usize = RUNTIME + 0x38;
const SPACE: usize = RUNTIME + 0x40;
const SAVE: usize = RUNTIME + 0x48;
const MISSES: usize = RUNTIME + 0x70;
const TURN: usize = RUNTIME + 0x80;
const REQUEST: usize = 0x400;
const GPR: usize = 0;
const SPILL: usize = 0x810;
const CODE_BASE: usize = 0x8a8;
const KERNEL_TLB: usize = 0x1000;
const KERNEL_JUMPS: usize = 0x9000;
const USER: usize = 0x1_9000;
const USER_JUMPS: usize = USER + 0x8000;
const BOTH_TLB: usize = USER + 0x1_8000;
const LEN: usize = USER + 0x1_c000;
// The bench's own.
const TURN64: usize = 0xb00;
const PARTIAL: usize = 0xb08;
const ONES16: usize = 0xb10;
const TOPS16: usize = 0xb18;
const SPACE32: usize = 0xb20;
const XMM: usize = 0xb40;
const ZERO: usize = 0xb80;

const WRITE: u32 = 1 << 16;
const KERNEL: u64 = 1 << 1;
const USERS: u64 = 1 << 2;
const WRITABLE: u64 = 1 << 3;
const GLOBAL: u64 = 1 << 4;

global_asm!(
    ".pushsection .text.ways,\"ax\",@progbits",
    ".irp name,ways_avx2,ways_avx512,ways_branchless,ways_drive,ways_drive_chained,ways_drive_jumps,ways_jump,ways_jump_2,ways_jump_bare,ways_jump_noflags,ways_line,ways_line_avx2,ways_line_avx512,ways_line_noflags,ways_line_sse41,ways_line_swap,ways_noflags,ways_none,ways_now,ways_partial16,ways_partial32,ways_prefetch,ways_sse2,ways_sse41",
    ".globl \\name",
    ".hidden \\name",
    ".endr",
    ".macro HEAD flags",
    "mov gs:[{SAVE}], rax",
    ".if \\flags",
    "lahf",
    "seto al",
    "mov gs:[{FLAGS}], ax",
    ".endif",
    "mov gs:[{SAVE} + 8], rcx",
    "mov gs:[{SAVE} + 16], rdx",
    "inc qword ptr gs:[{MISSES}]",
    "mov eax, r10d",
    "and eax, 0xfff",
    "movzx ecx, r11w",
    "add eax, ecx",
    "cmp eax, 0x1000",
    "ja 80f",
    ".endm",
    // rax: the tag to look for. rcx: the set, 128 bytes each.
    ".macro WIDE_SET",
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
    ".endm",
    // The same for sets of 64 bytes. The upper half's pages are looked for as global ones: a space of their own.
    ".macro LINE_SET",
    "mov rax, r10",
    "and rax, -0x1000",
    "mov ecx, r10d",
    "shr ecx, 6",
    "and ecx, 0xffc0",
    "test r10, r10",
    "js 21f",
    "or rax, gs:[{SPACE}]",
    "xor rcx, gs:[{TURN64}]",
    "jmp 22f",
    "21:",
    "or rax, 0x7ff",
    "22:",
    ".endm",
    ".macro PERMIT",
    "mov eax, r11d",
    "shr eax, 16",
    "and eax, edx",
    "test al, 6",
    "jz 81f",
    ".endm",
    // Without tags of their own for writes: the flag says it.
    ".macro PERMIT_WRITE",
    "test r11d, {WRITE}",
    "jz 23f",
    "test dl, 8",
    "jz 81f",
    "23:",
    "PERMIT",
    ".endm",
    ".macro FILL",
    "mov gs:[{SAVE} + 24], rsi",
    "mov rsi, r10",
    "and rsi, -0x1000",
    "mov eax, r10d",
    "shr eax, 7",
    "and eax, 0x3fe0",
    "cmp eax, 1",
    "sbb rcx, rcx",
    "test dl, 8",
    "cmovnz rcx, rsi",
    "test r11d, 1 << 18",
    "jz 40f",
    "add eax, {USER} - {KERNEL_TLB}",
    "test r11d, 1 << 17",
    "jz 40f",
    "add eax, {BOTH_TLB} - {USER}",
    "40:",
    "mov gs:[rax + {KERNEL_TLB}], rsi",
    "mov gs:[rax + {KERNEL_TLB} + 8], rcx",
    "mov rcx, rdx",
    "and rcx, -0x1000",
    "mov gs:[rax + {KERNEL_TLB} + 16], rcx",
    "test r11d, 1 << 19",
    "jnz 60f",
    "60:",
    "mov r11, rcx",
    "and r10d, 0xfff",
    "mov rsi, gs:[{SAVE} + 24]",
    "mov rdx, gs:[{SAVE} + 16]",
    "mov rcx, gs:[{SAVE} + 8]",
    "mov rax, gs:[{SAVE}]",
    "ret",
    // Not found: the bench's own way out.
    "80:",
    "81:",
    "mov r10d, 1",
    "xor r11d, r11d",
    "mov rdx, gs:[{SAVE} + 16]",
    "mov rcx, gs:[{SAVE} + 8]",
    "mov rax, gs:[{SAVE}]",
    "ret",
    ".endm",
    ".macro LOOK way at",
    "mov rdx, [rcx + 32 * \\way + \\at]",
    "xor rdx, rax",
    "test rdx, [rcx + 32 * \\way + 24]",
    "jz 3\\way\\()f",
    ".endm",
    ".macro CHAIN at",
    "LOOK 0, \\at",
    "LOOK 1, \\at",
    "LOOK 2, \\at",
    "LOOK 3, \\at",
    "jmp 81f",
    ".endm",
    ".macro CHAIN_ENDS",
    "33:",
    "add rcx, 32",
    "32:",
    "add rcx, 32",
    "31:",
    "add rcx, 32",
    "30:",
    "mov rdx, [rcx + 16]",
    ".endm",
    // What it is now.
    ".p2align 6",
    "ways_now:",
    "HEAD 1",
    "WIDE_SET",
    "test r11d, {WRITE}",
    "jnz 20f",
    "CHAIN 0",
    "20:",
    "CHAIN 8",
    "CHAIN_ENDS",
    "PERMIT",
    "FILL",
    // Without the flags: no point behind a miss says that they are in the host's.
    ".p2align 6",
    "ways_noflags:",
    "HEAD 0",
    "WIDE_SET",
    "test r11d, {WRITE}",
    "jnz 20f",
    "CHAIN 0",
    "20:",
    "CHAIN 8",
    "CHAIN_ENDS",
    "PERMIT",
    "FILL",
    // The set's second line asked for with the first.
    ".p2align 6",
    "ways_prefetch:",
    "HEAD 1",
    "WIDE_SET",
    "prefetcht0 [rcx + 64]",
    "test r11d, {WRITE}",
    "jnz 20f",
    "CHAIN 0",
    "20:",
    "CHAIN 8",
    "CHAIN_ENDS",
    "PERMIT",
    "FILL",
    // Scalar without branches: rdi ends as the slot that matched.
    ".p2align 6",
    "ways_branchless:",
    "HEAD 1",
    "WIDE_SET",
    "mov gs:[{SAVE} + 24], rsi",
    "mov gs:[{SPILL}], rdi",
    "mov gs:[{SPILL} + 8], rbx",
    "mov ebx, r11d",
    "shr ebx, 13",
    "and ebx, 8",
    "add rbx, rcx",
    "xor edi, edi",
    ".irp n,3,2,1,0",
    "mov rdx, [rbx + 32 * \\n]",
    "lea rsi, [rcx + 32 * \\n]",
    "xor rdx, rax",
    "test rdx, [rcx + 32 * \\n + 24]",
    "cmovz rdi, rsi",
    ".endr",
    "mov rcx, rdi",
    "mov rdi, gs:[{SPILL}]",
    "mov rbx, gs:[{SPILL} + 8]",
    "mov rsi, gs:[{SAVE} + 24]",
    "test rcx, rcx",
    "jz 81f",
    "mov rdx, [rcx + 16]",
    "PERMIT",
    "FILL",
    // 128 bytes a set: 4 read tags, 4 write tags, 4 pages, 4 masks.
    ".macro MASKED_PAIRS",
    "mov edx, r11d",
    "shr edx, 11",
    "and edx, 32",
    "movaps gs:[{XMM}], xmm0",
    "movaps gs:[{XMM} + 16], xmm1",
    "movq xmm0, rax",
    "punpcklqdq xmm0, xmm0",
    "movdqa xmm1, xmm0",
    "pxor xmm0, [rcx + rdx]",
    "pxor xmm1, [rcx + rdx + 16]",
    "pand xmm0, [rcx + 96]",
    "pand xmm1, [rcx + 112]",
    ".endm",
    ".macro PAIRS_WAY",
    "packssdw xmm0, xmm1",
    "movmskps edx, xmm0",
    "movaps xmm0, gs:[{XMM}]",
    "movaps xmm1, gs:[{XMM} + 16]",
    "bsf edx, edx",
    "jz 81f",
    ".endm",
    ".p2align 6",
    "ways_sse2:",
    "HEAD 1",
    "WIDE_SET",
    "MASKED_PAIRS",
    "pcmpeqd xmm0, gs:[{ZERO}]",
    "pcmpeqd xmm1, gs:[{ZERO}]",
    // Both halves of a qword, in both.
    "movaps gs:[{XMM} + 32], xmm2",
    "pshufd xmm2, xmm0, 0xb1",
    "pand xmm0, xmm2",
    "pshufd xmm2, xmm1, 0xb1",
    "pand xmm1, xmm2",
    "movaps xmm2, gs:[{XMM} + 32]",
    "PAIRS_WAY",
    "mov rdx, [rcx + 8 * rdx + 64]",
    "PERMIT",
    "FILL",
    ".p2align 6",
    "ways_sse41:",
    "HEAD 1",
    "WIDE_SET",
    "MASKED_PAIRS",
    "pcmpeqq xmm0, gs:[{ZERO}]",
    "pcmpeqq xmm1, gs:[{ZERO}]",
    "PAIRS_WAY",
    "mov rdx, [rcx + 8 * rdx + 64]",
    "PERMIT",
    "FILL",
    ".p2align 6",
    "ways_avx2:",
    "HEAD 1",
    "WIDE_SET",
    "mov edx, r11d",
    "shr edx, 11",
    "and edx, 32",
    "movaps gs:[{XMM}], xmm0",
    "vmovq xmm0, rax",
    "vpbroadcastq ymm0, xmm0",
    "vpxor ymm0, ymm0, [rcx + rdx]",
    "vpand ymm0, ymm0, [rcx + 96]",
    "vpcmpeqq ymm0, ymm0, gs:[{ZERO}]",
    "vmovmskpd edx, ymm0",
    "vzeroupper",
    "movaps xmm0, gs:[{XMM}]",
    "bsf edx, edx",
    "jz 81f",
    "mov rdx, [rcx + 8 * rdx + 64]",
    "PERMIT",
    "FILL",
    ".p2align 6",
    "ways_avx512:",
    "HEAD 1",
    "WIDE_SET",
    "mov edx, r11d",
    "shr edx, 11",
    "and edx, 32",
    "vpbroadcastq ymm16, rax",
    "vpxorq ymm16, ymm16, [rcx + rdx]",
    "vptestnmq k1, ymm16, [rcx + 96]",
    "kmovw edx, k1",
    "bsf edx, edx",
    "jz 81f",
    "mov rdx, [rcx + 8 * rdx + 64]",
    "PERMIT",
    "FILL",
    // 64 bytes a set: 4 tags, 4 pages. Global pages and writes as LINE_SET and PERMIT_WRITE say.
    ".macro LINE_LOOK way",
    "cmp rax, [rcx + 8 * \\way]",
    "je 3\\way\\()f",
    ".endm",
    ".macro LINE_CHAIN",
    "LINE_LOOK 0",
    "LINE_LOOK 1",
    "LINE_LOOK 2",
    "LINE_LOOK 3",
    "jmp 81f",
    "33:",
    "add rcx, 8",
    "32:",
    "add rcx, 8",
    "31:",
    "add rcx, 8",
    "30:",
    "mov rdx, [rcx + 32]",
    ".endm",
    ".p2align 6",
    "ways_line:",
    "HEAD 1",
    "LINE_SET",
    "add rcx, gs:[{SECOND}]",
    "LINE_CHAIN",
    "PERMIT_WRITE",
    "FILL",
    ".p2align 6",
    "ways_line_noflags:",
    "HEAD 0",
    "LINE_SET",
    "add rcx, gs:[{SECOND}]",
    "LINE_CHAIN",
    "PERMIT_WRITE",
    "FILL",
    // The entry that is found changes places with way 0's.
    ".p2align 6",
    "ways_line_swap:",
    "HEAD 0",
    "LINE_SET",
    "add rcx, gs:[{SECOND}]",
    "cmp rax, [rcx]",
    "jne 24f",
    "mov rdx, [rcx + 32]",
    "25:",
    "PERMIT_WRITE",
    "FILL",
    "24:",
    ".irp n,1,2,3",
    "cmp rax, [rcx + 8 * \\n]",
    "je 3\\n\\()f",
    ".endr",
    "jmp 81b",
    ".irp n,1,2,3",
    "3\\n:",
    "mov rdx, [rcx]",
    "mov [rcx], rax",
    "mov [rcx + 8 * \\n], rdx",
    "mov rax, [rcx + 32]",
    "mov rdx, [rcx + 8 * \\n + 32]",
    "mov [rcx + 8 * \\n + 32], rax",
    "mov [rcx + 32], rdx",
    "jmp 25b",
    ".endr",
    ".p2align 6",
    "ways_line_sse41:",
    "HEAD 0",
    "LINE_SET",
    "add rcx, gs:[{SECOND}]",
    "movaps gs:[{XMM}], xmm0",
    "movaps gs:[{XMM} + 16], xmm1",
    "movq xmm0, rax",
    "punpcklqdq xmm0, xmm0",
    "movdqa xmm1, xmm0",
    "pcmpeqq xmm0, [rcx]",
    "pcmpeqq xmm1, [rcx + 16]",
    "PAIRS_WAY",
    "mov rdx, [rcx + 8 * rdx + 32]",
    "PERMIT_WRITE",
    "FILL",
    ".p2align 6",
    "ways_line_avx2:",
    "HEAD 0",
    "LINE_SET",
    "add rcx, gs:[{SECOND}]",
    "movaps gs:[{XMM}], xmm0",
    "vmovq xmm0, rax",
    "vpbroadcastq ymm0, xmm0",
    "vpcmpeqq ymm0, ymm0, [rcx]",
    "vmovmskpd edx, ymm0",
    "vzeroupper",
    "movaps xmm0, gs:[{XMM}]",
    "bsf edx, edx",
    "jz 81f",
    "mov rdx, [rcx + 8 * rdx + 32]",
    "PERMIT_WRITE",
    "FILL",
    ".p2align 6",
    "ways_line_avx512:",
    "HEAD 0",
    "LINE_SET",
    "add rcx, gs:[{SECOND}]",
    "vpbroadcastq ymm16, rax",
    "vpcmpeqq k1, ymm16, [rcx]",
    "kmovw edx, k1",
    "bsf edx, edx",
    "jz 81f",
    "mov rdx, [rcx + 8 * rdx + 32]",
    "PERMIT_WRITE",
    "FILL",
    // Four tags of 32 bits in a table of their own say which way to look at: bits 53:22 of the address, with the space at 21.
    ".p2align 6",
    "ways_partial32:",
    "HEAD 0",
    "LINE_SET",
    "mov rdx, rax",
    "shr rdx, 22",
    "xor edx, gs:[{SPACE32}]",
    "movaps gs:[{XMM}], xmm0",
    "movd xmm0, edx",
    "mov edx, ecx",
    "shr edx, 2",
    "add rdx, gs:[{PARTIAL}]",
    "add rcx, gs:[{SECOND}]",
    "pshufd xmm0, xmm0, 0",
    "pcmpeqd xmm0, [rdx]",
    "movmskps edx, xmm0",
    "movaps xmm0, gs:[{XMM}]",
    "26:",
    "mov gs:[{SPILL}], edx",
    "bsf edx, edx",
    "jz 81f",
    "cmp rax, [rcx + 8 * rdx]",
    "jne 27f",
    "mov rdx, [rcx + 8 * rdx + 32]",
    "PERMIT_WRITE",
    "FILL",
    "27:",
    "mov edx, gs:[{SPILL}]",
    "push rdx",
    "dec edx",
    "and [rsp], rdx",
    "pop rdx",
    "jmp 26b",
    // Four of 16 bits in one general register: bits 37:22 of the address, turned by the space. A lane of 0 is found by the borrow.
    ".p2align 6",
    "ways_partial16:",
    "HEAD 0",
    "LINE_SET",
    "mov gs:[{SAVE} + 24], rsi",
    "mov rsi, rax",
    "shr rsi, 22",
    "xor esi, gs:[{SPACE32} + 4]",
    "movzx esi, si",
    "imul rsi, gs:[{ONES16}]",
    "mov edx, ecx",
    "shr edx, 3",
    "add rdx, gs:[{PARTIAL}]",
    "add rcx, gs:[{SECOND}]",
    "xor rsi, [rdx]",
    "mov rdx, rsi",
    "not rsi",
    "sub rdx, gs:[{ONES16}]",
    "and rdx, rsi",
    "mov rsi, gs:[{SAVE} + 24]",
    "and rdx, gs:[{TOPS16}]",
    "28:",
    "mov gs:[{SPILL}], rdx",
    "bsf rdx, rdx",
    "jz 81f",
    "shr edx, 4",
    "cmp rax, [rcx + 8 * rdx]",
    "jne 29f",
    "mov rdx, [rcx + 8 * rdx + 32]",
    "PERMIT_WRITE",
    "FILL",
    "29:",
    "mov rdx, gs:[{SPILL}]",
    "push rdx",
    "dec rdx",
    "and [rsp], rdx",
    "pop rdx",
    "jmp 28b",
    // The probe left out: r11d's page comes from way 0 without a look. What all the others have in common.
    ".p2align 6",
    "ways_none:",
    "HEAD 1",
    "WIDE_SET",
    "mov rdx, [rcx + 16]",
    "PERMIT",
    "FILL",
    // An indirect jump, now.
    ".macro JUMP_INDEX",
    "mov rax, r11",
    "shr rax, 12",
    "xor eax, r11d",
    "and eax, 0xfff0",
    ".endm",
    ".p2align 4",
    "ways_jump:",
    "mov gs:[{GPR}], rax",
    "lahf",
    "seto al",
    "mov gs:[{FLAGS}], ax",
    "cmp dword ptr gs:[{REQUEST}], 0",
    "jne 71f",
    "mov gs:[{SAVE} + 8], rcx",
    "JUMP_INDEX",
    "mov ecx, r10d",
    "and ecx, 12",
    "cmp ecx, 12",
    "jne 72f",
    "add eax, {USER_JUMPS} - {KERNEL_JUMPS}",
    "72:",
    "mov rcx, gs:[rax + {KERNEL_JUMPS} + 8]",
    "cmp gs:[rax + {KERNEL_JUMPS}], r11",
    "jne 71f",
    "cmp ecx, r10d",
    "jne 71f",
    "shr rcx, 32",
    "add rcx, gs:[{CODE_BASE}]",
    "mov r10, rcx",
    "mov rcx, gs:[{SAVE} + 8]",
    "movzx eax, word ptr gs:[{FLAGS}]",
    "add al, 0x7f",
    "sahf",
    "mov rax, gs:[{GPR}]",
    "jmp r10",
    "71:",
    "ud2",
    // The same with the flags left to be lost: what keeping them costs.
    ".p2align 4",
    "ways_jump_noflags:",
    "mov gs:[{GPR}], rax",
    "cmp dword ptr gs:[{REQUEST}], 0",
    "jne 71b",
    "mov gs:[{SAVE} + 8], rcx",
    "JUMP_INDEX",
    "mov ecx, r10d",
    "and ecx, 12",
    "cmp ecx, 12",
    "jne 72f",
    "add eax, {USER_JUMPS} - {KERNEL_JUMPS}",
    "72:",
    "mov rcx, gs:[rax + {KERNEL_JUMPS} + 8]",
    "cmp gs:[rax + {KERNEL_JUMPS}], r11",
    "jne 71b",
    "cmp ecx, r10d",
    "jne 71b",
    "shr rcx, 32",
    "add rcx, gs:[{CODE_BASE}]",
    "mov r10, rcx",
    "mov rcx, gs:[{SAVE} + 8]",
    "mov rax, gs:[{GPR}]",
    "jmp r10",
    // Two ways of 2,048 sets: way 1 is the other half of the table.
    ".p2align 4",
    "ways_jump_2:",
    "mov gs:[{GPR}], rax",
    "lahf",
    "seto al",
    "mov gs:[{FLAGS}], ax",
    "cmp dword ptr gs:[{REQUEST}], 0",
    "jne 71b",
    "mov gs:[{SAVE} + 8], rcx",
    "JUMP_INDEX",
    "and eax, 0x7ff0",
    "mov ecx, r10d",
    "and ecx, 12",
    "cmp ecx, 12",
    "jne 72f",
    "add eax, {USER_JUMPS} - {KERNEL_JUMPS}",
    "72:",
    "cmp gs:[rax + {KERNEL_JUMPS}], r11",
    "je 73f",
    "add eax, 0x8000",
    "cmp gs:[rax + {KERNEL_JUMPS}], r11",
    "jne 71b",
    "73:",
    "mov rcx, gs:[rax + {KERNEL_JUMPS} + 8]",
    "cmp ecx, r10d",
    "jne 71b",
    "shr rcx, 32",
    "add rcx, gs:[{CODE_BASE}]",
    "mov r10, rcx",
    "mov rcx, gs:[{SAVE} + 8]",
    "movzx eax, word ptr gs:[{FLAGS}]",
    "add al, 0x7f",
    "sahf",
    "mov rax, gs:[{GPR}]",
    "jmp r10",
    // The target known to the caller: what no table at all would leave, a mispredicted jump and all.
    ".p2align 4",
    "ways_jump_bare:",
    "mov r10, gs:[{CODE_BASE}]",
    "add r10, r9",
    "jmp r10",
    // The stream's jumps: r8 is the stream, rdi its end. r9: the target's offset, for `ways_jump_bare`.
    "ways_drive_jumps:",
    "push rbx",
    "mov rbx, rdx",
    "xor eax, eax",
    "2:",
    "mov r11, [r8]",
    "mov r10d, [r8 + 8]",
    "mov r9, [r8 + 16]",
    "call rbx",
    "add r8, 24",
    "cmp r8, rdi",
    "jb 2b",
    "pop rbx",
    "ret",
    // The stream's misses. rax: the sum of what came back. rbp: 0, or all ones to have each wait for the one before.
    "ways_drive:",
    "push rbx",
    "push r12",
    "mov rbx, rdx",
    "xor r12d, r12d",
    "2:",
    "mov r10, [r8]",
    "mov r11d, [r8 + 8]",
    "call rbx",
    "add r12, r10",
    "add r12, r11",
    "add r8, 16",
    "cmp r8, rdi",
    "jb 2b",
    "mov rax, r12",
    "pop r12",
    "pop rbx",
    "ret",
    "ways_drive_chained:",
    "push rbx",
    "push r12",
    "mov rbx, rdx",
    "xor r12d, r12d",
    "xor r11d, r11d",
    "2:",
    "and r11d, 0",
    "mov r10, [r8 + r11]",
    "mov r11d, [r8 + r11 + 8]",
    "call rbx",
    "add r12, r10",
    "add r12, r11",
    "add r8, 16",
    "cmp r8, rdi",
    "jb 2b",
    "mov rax, r12",
    "pop r12",
    "pop rbx",
    "ret",
    ".popsection",
    SAVE = const SAVE,
    FLAGS = const FLAGS,
    MISSES = const MISSES,
    SPACE = const SPACE,
    TURN = const TURN,
    TURN64 = const TURN64,
    SECOND = const SECOND,
    PARTIAL = const PARTIAL,
    SPACE32 = const SPACE32,
    ONES16 = const ONES16,
    TOPS16 = const TOPS16,
    SPILL = const SPILL,
    XMM = const XMM,
    ZERO = const ZERO,
    WRITE = const WRITE,
    KERNEL_TLB = const KERNEL_TLB,
    USER = const USER,
    BOTH_TLB = const BOTH_TLB,
    GPR = const GPR,
    REQUEST = const REQUEST,
    CODE_BASE = const CODE_BASE,
    KERNEL_JUMPS = const KERNEL_JUMPS,
    USER_JUMPS = const USER_JUMPS,
);

macro_rules! stubs {
    ($($name:ident)*) => { unsafe extern "C" { $(static $name: u8;)* } };
}
stubs! { ways_now ways_noflags ways_prefetch ways_branchless ways_sse2 ways_sse41 ways_avx2 ways_avx512 ways_line ways_line_noflags ways_line_swap
ways_line_sse41 ways_line_avx2 ways_line_avx512 ways_partial32 ways_partial16 ways_none ways_jump ways_jump_noflags ways_jump_2 ways_jump_bare }

type Rec = [u64; 2];

unsafe extern "C" {
    fn ways_drive();
    fn ways_drive_chained();
    fn ways_drive_jumps();
}

/// Which table a stub looks in.
#[derive(Clone, Copy, PartialEq)]
enum Layout {
    Now,
    Wide,
    Line,
    /// One of its own: the stub moves entries.
    Swapped,
    Partial32,
    Partial16,
}

fn page_aligned(len: usize) -> *mut u8 {
    // SAFETY: a size that isn't 0. Never freed.
    unsafe { std::alloc::alloc_zeroed(std::alloc::Layout::from_size_align(len, 4096).expect("a layout")) }
}

struct Area(*mut u8);

impl Area {
    fn new() -> Area {
        let at = page_aligned(LEN);
        // SAFETY: arch_prctl(ARCH_SET_GS): nothing else in this program uses GS.
        unsafe { asm!("syscall", inout("rax") 158usize => _, in("rdi") 0x1001, in("rsi") at, out("rcx") _, out("r11") _) };
        let a = Area(at);
        a.put(ONES16, 0x0001_0001_0001_0001);
        a.put(TOPS16, 0x8000_8000_8000_8000);
        a
    }
    fn put(&self, at: usize, v: u64) {
        assert!(at + 8 <= LEN);
        // SAFETY: inside the area.
        unsafe { self.0.add(at).cast::<u64>().write_unaligned(v) }
    }
}

fn turn_of(space: u64) -> u64 {
    space * 613 % 1024
}

fn set_of(va: u64, space: u64) -> usize {
    let set = va >> 12 & 1023;
    (if va >> 63 == 0 { set ^ turn_of(space) } else { set }) as usize
}

/// A second table in every layout, and the space it is looked at with.
struct Tables {
    space: u64,
    slots: Vec<[u64; 4]>,
    now: *mut u8,
    wide: *mut u8,
    line: *mut u8,
    swapped: *mut u8,
    partial32: *mut u8,
    partial16: *mut u8,
}

impl Tables {
    fn new(slots: Vec<[u64; 4]>, space: u64) -> Tables {
        let mut t = Tables {
            space,
            slots,
            now: page_aligned(128 << 10),
            wide: page_aligned(128 << 10),
            line: page_aligned(64 << 10),
            swapped: page_aligned(64 << 10),
            partial32: page_aligned(16 << 10),
            partial16: page_aligned(8 << 10),
        };
        t.fill();
        t
    }

    fn fill(&mut self) {
        // SAFETY (all of them): inside the tables just made.
        let put = |table: *mut u8, i: usize, v: u64| unsafe { table.cast::<u64>().add(i).write(v) };
        for (i, s) in self.slots.iter().enumerate() {
            let (set, way) = (i / 4, i % 4);
            for (k, v) in s.iter().enumerate() {
                put(self.now, 4 * i + k, *v);
            }
            for (k, v) in [s[0], s[1], s[2], s[3]].into_iter().enumerate() {
                put(self.wide, 16 * set + 4 * k + way, v);
            }
            let (page, space) = (s[0] & !0xfff, s[0] & 0xfff);
            let upper = page >> 63 != 0;
            // A page of the kernel's that isn't global is left out: it has no tag here, and Rust would answer for it.
            let tag = if s[2] == 0 { 0 } else if upper && s[2] & GLOBAL != 0 { page | 0x7ff } else { page | space };
            for table in [self.line, self.swapped] {
                put(table, 8 * set + way, tag);
                put(table, 8 * set + 4 + way, s[2]);
            }
            let p32 = (tag >> 22) as u32 ^ (self.space << 21) as u32;
            let p16 = (tag >> 22) as u16 ^ (self.space << 5) as u16;
            unsafe {
                self.partial32.cast::<u32>().add(i).write(if tag == 0 { 0 } else { p32 });
                self.partial16.cast::<u16>().add(i).write(if tag == 0 { 0 } else { p16 });
            }
        }
    }

    fn select(&self, area: &Area, layout: Layout) {
        let second = match layout {
            Layout::Now => self.now,
            Layout::Wide => self.wide,
            Layout::Swapped => self.swapped,
            _ => self.line,
        };
        area.put(SECOND, second as u64);
        area.put(PARTIAL, if layout == Layout::Partial16 { self.partial16 } else { self.partial32 } as u64);
        area.put(SPACE, self.space);
        area.put(TURN, turn_of(self.space) * 128);
        area.put(TURN64, turn_of(self.space) * 64);
        // The spaces of the two partial tags, 4 bytes each.
        area.put(SPACE32, (self.space << 21 & 0xffff_ffff) | (self.space << 5 & 0xffff) << 32);
    }

    /// The sum of what a stub has to answer over the stream.
    fn answers(&self, stream: &[Rec]) -> u64 {
        stream.iter().fold(0u64, |sum, &[va, access]| {
            let first = set_of(va, self.space) * 4;
            let write = (access >> 16 & 1) as usize;
            let hit = self.slots[first..first + 4].iter().find(|s| (s[write] ^ (va & !0xfff | self.space)) & s[3] == 0 && s[2] != 0);
            let (offset, page) = hit.map_or((1, 0), |s| (va & 0xfff, s[2] & !0xfff));
            sum.wrapping_add(offset).wrapping_add(page)
        })
    }
}

fn drive(driver: unsafe extern "C" fn(), stub: *const u8, stream: &[Rec]) -> u64 {
    let range = stream.as_ptr_range();
    let sum: u64;
    // SAFETY: the driver and the stub keep to the registers named here, and read the stream and the tables the area names.
    unsafe {
        asm!("call {}", in(reg) driver, in("rdx") stub, inout("r8") range.start => _, in("rdi") range.end, out("rax") sum,
             out("r10") _, out("r11") _, out("r9") _, out("xmm16") _, out("k1") _, clobber_abi("C"))
    };
    sum
}

struct Stub {
    name: &'static str,
    at: *const u8,
    layout: Layout,
    runs: bool,
}

fn miss_stubs() -> Vec<Stub> {
    let s = |name, at: *const u8, layout| Stub { name, at, layout, runs: true };
    let avx2 = detected!("avx2");
    let vl = detected!("avx512vl") && detected!("avx512f");
    vec![
        s("now: 32 bytes a slot, way after way", &raw const ways_now, Layout::Now),
        s("  without lahf, seto and their store", &raw const ways_noflags, Layout::Now),
        s("  prefetch of the set's second line", &raw const ways_prefetch, Layout::Now),
        s("  scalar without branches", &raw const ways_branchless, Layout::Now),
        s("tags side by side, SSE2 pcmpeqd", &raw const ways_sse2, Layout::Wide),
        s("tags side by side, SSE4.1 pcmpeqq", &raw const ways_sse41, Layout::Wide),
        Stub { runs: avx2, ..s("tags side by side, AVX2 vpcmpeqq", &raw const ways_avx2, Layout::Wide) },
        Stub { runs: vl, ..s("tags side by side, ymm16 vptestnmq", &raw const ways_avx512, Layout::Wide) },
        s("64 bytes a set, way after way", &raw const ways_line, Layout::Line),
        s("  and without lahf", &raw const ways_line_noflags, Layout::Line),
        s("  and the hit goes to way 0", &raw const ways_line_swap, Layout::Swapped),
        s("  SSE4.1 pcmpeqq, without lahf", &raw const ways_line_sse41, Layout::Line),
        Stub { runs: avx2, ..s("  AVX2 vpcmpeqq, without lahf", &raw const ways_line_avx2, Layout::Line) },
        Stub { runs: vl, ..s("  ymm16 vpcmpeqq, without lahf", &raw const ways_line_avx512, Layout::Line) },
        s("  32-bit tags, one pcmpeqd, without lahf", &raw const ways_partial32, Layout::Partial32),
        s("  16-bit tags in a register, without lahf", &raw const ways_partial16, Layout::Partial16),
    ]
}

/// Every miss stub over one stream.
fn misses(what: &str, area: &Area, tables: &mut Tables, stream: &[Rec], driver: unsafe extern "C" fn()) -> Vec<f64> {
    let want = tables.answers(stream);
    let tables = &*tables;
    let mut arms: Vec<Arm> = Vec::new();
    for s in miss_stubs() {
        if !s.runs {
            println!("skipped here: {}", s.name.trim());
            continue;
        }
        arms.push(arm(s.name, stream.len() as u64, move || {
            tables.select(area, s.layout);
            assert_eq!(drive(driver, s.at, stream), want, "{}", s.name);
        }));
    }
    let none = &raw const ways_none;
    arms.push(arm("(way 0 without a look: what all have in common)", stream.len() as u64, move || {
        tables.select(area, Layout::Now);
        black_box(drive(driver, none, stream));
    }));
    let got = compare(what, &mut arms);
    // The swaps have moved entries.
    got
}

/// One pass over tables that were driven out of the first two caches: each set once.
fn cold(area: &Area, tables: &Tables, stream: &[Rec]) {
    println!("\n## each set once, after 6 MiB of other memory");
    let mut other = vec![0u64; 6 << 17];
    let want = tables.answers(stream);
    let stubs: Vec<Stub> = miss_stubs().into_iter().filter(|s| s.runs).collect();
    let mut seen = vec![Vec::new(); stubs.len()];
    for _ in 0..41 {
        for (s, seen) in stubs.iter().zip(&mut seen) {
            other.iter_mut().step_by(8).for_each(|v| *v += 1);
            tables.select(area, s.layout);
            let cycle = rig::cycle();
            let start = Instant::now();
            let sum = drive(ways_drive, s.at, stream);
            seen.push(start.elapsed().as_nanos() as f64 / stream.len() as f64 / cycle);
            assert_eq!(sum, want, "{}", s.name);
        }
    }
    black_box(&other);
    for (s, seen) in stubs.iter().zip(&mut seen) {
        seen.sort_by(f64::total_cmp);
        println!("{:<64} {:>8.2} cycles   ({:.2} to {:.2})", s.name, seen[20], seen[4], seen[36]);
    }
}

struct Random(u64);
impl Random {
    fn next(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % below
    }
}

/// A full table of a process's pages in the lower half, all writable.
fn full(space: u64) -> Tables {
    let slots = (0..4096usize)
        .map(|i| {
            let (set, way) = (i as u64 / 4 ^ turn_of(space), i as u64 % 4);
            let page = 0x7000_0000_0000 | (way * 5 + 1) << 22 | set << 12;
            assert_eq!(set_of(page, space), i / 4);
            [page | space, page | space, (0x10_0000 + i as u64) << 12 | USERS | WRITABLE, u64::MAX]
        })
        .collect();
    Tables::new(slots, space)
}

fn synthetic(area: &Area) {
    let mut t = full(5);
    let mut random = Random(88172645463325252);
    let user = 8u64 | 1 << 18;
    let pick = |t: &Tables, i: usize| [t.slots[i][0] & !0xfff | 0x128, user];
    // Way 0 of 16 sets: everything is guessed right and in the first cache.
    let easy: Vec<Rec> = (0..16384).map(|i| pick(&t, i % 16 * 4)).collect();
    misses("hits, 16 sets, always way 0", area, &mut t, &easy, ways_drive);
    misses("hits, 16 sets, always way 0, each waits for the one before", area, &mut t, &easy, ways_drive_chained);
    let third: Vec<Rec> = (0..16384).map(|i| pick(&t, i % 16 * 4 + 3)).collect();
    misses("hits, 16 sets, always way 3 at first", area, &mut t, &third, ways_drive);
    t.fill();
    let ways: Vec<Rec> = (0..16384).map(|_| pick(&t, random.next(64))).collect();
    misses("hits, 16 sets, any way", area, &mut t, &ways, ways_drive);
    t.fill();
    let all: Vec<Rec> = (0..16384).map(|_| pick(&t, random.next(4096))).collect();
    misses("hits, all sets, any way", area, &mut t, &all, ways_drive);
    t.fill();
    let absent: Vec<Rec> = (0..16384).map(|i| [t.slots[i % 16 * 4][0] & !0xfff ^ 1 << 40, user]).collect();
    misses("not there, 16 sets", area, &mut t, &absent, ways_drive);
    let mut order: Vec<usize> = (0..1024).collect();
    (1..1024).rev().for_each(|i| order.swap(i, random.next(i + 1)));
    let once: Vec<Rec> = order.iter().map(|set| pick(&t, set * 4 + random.next(4))).collect();
    cold(area, &t, &once);
    // How much a branch that is guessed wrong costs: one on random bits, and the same on zeros.
    let bits: Vec<u8> = (0..16384).map(|_| random.next(2) as u8).collect();
    let zeros = vec![0u8; bits.len()];
    let run = |bits: &[u8]| {
        // SAFETY: reads the bytes.
        unsafe {
            asm!("2:", "cmp byte ptr [rsi], 0", "jne 3f", "nop", "3:", "inc rsi", "cmp rsi, rdi", "jb 2b",
                 inout("rsi") bits.as_ptr_range().start => _, in("rdi") bits.as_ptr_range().end)
        }
    };
    let m = compare("a branch", &mut [arm("random", 16384, || run(&bits)), arm("always the same", 16384, || run(&zeros))]);
    println!("one that is guessed wrong costs about {:.1} cycles", 2.0 * (m[0] - m[1]));
}

struct Window {
    seen: u64,
    tables: Tables,
    jumps: Vec<[u64; 2]>,
    misses: Vec<Rec>,
    taken: Vec<Rec>,
}

fn window(path: &str) -> Window {
    let bytes = std::fs::read(path).expect("a window");
    let mut words = bytes.chunks_exact(8).map(|b| u64::from_le_bytes(b.try_into().expect("8 bytes")));
    let mut next = || words.next().expect("a whole file");
    let (seen, space, misses, taken) = (next(), next(), next() as usize, next() as usize);
    let mut slots: Vec<[u64; 4]> = (0..4096).map(|_| [next(), next(), next(), next()]).collect();
    // The trace has no host pages. One for each slot, so that a wrong way is seen.
    for (i, s) in slots.iter_mut().enumerate().filter(|(_, s)| s[2] != 0) {
        s[2] = (0x10_0000 + i as u64) << 12 | s[2] & 0xfff;
    }
    let jumps = (0..8192).map(|_| [next(), next()]).collect();
    let misses = (0..misses).map(|_| [next(), next() & 0xffff_ffff]).collect();
    let taken = (0..taken).map(|_| [next(), next()]).collect();
    Window { seen, tables: Tables::new(slots, space), jumps, misses, taken }
}

/// The jumps of a window. Every target is a `ret`, 64 bytes from the next.
fn jumps(area: &Area, w: &Window) {
    if w.taken.len() < 1000 {
        println!("only {} jumps in this window", w.taken.len());
        return;
    }
    let mut places: HashMap<u64, u64> = HashMap::new();
    for [to, _] in &w.taken {
        let n = places.len() as u64;
        places.entry(*to).or_insert(64 * n);
    }
    let len = (places.len() * 64).next_multiple_of(4096);
    let code: *mut u8;
    // SAFETY: mmap(2) of new pages that may be written and run.
    unsafe {
        asm!("syscall", inout("rax") 9usize => code, in("rdi") 0, in("rsi") len, in("rdx") 7, in("r10") 0x22, in("r8") -1isize, in("r9") 0,
             out("rcx") _, out("r11") _)
    };
    assert!((code as isize) > 0, "mmap");
    (0..places.len()).for_each(|i| unsafe { code.add(64 * i).write(0xc3) });
    area.put(CODE_BASE, code as u64);
    let stream: Vec<[u64; 3]> = w.taken.iter().map(|[to, mode]| [*to, *mode & 0xffff_ffff, places[to]]).collect();
    let direct = |area: &Area| {
        for (i, [to, mode]) in w.jumps.iter().enumerate() {
            let at = if i < 4096 { KERNEL_JUMPS } else { USER_JUMPS } + 16 * (i % 4096);
            area.put(at, *to);
            area.put(at + 8, mode & 0xffff_ffff | places.get(to).copied().unwrap_or(0) << 32);
        }
    };
    // The same entries in two ways, the earlier address of a set in way 0.
    let two = |area: &Area| {
        direct(area);
        for table in [KERNEL_JUMPS, USER_JUMPS] {
            (0..8192).for_each(|i| area.put(table + 8 * i, 1));
        }
        let mut used: HashMap<usize, usize> = HashMap::new();
        for [to, mode, offset] in &stream {
            let table = if mode & 12 == 12 { USER_JUMPS } else { KERNEL_JUMPS };
            let set = table + ((to ^ to >> 12) & 0x7ff0) as usize;
            let way = used.entry(set).or_default();
            // SAFETY: inside the area.
            let there = (0..*way).any(|w| unsafe { area.0.add(set + 0x8000 * w).cast::<u64>().read() } == *to);
            if !there {
                assert!(*way < 2, "each half has one");
                area.put(set + 0x8000 * *way, *to);
                area.put(set + 0x8000 * *way + 8, mode | offset << 32);
                *way += 1;
            }
        }
    };
    let last = w.taken.windows(2).filter(|p| p[0][0] == p[1][0]).count();
    println!("\n{} jumps to {} places, {:.1}% to the place of the one before", stream.len(), places.len(), 100.0 * last as f64 / stream.len() as f64);
    let run = |stub: *const u8, stream: &[[u64; 3]]| {
        let range = stream.as_ptr_range();
        // SAFETY: as in `drive`: the stub jumps to a `ret`.
        unsafe {
            asm!("call {}", in(reg) ways_drive_jumps, in("rdx") stub, inout("r8") range.start => _, in("rdi") range.end, clobber_abi("C"))
        };
    };
    let one: Vec<[u64; 3]> = vec![stream[0]; stream.len()];
    let n = stream.len() as u64;
    let mut arms = Vec::new();
    for (name, stub, two_ways) in [
        ("now", &raw const ways_jump, false),
        ("without keeping the flags", &raw const ways_jump_noflags, false),
        ("two ways of 2,048", &raw const ways_jump_2, true),
        ("the target known, no table", &raw const ways_jump_bare, false),
    ] {
        for (which, stream) in [("the boot's targets", &stream), ("one target", &one)] {
            let (direct, two) = (&direct, &two);
            arms.push(arm(format!("{name}, {which}"), n, move || {
                run(stub, stream);
                let _ = (direct, two, two_ways);
            }));
        }
    }
    // Both layouts can't be in the area at once: a table for each group.
    let two_arms: Vec<Arm> = arms.drain(4..6).collect();
    direct(area);
    compare("indirect jumps, the direct table", &mut arms);
    two(area);
    compare("indirect jumps, two ways", &mut { two_arms });
}

fn registers(area: &Area) {
    let vl = detected!("avx512vl") && detected!("avx512f");
    let n = 100_000u64;
    macro_rules! chain {
        ($name:expr, $($line:literal),*) => {
            arm($name, n * 8, move || unsafe {
                // SAFETY: registers and the area's spill words.
                asm!("2:", "# {SPILL} {XMM}", ".rept 8", $($line,)* ".endr", "dec rcx", "jnz 2b", inout("rcx") n => _, inout("rax") 1u64 => _, out("rdx") _,
                     out("xmm0") _, out("xmm1") _, out("xmm2") _, SPILL = const SPILL, XMM = const XMM)
            })
        };
    }
    macro_rules! chain512 {
        ($name:expr, $($line:literal),*) => {
            arm($name, n * 8, move || unsafe {
                // SAFETY: as above, on a CPU that has the registers.
                asm!("2:", "# {SPILL} {XMM}", ".rept 8", $($line,)* ".endr", "dec rcx", "jnz 2b", inout("rcx") n => _, inout("rax") 1u64 => _, out("rdx") _,
                     out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm16") _, out("xmm17") _, SPILL = const SPILL, XMM = const XMM)
            })
        };
    }
    area.put(XMM, 0x1234);
    let mut arms = vec![
        chain!("a register to the spill word and back, each waits", "mov gs:[{SPILL}], rax", "mov rax, gs:[{SPILL}]"),
        chain!("a register to the spill word and back, on its own", "mov gs:[{SPILL}], rdx", "mov rdx, gs:[{SPILL}]", "xor edx, edx"),
        chain!("flags to the spill word and back, each waits", "lahf", "seto al", "mov gs:[{SPILL}], ax", "movzx eax, word ptr gs:[{SPILL}]", "add al, 0x7f", "sahf"),
        chain!("xmm0 stored and loaded again, each waits", "movaps gs:[{XMM}], xmm0", "movaps xmm0, gs:[{XMM}]"),
        chain!("a constant's movabs into a register, and an add", "movabs rdx, 0x123456789abcdef", "add rax, rdx"),
        chain!("a constant's movabs, movq and pcmpeqq", "movabs rdx, 0x123456789abcdef", "movq xmm1, rdx", "pcmpeqq xmm0, xmm1"),
        chain!("a constant in the area, pcmpeqq", "pcmpeqq xmm0, gs:[{XMM}]"),
    ];
    if vl {
        arms.extend([
            chain512!("a register to xmm16 and back, each waits", "vmovq xmm16, rax", "vmovq rax, xmm16"),
            chain512!("a register to xmm16 and back, on its own", "vmovq xmm16, rdx", "vmovq rdx, xmm16", "xor edx, edx"),
            chain512!("flags to xmm16 and back, each waits", "lahf", "seto al", "vmovd xmm16, eax", "vmovd eax, xmm16", "add al, 0x7f", "sahf"),
            chain512!("xmm0 to xmm16 and back, each waits", "vmovdqa64 xmm16, xmm0", "vmovdqa64 xmm0, xmm16"),
            chain512!("a constant in xmm16, to a register, and an add", "vmovq rdx, xmm16", "add rax, rdx"),
            chain512!("a constant in xmm17, vpternlogq", "vpternlogq xmm0, xmm0, xmm17, 0x96"),
            chain512!("a constant in xmm17, vpcmpeqq to k1", "vpcmpeqq k1, xmm0, xmm17", "kmovw edx, k1"),
        ]);
    } else {
        println!("skipped here: xmm16 and up");
    }
    compare("registers and spill words", &mut arms);
}

/// The size of the state the kernel saves, and the time to store and load it, with xmm16 in use and not.
fn contexts() {
    use std::arch::x86_64::{__cpuid_count, _xgetbv};
    if !detected!("avx512vl") {
        println!("\nno AVX-512VL: nothing to ask about a larger context");
        return;
    }
    // SAFETY: XGETBV with 0 and 1, on CPUs that have AVX-512.
    let xgetbv = |n: u32| -> u64 {
        let (a, d): (u32, u32);
        unsafe { asm!("xgetbv", in("ecx") n, out("eax") a, out("edx") d) };
        u64::from(d) << 32 | u64::from(a)
    };
    let _ = _xgetbv as usize;
    println!("\n## the state of a thread: XCR0 {:#x}", xgetbv(0));
    for (n, name) in [(2, "AVX's upper halves"), (5, "opmask"), (6, "ZMM_Hi256"), (7, "Hi16_ZMM")] {
        let leaf = __cpuid_count(0xd, n);
        println!("component {n}, {name}: {} bytes", leaf.eax);
    }
    let used = |what: &str| println!("in use {what}: {:#x}", xgetbv(1));
    let area = page_aligned(16 << 10);
    let clean = || unsafe {
        // SAFETY: puts components 5 to 7 in their initial state from a zeroed header.
        std::ptr::write_bytes(area, 0, 16 << 10);
        asm!("xrstor64 [{}]", in(reg) area, in("eax") 0xe0, in("edx") 0);
    };
    clean();
    used("at first");
    unsafe { asm!("vpternlogd xmm16, xmm16, xmm16, 0xff", out("xmm16") _) };
    used("after xmm16");
    clean();
    unsafe { asm!("vpcmpeqq k1, xmm0, xmm0", out("k1") _) };
    used("after k1");
    clean();
    unsafe { asm!("vpternlogd xmm16, xmm16, xmm16, 0xff", "vpxorq xmm16, xmm16, xmm16", out("xmm16") _) };
    used("after xmm16 was zeroed again");
    let saves = |set: fn()| {
        move || {
            clean();
            set();
            // SAFETY: XSAVEC and XRSTOR of all user state in an area large enough for it.
            unsafe {
                asm!("2:", "mov eax, -1", "mov edx, -1", "xsavec64 [{a}]", "xrstor64 [{a}]", "dec rcx", "jnz 2b", a = in(reg) area,
                     inout("rcx") 10_000u64 => _, out("eax") _, out("edx") _)
            }
        }
    };
    fn nothing() {}
    fn one() {
        unsafe { asm!("vpternlogd xmm16, xmm16, xmm16, 0xff", options(nomem, nostack)) }
    }
    fn mask() {
        unsafe { asm!("vpcmpeqq k1, xmm0, xmm0", options(nomem, nostack)) }
    }
    fn both() {
        one();
        mask();
    }
    compare(
        "xsavec64 and xrstor64 of everything",
        &mut [
            arm("none of 5 to 7 in use", 10_000, saves(nothing)),
            arm("xmm16", 10_000, saves(one)),
            arm("k1", 10_000, saves(mask)),
            arm("both", 10_000, saves(both)),
        ],
    );
    // Two threads of one CPU that hand a byte to and fro.
    let pinned = std::process::Command::new("taskset").args(["-cp", "0", &std::process::id().to_string()]).output();
    println!("on one CPU: {}", pinned.is_ok_and(|o| o.status.success()));
    let turns = |set: fn()| {
        use std::io::{Read, Write};
        let (mut from, mut to) = std::io::pipe().expect("a pipe");
        let (mut back, mut give) = std::io::pipe().expect("a pipe");
        let n = 4000;
        let other = std::thread::spawn(move || {
            let mut b = [0];
            for _ in 0..n {
                from.read_exact(&mut b).expect("a byte");
                set();
                give.write_all(&b).expect("a byte");
            }
        });
        let mut b = [0];
        for _ in 0..n {
            set();
            to.write_all(&b).expect("a byte");
            back.read_exact(&mut b).expect("a byte");
        }
        other.join().expect("the other");
        clean();
    };
    compare(
        "two threads that take turns: a switch",
        &mut [arm("nothing in use", 8000, || turns(nothing)), arm("xmm16", 8000, || turns(one)), arm("xmm16 and k1", 8000, || turns(both))],
    );
    let _ = std::process::Command::new("taskset").args(["-cp", "0-1023", &std::process::id().to_string()]).output();

    // The clock and the first registers after 50 ms of each.
    println!("\n## ns a cycle, and an SSE add, after 50 ms of");
    let spin = |f: fn()| {
        let start = Instant::now();
        while start.elapsed().as_millis() < 50 {
            (0..1000).for_each(|_| f());
        }
        let cycle: Vec<f64> = (0..5).map(|_| rig::cycle()).collect();
        let start = Instant::now();
        unsafe {
            asm!("2:", ".rept 16", "paddd xmm0, xmm1", ".endr", "dec rcx", "jnz 2b", inout("rcx") 20_000u64 => _, out("xmm0") _, out("xmm1") _)
        };
        let add = start.elapsed().as_nanos() as f64 / 320_000.0 / cycle[4];
        println!("  {:.4} {:.4} ns, {:.2} cycles", cycle[0], cycle[4], add);
    };
    fn sse() {
        unsafe { asm!(".rept 64", "paddd xmm2, xmm3", ".endr", out("xmm2") _, out("xmm3") _) }
    }
    fn evex() {
        unsafe { asm!(".rept 64", "vpaddd ymm16, ymm17, ymm18", ".endr", out("xmm16") _, out("xmm17") _, out("xmm18") _) }
    }
    fn vex_dirty() {
        // Leaves the upper half of ymm5 behind.
        unsafe { asm!("vpcmpeqd ymm5, ymm5, ymm5", ".rept 64", "vpaddd ymm5, ymm5, ymm5", ".endr", out("xmm5") _) }
    }
    fn heavy() {
        unsafe { asm!(".rept 64", "vfmadd231pd zmm16, zmm17, zmm18", ".endr", out("xmm16") _, out("xmm17") _, out("xmm18") _) }
    }
    for (name, f) in [("SSE", sse as fn()), ("ymm16 and up", evex), ("SSE again", sse), ("ymm5 without vzeroupper", vex_dirty), ("zmm multiply-add", heavy)] {
        println!("{name}");
        spin(f);
        unsafe { asm!("vzeroupper") };
    }
    clean();

    // Does the host's C library write to them?
    unsafe extern "C" {
        fn memcpy(to: *mut u8, from: *const u8, n: usize) -> *mut u8;
        fn memset(to: *mut u8, v: i32, n: usize) -> *mut u8;
        fn memchr(at: *const u8, v: i32, n: usize) -> *const u8;
        fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32;
        fn strlen(at: *const u8) -> usize;
        fn getppid() -> i32;
    }
    let (mut a, b) = (vec![1u8; 4096], [vec![1u8; 4095], vec![0]].concat());
    macro_rules! kept {
        ($name:literal, $f:expr, $x:expr, $y:expr, $z:expr) => {{
            let mask: u64;
            // SAFETY: a call of a C function with three arguments; all that it may change is named.
            unsafe {
                asm!("vpternlogd zmm16, zmm16, zmm16, 0xff",
                     ".irp n,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31", "vmovdqa64 zmm\\n, zmm16", ".endr",
                     "call {f}",
                     "vpternlogd xmm0, xmm0, xmm0, 0xff",
                     "xor r8d, r8d",
                     ".irp n,31,30,29,28,27,26,25,24,23,22,21,20,19,18,17,16",
                     "vpcmpeqq k1, xmm0, xmm\\n", "kmovw eax, k1", "cmp eax, 3", "setne al", "movzx eax, al", "lea r8, [r8 * 2 + rax]", ".endr",
                     "mov rdx, r8",
                     f = in(reg) $f as usize, inout("rdi") $x => _, inout("rsi") $y => _, inout("rdx") $z => mask, clobber_abi("C"))
            }
            println!("{:<20} changes of xmm16 to 31: {mask:#06x}", $name);
        }};
    }
    println!("\n## the C library");
    for n in [16usize, 100, 4000] {
        println!("{n} bytes");
        kept!("memcpy", memcpy, a.as_mut_ptr(), b.as_ptr(), n);
        kept!("memset", memset, a.as_mut_ptr(), 1usize, n);
        kept!("memchr", memchr, b.as_ptr(), 0usize, n);
        kept!("memcmp", memcmp, a.as_ptr(), b.as_ptr(), n);
    }
    kept!("strlen", strlen, b.as_ptr(), 0usize, 0usize);
    kept!("getppid", getppid, 0usize, 0usize, 0usize);
    black_box(&a);
}

fn main() {
    rig::host();
    let area = Area::new();
    synthetic(&area);
    let mut paths: Vec<String> = std::env::args().skip(1).collect();
    paths.sort();
    for path in &paths {
        let mut w = window(path);
        let kernel = w.misses.iter().filter(|m| m[1] & 1 << 17 != 0).count();
        println!("\n# a window of the boot, up to its miss {}: {} misses, {} by kernel code", w.seen, w.misses.len(), kernel);
        let ways = w.misses.iter().fold([0; 4], |mut n, m| {
            let first = set_of(m[0], w.tables.space) * 4;
            let write = (m[1] >> 16 & 1) as usize;
            let s = &w.tables.slots[first..first + 4];
            let way = s.iter().position(|s| (s[write] ^ (m[0] & !0xfff | w.tables.space)) & s[3] == 0).expect("it was found");
            n[way] += 1;
            n
        });
        println!("by way {ways:?}");
        // What has no tag in the smaller tables, or whose access crosses a page, isn't what this compares.
        let slots = &w.tables.slots;
        let space = w.tables.space;
        w.misses.retain(|m| {
            let first = set_of(m[0], space) * 4;
            let local = slots[first..first + 4].iter().any(|s| s[0] & !0xfff == m[0] & !0xfff && m[0] >> 63 != 0 && s[2] & GLOBAL == 0);
            let other = slots[first..first + 4].iter().any(|s| s[0] & !0xfff == m[0] & !0xfff && m[0] >> 63 == 0 && s[0] & 0xfff != space);
            !local && !other && (m[0] & 0xfff) + (m[1] & 0xffff) <= 0x1000
        });
        println!("{} of them compared", w.misses.len());
        if w.misses.len() > 1000 {
            let stream = std::mem::take(&mut w.misses);
            misses("the boot's misses", &area, &mut w.tables, &stream, ways_drive);
        }
        jumps(&area, &w);
    }
    registers(&area);
    contexts();
    let _ = KERNEL;
}
