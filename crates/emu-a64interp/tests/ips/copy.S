// A copy of 64 KiB by pairs of registers with post-indexed addressing, as a kernel's memcpy does.
    mov x21, x20
    add x22, x20, #0x10, lsl #12
    mov x23, #1024
1:  ldp x1, x2, [x21], #16
    ldp x3, x4, [x21], #16
    ldp x5, x6, [x21], #16
    ldp x7, x8, [x21], #16
    stp x1, x2, [x22], #16
    stp x3, x4, [x22], #16
    stp x5, x6, [x22], #16
    stp x7, x8, [x22], #16
    subs x23, x23, #1
    b.ne 1b
    sub x19, x19, #1
    cbnz x19, 4f
    hvc #0
4:  mov x21, x20
    add x22, x20, #0x10, lsl #12
    mov x23, #1024
    b 1b
