//! The stub, in assembly: it is all of the code in a stub process, and it is copied into a file of its own
//! (`elf.rs`), so it addresses nothing outside itself but the stub's region. It reads no memory a guest can write to
//! decide what to do, except in the signal handler, whose thread has the same filter as the guest code it serves.
//!
//! Three kinds of thread. The first thread takes its descriptors from the supervisor's socket, sets the region up,
//! removes every other mapping, installs the forker's filter and starts one thread for each vCPU and the mapper; it
//! then stays as the forker, which makes a copy of the process for each message on the socket. The mapper keeps
//! everything in registers and reads requests from a page the stub can't write. Each vCPU thread installs the guest
//! filter and raises a trap, and from then on runs what the supervisor puts in its mailbox. A forked stub starts at
//! the forker and goes the same way from there.
//!
//! The payloads at the end are guest code the tests and the cost lab load into guest memory.

use std::arch::global_asm;

use crate::layout::{self, mailbox, request};

global_asm!(
    r#"
    .pushsection .text.simee_stub, "ax", %progbits
    .balign 16
    .global simee_stub_start
    .hidden simee_stub_start
simee_stub_start:
    adr x19, simee_stub_start
    add x20, x19, #{REQUEST_PAGES}, lsl #12
    add x21, x19, #{MAILBOX_PAGES}, lsl #12
    add x26, x19, #{FORK_PAGES}, lsl #12
    mov x0, x26
    mov x1, #0x1000
    mov x2, #3
    mov x3, #0x32
    mov x4, #-1
    mov x5, #0
    mov x8, #222
    svc #0
    cmp x0, x26
    b.ne 99f
    // Guest RAM, the acknowledgement and the channel: nothing is known before the request page is mapped.
    bl .Lsimee_receive
    bl .Lsimee_map_channel
    ldr x22, [x20, #{VCPUS}]
    mov x23, #0
1:  cmp x23, x22
    b.hs 2f
    add x24, x19, #{STACK_PAGES}, lsl #12
    add x24, x24, x23, lsl #{SLOT_SHIFT}
    add x0, x24, #{GAP_PAGES}, lsl #12
    mov x1, #{STACK_LEN}
    mov x2, #3
    mov x3, #0x32
    mov x4, #-1
    mov x5, #0
    mov x8, #222
    svc #0
    tbnz x0, #63, 99f
    add x23, x23, #1
    b 1b
    // Remove every mapping but the region: the stack the kernel made, the vDSO and its data.
2:  mov x0, #0
    mov x1, x19
    mov x8, #215
    svc #0
    cbnz x0, 99f
    mov x1, #{REGION}
    add x0, x19, x1
    ldr x1, [x20, #{TASK_TOP}]
    sub x1, x1, x0
    mov x8, #215
    svc #0
    cbnz x0, 99f
    // SIGILL, SIGTRAP, SIGBUS, SIGFPE, SIGUSR1, SIGSEGV, SIGSYS.
    movz x23, #0x0db0
    movk x23, #0x8000, lsl #16
    mov x24, #1
3:  lsr x0, x23, x24
    tbz x0, #0, 4f
    mov x0, x24
    add x1, x20, #{SIGACTION}
    mov x2, #0
    mov x3, #8
    mov x8, #134
    svc #0
    cbnz x0, 99f
4:  add x24, x24, #1
    cmp x24, #32
    b.lo 3b
    mov x0, #38
    mov x1, #1
    mov x2, #0
    mov x3, #0
    mov x4, #0
    mov x8, #167
    svc #0
    cbnz x0, 99f
    // PR_PAC_SET_ENABLED_KEYS with all four keys off, where asked: every thread inherits it, a
    // forked stub's too, and no filter lets guest code turn them on again.
    ldr x6, [x20, #{FEATURES}]
    tbz x6, #2, 30f
    mov x0, #60
    mov x1, #0xf
    mov x2, #0
    mov x3, #0
    mov x4, #0
    mov x8, #167
    svc #0
    cbnz x0, 99f
30:
    // Signals reach guest threads only: a fault in the forker or the mapper kills the process.
    mov x0, #0
    add x1, x20, #{ALL_SIGNALS}
    mov x2, #0
    mov x3, #8
    mov x8, #135
    svc #0
    cbnz x0, 99f
    mov x0, #1
    mov x1, #0
    add x2, x20, #{FORKER_PROG}
    mov x8, #277
    svc #0
    cbnz x0, 99f

    // The threads of a stub: from here a new stub and a forked one are the same.
.Lsimee_threads:
    ldr x22, [x20, #{VCPUS}]
    mov x23, #0
5:  cmp x23, x22
    b.hs 7f
    // No stack: the new thread uses none until a signal.
    movz x0, #({THREAD_FLAGS} & 0xffff)
    movk x0, #({THREAD_FLAGS} >> 16), lsl #16
    mov x1, #0
    mov x2, #0
    mov x3, #0
    mov x4, #0
    mov x8, #220
    svc #0
    cbz x0, 6f
    tbnz x0, #63, 99f
    add x23, x23, #1
    b 5b
    // A vCPU thread.
6:  mov x0, #2
    add x1, x20, #{NO_SIGNALS}
    mov x2, #0
    mov x3, #8
    mov x8, #135
    svc #0
    cbnz x0, 99f
    mov x1, #24
    add x0, x20, #{SIGSTACKS}
    madd x0, x23, x1, x0
    mov x1, #0
    mov x8, #132
    svc #0
    cbnz x0, 99f
    mov x8, #178
    svc #0
    add x1, x21, x23, lsl #{MAILBOX_SHIFT}
    str w0, [x1, #{TID}]
    mov x0, #1
    mov x1, #0
    add x2, x20, #{GUEST_PROG}
    mov x8, #277
    svc #0
    cbnz x0, 99f
    brk #0x51
    b 99f
7:  movz x0, #({THREAD_FLAGS} & 0xffff)
    movk x0, #({THREAD_FLAGS} >> 16), lsl #16
    mov x1, #0
    mov x2, #0
    mov x3, #0
    mov x4, #0
    mov x8, #220
    svc #0
    cbz x0, .Lsimee_mapper
    tbnz x0, #63, 99f

    // The forker: a copy of the process for each message.
.Lsimee_forker:
    bl .Lsimee_receive
    mov x0, #{FORK_FLAGS}
    mov x1, #0
    mov x2, #0
    mov x3, #0
    mov x4, #0
    mov x8, #220
    svc #0
    cbz x0, .Lsimee_child
    tbz x0, #63, 8f
    // No process: the supervisor hears it where it waits for the new one.
    mov x0, #{NEW_ACK}
    add x1, x20, #{ACK_FAIL}
    mov x2, #8
    mov x8, #64
    svc #0
8:  mov x0, #{NEW_CHANNEL}
    mov x8, #57
    svc #0
    mov x0, #{NEW_ACK}
    mov x8, #57
    svc #0
    mov x0, #{NEW_CONTROL}
    mov x8, #57
    svc #0
    b .Lsimee_forker

    // The new process: its own channel, acknowledgement and socket in place of the parent's.
.Lsimee_child:
    mov x0, #1
    mov x1, #9
    mov x8, #167
    svc #0
    cbnz x0, 99f
    mov x0, #{NEW_ACK}
    mov x1, #{ACK_FD}
    mov x2, #0
    mov x8, #24
    svc #0
    cmp x0, #{ACK_FD}
    b.ne 99f
    mov x0, #{NEW_CONTROL}
    mov x1, #{CONTROL_FD}
    mov x2, #0
    mov x8, #24
    svc #0
    cmp x0, #{CONTROL_FD}
    b.ne 99f
    bl .Lsimee_map_channel
    mov x0, #{NEW_ACK}
    mov x8, #57
    svc #0
    mov x0, #{NEW_CONTROL}
    mov x8, #57
    svc #0
    mov x8, #178
    svc #0
    str w0, [x21, #{PID}]
    b .Lsimee_threads

    // Receives three descriptors. The message is written from registers each time; the kernel reads it as the call
    // starts, and a guest thread that changes it before that changes only where its own process's memory is written.
.Lsimee_receive:
    stp xzr, xzr, [x26]
    add x1, x26, #64
    mov x2, #1
    stp x1, x2, [x26, #16]
    add x1, x26, #128
    mov x2, #32
    stp x1, x2, [x26, #32]
    str xzr, [x26, #48]
    add x1, x26, #96
    mov x2, #1
    stp x1, x2, [x26, #64]
    mov x0, #{CONTROL_FD}
    mov x1, x26
    mov x2, #0
    mov x8, #212
    svc #0
    cmp x0, #1
    b.ne 99f
    ret

    // Maps the request page and the mailboxes from the channel that just arrived, and closes it.
.Lsimee_map_channel:
    mov x0, x20
    mov x1, #{SHARED_LEN}
    mov x2, #1
    mov x3, #0x11
    mov x4, #{NEW_CHANNEL}
    mov x5, #0
    mov x8, #222
    svc #0
    cmp x0, x20
    b.ne 99f
    mov x0, x21
    mov x1, #{SHARED_LEN}
    mov x2, #3
    mov x3, #0x11
    mov x4, #{NEW_CHANNEL}
    mov x5, #{SHARED_LEN}
    mov x8, #222
    svc #0
    cmp x0, x21
    b.ne 99f
    mov x0, #{NEW_CHANNEL}
    mov x8, #57
    svc #0
    cbnz x0, 99f
    ret

.Lsimee_mapper:
    mov x0, #1
    mov x1, #0
    add x2, x20, #{MAPPER_PROG}
    mov x8, #277
    svc #0
    cbnz x0, 99f
    mov w24, #0
    add x26, x20, #{MAPPER_SEQ}
    add x1, x20, #{ACK_OK}
    b 13f
8:  ldr x25, [x20, #{SPIN}]
9:  ldar w0, [x26]
    cmp w0, w24
    b.ne 11f
    cbz x25, 10f
    sub x25, x25, #1
    yield
    b 9b
10: mov x0, x26
    mov x1, #0
    mov w2, w24
    mov x3, #0
    mov x4, #0
    mov x5, #0
    mov x8, #98
    svc #0
    b 9b
11: mov w24, w0
    ldr x8, [x20, #{OP}]
    ldr x0, [x20, #{ADDR}]
    ldr x1, [x20, #{LEN}]
    ldr x2, [x20, #{PROT}]
    mov x3, #0x11
    mov x4, #{RAM_FD}
    ldr x5, [x20, #{OFFSET}]
    svc #0
    add x1, x20, #{ACK_OK}
    cmn x0, #4095
    b.lo 13f
    add x1, x20, #{ACK_FAIL}
13: mov x0, #{ACK_FD}
    mov x2, #8
    mov x8, #64
    svc #0
    cmp x0, #8
    b.eq 8b
99: brk #0x52
    b 99b

    // The signal handler: x0 the signal, x1 its siginfo, x2 the ucontext, on the thread's signal stack.
    .balign 16
    .global simee_stub_handler
    .hidden simee_stub_handler
simee_stub_handler:
    adr x10, simee_stub_start
    add x13, x10, #{REQUEST_PAGES}, lsl #12
    add x11, x10, #{STACK_PAGES}, lsl #12
    mov x12, sp
    sub x12, x12, x11
    lsr x12, x12, #{SLOT_SHIFT}
    ldr x14, [x13, #{VCPUS}]
    cmp x12, x14
    b.hs 99b
    add x20, x10, #{MAILBOX_PAGES}, lsl #12
    add x20, x20, x12, lsl #{MAILBOX_SHIFT}
    mov x19, x2
    // x0..x30, sp, pc and pstate, at offset 184 of the ucontext.
    add x3, x19, #184
    add x4, x20, #{REGS}
    mov x5, #34
1:  ldr x6, [x3], #8
    str x6, [x4], #8
    subs x5, x5, #1
    b.ne 1b
    mrs x6, tpidr_el0
    str x6, [x4]
    // The FP and SIMD record comes first in the context's reserved space, and is all of the vector state a thread
    // keeps. Any record after it (SVE, SME) is noted if it holds registers and then cut off, so that the return below
    // restores from the first alone and the kernel clears the rest: nothing of the thread that was here reaches the
    // next one.
    add x3, x19, #464
    ldr w6, [x3]
    movz w7, #0x8001
    movk w7, #0x4650, lsl #16
    cmp w6, w7
    b.ne 99b
    mov w9, #0
    add x4, x3, #528
    add x5, x3, #4096
20: cmp x4, x5
    b.hs 23f
    ldr w6, [x4]
    ldr w7, [x4, #4]
    cbz w6, 23f
    // Records that don't fit go elsewhere, and only live vector registers are that big.
    movz w8, #0x5401
    movk w8, #0x4558, lsl #16
    cmp w6, w8
    b.eq 22f
    movz w8, #0x4501
    movk w8, #0x5356, lsl #16
    cmp w6, w8
    b.eq 21f
    movz w8, #0x6345
    movk w8, #0x5436, lsl #16
    cmp w6, w8
    b.ne 24f
    // SVE and ZA records longer than their 16 byte header hold registers.
21: cmp w7, #16
    b.ls 24f
22: mov w9, #1
24: cmp w7, #8
    b.lo 23f
    add x4, x4, w7, uxtw
    b 20b
23: str xzr, [x3, #528]
    str w9, [x20, #{SVE}]
    // Registers a guest isn't told of that the frame doesn't carry: TPIDR2_EL0 and FPMR.
    ldr x6, [x13, #{FEATURES}]
    tbz x6, #0, 25f
    msr s3_3_c13_c0_5, xzr
25: tbz x6, #1, 26f
    msr s3_3_c4_c4_2, xzr
26:
    ldr x6, [x3, #8]
    str x6, [x20, #{FPSR}]
    add x3, x3, #16
    add x4, x20, #{VREGS}
    mov x5, #64
2:  ldr x6, [x3], #8
    str x6, [x4], #8
    subs x5, x5, #1
    b.ne 2b
    str w0, [x20, #{SIGNAL}]
    ldr w6, [x1, #8]
    str w6, [x20, #{CODE}]
    ldr x6, [x1, #16]
    str x6, [x20, #{ADDRESS}]
    ldr w6, [x1, #24]
    str w6, [x20, #{SYSCALL}]
    ldr w21, [x20]
    add w21, w21, #1
    stlr w21, [x20]
    dmb ish
    ldr w6, [x20, #{SLEEPING}]
    cbz w6, 3f
    mov x0, x20
    mov x1, #1
    mov x2, #1
    mov x3, #0
    mov x4, #0
    mov x5, #0
    mov x8, #98
    svc #0
    .global simee_stub_futex_wake
    .hidden simee_stub_futex_wake
simee_stub_futex_wake:
3:  add x22, x20, #{REPLY}
    ldr x25, [x13, #{SPIN}]
4:  ldar w6, [x22]
    cmp w6, w21
    b.eq 6f
    cbz x25, 5f
    sub x25, x25, #1
    yield
    b 4b
5:  mov x0, x22
    mov x1, #0
    mov w2, w6
    mov x3, #0
    mov x4, #0
    mov x5, #0
    mov x8, #98
    svc #0
    .global simee_stub_futex_wait
    .hidden simee_stub_futex_wait
simee_stub_futex_wait:
    b 4b
6:  add x3, x19, #184
    add x4, x20, #{REGS}
    mov x5, #34
7:  ldr x6, [x4], #8
    str x6, [x3], #8
    subs x5, x5, #1
    b.ne 7b
    ldr x6, [x4]
    msr tpidr_el0, x6
    add x3, x19, #464
    ldr x6, [x20, #{FPSR}]
    str x6, [x3, #8]
    add x3, x3, #16
    add x4, x20, #{VREGS}
    mov x5, #64
8:  ldr x6, [x4], #8
    str x6, [x3], #8
    subs x5, x5, #1
    b.ne 8b
    ret

    .balign 16
    .global simee_stub_restorer
    .hidden simee_stub_restorer
simee_stub_restorer:
    mov x8, #139
    svc #0
    .global simee_stub_sigreturn
    .hidden simee_stub_sigreturn
simee_stub_sigreturn:
    brk #0x53
    .global simee_stub_end
    .hidden simee_stub_end
simee_stub_end:

    // Guest payloads, each position independent and ending in a system call.
    .balign 4096
    .global simee_guest_start
    .hidden simee_guest_start
simee_guest_start:
    // One system call with the registers as they are.
    .global simee_guest_svc
    .hidden simee_guest_svc
simee_guest_svc:
    svc #0
    b simee_guest_svc
    // Store x1 at x0, then report.
    .global simee_guest_store
    .hidden simee_guest_store
simee_guest_store:
    str x1, [x0]
    svc #0
    b simee_guest_store
    // Load from x0 to x1, then report.
    .global simee_guest_load
    .hidden simee_guest_load
simee_guest_load:
    ldr x1, [x0]
    svc #0
    b simee_guest_load
    // getppid x19 times, stopping at an answer other than x20, then report.
    .global simee_guest_calls
    .hidden simee_guest_calls
simee_guest_calls:
    mov x8, #173
    svc #0
    cmp x0, x20
    b.ne 1f
    subs x19, x19, #1
    b.ne simee_guest_calls
1:  mov x8, #94
    svc #0
    // Load a byte of each of x19 pages of x21 bytes from x0, then report.
    .global simee_guest_touch
    .hidden simee_guest_touch
simee_guest_touch:
    ldrb w2, [x0]
    add x0, x0, x21
    subs x19, x19, #1
    b.ne simee_guest_touch
    mov x8, #94
    svc #0
    .global simee_guest_spin
    .hidden simee_guest_spin
simee_guest_spin:
    b simee_guest_spin
    // Sign x17 with the key of this process and the modifier in x16, then report.
    .global simee_guest_sign
    .hidden simee_guest_sign
simee_guest_sign:
    hint #8
    svc #0
    // Load V0 to V31 from x0 and FPSR from x1, then trap.
    .global simee_guest_vectors_load
    .hidden simee_guest_vectors_load
simee_guest_vectors_load:
    .irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    ldr q\n, [x0, #(\n*16)]
    .endr
    msr fpsr, x1
    brk #1
    // Store V0 to V31 at x0 and FPSR in x1, then trap.
    .global simee_guest_vectors_store
    .hidden simee_guest_vectors_store
simee_guest_vectors_store:
    .irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    str q\n, [x0, #(\n*16)]
    .endr
    mrs x1, fpsr
    brk #2
    .arch_extension sve
    // Fill every SVE register, predicate and the first-fault register, then trap (a system call would discard them).
    .global simee_guest_sve_fill
    .hidden simee_guest_sve_fill
simee_guest_sve_fill:
    .irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15
    ptrue p\n\().b
    .endr
    wrffr p0.b
    .irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    dup z\n\().b, #0x5a
    .endr
    brk #3
    // Store the predicates and then the first-fault register at x0, the SVE registers at x1, then trap.
    .global simee_guest_sve_store
    .hidden simee_guest_sve_store
simee_guest_sve_store:
    .irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15
    str p\n, [x0, #\n, mul vl]
    .endr
    rdffr p0.b
    str p0, [x0, #16, mul vl]
    .irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    str z\n, [x1, #\n, mul vl]
    .endr
    brk #4
    .arch_extension nosve
    .global simee_guest_end
    .hidden simee_guest_end
simee_guest_end:
    .popsection
    "#,
    REQUEST_PAGES = const layout::REQUEST >> 12,
    MAILBOX_PAGES = const layout::MAILBOXES >> 12,
    STACK_PAGES = const layout::STACKS >> 12,
    FORK_PAGES = const layout::FORK_PAGE >> 12,
    CONTROL_FD = const layout::fd::CONTROL,
    RAM_FD = const layout::fd::RAM,
    ACK_FD = const layout::fd::ACK,
    NEW_CHANNEL = const layout::fd::NEW_CHANNEL,
    NEW_ACK = const layout::fd::NEW_ACK,
    NEW_CONTROL = const layout::fd::NEW_CONTROL,
    THREAD_FLAGS = const layout::CLONE_THREAD_FLAGS,
    FORK_FLAGS = const layout::CLONE_FORK_FLAGS,
    GAP_PAGES = const layout::STACK_GAP >> 12,
    SHARED_LEN = const layout::SHARED_LEN,
    STACK_LEN = const layout::STACK_LEN,
    SLOT_SHIFT = const layout::SLOT_SHIFT,
    MAILBOX_SHIFT = const layout::MAILBOX_SHIFT,
    REGION = const layout::REGION,
    VCPUS = const request::VCPUS,
    TASK_TOP = const request::TASK_TOP,
    SPIN = const request::SPIN,
    FEATURES = const request::FEATURES,
    NO_SIGNALS = const request::NO_SIGNALS,
    MAPPER_SEQ = const request::MAPPER_SEQ,
    OP = const request::OP,
    ADDR = const request::ADDR,
    LEN = const request::LEN,
    PROT = const request::PROT,
    OFFSET = const request::OFFSET,
    ACK_OK = const request::ACK_OK,
    ACK_FAIL = const request::ACK_FAIL,
    ALL_SIGNALS = const request::ALL_SIGNALS,
    SIGACTION = const request::SIGACTION,
    GUEST_PROG = const request::GUEST_PROG,
    MAPPER_PROG = const request::MAPPER_PROG,
    FORKER_PROG = const request::FORKER_PROG,
    SIGSTACKS = const request::SIGSTACKS,
    TID = const mailbox::TID,
    SLEEPING = const mailbox::SLEEPING,
    REPLY = const mailbox::REPLY,
    SIGNAL = const mailbox::SIGNAL,
    CODE = const mailbox::CODE,
    ADDRESS = const mailbox::ADDRESS,
    SYSCALL = const mailbox::SYSCALL,
    REGS = const mailbox::REGS,
    FPSR = const mailbox::FPSR,
    VREGS = const mailbox::VREGS,
    PID = const mailbox::PID,
    SVE = const mailbox::SVE,
);

macro_rules! labels {
    ($($name:ident),*) => {
        // SAFETY: labels of the assembly above; only their addresses and the bytes between them are used.
        unsafe extern "C" {
            $(static $name: u8;)*
        }
    };
}

labels!(
    simee_stub_start,
    simee_stub_handler,
    simee_stub_futex_wake,
    simee_stub_futex_wait,
    simee_stub_restorer,
    simee_stub_sigreturn,
    simee_stub_end,
    simee_guest_start,
    simee_guest_svc,
    simee_guest_store,
    simee_guest_load,
    simee_guest_calls,
    simee_guest_touch,
    simee_guest_spin,
    simee_guest_sign,
    simee_guest_vectors_load,
    simee_guest_vectors_store,
    simee_guest_sve_fill,
    simee_guest_sve_store,
    simee_guest_end
);

/// Where a label is from another, both of the assembly above.
macro_rules! offset {
    ($from:ident, $to:ident) => {
        (&raw const $to) as u64 - (&raw const $from) as u64
    };
}

fn between(from: *const u8, len: u64) -> &'static [u8] {
    // SAFETY: the bytes between two labels of one section of this program's code.
    unsafe { std::slice::from_raw_parts(from, len as usize) }
}

/// The stub's code.
pub fn stub_code() -> &'static [u8] {
    between(&raw const simee_stub_start, offset!(simee_stub_start, simee_stub_end))
}

/// Offsets in the stub's code of the handler and the restorer.
pub fn handler() -> (u64, u64) {
    (offset!(simee_stub_start, simee_stub_handler), offset!(simee_stub_start, simee_stub_restorer))
}

pub fn sites() -> crate::filter::Sites {
    crate::filter::Sites {
        sigreturn: offset!(simee_stub_start, simee_stub_sigreturn),
        futex_wake: offset!(simee_stub_start, simee_stub_futex_wake),
        futex_wait: offset!(simee_stub_start, simee_stub_futex_wait),
    }
}

/// The offsets of every `svc` in the stub's code.
pub fn svcs() -> Vec<u64> {
    stub_code()
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, w)| u32::from_le_bytes(**w) & 0xffe0_001f == 0xd400_0001)
        .map(|(i, _)| i as u64 * 4)
        .collect()
}

#[derive(Clone, Copy, Debug)]
pub enum Payload {
    Svc,
    Store,
    Load,
    Calls,
    Touch,
    Spin,
    Sign,
    VectorsLoad,
    VectorsStore,
    SveFill,
    SveStore,
}

/// The payloads' code, and where one starts in it.
pub fn payloads() -> &'static [u8] {
    between(&raw const simee_guest_start, offset!(simee_guest_start, simee_guest_end))
}

pub fn payload(p: Payload) -> u64 {
    match p {
        Payload::Svc => offset!(simee_guest_start, simee_guest_svc),
        Payload::Store => offset!(simee_guest_start, simee_guest_store),
        Payload::Load => offset!(simee_guest_start, simee_guest_load),
        Payload::Calls => offset!(simee_guest_start, simee_guest_calls),
        Payload::Touch => offset!(simee_guest_start, simee_guest_touch),
        Payload::Spin => offset!(simee_guest_start, simee_guest_spin),
        Payload::Sign => offset!(simee_guest_start, simee_guest_sign),
        Payload::VectorsLoad => offset!(simee_guest_start, simee_guest_vectors_load),
        Payload::VectorsStore => offset!(simee_guest_start, simee_guest_vectors_store),
        Payload::SveFill => offset!(simee_guest_start, simee_guest_sve_fill),
        Payload::SveStore => offset!(simee_guest_start, simee_guest_sve_store),
    }
}
