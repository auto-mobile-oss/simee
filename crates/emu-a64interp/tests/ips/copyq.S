// A copy by 128-bit registers: copy_page's loop.
    mov x21, x20
    add x22, x20, #0x10, lsl #12
    mov x23, #1024
1:  ldp q0, q1, [x21], #32
    ldp q2, q3, [x21], #32
    stp q0, q1, [x22], #32
    stp q2, q3, [x22], #32
    subs x23, x23, #1
    b.ne 1b
    sub x19, x19, #1
    cbnz x19, 4f
    hvc #0
4:  mov x21, x20
    add x22, x20, #0x10, lsl #12
    mov x23, #1024
    b 1b
