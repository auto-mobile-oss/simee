//! The 256-bit registers (IRR, ISR and TMR): one bit per vector, in eight 32-bit words, vector `v`
//! at bit `v % 32` of word `v / 32` (SDM vol. 3A, 11.8.4, figure 11-20).

/// Whether vector `v`'s bit is set.
pub fn test(words: &[u32; 8], v: u8) -> bool {
    words[(v / 32) as usize] & (1u32 << (v % 32)) != 0
}

/// Sets vector `v`'s bit.
pub fn set(words: &mut [u32; 8], v: u8) {
    let i = (v / 32) as usize;
    words[i] |= 1u32 << (v % 32);
}

/// Clears vector `v`'s bit.
pub fn clear(words: &mut [u32; 8], v: u8) {
    let i = (v / 32) as usize;
    words[i] &= !(1u32 << (v % 32));
}

/// The number of `word`'s highest set bit; 0 for a zero word.
pub fn top_bit(word: u32) -> u8 {
    let (w, n) = if word >= 1 << 16 { (word >> 16, 16u8) } else { (word, 0) };
    let (w, n) = if w >= 1 << 8 { (w >> 8, n + 8) } else { (w, n) };
    let (w, n) = if w >= 1 << 4 { (w >> 4, n + 4) } else { (w, n) };
    let (w, n) = if w >= 1 << 2 { (w >> 2, n + 2) } else { (w, n) };
    if w >= 1 << 1 { n + 1 } else { n }
}

/// The highest vector whose bit is set.
pub fn highest(words: &[u32; 8]) -> Option<u8> {
    let mut i = 8usize;
    while i > 0 {
        i -= 1;
        let w = words[i];
        if w != 0 {
            return Some(i as u8 * 32 + top_bit(w));
        }
    }
    None
}
