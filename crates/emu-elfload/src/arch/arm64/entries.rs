//! What a library's entries into the loader look like in arm64 assembly: the functions that keep every register, take
//! variable arguments, tell who called, or enter a registered native. Each is a macro that writes the entry for a
//! function of the caller's, and the code around it never sees a register.

/// A function that calls `$with` and changes no register but those `$with` writes back: it gets the address of x0 to x17
/// as they were.
macro_rules! keeping_registers {
    ($(#[$doc:meta])* $visible:vis $name:ident, $with:ident) => {
        $(#[$doc])*
        #[unsafe(naked)]
        $visible extern "C" fn $name() {
            ::std::arch::naked_asm!(
                "sub sp, sp, #720",
                "stp x0, x1, [sp]", "stp x2, x3, [sp, #16]", "stp x4, x5, [sp, #32]", "stp x6, x7, [sp, #48]",
                "stp x8, x9, [sp, #64]", "stp x10, x11, [sp, #80]", "stp x12, x13, [sp, #96]", "stp x14, x15, [sp, #112]",
                "stp x16, x17, [sp, #128]", "stp x29, x30, [sp, #144]",
                "mrs x0, nzcv", "str x0, [sp, #160]",
                "stp q0, q1, [sp, #176]", "stp q2, q3, [sp, #208]", "stp q4, q5, [sp, #240]", "stp q6, q7, [sp, #272]",
                "stp q8, q9, [sp, #304]", "stp q10, q11, [sp, #336]", "stp q12, q13, [sp, #368]", "stp q14, q15, [sp, #400]",
                "stp q16, q17, [sp, #432]", "stp q18, q19, [sp, #464]", "stp q20, q21, [sp, #496]", "stp q22, q23, [sp, #528]",
                "stp q24, q25, [sp, #560]", "stp q26, q27, [sp, #592]", "stp q28, q29, [sp, #624]", "stp q30, q31, [sp, #656]",
                "add x29, sp, #144",
                "mov x0, sp",
                "bl {with}",
                "ldp q0, q1, [sp, #176]", "ldp q2, q3, [sp, #208]", "ldp q4, q5, [sp, #240]", "ldp q6, q7, [sp, #272]",
                "ldp q8, q9, [sp, #304]", "ldp q10, q11, [sp, #336]", "ldp q12, q13, [sp, #368]", "ldp q14, q15, [sp, #400]",
                "ldp q16, q17, [sp, #432]", "ldp q18, q19, [sp, #464]", "ldp q20, q21, [sp, #496]", "ldp q22, q23, [sp, #528]",
                "ldp q24, q25, [sp, #560]", "ldp q26, q27, [sp, #592]", "ldp q28, q29, [sp, #624]", "ldp q30, q31, [sp, #656]",
                "ldr x0, [sp, #160]", "msr nzcv, x0",
                "ldp x29, x30, [sp, #144]", "ldp x16, x17, [sp, #128]",
                "ldp x14, x15, [sp, #112]", "ldp x12, x13, [sp, #96]", "ldp x10, x11, [sp, #80]", "ldp x8, x9, [sp, #64]",
                "ldp x6, x7, [sp, #48]", "ldp x4, x5, [sp, #32]", "ldp x2, x3, [sp, #16]", "ldp x0, x1, [sp]",
                "add sp, sp, #720",
                "ret",
                with = sym $with,
            )
        }
    };
}
pub(crate) use keeping_registers;

/// A function with variable arguments: `$with` gets them all.
macro_rules! variadic {
    ($($name:ident, $with:ident;)*) => { $(
        #[unsafe(naked)]
        pub extern "C" fn $name() {
            ::std::arch::naked_asm!(
                "adrp x16, {with}@PAGE", "add x16, x16, {with}@PAGEOFF", "b {all}",
                with = sym $with, all = sym $crate::arch::arm64::calls::variable,
            )
        }
    )* };
}
pub(crate) use variadic;

/// A function that is told where it returns to: it puts x30 in x`$register` and goes on to `$with`, which takes that
/// as one more argument.
macro_rules! caller_address {
    ($(#[$doc:meta])* $visible:vis $name:ident, $with:ident, $register:literal) => {
        $(#[$doc])*
        #[unsafe(naked)]
        $visible extern "C" fn $name() {
            ::std::arch::naked_asm!(concat!("mov x", $register, ", x30"), "b {f}", f = sym $with)
        }
    };
}
pub(crate) use caller_address;

/// A registered native's entry: x16 is the library's function, x17 the library, and `$guest` takes the place of the
/// library's first argument.
macro_rules! native_entry {
    ($(#[$doc:meta])* $name:ident, $guest:ident) => {
        $(#[$doc])*
        #[unsafe(naked)]
        extern "C" fn $name() {
            ::std::arch::naked_asm!(
        "stp x29, x30, [sp, #-160]!", "mov x29, sp",
        "stp x1, x2, [sp, #16]", "stp x3, x4, [sp, #32]", "stp x5, x6, [sp, #48]", "stp x7, x16, [sp, #64]",
        "stp d0, d1, [sp, #80]", "stp d2, d3, [sp, #96]", "stp d4, d5, [sp, #112]", "stp d6, d7, [sp, #128]",
        "mov x1, x17",
        "bl {guest}",
        "ldp d6, d7, [sp, #128]", "ldp d4, d5, [sp, #112]", "ldp d2, d3, [sp, #96]", "ldp d0, d1, [sp, #80]",
        "ldp x7, x16, [sp, #64]", "ldp x5, x6, [sp, #48]", "ldp x3, x4, [sp, #32]", "ldp x1, x2, [sp, #16]",
        "ldp x29, x30, [sp], #160",
        "br x16",
        guest = sym $guest,
            )
        }
    };
}
pub(crate) use native_entry;
