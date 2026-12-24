//! Which 64-byte lines of a guest page a range of bytes touches. A page's word has bit `k` set when
//! some block was translated from its line `k`.

/// A line, the unit writes to code are tracked by.
pub const LINE: u64 = 64;

/// How many of the `len` bytes from `at` are in `at`'s page: at least 1 unless `len` is 0. A range
/// over several pages goes on at `at` plus this.
pub fn page_piece(at: u64, len: u64) -> u64 {
    let rest = 4096 - at % 4096;
    if len < rest { len } else { rest }
}

/// The lines the `len` bytes from `at` touch in `at`'s page, bit `k` for bytes `64k` to `64k + 63`.
/// Bytes past the page's end are left out ([`page_piece`]).
pub fn line_mask(at: u64, len: u64) -> u64 {
    let piece = page_piece(at, len);
    if piece == 0 {
        return 0;
    }
    let first = at % 4096 / LINE;
    let last = (at % 4096 + piece - 1) / LINE;
    (u64::MAX << first) & (u64::MAX >> (63 - last))
}
