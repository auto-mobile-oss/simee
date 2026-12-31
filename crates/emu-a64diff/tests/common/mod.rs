//! What the comparisons share: the seed, the random numbers, a page of the host's own code, the
//! guest's memory and which features the host has.
//!
//! `A64DIFF_SEED` sets the cases and `A64DIFF_ROUNDS` how many; every test prints both, and a
//! failure comes back with the same two on a CPU with the same features.
#![allow(dead_code)]

use std::cell::Cell;
use std::ffi::{c_int, c_void};

pub mod executor;

use emu_a64dec::Feature;

#[allow(unused_imports)]
pub use simee_emu_a64diff::{BASE, CODE, DATA, Guest, MEMORY, Random, TABLE, run_of};

/// Which optional features the host has.
pub fn host_has(feature: Feature) -> bool {
    use std::arch::is_aarch64_feature_detected as has;
    match feature {
        Feature::Base => true,
        Feature::Simd => has!("asimd"),
        Feature::Fp16 => has!("fp16"),
        Feature::Crc32 => has!("crc"),
        Feature::Lse => has!("lse"),
        Feature::Lrcpc => has!("rcpc"),
        Feature::Lrcpc2 => has!("rcpc2"),
        Feature::Sb => has!("sb"),
        Feature::Aes => has!("aes"),
        Feature::Pmull => has!("pmull"),
        // One flag for SHA-1 and SHA-256, one for SHA-512 and SHA-3, one for SM3 and SM4.
        Feature::Sha1 | Feature::Sha256 => has!("sha2"),
        Feature::Sha512 | Feature::Sha3 => has!("sha3"),
        Feature::Sm3 | Feature::Sm4 => has!("sm4"),
        Feature::Rdm => has!("rdm"),
        Feature::DotProd => has!("dotprod"),
        Feature::Fhm => has!("fhm"),
        Feature::Fcma => has!("fcma"),
        Feature::Jscvt => has!("jsconv"),
        Feature::Frintts => has!("frintts"),
        Feature::I8mm => has!("i8mm"),
        Feature::Bf16 => has!("bf16"),
        // Not offered to a guest, so undefined in the interpreter whatever the host has.
        Feature::Lor | Feature::FlagM | Feature::FlagM2 | Feature::PAuth => false,
    }
}

// Set when the host refused the instruction: undefined, or a trap. The signal comes on the thread
// that ran the instruction, and tests run beside each other.
thread_local! {
    static REFUSED: Cell<bool> = const { Cell::new(false) };
}

/// Whether the host has refused an instruction since the last call.
pub fn take_refused() -> bool {
    REFUSED.replace(false)
}

/// Steps over an instruction the host doesn't run.
extern "C" fn skip(_: c_int, _: *mut libc::siginfo_t, context: *mut c_void) {
    REFUSED.set(true);
    let context = context.cast::<libc::ucontext_t>();
    // SAFETY: the kernel hands the handler the interrupted thread's `ucontext_t`.
    #[cfg(target_os = "macos")]
    unsafe {
        (*(*context).uc_mcontext).__ss.__pc += 4;
    }
    // SAFETY: as above.
    #[cfg(not(target_os = "macos"))]
    unsafe {
        (*context).uc_mcontext.pc += 4;
    }
}

pub fn catch_undefined() {
    // SAFETY: an all-zero `sigaction` is a valid one, filled in below; the handler only stores a
    // flag and moves the saved PC, and only `Code` makes this process execute a word the CPU may
    // refuse.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = skip as extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) as usize;
        action.sa_flags = libc::SA_SIGINFO;
        assert_eq!(libc::sigaction(libc::SIGILL, &action, std::ptr::null_mut()), 0);
    }
}

pub const PAGE: usize = 0x4000;

/// Pages of code this thread writes and runs.
pub struct Code(*mut u32);

impl Drop for Code {
    fn drop(&mut self) {
        // SAFETY: the mapping `new` made, unmapped once.
        unsafe { libc::munmap(self.0.cast(), PAGE) };
    }
}

impl Code {
    pub fn new() -> Code {
        #[cfg(target_os = "macos")]
        let jit = libc::MAP_JIT;
        #[cfg(not(target_os = "macos"))]
        let jit = 0;
        let protection = libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC;
        // SAFETY: a new private anonymous mapping.
        let page = unsafe { libc::mmap(std::ptr::null_mut(), PAGE, protection, libc::MAP_PRIVATE | libc::MAP_ANON | jit, -1, 0) };
        assert!(page != libc::MAP_FAILED, "mmap of a page of code");
        Code(page.cast())
    }

    /// The address of word `index`.
    pub fn address(&self, index: usize) -> u64 {
        assert!(index < PAGE / 4);
        self.0 as u64 + index as u64 * 4
    }

    /// Writes `words` from word `at` on.
    pub fn set(&mut self, at: usize, words: &[u32]) {
        assert!(at + words.len() <= PAGE / 4);
        // SAFETY: the words are inside the page, which this thread may write between the two calls.
        unsafe {
            #[cfg(target_os = "macos")]
            libc::pthread_jit_write_protect_np(0);
            std::ptr::copy_nonoverlapping(words.as_ptr(), self.0.add(at), words.len());
            #[cfg(target_os = "macos")]
            libc::pthread_jit_write_protect_np(1);
        }
        for index in at..at + words.len() {
            let address = self.address(index);
            // SAFETY: cleaning a word of this mapping to the point of unification and dropping what
            // the instruction cache holds of it changes no memory.
            unsafe { core::arch::asm!("dc cvau, {a}", "dsb ish", "ic ivau, {a}", "dsb ish", "isb", a = in(reg) address, options(nostack)) };
        }
    }

    /// The word at `index`.
    pub fn word(&self, index: usize) -> u32 {
        assert!(index < PAGE / 4);
        // SAFETY: inside the mapping, which is readable.
        unsafe { self.0.add(index).read() }
    }
}

/// The host's copy of the memory, random and page aligned as the guest's is at [`DATA`], which
/// `DC ZVA` needs: it aligns the address it is given. Never unmapped.
pub fn host_memory(random: &mut Random) -> &'static mut [u8] {
    let protection = libc::PROT_READ | libc::PROT_WRITE;
    // SAFETY: a new private anonymous mapping.
    let at = unsafe { libc::mmap(std::ptr::null_mut(), MEMORY, protection, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0) };
    assert!(at != libc::MAP_FAILED, "mmap of the memory");
    // SAFETY: `MEMORY` bytes mapped above, zeroed, that only this slice reaches.
    let memory = unsafe { std::slice::from_raw_parts_mut(at.cast::<u8>(), MEMORY) };
    memory.fill_with(|| random.next() as u8);
    memory
}
