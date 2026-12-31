// A page table change as a kernel makes it: a TLB invalidation by address, barriers, then loads.
    mov x21, x20
1:  lsr x1, x21, #12
    tlbi vaae1is, x1
    dsb ish
    isb
    ldr x2, [x21]
    ldr x3, [x21, #4096]
    ldr x4, [x21, #8192]
    str x2, [x21, #16]
    add x21, x21, #4096
    and x21, x21, #0x3fffff
    orr x21, x21, x20
    sub x19, x19, #1
    cbnz x19, 1b
    hvc #0
