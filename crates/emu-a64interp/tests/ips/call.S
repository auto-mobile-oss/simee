// Calls and returns with frames: stack stores and loads, the link register, nested.
1:  bl 5f
    sub x19, x19, #1
    cbnz x19, 1b
    hvc #0
5:  stp x29, x30, [sp, #-32]!
    mov x29, sp
    str x19, [sp, #16]
    bl 6f
    ldr x1, [sp, #16]
    ldp x29, x30, [sp], #32
    ret
6:  stp x29, x30, [sp, #-16]!
    mov x29, sp
    add x0, x0, #1
    cbz x0, 7f
    ldp x29, x30, [sp], #16
    ret
7:  brk #0
