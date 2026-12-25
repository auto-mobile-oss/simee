//! Question 1 of the stubs lab: what the vector state costs at the entry to translated code and at the way out of it.
//!
//! The entry and the way out are copied from `crates/emu-x86run/src/enter.rs` at e5c61868a, with a switch for each piece (`LAB`), and
//! so is the miss stub (`MISS_STUB`). The area has the crate's offsets. `rustc -O --edition 2024 vector.rs`, x86-64 Linux only.
#[path = "rig.rs"]
mod rig;

use std::arch::{asm, global_asm};
use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};

use rig::{Arm, arm, compare};

// ---- the area

const GPR: usize = 0;
const FPU: usize = 144;
/// Where the crate has the XMM registers: 16 bytes past a 32-byte line.
const XMM: usize = FPU + 160;
/// The same registers at a 64-byte line.
const LINE: usize = 0x700;
const REQUEST: usize = 0x400;
const STUB: usize = 0x890;
const OWN: usize = 0x8f0;
const HOST_RSP: usize = OWN;
const RETURN_SP: usize = OWN + 8;
const HOST_MXCSR: usize = OWN + 0x10;
const REASON: usize = OWN + 0x14;
const R10: usize = OWN + 0x18;
const R11: usize = OWN + 0x20;
const FLAGS: usize = OWN + 0x28;
const SITE: usize = OWN + 0x30;
const SECOND: usize = OWN + 0x38;
const SPACE: usize = OWN + 0x40;
const SAVE: usize = OWN + 0x48;
const ENTER_AT: usize = OWN + 0x68;
const MISSES: usize = OWN + 0x70;
const TURN: usize = OWN + 0x80;
const X87: usize = OWN + 0x88;
/// The lab's own.
const DIRTY: usize = 0xf00;
const COMPUTED: usize = 0xf01;
const HERE: usize = 0xf08;
const FILL: usize = 0xf10;
const TABLE: usize = 0x1000;
const XSAVE: usize = 0x5000;
const JUMPS: usize = 0x9000;
const LEN: usize = 0x2_0000;

const VA: u64 = 0x7f00_0000_0123;

macro_rules! lab {
    ($($name:ident: $load:ident $save:ident $mxcsr:ident $gpr:literal $flags:literal $x87:literal $out:ident $vector:literal;)*) => {
        global_asm!(
            r#"
.macro LAB_LOAD how
.ifc \how,movaps
  .irp i,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15
  movaps xmm\i, gs:[{XMM} + 16 * \i]
  .endr
.endif
.ifc \how,vzeroupper
  vzeroupper
  .irp i,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15
  movaps xmm\i, gs:[{XMM} + 16 * \i]
  .endr
.endif
.ifc \how,line
  .irp i,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15
  movaps xmm\i, gs:[{LINE} + 16 * \i]
  .endr
.endif
.ifc \how,low
  .irp i,0,1,2,3,4,5,6,7
  movaps xmm\i, gs:[{XMM} + 16 * \i]
  .endr
.endif
.ifc \how,split
  vmovaps ymm0, gs:[{LINE}]
  vmovaps ymm2, gs:[{LINE} + 32]
  vmovaps ymm4, gs:[{LINE} + 64]
  vmovaps ymm6, gs:[{LINE} + 96]
  vmovaps ymm8, gs:[{LINE} + 128]
  vmovaps ymm10, gs:[{LINE} + 160]
  vmovaps ymm12, gs:[{LINE} + 192]
  vmovaps ymm14, gs:[{LINE} + 224]
  vextractf128 xmm1, ymm0, 1
  vextractf128 xmm3, ymm2, 1
  vextractf128 xmm5, ymm4, 1
  vextractf128 xmm7, ymm6, 1
  vextractf128 xmm9, ymm8, 1
  vextractf128 xmm11, ymm10, 1
  vextractf128 xmm13, ymm12, 1
  vextractf128 xmm15, ymm14, 1
  vzeroupper
.endif
.ifc \how,high
  LAB_HIGH xmm0,xmm16,xmm1,xmm17,xmm2,xmm18,xmm3,xmm19,xmm4,xmm20,xmm5,xmm21,xmm6,xmm22,xmm7,xmm23
  LAB_HIGH xmm8,xmm24,xmm9,xmm25,xmm10,xmm26,xmm11,xmm27,xmm12,xmm28,xmm13,xmm29,xmm14,xmm30,xmm15,xmm31
.endif
.ifc \how,xrstor
  mov eax, 2
  xor edx, edx
  xrstor64 gs:[{XSAVE}]
.endif
.ifc \how,fxrstor
  fxrstor64 gs:[{XSAVE}]
.endif
.ifc \how,dirty
  mov byte ptr gs:[{DIRTY}], 0
  .irp i,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15
  movaps xmm\i, gs:[{XMM} + 16 * \i]
  .endr
.endif
.ifc \how,lazy
  mov byte ptr gs:[{DIRTY}], 0
.endif
.ifc \how,xmark
  mov byte ptr gs:[{DIRTY}], 0
  .irp i,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15
  movaps xmm\i, gs:[{XMM} + 16 * \i]
  .endr
.endif
.endm

.macro LAB_HIGH a0,b0,a1,b1,a2,b2,a3,b3,a4,b4,a5,b5,a6,b6,a7,b7
  vmovaps \a0, \b0
  vmovaps \a1, \b1
  vmovaps \a2, \b2
  vmovaps \a3, \b3
  vmovaps \a4, \b4
  vmovaps \a5, \b5
  vmovaps \a6, \b6
  vmovaps \a7, \b7
.endm

.macro LAB_MOVAPS_OUT
  .irp i,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15
  movaps gs:[{XMM} + 16 * \i], xmm\i
  .endr
.endm

// Two registers in one store: `at` is where the first goes.
.macro LAB_PAIR a, xb, at
  vinsertf128 \a, \a, \xb, 1
  vmovups gs:[\at], \a
.endm

.macro LAB_SAVE how
.ifc \how,movaps
  LAB_MOVAPS_OUT
.endif
.ifc \how,line
  .irp i,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15
  movaps gs:[{LINE} + 16 * \i], xmm\i
  .endr
.endif
.ifc \how,low
  .irp i,0,1,2,3,4,5,6,7
  movaps gs:[{XMM} + 16 * \i], xmm\i
  .endr
.endif
.ifc \how,pair
  LAB_PAIR ymm0, xmm1, {XMM}
  LAB_PAIR ymm2, xmm3, {XMM}+32
  LAB_PAIR ymm4, xmm5, {XMM}+64
  LAB_PAIR ymm6, xmm7, {XMM}+96
  LAB_PAIR ymm8, xmm9, {XMM}+128
  LAB_PAIR ymm10, xmm11, {XMM}+160
  LAB_PAIR ymm12, xmm13, {XMM}+192
  LAB_PAIR ymm14, xmm15, {XMM}+224
  vzeroupper
.endif
.ifc \how,pairline
  LAB_PAIR ymm0, xmm1, {LINE}
  LAB_PAIR ymm2, xmm3, {LINE}+32
  LAB_PAIR ymm4, xmm5, {LINE}+64
  LAB_PAIR ymm6, xmm7, {LINE}+96
  LAB_PAIR ymm8, xmm9, {LINE}+128
  LAB_PAIR ymm10, xmm11, {LINE}+160
  LAB_PAIR ymm12, xmm13, {LINE}+192
  LAB_PAIR ymm14, xmm15, {LINE}+224
  vzeroupper
.endif
.ifc \how,quadline
  vinsertf128 ymm0, ymm0, xmm1, 1
  vinsertf128 ymm2, ymm2, xmm3, 1
  vinsertf128 ymm4, ymm4, xmm5, 1
  vinsertf128 ymm6, ymm6, xmm7, 1
  vinsertf128 ymm8, ymm8, xmm9, 1
  vinsertf128 ymm10, ymm10, xmm11, 1
  vinsertf128 ymm12, ymm12, xmm13, 1
  vinsertf128 ymm14, ymm14, xmm15, 1
  vinsertf64x4 zmm0, zmm0, ymm2, 1
  vinsertf64x4 zmm4, zmm4, ymm6, 1
  vinsertf64x4 zmm8, zmm8, ymm10, 1
  vinsertf64x4 zmm12, zmm12, ymm14, 1
  vmovaps gs:[{LINE}], zmm0
  vmovaps gs:[{LINE} + 64], zmm4
  vmovaps gs:[{LINE} + 128], zmm8
  vmovaps gs:[{LINE} + 192], zmm12
  vzeroupper
.endif
.ifc \how,high
  LAB_HIGH xmm16,xmm0,xmm17,xmm1,xmm18,xmm2,xmm19,xmm3,xmm20,xmm4,xmm21,xmm5,xmm22,xmm6,xmm23,xmm7
  LAB_HIGH xmm24,xmm8,xmm25,xmm9,xmm26,xmm10,xmm27,xmm11,xmm28,xmm12,xmm29,xmm13,xmm30,xmm14,xmm31,xmm15
.endif
.ifc \how,xsave
  mov eax, 2
  xor edx, edx
  xsave64 gs:[{XSAVE}]
.endif
.ifc \how,xsaveopt
  mov eax, 2
  xor edx, edx
  xsaveopt64 gs:[{XSAVE}]
.endif
.ifc \how,xsavec
  mov eax, 2
  xor edx, edx
  xsavec64 gs:[{XSAVE}]
.endif
.ifc \how,fxsave
  fxsave64 gs:[{XSAVE}]
.endif
.ifc \how,xmark
  cmp byte ptr gs:[{DIRTY}], 0
  je 76f
  LAB_MOVAPS_OUT
  76:
.endif
.ifc \how,dirty
  cmp byte ptr gs:[{DIRTY}], 0
  je 77f
  LAB_MOVAPS_OUT
  stmxcsr gs:[{FPU} + 24]
  mov eax, gs:[{FPU} + 24]
  xor eax, gs:[{HOST_MXCSR}]
  test eax, 0xffc0
  jz 77f
  ldmxcsr gs:[{HOST_MXCSR}]
  77:
.endif
.endm

// MXCSR is stored only when a block that calculates ran; the host's control bits come back whoever changed them.
.macro LAB_MARKED
  cmp byte ptr gs:[{COMPUTED}], 0
  je 78f
  stmxcsr gs:[{FPU} + 24]
  78:
  mov eax, gs:[{FPU} + 24]
  xor eax, gs:[{HOST_MXCSR}]
  test eax, 0xffc0
  jz 79f
  ldmxcsr gs:[{HOST_MXCSR}]
  79:
.endm

// A guest block's one SSE instruction, and what a design has the block do before it.
.macro LAB_VECTOR name, save, mxcsr, vector
.ifc \mxcsr,marked
  mov byte ptr gs:[{COMPUTED}], 1
.endif
.if \vector
  .ifc \save,xmark
  mov byte ptr gs:[{DIRTY}], 1
  .endif
  .ifc \save,dirty
  mov byte ptr gs:[{DIRTY}], 1
  .endif
  paddq xmm3, xmm4
.endif
.endm

.macro LAB name, load, save, mxcsr, gpr, flags, x87, out, vector
.p2align 6
lab_\name:
  push rbp
  push rbx
  push r12
  push r13
  push r14
  push r15
.ifc \mxcsr,full
  stmxcsr gs:[{HOST_MXCSR}]
.endif
.ifc \mxcsr,dirty
  stmxcsr gs:[{HOST_MXCSR}]
.endif
  mov gs:[{HOST_RSP}], rsp
.if \x87
  cmp dword ptr gs:[{X87}], 0
  je 15f
  ud2
  15:
.endif
.ifc \mxcsr,full
  mov eax, gs:[{HOST_MXCSR}]
  cmp eax, gs:[{FPU} + 24]
  je 13f
  ldmxcsr gs:[{FPU} + 24]
  13:
.endif
.ifc \mxcsr,dirty
  mov eax, gs:[{HOST_MXCSR}]
  cmp eax, gs:[{FPU} + 24]
  je 13f
  ldmxcsr gs:[{FPU} + 24]
  13:
.endif
.ifc \mxcsr,always
  ldmxcsr gs:[{FPU} + 24]
.endif
.ifc \mxcsr,unmarked
  ldmxcsr gs:[{FPU} + 24]
  mov byte ptr gs:[{COMPUTED}], 0
.endif
.ifc \mxcsr,marked
  ldmxcsr gs:[{FPU} + 24]
  mov byte ptr gs:[{COMPUTED}], 0
.endif
  LAB_LOAD \load
  mov rsp, gs:[{RETURN_SP}]
.if \gpr
  mov rcx, gs:[{GPR} + 8 * 1]
  mov rdx, gs:[{GPR} + 8 * 2]
  mov rbx, gs:[{GPR} + 8 * 3]
  mov r13, gs:[{GPR} + 8 * 4]
  mov rbp, gs:[{GPR} + 8 * 5]
  mov rsi, gs:[{GPR} + 8 * 6]
  mov rdi, gs:[{GPR} + 8 * 7]
  mov r8, gs:[{GPR} + 8 * 8]
  mov r9, gs:[{GPR} + 8 * 9]
  mov r12, gs:[{GPR} + 8 * 12]
  mov r14, gs:[{GPR} + 8 * 14]
  mov r15, gs:[{GPR} + 8 * 15]
.endif
  mov r10, gs:[{R10}]
  mov r11, gs:[{R11}]
.if \flags
  movzx eax, word ptr gs:[{FLAGS}]
  add al, 0x7f
  sahf
.endif
  mov rax, gs:[{GPR}]
  jmp qword ptr gs:[{ENTER_AT}]

.p2align 6
lab_block_\name:
.rept 16
  .p2align 5
  add rbx, 1
  LAB_VECTOR \name, \save, \mxcsr, \vector
.ifc \out,call
  call qword ptr gs:[{STUB}]
.else
  mov r11d, 0x1000
  mov r10d, 0x1f
  jmp qword ptr gs:[{STUB}]
.endif
.endr

.p2align 4
lab_out_\name:
.ifc \out,call
  mov dword ptr gs:[{REASON}], 3
  mov gs:[{R10}], r10
  mov r10, [rsp]
  mov gs:[{SITE}], r10
  lea r10, [rip + lab_landing_\name]
  mov [rsp], r10
  mov r10, gs:[{R10}]
  ret
.endif
.ifc \out,leave
  mov dword ptr gs:[{REASON}], 9
.endif
.ifc \out,indirect
  mov gs:[{GPR}], rax
  lahf
  seto al
  mov gs:[{FLAGS}], ax
  cmp dword ptr gs:[{REQUEST}], 0
  jne 71f
  mov gs:[{SAVE} + 8], rcx
  mov rax, r11
  shr rax, 12
  xor eax, r11d
  and eax, 0xfff0
  mov ecx, r10d
  and ecx, 12
  cmp ecx, 12
  jne 72f
  add eax, 0
  72:
  mov rcx, gs:[rax + {JUMPS} + 8]
  cmp gs:[rax + {JUMPS}], r11
  jne 70f
  71:
  ud2
  70:
  mov rcx, gs:[{SAVE} + 8]
  mov dword ptr gs:[{REASON}], 5
  jmp lab_95_\name
.endif
lab_landing_\name:
  mov gs:[{GPR}], rax
.if \flags
  lahf
  seto al
  mov gs:[{FLAGS}], ax
.endif
lab_95_\name:
  mov gs:[{R10}], r10
  mov gs:[{R11}], r11
.if \gpr
  mov gs:[{GPR} + 8 * 1], rcx
  mov gs:[{GPR} + 8 * 2], rdx
  mov gs:[{GPR} + 8 * 3], rbx
  mov gs:[{GPR} + 8 * 4], r13
  mov gs:[{GPR} + 8 * 5], rbp
  mov gs:[{GPR} + 8 * 6], rsi
  mov gs:[{GPR} + 8 * 7], rdi
  mov gs:[{GPR} + 8 * 8], r8
  mov gs:[{GPR} + 8 * 9], r9
  mov gs:[{GPR} + 8 * 12], r12
  mov gs:[{GPR} + 8 * 14], r14
  mov gs:[{GPR} + 8 * 15], r15
.endif
  LAB_SAVE \save
.ifc \mxcsr,full
  stmxcsr gs:[{FPU} + 24]
  mov eax, gs:[{FPU} + 24]
  xor eax, gs:[{HOST_MXCSR}]
  test eax, 0xffc0
  jz 96f
  ldmxcsr gs:[{HOST_MXCSR}]
  96:
.endif
.ifc \mxcsr,out
  stmxcsr gs:[{FPU} + 24]
  mov eax, gs:[{FPU} + 24]
  and eax, 0xffc0
  cmp eax, 0x1f80
  jne 98f
.endif
.ifc \mxcsr,unmarked
  LAB_MARKED
.endif
.ifc \mxcsr,marked
  LAB_MARKED
.endif
.ifc \mxcsr,always
  stmxcsr gs:[{FPU} + 24]
  mov eax, gs:[{FPU} + 24]
  and eax, 0xffc0
  cmp eax, 0x1f80
  jne 98f
.endif
.if \x87
  cmp dword ptr gs:[{X87}], 0
  je 22f
  98:
  ud2
  22:
.endif
  mov gs:[{RETURN_SP}], rsp
  mov rsp, gs:[{HOST_RSP}]
  pop r15
  pop r14
  pop r13
  pop r12
  pop rbx
  pop rbp
  ret
.if \x87 == 0
  98:
  ud2
.endif
.pushsection .data.rel.ro.lab,"aw",@progbits
.quad lab_\name, lab_block_\name, lab_out_\name, lab_95_\name
.popsection
.endm

// The way back in for a miss, and the stub. `how`: `out` leaves by `base`'s way out and is entered by its entry; `nested` calls
// Rust from the stub, with the guest's registers that a function keeps where they are.
.macro MISS_STUB name, base, how, load, save, mxcsr
.p2align 6
lab_reenter_\name:
  call 14f
  ud2
  14:
  lea rsp, [rsp + 8]
  jmp lab_\base
.p2align 6
lab_miss_\name:
  mov gs:[{SAVE}], rax
  lahf
  seto al
  mov gs:[{FLAGS}], ax
  mov gs:[{SAVE} + 8], rcx
  mov gs:[{SAVE} + 16], rdx
  inc qword ptr gs:[{MISSES}]
  mov eax, r10d
  and eax, 0xfff
  movzx ecx, r11w
  add eax, ecx
  cmp eax, 0x1000
  ja 80f
  mov rax, r10
  and rax, -0x1000
  or rax, gs:[{SPACE}]
  mov ecx, r10d
  shr ecx, 5
  and ecx, 0x1ff80
  test r10, r10
  js 21f
  xor rcx, gs:[{TURN}]
  21:
  add rcx, gs:[{SECOND}]
  test r11d, 0x10000
  jnz 80f
  mov rdx, [rcx]
  xor rdx, rax
  test rdx, [rcx + 24]
  jz 30f
  mov rdx, [rcx + 32]
  xor rdx, rax
  test rdx, [rcx + 32 + 24]
  jz 80f
  mov rdx, [rcx + 64]
  xor rdx, rax
  test rdx, [rcx + 64 + 24]
  jz 80f
  mov rdx, [rcx + 96]
  xor rdx, rax
  test rdx, [rcx + 96 + 24]
  jz 80f
  jmp 81f
  80:
  ud2
  30:
  mov rdx, [rcx + 16]
  mov eax, r11d
  shr eax, 16
  and eax, edx
  test al, 6
  jz 80b
  mov gs:[{SAVE} + 24], rsi
  mov rsi, r10
  and rsi, -0x1000
  mov eax, r10d
  shr eax, 7
  and eax, 0x3fe0
  cmp eax, 1
  sbb rcx, rcx
  test dl, 1
  cmovnz rcx, rsi
  test r11d, 0x40000
  jz 40f
  40:
  mov gs:[rax + {TABLE}], rsi
  mov gs:[rax + {TABLE} + 8], rcx
  mov rcx, rdx
  and rcx, -0x1000
  mov gs:[rax + {TABLE} + 16], rcx
  test r11d, 0x80000
  jnz 80b
  mov r11, rcx
  and r10d, 0xfff
  mov rsi, gs:[{SAVE} + 24]
  mov rdx, gs:[{SAVE} + 16]
  mov rcx, gs:[{SAVE} + 8]
  mov rax, gs:[{SAVE}]
  ret
  81:
.ifc \how,out
  mov dword ptr gs:[{REASON}], 1
  mov rdx, gs:[{SAVE} + 16]
  mov rcx, gs:[{SAVE} + 8]
  mov rax, gs:[{SAVE}]
  mov gs:[{GPR}], rax
  mov gs:[{R10}], r10
  mov r10, [rsp]
  mov gs:[{SITE}], r10
  lea r10, [rip + 83f]
  mov [rsp], r10
  mov r10, gs:[{R10}]
  ret
  83:
  jmp lab_95_\base
.else
  mov dword ptr gs:[{REASON}], 1
  mov gs:[{R10}], r10
  mov gs:[{R11}], r11
  mov r10, [rsp]
  mov gs:[{SITE}], r10
  mov gs:[{GPR} + 8 * 6], rsi
  mov gs:[{GPR} + 8 * 7], rdi
  mov gs:[{GPR} + 8 * 8], r8
  mov gs:[{GPR} + 8 * 9], r9
  LAB_SAVE \save
.ifc \mxcsr,full
  stmxcsr gs:[{FPU} + 24]
  mov eax, gs:[{FPU} + 24]
  xor eax, gs:[{HOST_MXCSR}]
  test eax, 0xffc0
  jnz 80b
.endif
.ifc \mxcsr,marked
  LAB_MARKED
.endif
  mov gs:[{RETURN_SP}], rsp
  mov rsp, gs:[{HOST_RSP}]
  sub rsp, 8
  call qword ptr gs:[{FILL}]
  mov rsp, gs:[{RETURN_SP}]
  test al, al
  jz 80b
.ifc \mxcsr,full
  stmxcsr gs:[{HOST_MXCSR}]
  mov eax, gs:[{HOST_MXCSR}]
  cmp eax, gs:[{FPU} + 24]
  jne 80b
.endif
.ifc \mxcsr,marked
  ldmxcsr gs:[{FPU} + 24]
.endif
  LAB_LOAD \load
  mov r9, gs:[{GPR} + 8 * 9]
  mov r8, gs:[{GPR} + 8 * 8]
  mov rdi, gs:[{GPR} + 8 * 7]
  mov rsi, gs:[{GPR} + 8 * 6]
  mov rdx, gs:[{SAVE} + 16]
  mov rcx, gs:[{SAVE} + 8]
  mov rax, gs:[{SAVE}]
  mov r10, gs:[{R10}]
  mov r11, gs:[{R11}]
  ret
.endif
// Misses `rcx` times, and leaves. The page is taken out of both tables again each time.
.p2align 6
lab_misses_\name:
  2:
  mov r10, r12
  mov r11d, 0x20008
  call qword ptr gs:[{STUB}]
  mov r11, [r10 + r11]
  add rbx, r11
  mov rdx, gs:[{SECOND}]
  mov qword ptr [rdx], 0
  .if \how\()_way
  paddq xmm3, xmm4
  .endif
  dec rcx
  jnz 2b
  mov r11d, 0x1000
  mov dword ptr gs:[{REASON}], 9
  jmp lab_landing_\base
.pushsection .data.rel.ro.lab_miss,"aw",@progbits
.quad lab_miss_\name, lab_misses_\name, lab_reenter_\name, lab_\base
.popsection
.endm

.set out_way, 1
.set nested_way, 1

.pushsection .data.rel.ro.lab,"aw",@progbits
.p2align 3
.globl lab_table
lab_table:
.popsection
.pushsection .data.rel.ro.lab_miss,"aw",@progbits
.p2align 3
.globl lab_miss_table
lab_miss_table:
.popsection
.pushsection .text.lab,"ax",@progbits
"#,
            $(concat!("LAB ", stringify!($name), ",", stringify!($load), ",", stringify!($save), ",", stringify!($mxcsr), ",",
                stringify!($gpr), ",", stringify!($flags), ",", stringify!($x87), ",", stringify!($out), ",", stringify!($vector)),)*
            "MISS_STUB m_out,leave,out,movaps,movaps,full",
            "MISS_STUB m_out_no_xmm,no_xmm_no_mxcsr,out,none,none,none",
            "MISS_STUB m_nested,leave,nested,movaps,movaps,full",
            "MISS_STUB m_nested_no_xmm,leave,nested,none,none,none",
            "MISS_STUB m_out_marked,m_clean,out,movaps,movaps,none",
            "MISS_STUB m_nested_marked,m_clean,nested,movaps,movaps,marked",
            ".popsection",
            GPR = const GPR, FPU = const FPU, XMM = const XMM, LINE = const LINE, REQUEST = const REQUEST, STUB = const STUB,
            HOST_RSP = const HOST_RSP, RETURN_SP = const RETURN_SP, HOST_MXCSR = const HOST_MXCSR, REASON = const REASON,
            R10 = const R10, R11 = const R11, FLAGS = const FLAGS, SITE = const SITE, SECOND = const SECOND, SPACE = const SPACE,
            SAVE = const SAVE, ENTER_AT = const ENTER_AT, MISSES = const MISSES, TURN = const TURN, X87 = const X87, DIRTY = const DIRTY, COMPUTED = const COMPUTED,
            FILL = const FILL, TABLE = const TABLE, XSAVE = const XSAVE, JUMPS = const JUMPS,
        );
        const NAMES: &[&str] = &[$(stringify!($name),)*];
        const LOADS: &[&str] = &[$(stringify!($load),)*];
        const VECTOR: &[bool] = &[$($vector == 1,)*];
        const GPRS: &[bool] = &[$($gpr == 1,)*];
    };
}

// name: load save mxcsr gpr flags x87 out vector
lab! {
    call:            movaps movaps full 1 1 1 call 1;
    indirect:        movaps movaps full 1 1 1 indirect 1;
    leave:           movaps movaps full 1 1 1 leave 1;
    no_save:         movaps none full 1 1 1 leave 0;
    no_load:         none movaps full 1 1 1 leave 0;
    no_xmm:          none none full 1 1 1 leave 0;
    no_mxcsr:        movaps movaps none 1 1 1 leave 1;
    no_xmm_no_mxcsr: none none none 1 1 1 leave 0;
    no_gpr:          movaps movaps full 0 1 1 leave 1;
    no_flags:        movaps movaps full 1 0 1 leave 1;
    no_x87:          movaps movaps full 1 1 0 leave 1;
    nothing:         none none none 0 0 0 leave 0;
    nothing_call:    none none none 0 0 0 call 0;
    only_xmm:        movaps movaps none 0 0 0 leave 1;
    mxcsr_out:       movaps movaps out 1 1 1 leave 1;
    mxcsr_always:    movaps movaps always 1 1 1 leave 1;
    line:            line line full 1 1 1 leave 1;
    pair:            movaps pair full 1 1 1 leave 1;
    pairline:        line pairline full 1 1 1 leave 1;
    split:           split pairline full 1 1 1 leave 1;
    quadline:        line quadline full 1 1 1 leave 1;
    high:            high high full 1 1 1 leave 1;
    xsave:           xrstor xsave none 1 1 1 leave 1;
    xsaveopt:        xrstor xsaveopt none 1 1 1 leave 1;
    xsaveopt_same:   xrstor xsaveopt none 1 1 1 leave 0;
    xsavec:          xrstor xsavec none 1 1 1 leave 1;
    fxsave:          fxrstor fxsave none 1 1 1 leave 1;
    low:             low low full 1 1 1 leave 1;
    dirty_clean:     dirty dirty dirty 1 1 1 leave 0;
    dirty_dirty:     dirty dirty dirty 1 1 1 leave 1;
    lazy_clean:      lazy dirty none 1 1 1 leave 0;
    vzeroupper:      vzeroupper movaps full 1 1 1 leave 1;
    m_clean:         movaps movaps unmarked 1 1 1 leave 1;
    m_marked:        movaps movaps marked 1 1 1 leave 1;
    m_clean_call:    movaps movaps unmarked 1 1 1 call 1;
    xm_clean:        xmark xmark unmarked 1 1 1 leave 0;
    xm_xmm:          xmark xmark unmarked 1 1 1 leave 1;
    xm_both:         xmark xmark marked 1 1 1 leave 1;
}

#[derive(Clone, Copy)]
#[repr(C)]
struct Code {
    enter: unsafe extern "C" fn(),
    block: usize,
    out: usize,
    _saves: usize,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct MissCode {
    miss: usize,
    block: usize,
    reenter: unsafe extern "C" fn(),
    enter: unsafe extern "C" fn(),
}

#[allow(suspicious_runtime_symbol_definitions)]
unsafe extern "C" {
    static lab_table: [Code; 40];
    static lab_miss_table: [MissCode; 6];
    fn memcpy(to: *mut u8, from: *const u8, n: usize) -> *mut u8;
    fn memset(to: *mut u8, with: i32, n: usize) -> *mut u8;
    fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32;
    fn getauxval(what: u64) -> u64;
    fn syscall(number: i64, ...) -> i64;
}

fn code(name: &str) -> (usize, Code) {
    assert!(NAMES.len() <= 40);
    let i = NAMES.iter().position(|n| *n == name).expect("an arm of that name");
    // SAFETY: the table has an entry a name.
    (i, unsafe { lab_table[i] })
}

/// GS points at it.
#[derive(Clone, Copy)]
struct Area(*mut u8);

#[repr(C, align(4096))]
struct Room([u8; LEN]);
#[repr(C, align(4096))]
struct Stack([u8; 65536]);

impl Area {
    fn new() -> Area {
        // SAFETY: zeroes are values of both; they stay for ever.
        let (room, stack): (&'static mut Room, &'static mut Stack) = unsafe { (Box::leak(Box::<Room>::new_zeroed().assume_init()), Box::leak(Box::<Stack>::new_zeroed().assume_init())) };
        let area = Area(room.0.as_mut_ptr());
        area.put(RETURN_SP, stack.0.as_mut_ptr() as u64 + 65536 - 4096);
        // SAFETY: GS is the program's own on x86-64 Linux. AT_HWCAP2's bit 1 says that it may use the instruction.
        unsafe {
            if getauxval(26) & 2 != 0 {
                asm!("wrgsbase {}", in(reg) area.0);
            } else {
                assert_eq!(syscall(158, 0x1001i64, area.0), 0);
            }
        }
        area
    }
    fn put(self, at: usize, value: u64) {
        // SAFETY: in the area.
        unsafe { self.0.add(at).cast::<u64>().write_volatile(value) }
    }
    fn put32(self, at: usize, value: u32) {
        // SAFETY: as above.
        unsafe { self.0.add(at).cast::<u32>().write_volatile(value) }
    }
    fn get(self, at: usize) -> u64 {
        // SAFETY: as above.
        unsafe { self.0.add(at).cast::<u64>().read_volatile() }
    }
    fn get32(self, at: usize) -> u32 {
        // SAFETY: as above.
        unsafe { self.0.add(at).cast::<u32>().read_volatile() }
    }
}

const fn pattern(i: usize) -> u64 {
    0x0101_0101_0101_0101u64.wrapping_mul(i as u64 + 1)
}

/// Where an arm has its registers.
fn place(load: &str) -> usize {
    match load {
        "line" | "split" => LINE,
        "xrstor" | "fxrstor" => XSAVE + 160,
        _ => XMM,
    }
}

const FXSAVE_HEAD: [u32; 7] = [0x37f, 0, 0, 0, 0, 0, 0x1f80];

/// The state before an arm runs.
fn prepare(area: Area, i: usize, c: Code) {
    area.put(ENTER_AT, c.block as u64);
    area.put(STUB, c.out as u64);
    area.put32(FPU + 24, 0x1f80);
    area.put32(HOST_MXCSR, 0x1f80);
    area.put(GPR + 24, 0);
    area.put(FLAGS, 0x0200);
    for n in 0..7 {
        area.put32(XSAVE + 4 * n, FXSAVE_HEAD[n]);
    }
    for n in 0..32 {
        for at in [XMM, LINE, XSAVE + 160] {
            area.put(at + 8 * n, pattern(n));
        }
    }
    for n in 0..8 {
        area.put(XSAVE + 512 + 8 * n, 0);
    }
    area.put(XSAVE + 512, 2);
    if LOADS[i] == "high" {
        // SAFETY: only an arm that asked for AVX-512VL gets here. Nothing between here and the entry uses the registers: checked at the end.
        unsafe { load_high(area.0.add(XMM)) };
    }
}

/// Whether `times` runs did what they should.
fn check(area: Area, i: usize, times: u64) {
    if GPRS[i] {
        assert_eq!(area.get(GPR + 24), times, "{}: rbx", NAMES[i]);
    }
    if ["none", "low", "lazy"].contains(&LOADS[i]) {
        return;
    }
    if LOADS[i] == "high" {
        // SAFETY: as in `prepare`.
        unsafe { store_high(area.0.add(XMM)) };
    }
    for n in 0..32 {
        let add = if VECTOR[i] && n / 2 == 3 { pattern(n + 2).wrapping_mul(times) } else { 0 };
        assert_eq!(area.get(place(LOADS[i]) + 8 * n), pattern(n).wrapping_add(add), "{}: xmm{}", NAMES[i], n / 2);
    }
}

#[target_feature(enable = "avx512f,avx512vl")]
unsafe fn load_high(from: *const u8) {
    // SAFETY: the caller's.
    unsafe {
        asm!("vmovaps xmm16, [{0}]", "vmovaps xmm17, [{0} + 16]", "vmovaps xmm18, [{0} + 32]", "vmovaps xmm19, [{0} + 48]", "vmovaps xmm20, [{0} + 64]", "vmovaps xmm21, [{0} + 80]", "vmovaps xmm22, [{0} + 96]", "vmovaps xmm23, [{0} + 112]",
             "vmovaps xmm24, [{0} + 128]", "vmovaps xmm25, [{0} + 144]", "vmovaps xmm26, [{0} + 160]", "vmovaps xmm27, [{0} + 176]", "vmovaps xmm28, [{0} + 192]", "vmovaps xmm29, [{0} + 208]", "vmovaps xmm30, [{0} + 224]", "vmovaps xmm31, [{0} + 240]", in(reg) from);
    }
}

#[target_feature(enable = "avx512f,avx512vl")]
unsafe fn store_high(to: *mut u8) {
    // SAFETY: the caller's.
    unsafe {
        asm!("vmovaps [{0}], xmm16", "vmovaps [{0} + 16], xmm17", "vmovaps [{0} + 32], xmm18", "vmovaps [{0} + 48], xmm19", "vmovaps [{0} + 64], xmm20", "vmovaps [{0} + 80], xmm21", "vmovaps [{0} + 96], xmm22", "vmovaps [{0} + 112], xmm23",
             "vmovaps [{0} + 128], xmm24", "vmovaps [{0} + 144], xmm25", "vmovaps [{0} + 160], xmm26", "vmovaps [{0} + 176], xmm27", "vmovaps [{0} + 192], xmm28", "vmovaps [{0} + 208], xmm29", "vmovaps [{0} + 224], xmm30", "vmovaps [{0} + 240], xmm31", in(reg) to);
    }
}

/// What the host lacks for an arm.
fn lacks(name: &str) -> Option<&'static str> {
    let has = |ok: bool, what| if ok { None } else { Some(what) };
    match name {
        "pair" | "pairline" | "split" | "vzeroupper" => has(is_x86_feature_detected!("avx"), "avx"),
        "quadline" => has(is_x86_feature_detected!("avx512f"), "avx512f"),
        "high" => has(is_x86_feature_detected!("avx512vl"), "avx512vl"),
        "xsave" => has(is_x86_feature_detected!("xsave"), "xsave"),
        "xsaveopt" | "xsaveopt_same" => has(is_x86_feature_detected!("xsaveopt"), "xsaveopt"),
        "xsavec" => has(is_x86_feature_detected!("xsavec"), "xsavec"),
        _ => None,
    }
}

const TIMES: u64 = 4000;

/// Work of about `n` times 8 instructions, three a cycle, on registers and a little memory, as an interpreter has between two entries.
#[inline(never)]
fn work(memory: &mut [u64; 64], n: usize) -> u64 {
    let (mut a, mut b, mut c) = (1u64, 2u64, 3u64);
    for i in 0..n {
        a = a.wrapping_add(memory[i % 64]).rotate_left(7);
        b ^= memory[(i * 7) % 64].wrapping_add(i as u64);
        c = c.wrapping_mul(5) + (a & 3);
        memory[(i * 3) % 64] = b ^ c;
    }
    a ^ b ^ c
}

fn way<'a>(area: Area, what: &str, name: &str, between: usize, before: impl Fn() + 'a) -> Option<Arm<'a>> {
    if let Some(feature) = lacks(name) {
        println!("skipped, no {feature}: {what}");
        return None;
    }
    let (i, c) = code(name);
    Some(arm(format!("{name}: {what}"), TIMES, move || {
        before();
        prepare(area, i, c);
        if between == 0 {
            for _ in 0..TIMES {
                // SAFETY: GS is the area, `prepare` made it ready, and the entry keeps the ABI's registers.
                unsafe { (c.enter)() };
            }
        } else {
            let mut memory = [7u64; 64];
            for _ in 0..TIMES {
                // SAFETY: as above.
                unsafe { (c.enter)() };
                black_box(work(&mut memory, between));
            }
        }
        check(area, i, TIMES);
    }))
}

/// What Rust does about a miss, as little as possible: the page goes in the second table, and the stub's answer in the area.
extern "C" fn fill() -> bool {
    let area: *mut u8;
    // SAFETY: the area's own address is where the bench put it.
    unsafe { asm!("mov {}, gs:[0xf18]", out(reg) area) };
    let area = Area(area);
    let set = area.get(SECOND) as *mut u64;
    let page = area.get(0xf20);
    // SAFETY: the table's first set.
    unsafe {
        set.write_volatile(VA & !0xfff);
        set.add(1).write_volatile(0);
        set.add(2).write_volatile(page | 2);
        set.add(3).write_volatile(!0xfff);
    }
    area.put(R10, VA & 0xfff);
    area.put(R11, page);
    true
}

fn misses(area: Area) {
    #[repr(align(4096))]
    struct Page([u8; 4096]);
    let set: &'static mut Page = Box::leak(Box::new(Page([0; 4096])));
    // Every way: a tag that no address has, looked at whole.
    for way in 0..4 {
        set.0[32 * way + 24..32 * way + 32].fill(0xff);
    }
    let page: &'static mut Page = Box::leak(Box::new(Page([0; 4096])));
    page.0[0x123] = 1;
    area.put(SECOND, set.0.as_ptr() as u64);
    area.put(0xf18, area.0 as u64);
    area.put(0xf20, page.0.as_ptr() as u64);
    area.put(FILL, fill as extern "C" fn() -> bool as usize as u64);
    let fill: extern "C" fn() -> bool = black_box(fill);
    // `behind`: the entry goes on behind the stub's call, with its answer, as origin/work/x86-links-miss has it.
    let run = |i: usize, name: &str, behind: bool| {
        // SAFETY: the table has six.
        let c = unsafe { lab_miss_table[i] };
        arm(name, TIMES, move || {
            let (base, code) = code("leave");
            prepare(area, base, code);
            area.put(ENTER_AT, c.block as u64);
            area.put(STUB, c.miss as u64);
            area.put(GPR + 8, TIMES);
            area.put(GPR + 8 * 12, VA);
            let mut enter = c.enter;
            loop {
                // SAFETY: as in `way`.
                unsafe { enter() };
                if area.get32(REASON) == 9 {
                    break;
                }
                assert!(fill());
                if behind {
                    enter = c.enter;
                    area.put(ENTER_AT, area.get(SITE));
                } else {
                    // r10 and r11 as the stub takes them.
                    area.put(R10, VA);
                    area.put(R11, 0x20008);
                    enter = c.reenter;
                    let sp = area.get(RETURN_SP) - 8;
                    // SAFETY: the return stack.
                    unsafe { (sp as *mut u64).write_volatile(area.get(SITE)) };
                    area.put(RETURN_SP, sp);
                    area.put(ENTER_AT, c.miss as u64);
                }
            }
            assert_eq!(area.get(GPR + 24), TIMES);
        })
    };
    compare(
        "A miss that Rust fills, with a Rust that only stores the entry",
        &mut [
            run(0, "out, back in at the stub, which looks again (the crate's)", false),
            run(0, "out, back in behind the stub's call (work/x86-links-miss)", true),
            run(4, "  the same, MXCSR stored by a mark, not marked", true),
            run(1, "  the same without XMM and MXCSR", true),
            run(2, "the stub calls Rust, XMM and MXCSR saved", true),
            run(5, "the stub calls Rust, XMM saved, MXCSR by a mark, not marked", true),
            run(3, "the stub calls Rust, XMM and MXCSR not saved", true),
        ],
    );
}

/// The upper halves of ymm0 to 15 not zero, or zero.
#[target_feature(enable = "avx")]
fn uppers(dirty: bool) {
    // SAFETY: registers only.
    unsafe {
        if dirty {
            asm!("vcmpps ymm0, ymm0, ymm0, 15", "vmovaps ymm1, ymm0", "vmovaps ymm2, ymm0", "vmovaps ymm3, ymm0", "vmovaps ymm4, ymm0", "vmovaps ymm5, ymm0", "vmovaps ymm6, ymm0", "vmovaps ymm7, ymm0",
                 "vmovaps ymm8, ymm0", "vmovaps ymm9, ymm0", "vmovaps ymm10, ymm0", "vmovaps ymm11, ymm0", "vmovaps ymm12, ymm0", "vmovaps ymm13, ymm0", "vmovaps ymm14, ymm0", "vmovaps ymm15, ymm0", options(nomem, nostack));
        } else {
            asm!("vzeroupper", options(nomem, nostack));
        }
    }
}

#[target_feature(enable = "avx512f")]
fn uppers_512() {
    // SAFETY: registers only.
    unsafe {
        asm!("vpternlogd zmm0, zmm0, zmm0, 255", "vmovaps zmm1, zmm0", "vmovaps zmm2, zmm0", "vmovaps zmm3, zmm0", "vmovaps zmm4, zmm0", "vmovaps zmm5, zmm0", "vmovaps zmm6, zmm0", "vmovaps zmm7, zmm0", options(nomem, nostack));
    }
}

/// Whether the CPU says that they are in use (XGETBV with ECX = 1).
fn in_use() -> u32 {
    let low: u32;
    // SAFETY: the callers asked CPUID.
    unsafe { asm!("xgetbv", in("ecx") 1, out("eax") low, out("edx") _, options(nomem, nostack)) };
    low
}

fn legacy_sse(memory: &mut [u8]) {
    let states: Vec<(&str, u8)> = [("clean", 0u8), ("dirty", 1), ("dirty zmm", 2)].into_iter().filter(|s| s.1 < 2 || is_x86_feature_detected!("avx512f")).collect();
    let set = |s: u8| {
        // SAFETY: AVX, and AVX-512F for the last, were asked for.
        unsafe {
            match s {
                0 => uppers(false),
                1 => uppers(true),
                _ => uppers_512(),
            }
        }
    };
    const LOOPS: u64 = 4096;
    let p = memory.as_mut_ptr();
    macro_rules! kernel {
        ($what:literal, $($line:literal),+) => {
            let mut arms: Vec<Arm> = states.iter().map(|&(name, s)| arm(format!("{}, upper halves {name}", $what), LOOPS, move || {
                set(s);
                // SAFETY: inside `memory`, 64 KiB; the registers are named.
                unsafe {
                    asm!("2:", $($line,)+ "dec {n}", "jnz 2b", n = inout(reg) LOOPS => _, p = in(reg) p, out("rax") _,
                         out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _, out("xmm4") _, out("xmm5") _, out("xmm6") _, out("xmm7") _);
                }
                // SAFETY: as above.
                unsafe { uppers(false) };
            })).collect();
            compare($what, &mut arms);
        };
    }
    kernel!("a copy of 64 bytes, movdqu and movaps", "movdqu xmm0, [{p}]", "movdqu xmm1, [{p} + 16]", "movdqu xmm2, [{p} + 32]", "movdqu xmm3, [{p} + 48]",
        "movaps [{p} + 4096], xmm0", "movaps [{p} + 4112], xmm1", "movaps [{p} + 4128], xmm2", "movaps [{p} + 4144], xmm3");
    kernel!("sixteen independent loads, moves and logic", "movaps xmm0, [{p}]", "movaps xmm1, [{p} + 16]", "movaps xmm2, xmm0", "movaps xmm3, xmm1", "pxor xmm2, xmm1", "pxor xmm3, xmm0", "movaps xmm0, [{p} + 32]", "movaps xmm1, [{p} + 48]",
        "movaps xmm4, xmm0", "movaps xmm5, xmm1", "pand xmm4, xmm1", "pand xmm5, xmm0", "movaps xmm6, xmm2", "movaps xmm7, xmm3", "paddd xmm6, xmm4", "paddd xmm7, xmm5");
    kernel!("a string's end: pcmpeqb, pmovmskb", "movdqu xmm0, [{p}]", "pxor xmm1, xmm1", "pcmpeqb xmm1, xmm0", "pmovmskb eax, xmm1", "movdqu xmm2, [{p} + 16]", "pxor xmm3, xmm3", "pcmpeqb xmm3, xmm2", "pmovmskb eax, xmm3");
    kernel!("doubles: cvtsi2sd, mulsd, addsd, movsd", "pxor xmm0, xmm0", "cvtsi2sd xmm0, {n}", "movsd xmm1, [{p}]", "mulsd xmm1, xmm0", "movapd xmm2, xmm1", "addsd xmm2, xmm0", "movsd [{p} + 8192], xmm2", "cvttsd2si rax, xmm2");
    kernel!("shuffles of 16 bytes", "movdqa xmm0, [{p}]", "pshufd xmm1, xmm0, 0x4e", "punpcklbw xmm1, xmm0", "movdqa xmm2, xmm1", "psrldq xmm2, 4", "por xmm2, xmm0", "pshufd xmm3, xmm2, 0x1b", "movdqa [{p} + 4096], xmm3");
}

/// Which registers the C library's own functions change, and what they leave in the upper halves.
#[target_feature(enable = "avx")]
fn library(memory: &mut [u8]) {
    #[repr(align(64))]
    struct Seen([u64; 64]);
    println!("\n## What the C library's functions do to the vector registers");
    let wide = is_x86_feature_detected!("avx512vl");
    let p = memory.as_mut_ptr();
    let mut from = Seen([0; 64]);
    for (i, w) in from.0.iter_mut().enumerate() {
        *w = pattern(i) ^ 0x5a5a;
    }
    // memcmp before memset: its operands are equal then.
    for (name, which) in [("memcpy", 0), ("memcmp", 2), ("memset", 1)] {
        for size in [16usize, 24, 32, 48, 64, 100, 128, 200, 256, 512, 1024, 4096, 16384] {
            let mut to = Seen([0; 64]);
            let f: usize = match which {
                0 => memcpy as *const () as usize,
                1 => memset as *const () as usize,
                _ => memcmp as *const () as usize,
            };
            // memset's second argument is a byte: the address's lowest.
            // SAFETY: everything a function may change is named, and the memory is large enough for both operands. The registers above 15 are touched
            // only with AVX-512VL.
            unsafe {
                asm!("vzeroupper",
                     "test r14, r14", "jz 2f", "vmovaps xmm16, [r12 + 256]", "vmovaps xmm17, [r12 + 272]", "vmovaps xmm18, [r12 + 288]", "vmovaps xmm19, [r12 + 304]", "vmovaps xmm20, [r12 + 320]", "vmovaps xmm21, [r12 + 336]", "vmovaps xmm22, [r12 + 352]", "vmovaps xmm23, [r12 + 368]",
                     "vmovaps xmm24, [r12 + 384]", "vmovaps xmm25, [r12 + 400]", "vmovaps xmm26, [r12 + 416]", "vmovaps xmm27, [r12 + 432]", "vmovaps xmm28, [r12 + 448]", "vmovaps xmm29, [r12 + 464]", "vmovaps xmm30, [r12 + 480]", "vmovaps xmm31, [r12 + 496]", "2:",
                     ".irp i,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15", "movaps xmm\\i, [r12 + 16 * \\i]", ".endr",
                     "call {f}",
                     ".irp i,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15", "movaps [r13 + 16 * \\i], xmm\\i", ".endr",
                     "test r14, r14", "jz 3f", "vmovaps [r13 + 256], xmm16", "vmovaps [r13 + 272], xmm17", "vmovaps [r13 + 288], xmm18", "vmovaps [r13 + 304], xmm19", "vmovaps [r13 + 320], xmm20", "vmovaps [r13 + 336], xmm21", "vmovaps [r13 + 352], xmm22", "vmovaps [r13 + 368], xmm23",
                     "vmovaps [r13 + 384], xmm24", "vmovaps [r13 + 400], xmm25", "vmovaps [r13 + 416], xmm26", "vmovaps [r13 + 432], xmm27", "vmovaps [r13 + 448], xmm28", "vmovaps [r13 + 464], xmm29", "vmovaps [r13 + 480], xmm30", "vmovaps [r13 + 496], xmm31", "3:",
                     f = in(reg) f, in("r14") u64::from(wide), in("r12") from.0.as_ptr(), in("r13") to.0.as_mut_ptr(),
                     inout("rdi") p => _, inout("rsi") p.add(20000) => _, inout("rdx") size => _, clobber_abi("C"));
            }
            let used = in_use();
            let changed: Vec<String> = (0..if wide { 32 } else { 16 }).filter(|i| to.0[2 * i..2 * i + 2] != from.0[2 * i..2 * i + 2]).map(|i| i.to_string()).collect();
            println!("{name} of {size}: changes xmm {}; upper halves in use after it: {}", changed.join(" "), if used & 4 != 0 { "yes" } else { "no" });
            uppers(false);
        }
    }
}

fn main() {
    rig::host();
    let area = Area::new();
    let nothing = || ();
    let arms = |list: &[(&str, &str)], between: usize| -> Vec<Arm<'static>> { list.iter().filter_map(|(name, what)| way(area, what, name, between, nothing)).collect() };

    // 1. The pieces, each taken away alone.
    let pieces = [
        ("leave", "all of it, out by `leave`"),
        ("call", "all of it, out by a call whose return is guessed wrong"),
        ("indirect", "all of it, out by a jump that finds no block"),
        ("no_save", "without XMM's stores"),
        ("no_load", "without XMM's loads"),
        ("no_xmm", "without both"),
        ("no_mxcsr", "without MXCSR"),
        ("no_xmm_no_mxcsr", "without XMM and MXCSR"),
        ("no_gpr", "without the loads and stores of rcx to r15"),
        ("no_flags", "without lahf, seto, sahf"),
        ("no_x87", "without the two looks at X87"),
        ("only_xmm", "XMM alone"),
        ("nothing", "none of these"),
        ("nothing_call", "none of these, out by a call"),
    ];
    compare("1. The entry and the way out, back to back", &mut arms(&pieces, 0));
    compare("1. The same with about 300 instructions of other work after each", &mut arms(&pieces, 40));

    // The entry's own jump: the same block each time, or any of sixteen.
    let (i, c) = code("leave");
    // The distance of two of the block's sixteen copies: they are aligned to 32 bytes, and shorter.
    let to = |any: bool| {
        // Another order each time, or a CPU learns it.
        let mut x = 0x1234_5678_9abc_def1u64;
        arm(if any { "into any of 16 blocks" } else { "into one block" }, TIMES, move || {
            prepare(area, i, c);
            for _ in 0..TIMES {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let n = x >> 30 & 15;
                area.put(ENTER_AT, c.block as u64 + if any { 32 * n } else { 32 * (n & 0) });
                // SAFETY: as in `way`.
                unsafe { (c.enter)() };
            }
            check(area, i, TIMES);
        })
    };
    compare("1. The jump into the block", &mut [to(false), to(true)]);

    static WORD: AtomicU64 = AtomicU64::new(0);
    let mut small: Vec<Arm> = vec![
        arm("a SeqCst store (without membarrier there are two an entry)", 10_000, || (0..10_000).for_each(|i| WORD.store(i, Ordering::SeqCst))),
        arm("a SeqCst load (the request word)", 10_000, || (0..10_000).for_each(|_| { black_box(WORD.load(Ordering::SeqCst)); })),
    ];
    // SAFETY: only asks.
    if unsafe { getauxval(26) } & 2 != 0 {
        small.push(arm("rdgsbase, cmp, jne (`set_gs`)", 10_000, move || {
            for _ in 0..10_000 {
                // SAFETY: reads GS base.
                unsafe { asm!("rdgsbase {0}", "cmp {0}, {1}", "jne 2f", "2:", out(reg) _, in(reg) area.0, options(nomem, nostack)) };
            }
        }));
        small.push(arm("rdgsbase, wrgsbase", 10_000, || {
            for _ in 0..10_000 {
                // SAFETY: writes what is there.
                unsafe { asm!("rdgsbase {0}", "wrgsbase {0}", out(reg) _, options(nomem, nostack)) };
            }
        }));
    }
    let mxcsr: &'static mut [u32; 2] = Box::leak(Box::new([0x1f80, 0x1fa0]));
    let at = mxcsr.as_mut_ptr() as usize;
    macro_rules! mx {
        ($what:literal, $($line:literal),+) => {
            small.push(arm($what, 10_000, move || {
                for _ in 0..10_000 {
                    // SAFETY: MXCSR ends as it was: the same control bits throughout.
                    unsafe { asm!($($line,)+ "/* {0} */", in(reg) at, out("eax") _, options(nostack)) };
                }
                // SAFETY: the value Rust has it at.
                unsafe { asm!("mov dword ptr [{0}], 0x1f80", "ldmxcsr [{0}]", in(reg) at, options(nostack)) };
            }));
        };
    }
    mx!("stmxcsr", "stmxcsr [{0}]");
    mx!("stmxcsr, load, cmp (the way in)", "stmxcsr [{0}]", "mov eax, [{0}]", "cmp eax, 0x1f80");
    mx!("ldmxcsr, always the same", "ldmxcsr [{0}]");
    mx!("ldmxcsr twice, of two values", "ldmxcsr [{0}]", "ldmxcsr [{0} + 4]");
    compare("1. Small pieces, alone and back to back", &mut small);

    // 2. The ways to save sixteen registers.
    let ways = [
        ("leave", "movaps, 16 past a line (now)"),
        ("line", "movaps, at a line"),
        ("pair", "pairs stored by vmovups, 16 past a line; movaps loads"),
        ("pairline", "pairs stored at a line; movaps loads"),
        ("split", "pairs stored and loaded at a line"),
        ("quadline", "four a store, at a line; movaps loads"),
        ("high", "in xmm16 to 31"),
        ("xsave", "xsave, xrstor"),
        ("xsaveopt", "xsaveopt, xrstor; a register changed"),
        ("xsaveopt_same", "xsaveopt, xrstor; none changed"),
        ("xsavec", "xsavec, xrstor"),
        ("fxsave", "fxsave, fxrstor"),
        ("low", "movaps, xmm0 to 7 alone"),
        ("dirty_clean", "loads; stores if a block marked it: not marked"),
        ("dirty_dirty", "loads; stores if a block marked it: marked"),
        ("lazy_clean", "no loads and stores, as no block asked"),
        ("vzeroupper", "movaps, vzeroupper at the entry"),
        ("m_clean", "MXCSR loaded without a look, stored if a block marked it: not marked"),
        ("m_marked", "MXCSR loaded without a look, stored if a block marked it: marked"),
        ("m_clean_call", "the first, out by a call (compare with 1's `call`)"),
        ("mxcsr_always", "MXCSR loaded without a look, always stored"),
        ("xm_clean", "XMM's stores and MXCSR's by a mark each: none marked"),
        ("xm_xmm", "XMM's stores and MXCSR's by a mark each: XMM marked"),
        ("xm_both", "XMM's stores and MXCSR's by a mark each: both marked"),
        ("no_xmm", "none, MXCSR stays"),
        ("no_xmm_no_mxcsr", "none, and no MXCSR"),
    ];
    compare("2. XMM in and out, back to back", &mut arms(&ways, 0));
    compare("2. The same with about 300 instructions of other work after each", &mut arms(&ways, 40));
    if is_x86_feature_detected!("avx") {
        // x87: a value on its stack, taken off after. SAFETY for each: AVX is there, and the x87 stack is empty again before Rust could use it.
        let with = |x87: bool, avx: bool| {
            move || {
                // SAFETY: as above. FNINIT is what puts x87 back in its initial state.
                unsafe {
                    asm!("fninit");
                    if x87 {
                        asm!("fld1", "fstp st(0)");
                    }
                    uppers(avx);
                }
            }
        };
        let mut list = Vec::new();
        for (x87, avx) in [(false, false), (true, false), (false, true), (true, true)] {
            for name in ["leave", "xsave", "xsaveopt", "xsavec"] {
                let what = format!("x87 {}, upper halves {}", if x87 { "in use" } else { "initial" }, if avx { "in use" } else { "zero" });
                list.extend(way(area, &what, name, 0, with(x87, avx)));
            }
        }
        compare("2. By what else is in use", &mut list);
        // SAFETY: AVX is there.
        unsafe {
            asm!("fninit");
            uppers(false);
        }
    }

    // 3. MXCSR.
    let control = |name: &'static str, what: &str, guest: u32| {
        let (i, c) = code(name);
        arm(format!("{name}: {what}"), TIMES, move || {
            prepare(area, i, c);
            area.put32(FPU + 24, guest);
            for _ in 0..TIMES {
                // SAFETY: as in `way`.
                unsafe { (c.enter)() };
            }
            // Without a load on the way in the guest gets the flags of the host's own sums: 1fa0 here, which is a mistake to see.
            let same = area.get32(FPU + 24) == guest;
            assert!(same || name == "mxcsr_out", "{name}: {:x}", area.get32(FPU + 24));
            check(area, i, TIMES);
        })
    };
    compare(
        "3. MXCSR",
        &mut [
            control("leave", "as it is, the guest's is the host's", 0x1f80),
            control("leave", "as it is, the guest's has other control bits", 0x9fc0),
            control("mxcsr_out", "not looked at on the way in", 0x1f80),
            control("mxcsr_always", "loaded without a look on the way in", 0x1f80),
            control("mxcsr_always", "the same, the guest's has PE set, which the host's has too by then", 0x1fa0),
            control("m_clean", "loaded, and stored by a mark: not marked", 0x1f80),
            control("m_marked", "loaded, and stored by a mark: marked", 0x1f80),
            control("m_clean", "the same not marked, the guest's has other control bits", 0x9fc0),
            control("no_mxcsr", "left alone", 0x1f80),
        ],
    );

    // What a block pays for a mark, and for a stub that loads on demand.
    blocks(area);
    misses(area);

    if is_x86_feature_detected!("avx") {
        let mut memory = vec![0u8; 1 << 16 | 64];
        let from = memory.as_ptr().align_offset(64);
        legacy_sse(&mut memory[from..]);
        // SAFETY: AVX is there.
        unsafe { library(&mut memory[from..]) };
    }
}

/// A guest loop with SSE instructions, and what each design adds to it.
fn blocks(area: Area) {
    const LOOPS: u64 = 4096;
    area.put(DIRTY, 0);
    area.put(HERE, 1);
    // SAFETY: asks for the address of a `ret`.
    let ret: u64 = unsafe {
        let at: u64;
        asm!("lea {0}, [rip + 2f]", "jmp 3f", ".p2align 4", "2: ret", "3:", out(reg) at);
        at
    };
    area.put(0xf28, ret);
    let memory: &'static mut [u8] = Box::leak(vec![0u8; 1 << 15].into_boxed_slice());
    // SAFETY: inside `memory`.
    let p = unsafe { memory.as_mut_ptr().add(memory.as_ptr().align_offset(64)) };
    macro_rules! one {
        ($name:literal, [$($mark:literal),*], [$($body:literal),+]) => {
            arm($name, LOOPS, move || {
                // SAFETY: inside `memory` and the area. No red zone is told to `asm!`, so a `call` has room.
                unsafe {
                    asm!("2:", $($mark,)* $($body,)+ "dec {n}", "jnz 2b", n = inout(reg) LOOPS => _, p = in(reg) p, out("r10") _, out("r11") _, out("rax") _,
                         out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _);
                }
            })
        };
    }
    macro_rules! body {
        ($what:literal, $body:tt) => {
            compare($what, &mut [
                one!("as it is", [], $body),
                one!("a mark: mov byte ptr gs:[DIRTY], 1", ["mov byte ptr gs:[0xf00], 1"], $body),
                one!("a look: cmp dword ptr gs:[HERE], 0; je", ["cmp dword ptr gs:[0xf08], 0", "je 2b"], $body),
                one!("a look that keeps the flags: lahf, seto, cmp, je, add, sahf", ["lahf", "seto al", "cmp dword ptr gs:[0xf08], 0", "je 2b", "add al, 0x7f", "sahf"], $body),
                one!("a stub, as for x87: call qword ptr gs:[]", ["call qword ptr gs:[0xf28]"], $body),
            ]);
        };
    }
    body!("2. A block that copies 16 bytes", ["movdqu xmm0, [{p}]", "movdqu [{p} + 4096], xmm0"]);
    body!("2. A block of 12 instructions with SSE", ["mov r10, [{p}]", "lea r11, [r10 + 8]", "movdqu xmm0, [{p}]", "movdqu xmm1, [{p} + 16]", "pcmpeqb xmm0, xmm1", "pmovmskb eax, xmm0", "add r11, rax", "xor r10, r11", "movd xmm2, r10d", "paddd xmm2, xmm1", "movq [{p} + 4096], xmm2", "mov [{p} + 4104], r11"]);
}
