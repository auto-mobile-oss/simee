//! `sigsetjmp`, `siglongjmp` and the `setjmp` family as bionic's x86-64 `setjmp.S` and `setjmp_cookie.cpp` have them
//! (Android 16). A `jmp_buf` of Android is 11 words and a `sigjmp_buf` 12, and glibc's is larger: glibc's is never
//! written into one. The buffer is bionic's own layout, which only these two functions read:
//!
//! | word | what |
//! |---|---|
//! | 0 to 5 | `rbx`, `rbp`, `r12` to `r15` |
//! | 6, 7 | the stack pointer and the return address |
//! | 8 | the cookie, and in its lowest bit whether the signal mask was saved |
//! | 9 | the signal mask, bionic's one word |
//! | 10 | the checksum of words 0 to 7 |
//!
//! Words 0 to 7 are exclusive-ored with the cookie, a number made at random once per process. A buffer whose checksum
//! or cookie is not the one that `sigsetjmp` wrote ends the run, as bionic's fatal does.
//!
//! The two entries are written in assembly, because `sigsetjmp` returns twice, which no Rust function may. Each calls a
//! Rust function that does the signal mask and the checks, and nothing of Rust is ever live across the jump. Not done:
//! the shadow stack of a CPU with CET on (glibc's own `longjmp` unwinds it, and nothing here does).

use std::ffi::c_int;
use std::sync::OnceLock;

use super::signal;
use crate::sys;

/// The cookie of this process, its lowest bit clear.
fn cookie() -> u64 {
    static COOKIE: OnceLock<u64> = OnceLock::new();
    *COOKIE.get_or_init(|| {
        use std::hash::{BuildHasher, Hasher};
        std::collections::hash_map::RandomState::new().build_hasher().finish() & !1
    })
}

fn fatal(what: &str) -> ! {
    say!("{what}");
    sys::end()
}

/// The checksum of the registers' words.
unsafe fn checksum(env: *const u64) -> u64 {
    // SAFETY: the buffer is 12 words.
    (0..8).fold(0, |all, i| all ^ unsafe { env.add(i).read() })
}

/// Records the cookie and the mask if it is asked for, and answers the cookie for the assembly to mangle with.
extern "C" fn prepare(env: *mut u64, save: c_int) -> u64 {
    if save & !1 != 0 {
        fatal(&format!("unexpected sigflag value: {save}"));
    }
    let word = cookie() | save as u64;
    // SAFETY: the caller's `sigjmp_buf`, of 12 words.
    unsafe {
        env.add(8).write(word);
        if save == 1 {
            // SIG_BLOCK, which with no new set only reads the mask.
            signal::sigprocmask(0, std::ptr::null(), env.add(9));
        }
    }
    cookie()
}

/// Checks the buffer, puts the mask back if it was saved, and answers the cookie to unmangle with.
extern "C" fn check(env: *mut u64) -> u64 {
    // SAFETY: the caller's `sigjmp_buf`, which `sigsetjmp` wrote.
    unsafe {
        if checksum(env) != env.add(10).read() {
            fatal("setjmp checksum mismatch");
        }
        let word = env.add(8).read();
        if word & !1 != cookie() {
            fatal("setjmp cookie mismatch");
        }
        if word & 1 == 1 {
            // SIG_SETMASK.
            signal::sigprocmask(2, env.add(9), std::ptr::null_mut());
        }
        word & !1
    }
}

/// `int sigsetjmp(sigjmp_buf env, int save_signal_mask)`.
#[unsafe(naked)]
pub extern "C" fn sigsetjmp() {
    std::arch::naked_asm!(
        "push rdi",
        "call {prepare}",
        "pop rdi",
        "mov r11, [rsp]",
        "mov [rdi], rbx", "xor [rdi], rax",
        "mov [rdi + 8], rbp", "xor [rdi + 8], rax",
        "mov [rdi + 16], r12", "xor [rdi + 16], rax",
        "mov [rdi + 24], r13", "xor [rdi + 24], rax",
        "mov [rdi + 32], r14", "xor [rdi + 32], rax",
        "mov [rdi + 40], r15", "xor [rdi + 40], rax",
        "mov [rdi + 48], rsp", "xor [rdi + 48], rax",
        "mov [rdi + 56], r11", "xor [rdi + 56], rax",
        "xor rdx, rdx",
        "xor rdx, [rdi]", "xor rdx, [rdi + 8]", "xor rdx, [rdi + 16]", "xor rdx, [rdi + 24]",
        "xor rdx, [rdi + 32]", "xor rdx, [rdi + 40]", "xor rdx, [rdi + 48]", "xor rdx, [rdi + 56]",
        "mov [rdi + 80], rdx",
        "xor eax, eax",
        "ret",
        prepare = sym prepare,
    )
}

/// `void siglongjmp(sigjmp_buf env, int value)`: `sigsetjmp` returns again, with `value`, or 1 for 0.
#[unsafe(naked)]
pub extern "C" fn siglongjmp() {
    std::arch::naked_asm!(
        "sub rsp, 8",
        "mov r12, rdi",
        "mov r13d, esi",
        "call {check}",
        "mov rcx, rax",
        "mov eax, r13d",
        "test eax, eax",
        "jnz 2f",
        "mov eax, 1",
        "2:",
        "mov rbx, [r12]", "xor rbx, rcx",
        "mov rbp, [r12 + 8]", "xor rbp, rcx",
        "mov r14, [r12 + 32]", "xor r14, rcx",
        "mov r15, [r12 + 40]", "xor r15, rcx",
        "mov r11, [r12 + 56]", "xor r11, rcx",
        "mov rsp, [r12 + 48]", "xor rsp, rcx",
        "mov r13, [r12 + 24]", "xor r13, rcx",
        "mov r12, [r12 + 16]", "xor r12, rcx",
        "mov [rsp], r11",
        "ret",
        check = sym check,
    )
}

/// `setjmp`: `sigsetjmp` with the mask saved.
#[unsafe(naked)]
pub extern "C" fn setjmp() {
    std::arch::naked_asm!("mov esi, 1", "jmp {set}", set = sym sigsetjmp)
}

/// `_setjmp`: `sigsetjmp` with no mask.
#[unsafe(naked)]
pub extern "C" fn _setjmp() {
    std::arch::naked_asm!("xor esi, esi", "jmp {set}", set = sym sigsetjmp)
}

/// `longjmp` and `_longjmp`: `siglongjmp`.
#[unsafe(naked)]
pub extern "C" fn longjmp() {
    std::arch::naked_asm!("jmp {long}", long = sym siglongjmp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cookie_has_its_lowest_bit_free_for_the_mask_flag() {
        assert_eq!(cookie() & 1, 0);
        assert_eq!(cookie(), cookie());
    }
}
