//! The check of a memory access in translated code: as `crates/emu-x86gen/src/mem.rs` emits it at e5c61868a, shorter forms of
//! it, one check for several accesses, and several checks at once with SSE4.1, AVX2 and AVX-512VL.
//!
//! Guest and host addresses are the same here, so that `none`, without any check, runs on the same data. Every block is followed by
//! as many bytes as what the generator puts out of line for it; nothing in there runs. `hot` is a loop of 4 blocks, `wide` one of 1,024.
#[path = "rig.rs"]
mod rig;

use std::arch::{asm, global_asm};

/// Where things are from GS on. The table that short displacements reach is at 0.
const TABLE: usize = 0x1_9000;
const STACK: usize = 0x8860;
const LEN: usize = 0x2_0000;

global_asm!(
    r#"
.equ T, 0x19000
.equ SE, 0x8860
.equ SPILL, 0x8810
.equ REQ, 0x8400
.equ SAVE, 0x8900
.equ OUT, 0x8940
.equ CMASK, 0x8980
.equ CLAST, 0x89a0
.equ CPAGE, 0x89c0

.macro ea r, b, o
  .if \o
    lea \r, [\b + \o]
  .else
    mov \r, \b
  .endif
.endm

// ---- one check, for an access of \n bytes at \b + \o. \t: 0 for the read tag, 8 for the write tag.
.macro now_chk b, o, n, t
  ea r10, \b, \o
  mov r11, r10
  shr r11, 7
  and r11d, 0x3fe0
  xor r10, gs:[r11 + T + \t]
  cmp r10, 4096 - \n
  ja checks_slow
  add r10, gs:[r11 + T + 16]
.endm
.macro now_ld d, b, o
  now_chk \b, \o, 8, 0
  mov \d, [r10]
.endm
.macro now_st d, b, o
  now_chk \b, \o, 8, 8
  mov [r10], \d
.endm

// rorx for mov and shr
.macro rorx_chk b, o, n, t
  ea r10, \b, \o
  rorx r11, r10, 7
  and r11d, 0x3fe0
  xor r10, gs:[r11 + T + \t]
  cmp r10, 4096 - \n
  ja checks_slow
  add r10, gs:[r11 + T + 16]
.endm
.macro rorx_ld d, b, o
  rorx_chk \b, \o, 8, 0
  mov \d, [r10]
.endm
.macro rorx_st d, b, o
  rorx_chk \b, \o, 8, 8
  mov [r10], \d
.endm

// The entry has host - guest: the access is at the guest's own operand and r11.
.macro diff_chk b, o, n, t
  ea r10, \b, \o
  mov r11, r10
  shr r11, 7
  and r11d, 0x3fe0
  xor r10, gs:[r11 + T + \t]
  cmp r10, 4096 - \n
  ja checks_slow
  mov r11, gs:[r11 + T + 24]
.endm
.macro diff_ld d, b, o
  diff_chk \b, \o, 8, 0
  mov \d, [r11 + \b + \o]
.endm
.macro diff_st d, b, o
  diff_chk \b, \o, 8, 8
  mov [r11 + \b + \o], \d
.endm

// Both.
.macro both_chk b, o, n, t
  ea r10, \b, \o
  rorx r11, r10, 7
  and r11d, 0x3fe0
  xor r10, gs:[r11 + T + \t]
  cmp r10, 4096 - \n
  ja checks_slow
  mov r11, gs:[r11 + T + 24]
.endm
.macro both_ld d, b, o
  both_chk \b, \o, 8, 0
  mov \d, [r11 + \b + \o]
.endm
.macro both_st d, b, o
  both_chk \b, \o, 8, 8
  mov [r11 + \b + \o], \d
.endm

// Both, with the last load before the compare.
.macro early_chk b, o, n, t
  ea r10, \b, \o
  rorx r11, r10, 7
  and r11d, 0x3fe0
  xor r10, gs:[r11 + T + \t]
  mov r11, gs:[r11 + T + 24]
  cmp r10, 4096 - \n
  ja checks_slow
.endm
.macro early_ld d, b, o
  early_chk \b, \o, 8, 0
  mov \d, [r11 + \b + \o]
.endm
.macro early_st d, b, o
  early_chk \b, \o, 8, 8
  mov [r11 + \b + \o], \d
.endm

// The slot by the first byte, the tag by the last one's page: no xor, and an access over the page's end finds another tag.
.macro last_chk b, o, n, t
  ea r11, \b, \o
  lea r10, [\b + \o + \n - 1]
  shr r11, 7
  and r11d, 0x3fe0
  and r10, -4096
  cmp r10, gs:[r11 + T + \t]
  jne checks_slow
  mov r11, gs:[r11 + T + 24]
.endm
.macro last_ld d, b, o
  last_chk \b, \o, 8, 0
  mov \d, [r11 + \b + \o]
.endm
.macro last_st d, b, o
  last_chk \b, \o, 8, 8
  mov [r11 + \b + \o], \d
.endm

// Both, with the table within 8 bits of GS base: 6 bytes shorter.
.macro short_chk b, o, n, t
  ea r10, \b, \o
  rorx r11, r10, 7
  and r11d, 0x3fe0
  xor r10, gs:[r11 + \t]
  cmp r10, 4096 - \n
  ja checks_slow
  mov r11, gs:[r11 + 24]
.endm
.macro short_ld d, b, o
  short_chk \b, \o, 8, 0
  mov \d, [r11 + \b + \o]
.endm
.macro short_st d, b, o
  short_chk \b, \o, 8, 8
  mov [r11 + \b + \o], \d
.endm

.macro none_ld d, b, o
  mov \d, [\b + \o]
.endm
.macro none_st d, b, o
  mov [\b + \o], \d
.endm

// What follows a block: \n bytes that never run, and the next block at a multiple of 16.
.macro gap n
  jmp 7f
  .skip \n, 0xcc
  .p2align 4, 0xcc
  7:
.endm

// ---- four loads, each at what the one before loaded
.macro chase v
  .rept 4
  \v\()_ld rdi, rdi, 0
  .endr
  add rbx, rdi
  gap 156
.endm

// ---- four loads and a store in one struct, and the next struct
.macro fields v
  \v\()_ld rax, rdi, 8
  add rbx, rax
  \v\()_ld rcx, rdi, 16
  xor rbx, rcx
  \v\()_st rbx, rdi, 32
  \v\()_ld r9, rdi, 24
  add rbx, r9
  \v\()_ld rdi, rdi, 0
  gap 189
.endm
.macro fieldsfar v
  \v\()_ld rax, rdi, 8
  add rbx, rax
  \v\()_ld rcx, rdi, 16
  xor rbx, rcx
  \v\()_st rbx, rdi, 32
  \v\()_ld r9, rdi, 24
  add rbx, r9
  \v\()_ld rdi, rdi, 0
  gap 0
.endm
// One check for them; a copy with a check each is out of line.
.macro fields_r10 v
  \v\()_chk rdi, 0, 40, 8
  mov rax, [r10 + 8]
  add rbx, rax
  mov rcx, [r10 + 16]
  xor rbx, rcx
  mov [r10 + 32], rbx
  mov r9, [r10 + 24]
  add rbx, r9
  mov rdi, [r10]
  gap 455
.endm
.macro fields_diff v
  \v\()_chk rdi, 0, 40, 8
  mov rax, [r11 + rdi + 8]
  add rbx, rax
  mov rcx, [r11 + rdi + 16]
  xor rbx, rcx
  mov [r11 + rdi + 32], rbx
  mov r9, [r11 + rdi + 24]
  add rbx, r9
  mov rdi, [r11 + rdi]
  gap 455
.endm
// As if something between any two of them used r10.
.macro fields_spill v
  \v\()_chk rdi, 0, 40, 8
  mov gs:[SPILL], r10
  mov rax, [r10 + 8]
  add rbx, rax
  mov r10, gs:[SPILL]
  mov rcx, [r10 + 16]
  xor rbx, rcx
  mov r10, gs:[SPILL]
  mov [r10 + 32], rbx
  mov r10, gs:[SPILL]
  mov r9, [r10 + 24]
  add rbx, r9
  mov r10, gs:[SPILL]
  mov rdi, [r10]
  gap 455
.endm
.macro fields_xmm v
  \v\()_chk rdi, 0, 40, 8
  vmovq xmm16, r10
  mov rax, [r10 + 8]
  add rbx, rax
  vmovq r10, xmm16
  mov rcx, [r10 + 16]
  xor rbx, rcx
  vmovq r10, xmm16
  mov [r10 + 32], rbx
  vmovq r10, xmm16
  mov r9, [r10 + 24]
  add rbx, r9
  vmovq r10, xmm16
  mov rdi, [r10]
  gap 455
.endm

// ---- three accesses each in two structs, in turn
.macro two v
  \v\()_ld rax, rdi, 8
  \v\()_ld rcx, rsi, 8
  add rbx, rax
  xor rbx, rcx
  \v\()_ld rax, rdi, 16
  \v\()_st rbx, rsi, 32
  add rbx, rax
  \v\()_ld rsi, rsi, 0
  \v\()_ld rdi, rdi, 0
  gap 222
.endm
.macro two_spill v
  \v\()_chk rdi, 0, 24, 0
  mov gs:[SPILL], r10
  mov rax, [r10 + 8]
  \v\()_chk rsi, 0, 40, 8
  mov gs:[SPILL + 8], r10
  mov rcx, [r10 + 8]
  add rbx, rax
  xor rbx, rcx
  mov r10, gs:[SPILL]
  mov rax, [r10 + 16]
  mov r10, gs:[SPILL + 8]
  mov [r10 + 32], rbx
  add rbx, rax
  mov rsi, [r10]
  mov r10, gs:[SPILL]
  mov rdi, [r10]
  gap 530
.endm
.macro two_xmm v
  \v\()_chk rdi, 0, 24, 0
  vmovq xmm16, r10
  mov rax, [r10 + 8]
  \v\()_chk rsi, 0, 40, 8
  vmovq xmm17, r10
  mov rcx, [r10 + 8]
  add rbx, rax
  xor rbx, rcx
  vmovq r10, xmm16
  mov rax, [r10 + 16]
  vmovq r10, xmm17
  mov [r10 + 32], rbx
  add rbx, rax
  mov rsi, [r10]
  vmovq r10, xmm16
  mov rdi, [r10]
  gap 530
.endm

// ---- three blocks with a branch each that is never taken; the second has two of a struct
.macro branches v
  \v\()_ld rax, rdi, 8
  test rax, rax
  jz checks_slow
  gap 57
  \v\()_ld rcx, rdi, 16
  add rbx, rcx
  \v\()_ld r9, rdi, 24
  add rbx, r9
  cmp rcx, r9
  je checks_slow
  gap 90
  \v\()_ld rdi, rdi, 0
  add rbx, rax
  cmp dword ptr gs:[REQ], 0
  jne checks_slow
  gap 71
.endm
.macro branches_r10 v
  \v\()_ld rax, rdi, 8
  test rax, rax
  jz checks_slow
  gap 57
  \v\()_chk rdi, 16, 16, 0
  mov rcx, [r10]
  add rbx, rcx
  mov r9, [r10 + 8]
  add rbx, r9
  cmp rcx, r9
  je checks_slow
  gap 202
  \v\()_ld rdi, rdi, 0
  add rbx, rax
  cmp dword ptr gs:[REQ], 0
  jne checks_slow
  gap 71
.endm

// ---- a function's prologue in one block and its epilogue in the next
.macro nows_chk o, n
  lea r10, [r13 + \o]
  xor r10, gs:[SE]
  cmp r10, 4096 - \n
  ja checks_slow
  add r10, gs:[SE + 16]
.endm
.macro nows_st d, o
  nows_chk \o, 8
  mov [r10], \d
.endm
.macro nows_ld d, o
  nows_chk \o, 8
  mov \d, [r10]
.endm
.macro diffs_chk o, n
  lea r10, [r13 + \o]
  xor r10, gs:[SE]
  cmp r10, 4096 - \n
  ja checks_slow
  mov r10, gs:[SE + 24]
.endm
.macro diffs_st d, o
  diffs_chk \o, 8
  mov [r10 + r13 + \o], \d
.endm
.macro diffs_ld d, o
  diffs_chk \o, 8
  mov \d, [r10 + r13 + \o]
.endm
.macro nones_st d, o
  mov [r13 + \o], \d
.endm
.macro nones_ld d, o
  mov \d, [r13 + \o]
.endm
.macro frame v
  \v\()s_st rax, -8
  lea r13, [r13 - 8]
  \v\()s_st rbx, -8
  lea r13, [r13 - 8]
  \v\()s_st r12, -8
  lea r13, [r13 - 8]
  \v\()s_st r14, -8
  lea r13, [r13 - 8]
  lea r13, [r13 - 32]
  \v\()s_st rcx, 8
  gap 189
  \v\()s_ld rcx, 8
  add rbx, rcx
  lea r13, [r13 + 32]
  \v\()s_ld r14, 0
  lea r13, [r13 + 8]
  \v\()s_ld r12, 0
  lea r13, [r13 + 8]
  \v\()s_ld r9, 0
  lea r13, [r13 + 8]
  \v\()s_ld rax, 0
  lea r13, [r13 + 8]
  lea rcx, [rcx + r9 + 3]
  gap 189
.endm
.macro frame_group v
  \v\()_chk -64, 64
  mov [r10 + 56], rax
  lea r13, [r13 - 8]
  mov [r10 + 48], rbx
  lea r13, [r13 - 8]
  mov [r10 + 40], r12
  lea r13, [r13 - 8]
  mov [r10 + 32], r14
  lea r13, [r13 - 8]
  lea r13, [r13 - 32]
  mov [r10 + 8], rcx
  gap 380
  \v\()_chk 0, 64
  mov rcx, [r10 + 8]
  add rbx, rcx
  lea r13, [r13 + 32]
  mov r14, [r10 + 32]
  lea r13, [r13 + 8]
  mov r12, [r10 + 40]
  lea r13, [r13 + 8]
  mov r9, [r10 + 48]
  lea r13, [r13 + 8]
  mov rax, [r10 + 56]
  lea r13, [r13 + 8]
  lea rcx, [rcx + r9 + 3]
  gap 380
.endm

// ---- four loads off four registers, all known at the start
.macro mix
  add rbx, rdi
  xor rbx, rsi
  add rbx, rdx
  xor rbx, r8
.endm
.macro four v
  \v\()_ld rdi, rdi, 0
  \v\()_ld rsi, rsi, 0
  \v\()_ld rdx, rdx, 0
  \v\()_ld r8, r8, 0
  mix
  gap 156
.endm
// Two at once with SSE4.1. No XMM register is free: the guest's go to memory and back.
.macro sse_two a, b
  movaps gs:[SAVE], xmm0
  movaps gs:[SAVE + 16], xmm1
  movq xmm0, \a
  pinsrq xmm0, \b, 1
  movdqa xmm1, xmm0
  psrlq xmm1, 7
  pand xmm1, gs:[CMASK]
  movq r10, xmm1
  pextrq r11, xmm1, 1
  paddq xmm0, gs:[CLAST]
  movq xmm1, qword ptr gs:[r10 + T]
  movhps xmm1, gs:[r11 + T]
  pxor xmm0, xmm1
  ptest xmm0, gs:[CPAGE]
  movaps xmm0, gs:[SAVE]
  movaps xmm1, gs:[SAVE + 16]
  jnz checks_slow
  mov r10, gs:[r10 + T + 24]
  mov r11, gs:[r11 + T + 24]
  mov \a, [r10 + \a]
  mov \b, [r11 + \b]
.endm
.macro four_sse v
  sse_two rdi, rsi
  sse_two rdx, r8
  mix
  gap 400
.endm
// The same with registers that no guest has.
.macro evex_two a, b
  vmovq xmm16, \a
  vpinsrq xmm16, xmm16, \b, 1
  vpsrlq xmm17, xmm16, 7
  vpandq xmm17, xmm17, gs:[CMASK]
  vmovq r10, xmm17
  vpextrq r11, xmm17, 1
  vpaddq xmm16, xmm16, gs:[CLAST]
  vmovq xmm18, qword ptr gs:[r10 + T]
  vmovhps xmm18, xmm18, gs:[r11 + T]
  vpxorq xmm16, xmm16, xmm18
  vptestmq k1, xmm16, gs:[CPAGE]
  kortestw k1, k1
  jnz checks_slow
  mov r10, gs:[r10 + T + 24]
  mov r11, gs:[r11 + T + 24]
  mov \a, [r10 + \a]
  mov \b, [r11 + \b]
.endm
.macro four_evex v
  evex_two rdi, rsi
  evex_two rdx, r8
  mix
  gap 400
.endm
.macro from_lanes
  mov r10, gs:[OUT]
  mov rdi, [r10 + rdi]
  mov r10, gs:[OUT + 8]
  mov rsi, [r10 + rsi]
  mov r10, gs:[OUT + 16]
  mov rdx, [r10 + rdx]
  mov r10, gs:[OUT + 24]
  mov r8, [r10 + r8]
.endm
.macro four_avx2 v
  movaps gs:[SAVE], xmm0
  movaps gs:[SAVE + 16], xmm1
  movaps gs:[SAVE + 32], xmm2
  movaps gs:[SAVE + 48], xmm3
  vmovq xmm0, rdi
  vpinsrq xmm0, xmm0, rsi, 1
  vmovq xmm1, rdx
  vpinsrq xmm1, xmm1, r8, 1
  vinserti128 ymm0, ymm0, xmm1, 1
  vpsrlq ymm1, ymm0, 7
  vpand ymm1, ymm1, gs:[CMASK]
  vpcmpeqd ymm3, ymm3, ymm3
  vpxor xmm2, xmm2, xmm2
  vpgatherqq ymm2, gs:[ymm1 + T], ymm3
  vpaddq ymm0, ymm0, gs:[CLAST]
  vpxor ymm0, ymm0, ymm2
  vptest ymm0, gs:[CPAGE]
  jnz checks_slow
  vpcmpeqd ymm3, ymm3, ymm3
  vpxor xmm2, xmm2, xmm2
  vpgatherqq ymm2, gs:[ymm1 + T + 24], ymm3
  vmovdqu gs:[OUT], ymm2
  vzeroupper
  movaps xmm0, gs:[SAVE]
  movaps xmm1, gs:[SAVE + 16]
  movaps xmm2, gs:[SAVE + 32]
  movaps xmm3, gs:[SAVE + 48]
  from_lanes
  mix
  gap 400
.endm
.macro four_gather v
  vmovq xmm16, rdi
  vpinsrq xmm16, xmm16, rsi, 1
  vmovq xmm17, rdx
  vpinsrq xmm17, xmm17, r8, 1
  vinserti32x4 ymm16, ymm16, xmm17, 1
  vpsrlq ymm17, ymm16, 7
  vpandq ymm17, ymm17, gs:[CMASK]
  kxnorw k1, k1, k1
  vpxord xmm18, xmm18, xmm18
  vpgatherqq ymm18 {k1}, gs:[ymm17 + T]
  vpaddq ymm16, ymm16, gs:[CLAST]
  vpxorq ymm16, ymm16, ymm18
  vptestmq k1, ymm16, gs:[CPAGE]
  kortestw k1, k1
  jnz checks_slow
  kxnorw k1, k1, k1
  vpxord xmm18, xmm18, xmm18
  vpgatherqq ymm18 {k1}, gs:[ymm17 + T + 24]
  vmovdqu64 gs:[OUT], ymm18
  from_lanes
  mix
  gap 400
.endm

// extern "C" fn(&[u64; 5], rounds) -> u64: rdi, rsi, rdx, r8 and the guest's stack from the first, rbx at the end.
.macro checks_fn name, shape, v, blocks
  .p2align 6
  .globl checks_\name
  checks_\name:
  push rbx
  push rbp
  push r12
  push r13
  push r14
  push r15
  mov r15, rsi
  mov rsi, [rdi + 8]
  mov rdx, [rdi + 16]
  mov r8, [rdi + 24]
  mov r13, [rdi + 32]
  mov rdi, [rdi]
  xor eax, eax
  xor ebx, ebx
  xor ecx, ecx
  mov r12d, 12
  mov r14d, 14
  .p2align 6
  5:
  .rept \blocks
    \shape \v
  .endr
  dec r15
  jnz 5b
  mov rax, rbx
  pop r15
  pop r14
  pop r13
  pop r12
  pop rbp
  pop rbx
  ret
  .globl checks_\name\()_end
  checks_\name\()_end:
.endm

.text
.p2align 4
checks_slow:
  ud2
"#,
    options(raw)
);

type Run = unsafe extern "C" fn(*const [u64; 5], u64) -> u64;

macro_rules! benches {
    ($($name:ident $end:ident $text:literal: $shape:literal, $v:literal, $needs:expr;)*) => {
        $(global_asm!(concat!("checks_fn hot_", stringify!($name), ", ", $shape, ", ", $v, ", 4"));
        global_asm!(concat!("checks_fn wide_", stringify!($name), ", ", $shape, ", ", $v, ", 1024"));)*
        mod hot { unsafe extern "C" { $(#[link_name = concat!("checks_hot_", stringify!($name))] pub fn $name(from: *const [u64; 5], rounds: u64) -> u64;)* } }
        mod wide { unsafe extern "C" { $(#[link_name = concat!("checks_wide_", stringify!($name))] pub fn $name(from: *const [u64; 5], rounds: u64) -> u64;
            #[link_name = concat!("checks_wide_", stringify!($name), "_end")] pub fn $end();)* } }
        /// Shape, name, the loop of 4 blocks and of 1,024, a block's bytes, and what the host needs for it.
        fn all() -> Vec<(&'static str, &'static str, Run, Run, usize, bool)> {
            vec![$((stringify!($name).split('_').next().unwrap(), $text, hot::$name as Run, wide::$name as Run,
                (wide::$end as *const () as usize - wide::$name as *const () as usize) / 1024, $needs),)*]
        }
    };
}

fn bmi2() -> bool {
    is_x86_feature_detected!("bmi2")
}
fn vl() -> bool {
    is_x86_feature_detected!("avx512f") && is_x86_feature_detected!("avx512vl") && bmi2()
}

benches! {
    chase_none e0 "no check": "chase", "none", true;
    chase_now e1 "as it is": "chase", "now", true;
    chase_rorx e2 "rorx": "chase", "rorx", bmi2();
    chase_diff e3 "host - guest in the entry": "chase", "diff", true;
    chase_both e4 "rorx, host - guest": "chase", "both", bmi2();
    chase_early e5 "rorx, host - guest, loaded before the compare": "chase", "early", bmi2();
    chase_last e6 "the last byte's page compared, host - guest": "chase", "last", true;
    chase_short e7 "rorx, host - guest, 8-bit displacements": "chase", "short", bmi2();
    fields_none f0 "no check": "fields", "none", true;
    fields_now f1 "as it is": "fields", "now", true;
    fields_far f2 "as it is, the way out of line far away": "fieldsfar", "now", true;
    fields_rorx f3 "rorx": "fields", "rorx", bmi2();
    fields_diff f4 "host - guest in the entry": "fields", "diff", true;
    fields_both f5 "rorx, host - guest": "fields", "both", bmi2();
    fields_early f6 "rorx, host - guest, loaded before the compare": "fields", "early", bmi2();
    fields_last f7 "the last byte's page compared, host - guest": "fields", "last", true;
    fields_short f8 "rorx, host - guest, 8-bit displacements": "fields", "short", bmi2();
    fields_group f9 "one check, r10 kept": "fields_r10", "now", true;
    fields_groupdiff f10 "one check, rorx, host - guest in r11": "fields_diff", "both", bmi2();
    fields_groupspill f11 "one check, r10 from the area each time": "fields_spill", "now", true;
    fields_groupxmm f12 "one check, r10 from xmm16 each time": "fields_xmm", "now", vl();
    two_none g0 "no check": "two", "none", true;
    two_now g1 "as it is": "two", "now", true;
    two_both g2 "rorx, host - guest": "two", "both", bmi2();
    two_spill g3 "two checks, r10 from the area": "two_spill", "now", true;
    two_xmm g4 "two checks, r10 from xmm16 and 17": "two_xmm", "now", vl();
    branches_none h0 "no check": "branches", "none", true;
    branches_now h1 "as it is": "branches", "now", true;
    branches_both h2 "rorx, host - guest": "branches", "both", bmi2();
    branches_group h3 "one check for the pair": "branches_r10", "now", true;
    frame_none i0 "no check": "frame", "none", true;
    frame_now i1 "as it is": "frame", "now", true;
    frame_diff i2 "host - guest in the entry": "frame", "diff", true;
    frame_group i3 "one check a block": "frame_group", "nows", true;
    four_none j0 "no check": "four", "none", true;
    four_now j1 "as it is": "four", "now", true;
    four_both j2 "rorx, host - guest": "four", "both", bmi2();
    four_sse j3 "two at once, SSE4.1": "four_sse", "now", is_x86_feature_detected!("sse4.1");
    four_evex j4 "two at once, AVX-512VL": "four_evex", "now", vl();
    four_avx2 j5 "four at once, AVX2 gathers": "four_avx2", "now", is_x86_feature_detected!("avx2");
    four_gather j6 "four at once, AVX-512VL gathers": "four_gather", "now", vl();
}

#[repr(C, align(4096))]
struct Area([u8; LEN]);
const PAGES: usize = 48;
/// In 64 bytes: the next one's address, three numbers, and a place to write to.
type Node = [u64; 8];
#[repr(C, align(4096))]
struct Nodes([Node; PAGES * 64]);

/// Nodes a list. Four of them, and all their data, fit the first cache.
const LIST: usize = 96;

fn main() {
    rig::host();
    let area = Box::leak(unsafe { Box::<Area>::new_zeroed().assume_init() });
    let nodes = Box::leak(unsafe { Box::<Nodes>::new_zeroed().assume_init() });
    let stack = Box::leak(Box::new(Area([0; LEN])));
    let put = |area: &mut Area, at: usize, v: u64| area.0[at..at + 8].copy_from_slice(&v.to_le_bytes());

    // The lists' nodes are all over the pages.
    let mut order: Vec<usize> = (0..PAGES * 64).collect();
    let mut seed = 1u64;
    for i in (1..order.len()).rev() {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        order.swap(i, (seed >> 33) as usize % (i + 1));
    }
    let at = |n: &Nodes, i: usize| &raw const n.0[i] as u64;
    let mut from = [0; 5];
    for list in 0..4 {
        let own = &order[list * LIST..][..LIST];
        for (k, &i) in own.iter().enumerate() {
            let next = at(nodes, own[(k + 1) % LIST]);
            nodes.0[i] = [next, i as u64 + 1, 3 * i as u64, 5 * i as u64 + 7, 0, 0, 0, 0];
        }
        from[list] = at(nodes, own[0]);
    }
    from[4] = &raw const stack.0 as u64 + 4096 + 2048;

    for table in [0, TABLE] {
        put(area, table, u64::MAX);
        put(area, table + 8, u64::MAX);
        for page in 0..PAGES {
            let va = at(nodes, page * 64);
            let slot = table + ((va >> 7) & 0x3fe0) as usize;
            for (field, v) in [(0, va), (8, va), (16, va), (24, 0)] {
                put(area, slot + field, v);
            }
        }
    }
    for (field, v) in [(0, from[4] & !4095), (8, from[4] & !4095), (16, from[4] & !4095), (24, 0)] {
        put(area, STACK + field, v);
    }
    for lane in 0..4 {
        put(area, 0x8980 + 8 * lane, 0x3fe0);
        put(area, 0x89a0 + 8 * lane, 7);
        put(area, 0x89c0 + 8 * lane, !4095);
    }
    // SAFETY: arch_prctl(ARCH_SET_GS): nothing else in this program uses GS.
    let failed: i64;
    unsafe {
        asm!("syscall", inlateout("rax") 158i64 => failed, in("rdi") 0x1001u64, in("rsi") area.0.as_ptr(), out("rcx") _, out("r11") _);
    }
    assert_eq!(failed, 0);

    let all = all();
    let mut shapes: Vec<&str> = Vec::new();
    for a in &all {
        if !shapes.contains(&a.0) {
            shapes.push(a.0);
        }
    }
    for shape in shapes {
        for (which, blocks, rounds) in [("hot, 4 blocks", 4u64, 12_000u64), ("wide, 1,024 blocks", 1024, 48)] {
            let from = &from;
            let arms: Vec<_> = all.iter().filter(|a| a.0 == shape).collect();
            // SAFETY: the lists and the stack are as the code expects them.
            let run = |a: &(_, _, Run, Run, _, _), n| unsafe { if blocks == 4 { a.2(from, n) } else { a.3(from, n) } };
            let right = run(arms[0], rounds);
            let mut timed: Vec<rig::Arm> = Vec::new();
            for a in arms {
                if a.5 {
                    let check = move || assert_eq!(run(a, rounds), right, "{} {}", a.0, a.1);
                    timed.push(rig::arm(format!("{} ({} bytes)", a.1, a.4), blocks * rounds, check));
                } else {
                    println!("skipped, the host can't: {shape} {}", a.1);
                }
            }
            rig::compare(&format!("{shape}, {which}: cycles a block"), &mut timed);
        }
    }
}
