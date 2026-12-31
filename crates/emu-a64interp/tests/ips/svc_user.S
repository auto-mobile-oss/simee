// A user program that makes a system call and keeps counting.
1:  add x1, x1, #1
    svc #0
    add x2, x2, x1
    sub x19, x19, #1
    cbnz x19, 1b
    svc #1
