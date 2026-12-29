//! The arm64 instructions a loader writes and replaces.

/// `b`, before its 26-bit distance in words: 5 in the top 6 bits.
const B: u32 = 0x1400_0000;
/// How many distances 26 bits hold.
const DISTANCES: u32 = 0x400_0000;
/// `mrs x0, TPIDR_EL0`: the register is the last 5 bits.
const READ: u32 = 0xd53b_d040;
/// `mrs x0, CTR_EL0`: the register is the last 5 bits.
const CACHES: u32 = 0xd53b_0020;
/// `msr TPIDR_EL0, x0`: the register is the last 5 bits.
const WRITE: u32 = 0xd51b_d040;
/// `svc #0`: its number is bits 5 to 20.
const CALL: u32 = 0xd400_0001;
/// Half the distances 26 bits hold: 128 MB in words.
const HALF: u64 = 0x200_0000;

/// The `b` at `from` that jumps to `to`, or `None` when one isn't aligned or they are more than
/// 128 MB apart.
pub fn branch(from: u64, to: u64) -> Option<u32> {
    if from % 4 != 0 || to % 4 != 0 {
        return None;
    }
    if to >= from {
        let words = (to - from) / 4;
        if words >= HALF { None } else { Some(B + words as u32) }
    } else {
        let words = (from - to) / 4;
        if words > HALF { None } else { Some(B + (2 * HALF - words) as u32) }
    }
}

/// Where the instruction `word` at `from` jumps when it is a `b`, or `None` when it isn't one or
/// its target is outside 64 bits.
pub fn branch_target(from: u64, word: u32) -> Option<u64> {
    if word / DISTANCES != 5 {
        return None;
    }
    let words = (word % DISTANCES) as u64;
    if words < HALF {
        let on = words * 4;
        if from > u64::MAX - on { None } else { Some(from + on) }
    } else {
        let back = (2 * HALF - words) * 4;
        if from < back { None } else { Some(from - back) }
    }
}

/// The register that `word` reads Android's thread pointer (`TPIDR_EL0`) into, 0 to 30, or `None`
/// when it is another instruction. A read into `xzr` (31) has no effect, and code written for
/// register 31 would change the stack pointer: it is left as it is.
pub fn thread_pointer_read(word: u32) -> Option<u32> {
    if word < READ || word - READ >= 31 { None } else { Some(word - READ) }
}

/// The register that `word` reads the size of a cache's lines (`CTR_EL0`) into, 0 to 30, or `None` when it is another
/// instruction. A Mac ends a process that reads it.
pub fn cache_type_read(word: u32) -> Option<u32> {
    if word < CACHES || word - CACHES >= 31 { None } else { Some(word - CACHES) }
}

/// An instruction that can't run as it is in a process that isn't Android's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Foreign {
    /// Reads the thread pointer into this register, 0 to 30.
    Read(u32),
    /// Reads the size of a cache's lines into this register, 0 to 30.
    Caches(u32),
    /// `msr TPIDR_EL0, xN`: would change the host's own.
    Write,
    /// `svc`: a Linux system call, which the host would take for one of its own.
    Call,
}

/// What has to become of `word`, or `None` when it may stay.
pub fn foreign(word: u32) -> Option<Foreign> {
    if word >= WRITE && word - WRITE < 32 {
        return Some(Foreign::Write);
    }
    if word / 0x20_0000 == CALL / 0x20_0000 && word % 32 == 1 {
        return Some(Foreign::Call);
    }
    match thread_pointer_read(word) {
        Some(n) => Some(Foreign::Read(n)),
        None => match cache_type_read(word) {
            Some(n) => Some(Foreign::Caches(n)),
            None => None,
        },
    }
}
