//! The 32-bit displacement of a `jmp`, `jcc` or `call`. The CPU adds it to the address of the next
//! instruction, which is where the displacement's 4 bytes end.

/// The displacement at `at` that reaches `to`, or `None` when they are too far apart. Both are
/// offsets in the code cache, or both addresses.
pub fn displacement(at: u64, to: u64) -> Option<i32> {
    if to >= at {
        let ahead = to - at;
        if ahead <= 0x8000_0003 { Some((ahead as i64 - 4) as i32) } else { None }
    } else {
        let back = at - to;
        if back <= 0x7fff_fffc { Some((-(back as i64) - 4) as i32) } else { None }
    }
}

/// [`displacement`] for one that is stored while other threads may run it. That takes one write of
/// 4 aligned bytes, which never cross a cache line, so `None` also when `at` isn't a multiple of 4.
pub fn patch(at: u64, to: u64) -> Option<i32> {
    if at % 4 == 0 { displacement(at, to) } else { None }
}

/// How many bytes of `nop`, 0 to 3, go before a branch at `at` whose opcode is `opcode` bytes long,
/// to make its displacement patchable.
pub fn align_padding(at: u32, opcode: u32) -> u32 {
    (4 - (at % 4 + opcode % 4) % 4) % 4
}
