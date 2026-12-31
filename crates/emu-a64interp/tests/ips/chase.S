// A chain of pointers through 4096 pages (16 MiB, more than the TLB's 1024 slots): lists and trees.
1:  ldr x0, [x0]
    ldr x1, [x0, #8]
    add x2, x2, x1
    str x2, [x0, #16]
    sub x19, x19, #1
    cbnz x19, 1b
    hvc #0
