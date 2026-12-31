// Exclusives, LSE atomics and acquire and release: spinlocks, reference counts and bit operations.
    add x9, x20, #16
    add x10, x20, #24
    add x11, x20, #32
    add x12, x20, #40
    add x13, x20, #8
    mov x5, #1
1:  ldxr x1, [x20]
    add x1, x1, #1
    stxr w2, x1, [x20]
    cbnz w2, 1b
    ldaxr w3, [x13]
    add w3, w3, #1
    stlxr w4, w3, [x13]
    cbnz w4, 1b
    ldadd x5, x6, [x9]
    swp x5, x7, [x10]
    ldr x8, [x11]
    mov x16, x8
    cas x16, x5, [x11]
    ldclr x5, x14, [x9]
    stlr x5, [x12]
    ldar x15, [x12]
    dmb ish
    sub x19, x19, #1
    cbnz x19, 1b
    hvc #0
