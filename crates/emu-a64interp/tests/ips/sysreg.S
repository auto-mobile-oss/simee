// System registers, interrupt masking and barriers: what a kernel's entry, exit and scheduler read and write.
1:  mrs x1, tpidr_el1
    add x1, x1, #1
    msr tpidr_el1, x1
    mrs x2, sctlr_el1
    mrs x3, midr_el1
    mrs x4, mpidr_el1
    msr daifset, #2
    msr daifclr, #2
    mrs x5, cntvct_el0
    mrs x6, daif
    mrs x7, currentel
    mrs x8, nzcv
    isb
    dsb ish
    mrs x9, esr_el1
    mrs x10, vbar_el1
    msr vbar_el1, x10
    mrs x11, ttbr0_el1
    sub x19, x19, #1
    cbnz x19, 1b
    hvc #0
