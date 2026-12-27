//! The image: where each PT_LOAD goes, and what is where.

/// The host's page: an Apple silicon Mac's.
pub const PAGE: u64 = 16384;
/// The largest image: no Android library comes near it, and every sum below stays far from 2^64.
pub const MAX_IMAGE: u64 = 0x1_0000_0000;

/// What a segment's pages may be used for, besides reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegmentKind {
    /// Only read: constants and tables.
    Constant,
    /// Written: variables, and the pointers a relocation fills in.
    Variable,
    /// Run.
    Code,
}

/// A PT_LOAD program header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    /// Where its bytes are in the file, and how many.
    pub offset: u64,
    pub filesz: u64,
    /// Where it goes in the image, and how much room it takes: what the file doesn't fill is zero.
    pub vaddr: u64,
    pub memsz: u64,
    pub kind: SegmentKind,
}

/// Whether `len` bytes at `at` lie within the first `bound` bytes.
pub fn fits(at: u64, len: u64, bound: u64) -> bool {
    at <= bound && len <= bound - at
}

/// The kind for a program header's flags (1 execute, 2 write, 4 read), or `None` for a segment
/// that would be both writable and executable.
pub fn segment_kind(flags: u32) -> Option<SegmentKind> {
    let (execute, write) = (flags % 2 == 1, flags / 2 % 2 == 1);
    if execute && write {
        None
    } else if execute {
        Some(SegmentKind::Code)
    } else if write {
        Some(SegmentKind::Variable)
    } else {
        Some(SegmentKind::Constant)
    }
}

/// The start of the page that holds `x`.
pub fn page_down(x: u64) -> u64 {
    x - x % PAGE
}

/// `x` rounded up to a page, for an `x` of at most [`MAX_IMAGE`]; [`MAX_IMAGE`] for any above.
pub fn page_up(x: u64) -> u64 {
    if x > MAX_IMAGE { MAX_IMAGE } else { (x + (PAGE - 1)) / PAGE * PAGE }
}

/// Whether `s` alone can be mapped: not empty, its bytes inside a file of `file_len`, its room at
/// least as large as them and inside [`MAX_IMAGE`].
fn segment_ok(s: &Segment, file_len: u64) -> bool {
    s.memsz > 0 && s.filesz <= s.memsz && fits(s.offset, s.filesz, file_len) && fits(s.vaddr, s.memsz, MAX_IMAGE)
}

/// Whether `b` may follow `a`: it starts at or after `a`'s end, and on a later page than `a`'s last
/// unless both are of one kind. Both must be `segment_ok`.
fn follows(a: &Segment, b: &Segment) -> bool {
    let end = a.vaddr + a.memsz;
    if same_kind(a.kind, b.kind) { end <= b.vaddr } else { page_up(end) <= page_down(b.vaddr) }
}

fn same_kind(a: SegmentKind, b: SegmentKind) -> bool {
    match a {
        SegmentKind::Constant => matches!(b, SegmentKind::Constant),
        SegmentKind::Variable => matches!(b, SegmentKind::Variable),
        SegmentKind::Code => matches!(b, SegmentKind::Code),
    }
}

/// The image's size in bytes, whole pages, for a library with these PT_LOADs in a file of
/// `file_len` bytes. `None` when there are none, when one can't be mapped, when they aren't in
/// order (the ELF format asks for that) or overlap, and when two of different kinds share a page.
pub fn plan(segments: &[Segment], file_len: u64) -> Option<u64> {
    let mut i = 0;
    let mut span = 0;
    while i < segments.len() {
        let s = segments[i];
        if !segment_ok(&s, file_len) {
            return None;
        }
        if i > 0 && !follows(&segments[i - 1], &s) {
            return None;
        }
        span = page_up(s.vaddr + s.memsz);
        i += 1;
    }
    if span == 0 { None } else { Some(span) }
}

/// The kind of the segment that holds all of the `len` bytes at `at`, or `None` when none does.
/// The segments are ones [`plan`] accepted.
pub fn kind_at(segments: &[Segment], at: u64, len: u64) -> Option<SegmentKind> {
    let mut i = 0;
    while i < segments.len() {
        let s = segments[i];
        if at >= s.vaddr && fits(at - s.vaddr, len, s.memsz) {
            return Some(s.kind);
        }
        i += 1;
    }
    None
}

/// Whether the `len` bytes at `at` are a table that stays as it was checked: in one segment,
/// and not one that relocations or the library's own code can write.
pub fn table(segments: &[Segment], at: u64, len: u64) -> bool {
    matches!(kind_at(segments, at, len), Some(SegmentKind::Constant | SegmentKind::Code))
}

/// Whether an instruction at `at` may be run: whole, aligned, in a segment of code.
pub fn code(segments: &[Segment], at: u64) -> bool {
    at % 4 == 0 && matches!(kind_at(segments, at, 4), Some(SegmentKind::Code))
}
