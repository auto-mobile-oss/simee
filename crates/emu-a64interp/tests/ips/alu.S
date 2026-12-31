// Data processing, the flags and a conditional branch: the straight-line integer code of a kernel.
1:  add x1, x1, x2
    eor x3, x3, x1
    lsl x4, x3, #3
    sub x5, x4, x1
    and x6, x5, #0xff
    orr x7, x6, x2
    cmp x7, x1
    csel x8, x7, x1, lo
    madd x9, x8, x2, x1
    ubfx x10, x9, #4, #12
    add x11, x10, x8, lsl #2
    adds x12, x11, #1
    b.eq 2f
    sub x19, x19, #1
    cbnz x19, 1b
2:  hvc #0
