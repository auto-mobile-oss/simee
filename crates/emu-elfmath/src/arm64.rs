//! The arm64 instructions a loader writes and replaces.

/// `b`, before its 26-bit distance in words: 5 in the top 6 bits.
const B: u32 = 0x1400_0000;
/// How many distances 26 bits hold.
const DISTANCES: u32 = 0x400_0000;
/// `mrs x0, TPIDR_EL0`: the register is the last 5 bits.
const READ: u32 = 0xd53b_d040;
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
