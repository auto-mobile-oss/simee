//! The signed offsets, in words, of `B` and `BL` (26 bits), `B.cond`, `CBZ` and `ADR` (19) and
//! `TBZ` (14): a field holds the low bits of the offset, and reads back as the offset when the offset
//! was in range.

/// `B`'s and `BL`'s field for an offset of `words` words, or `None` when 26 bits don't hold it.
pub fn branch26(words: i32) -> Option<u32> {
    if words >= -0x200_0000 && words < 0x200_0000 { Some(words as u32 & 0x3ff_ffff) } else { None }
}

/// The field of `B.cond`, `CBZ`, `CBNZ` and `ADR`: 19 bits.
pub fn branch19(words: i32) -> Option<u32> {
    if words >= -0x4_0000 && words < 0x4_0000 { Some(words as u32 & 0x7_ffff) } else { None }
}

/// The field of `TBZ` and `TBNZ`: 14 bits.
pub fn branch14(words: i32) -> Option<u32> {
    if words >= -0x2000 && words < 0x2000 { Some(words as u32 & 0x3fff) } else { None }
}

/// The offset a 26-bit field holds, its bit 25 the sign.
pub fn unbranch26(field: u32) -> i32 {
    let f = field & 0x3ff_ffff;
    if f >= 0x200_0000 { (f as i32) - 0x400_0000 } else { f as i32 }
}

/// The offset a 19-bit field holds.
pub fn unbranch19(field: u32) -> i32 {
    let f = field & 0x7_ffff;
    if f >= 0x4_0000 { (f as i32) - 0x8_0000 } else { f as i32 }
}

/// The offset a 14-bit field holds.
pub fn unbranch14(field: u32) -> i32 {
    let f = field & 0x3fff;
    if f >= 0x2000 { (f as i32) - 0x4000 } else { f as i32 }
}
