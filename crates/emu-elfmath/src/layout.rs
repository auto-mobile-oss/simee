//! A library whose segments make an image, and what of it a loader may copy, protect, write and
//! run. Each answer is a type that only this module makes: a loader whose unsafe code takes nothing
//! else can't use a number of the file that wasn't checked.

use crate::image::{MAX_IMAGE, PAGE, Segment, SegmentKind, code, holder, page_down, page_up, plan};

/// The largest library a loader takes, 1 GB.
pub const LARGEST: u64 = 0x4000_0000;
/// How far the first word of an image may be from the last of the code behind it: a branch, which
/// goes 128 MB either way, reaches all of it from anywhere.
pub const REACH: u64 = 127 << 20;

/// Segments that make an image ([`plan`]) of at most [`LARGEST`].
#[derive(Clone, Copy)]
pub struct Layout<'a> {
    segments: &'a [Segment],
    span: u64,
}

/// `len` bytes of the file, at `offset`: all inside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part {
    offset: u64,
    len: u64,
}

/// A segment's bytes: `part` of the file goes to `to` in the image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fill {
    part: Part,
    to: u64,
}

/// Whole pages of the image, `len` bytes from `start`, and what they are for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pages {
    start: u64,
    len: u64,
    kind: SegmentKind,
}

/// Eight aligned bytes that a relocation may write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    at: u64,
}

/// `count` aligned words of eight bytes, in one segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Array {
    at: u64,
    count: u64,
}

/// One word of an [`Array`]: it may be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Item {
    at: u64,
}

/// An aligned instruction in a segment of code: it may be called.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Function {
    at: u64,
}

/// Instructions of one segment of code, `count` from `at`, and the bytes of the file they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Words {
    part: Part,
    at: u64,
    count: u64,
}

/// One instruction of [`Words`]: it may be replaced before the code runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Site {
    at: u64,
}

/// Whole pages behind the image, for the code that takes the place of its instructions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Room {
    at: u64,
    len: u64,
}

/// A library's thread-local variables (PT_TLS): what each thread's copy starts as, `part` of the
/// file and then zeros up to `size`, and how it is aligned, a power of two up to a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Template {
    at: u64,
    part: Part,
    size: u64,
    align: u64,
}

impl<'a> Layout<'a> {
    /// For a library with these PT_LOADs in a file of `file_len` bytes.
    pub fn new(segments: &'a [Segment], file_len: u64) -> Option<Layout<'a>> {
        match plan(segments, file_len) {
            Some(span) => {
                if span <= LARGEST {
                    Some(Layout { segments, span })
                } else {
                    None
                }
            }
            None => None,
        }
    }

    /// The image's size, whole pages.
    pub fn span(self) -> u64 {
        self.span
    }

    /// What segment `i` holds from the start.
    pub fn fill(self, i: usize) -> Option<Fill> {
        if i < self.segments.len() {
            let s = self.segments[i];
            Some(Fill { part: Part { offset: s.offset, len: s.filesz }, to: s.vaddr })
        } else {
            None
        }
    }

    /// The pages of segment `i`: a written one's have no byte of another kind, and the others' none that is written.
    /// Constants may lie beside code in a library built for smaller pages: those pages have to run.
    pub fn pages(self, i: usize) -> Option<Pages> {
        if i < self.segments.len() {
            let s = self.segments[i];
            let start = page_down(s.vaddr);
            Some(Pages { start, len: page_up(s.vaddr + s.memsz) - start, kind: s.kind })
        } else {
            None
        }
    }

    /// The pages that are only read once relocations are done (PT_GNU_RELRO), for `len` bytes at
    /// `at`: all of them a writable segment's, or there are none.
    pub fn sealed(self, at: u64, len: u64) -> Option<Pages> {
        if len == 0 || len > LARGEST {
            return None;
        }
        match holder(self.segments, at, 1, false) {
            Some(i) => {
                let s = self.segments[i];
                let (start, end) = (page_down(at), page_up(at + len));
                if matches!(s.kind, SegmentKind::Variable) && end <= page_up(s.vaddr + s.memsz) {
                    Some(Pages { start, len: end - start, kind: SegmentKind::Constant })
                } else {
                    None
                }
            }
            None => None,
        }
    }

    /// The bytes of the file behind the `len` at `at` in the image, which must be a multiple of
    /// `align`. A table read there is what the file says, whatever relocations write.
    pub fn part(self, at: u64, len: u64, align: u64) -> Option<Part> {
        if align == 0 || at % align != 0 {
            return None;
        }
        match holder(self.segments, at, len, true) {
            Some(i) => Some(Part { offset: self.segments[i].offset + (at - self.segments[i].vaddr), len }),
            None => None,
        }
    }

    /// As [`Layout::part`], from `at` to the end of what the file has of that segment: for a table
    /// that says itself how long it is.
    pub fn rest(self, at: u64, align: u64) -> Option<Part> {
        if align == 0 || at % align != 0 {
            return None;
        }
        match holder(self.segments, at, 1, true) {
            Some(i) => {
                let s = self.segments[i];
                Some(Part { offset: s.offset + (at - s.vaddr), len: s.filesz - (at - s.vaddr) })
            }
            None => None,
        }
    }

    /// Where a relocation at `at` writes: aligned, and all in one writable segment.
    pub fn slot(self, at: u64) -> Option<Slot> {
        if at % 8 != 0 {
            return None;
        }
        match holder(self.segments, at, 8, false) {
            Some(i) => {
                if matches!(self.segments[i].kind, SegmentKind::Variable) {
                    Some(Slot { at })
                } else {
                    None
                }
            }
            None => None,
        }
    }

    /// The `size` bytes at `at` as words of eight bytes.
    pub fn array(self, at: u64, size: u64) -> Option<Array> {
        if at % 8 != 0 {
            return None;
        }
        match holder(self.segments, at, size, false) {
            Some(_) => Some(Array { at, count: size / 8 }),
            None => None,
        }
    }

    /// The function at `at`.
    pub fn function(self, at: u64) -> Option<Function> {
        if code(self.segments, at) { Some(Function { at }) } else { None }
    }

    /// The function at the address `value`, for an image mapped at `base`.
    pub fn mapped(self, base: u64, value: u64) -> Option<Function> {
        if value < base { None } else { self.function(value - base) }
    }

    /// The instructions in the `len` bytes at `at`, all of which the file has.
    pub fn words(self, at: u64, len: u64) -> Option<Words> {
        if at % 4 != 0 {
            return None;
        }
        match holder(self.segments, at, len, true) {
            Some(i) => {
                let s = self.segments[i];
                if matches!(s.kind, SegmentKind::Code) {
                    let part = Part { offset: s.offset + (at - s.vaddr), len: len - len % 4 };
                    Some(Words { part, at, count: len / 4 })
                } else {
                    None
                }
            }
            None => None,
        }
    }

    /// Room for `count` pieces of code of `each` bytes, near enough for a branch from any instruction at `first` or after it.
    pub fn room(self, first: u64, count: u64, each: u64) -> Option<Room> {
        if count == 0 {
            return Some(Room { at: self.span, len: 0 });
        }
        if count > REACH || each > PAGE || first > self.span {
            return None;
        }
        let behind = self.span - first;
        if behind > REACH {
            return None;
        }
        let len = page_up(count * each);
        if len > REACH - behind { None } else { Some(Room { at: self.span, len }) }
    }

    /// The thread-local variables of a PT_TLS header with these fields.
    pub fn template(self, at: u64, filesz: u64, memsz: u64, align: u64) -> Option<Template> {
        let align = if align == 0 { 1 } else { align };
        // The divisors of a page are the powers of two up to it.
        if PAGE % align != 0 || filesz > memsz || memsz > MAX_IMAGE {
            return None;
        }
        match self.part(at, filesz, align) {
            Some(part) => Some(Template { at, part, size: memsz, align }),
            None => None,
        }
    }
}

impl Part {
    pub fn offset(self) -> u64 {
        self.offset
    }
    pub fn size(self) -> u64 {
        self.len
    }
}

impl Fill {
    pub fn part(self) -> Part {
        self.part
    }
    pub fn to(self) -> u64 {
        self.to
    }
}

impl Pages {
    pub fn start(self) -> u64 {
        self.start
    }
    pub fn size(self) -> u64 {
        self.len
    }
    pub fn kind(self) -> SegmentKind {
        self.kind
    }
}

impl Slot {
    pub fn at(self) -> u64 {
        self.at
    }
}

impl Array {
    pub fn count(self) -> u64 {
        self.count
    }
    /// Word `n`.
    pub fn item(self, n: u64) -> Option<Item> {
        if n < self.count { Some(Item { at: self.at + n * 8 }) } else { None }
    }
}

impl Item {
    pub fn at(self) -> u64 {
        self.at
    }
}

impl Function {
    pub fn at(self) -> u64 {
        self.at
    }
}

impl Words {
    pub fn part(self) -> Part {
        self.part
    }
    pub fn count(self) -> u64 {
        self.count
    }
    /// Instruction `n`.
    pub fn site(self, n: u64) -> Option<Site> {
        if n < self.count { Some(Site { at: self.at + n * 4 }) } else { None }
    }
}

impl Site {
    pub fn at(self) -> u64 {
        self.at
    }
}

impl Room {
    pub fn at(self) -> u64 {
        self.at
    }
    pub fn size(self) -> u64 {
        self.len
    }
}

impl Template {
    /// Where the filled part is in the image.
    pub fn at(self) -> u64 {
        self.at
    }
    pub fn part(self) -> Part {
        self.part
    }
    pub fn size(self) -> u64 {
        self.size
    }
    pub fn align(self) -> u64 {
        self.align
    }
}
