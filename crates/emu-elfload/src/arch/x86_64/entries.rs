//! What a library's entries into the loader look like in x86-64 assembly: the functions that take variable arguments,
//! tell who called, or enter a registered native. Each is a macro that writes the entry for a function of the caller's,
//! as `arm64::entries` does. There is no `keeping_registers`: nothing of a library's code is rewritten here, so no
//! instruction needs the loader to run while every register is live.

/// A function with variable arguments: `$with` gets them all, as [`calls::variable`](super::calls::variable) says.
macro_rules! variadic {
    ($($name:ident, $with:ident;)*) => { $(
        #[unsafe(naked)]
        pub extern "C" fn $name() {
            ::std::arch::naked_asm!(
                "lea r10, [rip + {with}]", "jmp {all}",
                with = sym $with, all = sym $crate::arch::x86_64::calls::variable,
            )
        }
    )* };
}
pub(crate) use variadic;

/// A function that is told where it returns to: it puts that in the argument with the number `$argument` (from 0:
/// 2 is rdx, 3 is rcx) and goes on to `$with`.
macro_rules! caller_address {
    ($(#[$doc:meta])* $visible:vis $name:ident, $with:ident, 2) => {
        $crate::arch::caller_address!(@ $(#[$doc])* $visible $name, $with, "rdx");
    };
    ($(#[$doc:meta])* $visible:vis $name:ident, $with:ident, 3) => {
        $crate::arch::caller_address!(@ $(#[$doc])* $visible $name, $with, "rcx");
    };
    (@ $(#[$doc:meta])* $visible:vis $name:ident, $with:ident, $register:literal) => {
        $(#[$doc])*
        #[unsafe(naked)]
        $visible extern "C" fn $name() {
            ::std::arch::naked_asm!(concat!("mov ", $register, ", [rsp]"), "jmp {f}", f = sym $with)
        }
    };
}
pub(crate) use caller_address;

/// A registered native's entry: r10 is the library's function, r11 the library, and `$guest` takes the place of the
/// library's first argument, given ART's environment and the library.
macro_rules! native_entry {
    ($(#[$doc:meta])* $name:ident, $guest:ident) => {
        $(#[$doc])*
        #[unsafe(naked)]
        extern "C" fn $name() {
            ::std::arch::naked_asm!(
                "push rbp",
                "mov rbp, rsp",
                "sub rsp, 176",
                "mov [rsp], rsi", "mov [rsp + 8], rdx", "mov [rsp + 16], rcx", "mov [rsp + 24], r8", "mov [rsp + 32], r9",
                "mov [rsp + 40], r10",
                "movaps [rsp + 48], xmm0", "movaps [rsp + 64], xmm1", "movaps [rsp + 80], xmm2", "movaps [rsp + 96], xmm3",
                "movaps [rsp + 112], xmm4", "movaps [rsp + 128], xmm5", "movaps [rsp + 144], xmm6", "movaps [rsp + 160], xmm7",
                "mov rsi, r11",
                "call {guest}",
                "mov rdi, rax",
                "mov rsi, [rsp]", "mov rdx, [rsp + 8]", "mov rcx, [rsp + 16]", "mov r8, [rsp + 24]", "mov r9, [rsp + 32]",
                "mov r10, [rsp + 40]",
                "movaps xmm0, [rsp + 48]", "movaps xmm1, [rsp + 64]", "movaps xmm2, [rsp + 80]", "movaps xmm3, [rsp + 96]",
                "movaps xmm4, [rsp + 112]", "movaps xmm5, [rsp + 128]", "movaps xmm6, [rsp + 144]", "movaps xmm7, [rsp + 160]",
                "leave",
                "jmp r10",
                guest = sym $guest,
            )
        }
    };
}
pub(crate) use native_entry;
