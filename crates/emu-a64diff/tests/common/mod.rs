//! What the comparisons share: the seed, the random numbers, a page of the host's own code, the
//! guest's memory and which features the host has.
//!
//! `A64DIFF_SEED` sets the cases and `A64DIFF_ROUNDS` how many; every test prints both, and a
//! failure comes back with the same two on a CPU with the same features.
#![allow(dead_code)]

use std::cell::Cell;
use std::ffi::{c_int, c_void};

use emu_a64dec::Feature;
use emu_a64interp::Env;

pub const MEMORY: usize = 0x4_0000;
/// Where X1, the base of the loads and stores, points into the memory.
pub const BASE: usize = 0x2_0000;
/// The translation table and the memory, at guest addresses.
pub const TABLE: u64 = 0x20_0000;
pub const DATA: u64 = 0x10_0000;
/// Where the code is, for the interpreter.
pub const CODE: u64 = 0x1000;

pub fn setting(name: &str, default: u64) -> u64 {
    match std::env::var(name) {
        Ok(v) if !v.is_empty() => v.parse().unwrap_or_else(|_| panic!("{name}={v} is not a number")),
        _ => default,
    }
}

/// The seed and the rounds, printed so that a failure can be run again.
pub fn run_of(test: &str, rounds: u64) -> (u64, u64) {
    let (seed, rounds) = (setting("A64DIFF_SEED", 0x6230), setting("A64DIFF_ROUNDS", rounds));
    println!("{test}: A64DIFF_SEED={seed} A64DIFF_ROUNDS={rounds}");
    (seed, rounds)
}

/// SplitMix64.
pub struct Random(pub u64);

impl Random {
    /// A stream of its own for `name`, so that one group's cases don't depend on the others.
    pub fn of(seed: u64, name: &str) -> Random {
        // FNV-1a.
        let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
        Random(Random(seed).next() ^ hash)
    }

    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// An integer, the values at the edges often.
    pub fn value(&mut self) -> u64 {
        const EDGES: [u64; 8] = [0, 1, u64::MAX, 1 << 63, i64::MAX as u64, 0x8000_0000, 0xffff_ffff, 63];
        match self.below(4) {
            0 => EDGES[self.below(8) as usize],
            _ => self.next(),
        }
    }
}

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

/// The guest: `words` at [`CODE`] or what [`Guest::code`] covers, the memory at [`DATA`], and a
/// translation table that maps the first gigabyte to itself as Normal memory that EL0 may use.
pub struct Guest {
    /// The guest address of `words[0]`.
    pub code: u64,
    pub words: Vec<u32>,
    pub memory: Vec<u8>,
}

impl Guest {
    pub fn new(memory: Vec<u8>) -> Guest {
        Guest { code: CODE, words: Vec::new(), memory }
    }

    fn range(&self, address: u64, len: usize) -> Option<std::ops::Range<usize>> {
        let start = usize::try_from(address.checked_sub(DATA)?).ok()?;
        (start + len <= self.memory.len()).then(|| start..start + len)
    }
}

impl Env for Guest {
    fn read(&mut self, address: u64, into: &mut [u8]) -> bool {
        if address == TABLE && into.len() == 8 {
            // A block: valid, attribute 0, read and write at EL0, the access flag.
            into.copy_from_slice(&0x441u64.to_le_bytes());
        } else if let Some(range) = self.range(address, into.len()) {
            into.copy_from_slice(&self.memory[range]);
        } else {
            for (i, byte) in into.iter_mut().enumerate() {
                let Some(offset) = (address + i as u64).checked_sub(self.code) else { return false };
                let Some(word) = self.words.get(offset as usize / 4) else { return false };
                *byte = word.to_le_bytes()[offset as usize % 4];
            }
        }
        true
    }
    fn write(&mut self, address: u64, from: &[u8]) -> bool {
        let Some(range) = self.range(address, from.len()) else { return false };
        self.memory[range].copy_from_slice(from);
        true
    }
    fn compare_exchange(&mut self, address: u64, size: u8, current: u128, new: u128) -> Option<bool> {
        let range = self.range(address, usize::from(size))?;
        let held = &mut self.memory[range];
        let same = held[..] == current.to_le_bytes()[..held.len()];
        if same {
            held.copy_from_slice(&new.to_le_bytes()[..held.len()]);
        }
        Some(same)
    }
    fn read_register(&mut self, _: u16) -> Option<u64> {
        None
    }
    fn write_register(&mut self, _: u16, _: u64) -> bool {
        false
    }
}
