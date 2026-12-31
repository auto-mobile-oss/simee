// A blend with a kernel's proportions: a list walk, a lock, counters, a small clear, bit fields, a
// call and a per-CPU read. 64 nodes of 64 bytes at x20 form a ring; x24 is the lock, x25 the counter.
    add x24, x20, #0x1000
    add x25, x24, #8
    add x26, x24, #0x1000
1:  mrs x9, tpidr_el1
    mov x10, #8
2:  ldr x0, [x0]
    ldr w1, [x0, #8]
    ldrb w2, [x0, #12]
    ubfx x3, x1, #3, #9
    cmp x3, x10
    b.hi 3f
    add x4, x4, x3
    strh w3, [x0, #14]
3:  subs x10, x10, #1
    b.ne 2b
    bl 5f
    stp xzr, xzr, [x26, #0]
    stp xzr, xzr, [x26, #16]
    stp xzr, xzr, [x26, #32]
    stp xzr, xzr, [x26, #48]
    ldr x5, [x25]
    add x5, x5, x4
    str x5, [x25]
    sub x19, x19, #1
    cbnz x19, 1b
    hvc #0
5:  stp x29, x30, [sp, #-16]!
    mov x29, sp
6:  ldaxr w6, [x24]
    cbnz w6, 6b
    mov w6, #1
    stxr w7, w6, [x24]
    cbnz w7, 6b
    ldr x8, [x25]
    add x8, x8, #1
    str x8, [x25]
    stlr wzr, [x24]
    ldp x29, x30, [sp], #16
    ret
