// A page table change as a kernel makes it: a TLB invalidation by address and its barriers, then a
// run of loads and stores over pages.
    mov x21, x20
1:  lsr x1, x21, #12
    tlbi vaae1is, x1
    dsb ish
    isb
    mov x5, #8
2:  ldr x2, [x21]
    ldr x3, [x21, #4096]
    str x2, [x21, #16]
    add x4, x2, x3
    add x21, x21, #4096
    and x21, x21, #0x3fffff
    orr x21, x21, x20
    subs x5, x5, #1
    b.ne 2b
    sub x19, x19, #1
    cbnz x19, 1b
    hvc #0
