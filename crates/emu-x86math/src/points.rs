//! A block's point table: from which host offset on a fault belongs to which guest instruction, and
//! where the guest's flags are then. Every block has one and few are ever read, so it is kept
//! small: 2 bytes for a point with short steps and flags that need no record.
//!
//! A point is written as steps from the one before it:
//!
//! - one byte: the kind of flags record in bits 0 to 2, the step to the guest offset in bits 3 to 6
//!   (15: written out below), and in bit 7 whether the host step takes 4 bytes;
//! - the step to the host offset, 1 or 4 bytes;
//! - the guest offset, 2 bytes, when bits 3 to 6 are 15. An out-of-line path belongs to an earlier
//!   instruction than the code before it, so guest offsets may go down;
//! - for flags that are recomputed: a byte with a register in bits 0 to 3, the operand size's
//!   logarithm in bits 4 and 5, and in bit 6 whether the constant takes 4 bytes; then the other
//!   register (1 byte) or the constant (1 or 4 bytes), if there is one.
//!
//! Numbers of several bytes are little-endian.

/// From host offset `host` on, a fault belongs to the guest instruction at `guest`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Point {
    /// From the block's entry.
    pub host: u32,
    /// From the block's first guest instruction.
    pub guest: u16,
    pub flags: FlagsAt,
}

/// Where the guest's arithmetic flags are. Registers are numbered 0 to 15 as instructions encode
/// them, and a `size` is 1, 2, 4 or 8 bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlagsAt {
    /// In the host's flags.
    Host,
    /// In the vCPU's area.
    Saved,
    /// Those of `a - b`.
    Compare { a: u8, b: Term, size: u8 },
    /// Those of `a & b`.
    Test { a: u8, b: Term, size: u8 },
    /// Those of the addition of `term` that gave `result`.
    Added { result: u8, term: i32, size: u8 },
    /// Those of the logic operation that gave `result`.
    Logic { result: u8, size: u8 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Term {
    Reg(u8),
    Imm(i32),
}

/// Why a point can't be written, or bytes aren't a point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointError {
    /// The point's host offset is below the one before it.
    Backwards,
    /// A register above 15.
    BadRegister(u8),
    /// A size other than 1, 2, 4 and 8.
    BadSize(u8),
    /// The bytes end inside a point.
    Truncated,
    /// An offset too large for its type.
    TooFar,
    /// A bit that is always 0 is set.
    BadRecord,
}

/// The offsets of the point before, which the next one is written from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Previous {
    pub host: u32,
    pub guest: u16,
}

/// Before a table's first point.
pub const START: Previous = Previous { host: 0, guest: 0 };

/// One point's bytes.
#[derive(Clone, Copy, Debug)]
pub struct Encoded {
    bytes: [u8; 12],
    len: usize,
}

impl Previous {
    pub fn of(p: Point) -> Previous {
        Previous { host: p.host, guest: p.guest }
    }
}

impl Encoded {
    pub fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// `e` with one byte more. No point takes over 12.
fn push(e: Encoded, b: u8) -> Encoded {
    let mut bytes = e.bytes;
    if e.len < 12 {
        bytes[e.len] = b;
        Encoded { bytes, len: e.len + 1 }
    } else {
        e
    }
}

fn push_u32(e: Encoded, v: u32) -> Encoded {
    push(push(push(push(e, (v % 256) as u8), (v / 256 % 256) as u8), (v / 65536 % 256) as u8), (v / 16777216) as u8)
}

fn is_short(v: i32) -> bool {
    -128 <= v && v <= 127
}

/// The byte with register `r`, `size` and whether a constant takes 4 bytes.
fn operand(r: u8, size: u8, long: bool) -> Result<u8, PointError> {
    if r > 15 {
        return Err(PointError::BadRegister(r));
    }
    let log = if size == 1 {
        0
    } else if size == 2 {
        1
    } else if size == 4 {
        2
    } else if size == 8 {
        3
    } else {
        return Err(PointError::BadSize(size));
    };
    Ok(r + 16 * log + if long { 64 } else { 0 })
}

fn push_register(e: Encoded, a: u8, b: u8, size: u8) -> Result<Encoded, PointError> {
    match operand(a, size, false) {
        Ok(o) => {
            if b > 15 {
                Err(PointError::BadRegister(b))
            } else {
                Ok(push(push(e, o), b))
            }
        }
        Err(x) => Err(x),
    }
}

fn push_constant(e: Encoded, a: u8, v: i32, size: u8) -> Result<Encoded, PointError> {
    match operand(a, size, !is_short(v)) {
        Ok(o) => {
            if is_short(v) {
                Ok(push(push(e, o), (v + 128) as u8))
            } else {
                Ok(push_u32(push(e, o), (v as i64 + 0x8000_0000) as u32))
            }
        }
        Err(x) => Err(x),
    }
}

fn kind(flags: FlagsAt) -> u8 {
    match flags {
        FlagsAt::Host => 0,
        FlagsAt::Saved => 1,
        FlagsAt::Compare { b: Term::Reg(_), .. } => 2,
        FlagsAt::Compare { b: Term::Imm(_), .. } => 3,
        FlagsAt::Test { b: Term::Reg(_), .. } => 4,
        FlagsAt::Test { b: Term::Imm(_), .. } => 5,
        FlagsAt::Added { .. } => 6,
        FlagsAt::Logic { .. } => 7,
    }
}

fn push_flags(e: Encoded, flags: FlagsAt) -> Result<Encoded, PointError> {
    match flags {
        FlagsAt::Host => Ok(e),
        FlagsAt::Saved => Ok(e),
        FlagsAt::Compare { a, b: Term::Reg(b), size } => push_register(e, a, b, size),
        FlagsAt::Compare { a, b: Term::Imm(v), size } => push_constant(e, a, v, size),
        FlagsAt::Test { a, b: Term::Reg(b), size } => push_register(e, a, b, size),
        FlagsAt::Test { a, b: Term::Imm(v), size } => push_constant(e, a, v, size),
        FlagsAt::Added { result, term, size } => push_constant(e, result, term, size),
        FlagsAt::Logic { result, size } => match operand(result, size, false) {
            Ok(o) => Ok(push(e, o)),
            Err(x) => Err(x),
        },
    }
}

/// The bytes of `p`, which follows `prev` in the table ([`START`] for the first). They go at the
/// table's end.
pub fn encode_point(prev: Previous, p: Point) -> Result<Encoded, PointError> {
    if p.host < prev.host {
        return Err(PointError::Backwards);
    }
    let step = p.host - prev.host;
    let far = step > 255;
    let near = p.guest >= prev.guest && p.guest - prev.guest < 15;
    let guest = if near { (p.guest - prev.guest) as u8 } else { 15 };
    let empty = Encoded { bytes: [0; 12], len: 0 };
    let head = push(empty, kind(p.flags) + 8 * guest + if far { 128 } else { 0 });
    let host = if far { push_u32(head, step) } else { push(head, step as u8) };
    let both = if near { host } else { push(push(host, (p.guest % 256) as u8), (p.guest / 256) as u8) };
    push_flags(both, p.flags)
}

/// The number at `at` and where it ends.
fn read_u32(bytes: &[u8], at: usize) -> Result<(u32, usize), PointError> {
    if at > bytes.len() || bytes.len() - at < 4 {
        return Err(PointError::Truncated);
    }
    let v = bytes[at] as u32 + 256 * bytes[at + 1] as u32 + 65536 * bytes[at + 2] as u32 + 16777216 * bytes[at + 3] as u32;
    Ok((v, at + 4))
}

fn read_u8(bytes: &[u8], at: usize) -> Result<(u8, usize), PointError> {
    if at < bytes.len() { Ok((bytes[at], at + 1)) } else { Err(PointError::Truncated) }
}

fn read_step(bytes: &[u8], at: usize, far: bool) -> Result<(u32, usize), PointError> {
    if far {
        read_u32(bytes, at)
    } else {
        match read_u8(bytes, at) {
            Ok((b, next)) => Ok((b as u32, next)),
            Err(x) => Err(x),
        }
    }
}

fn read_guest(bytes: &[u8], at: usize, prev: u16, step: u8) -> Result<(u16, usize), PointError> {
    if step < 15 {
        return if prev > u16::MAX - step as u16 { Err(PointError::TooFar) } else { Ok((prev + step as u16, at)) };
    }
    if at > bytes.len() || bytes.len() - at < 2 {
        return Err(PointError::Truncated);
    }
    Ok((bytes[at] as u16 + 256 * bytes[at + 1] as u16, at + 2))
}

/// A register, a size, whether a constant takes 4 bytes, and where the byte ends.
fn read_operand(bytes: &[u8], at: usize) -> Result<(u8, u8, bool, usize), PointError> {
    match read_u8(bytes, at) {
        Ok((o, next)) => {
            if o >= 128 {
                return Err(PointError::BadRecord);
            }
            let log = o / 16 % 4;
            let size = if log == 0 {
                1
            } else if log == 1 {
                2
            } else if log == 2 {
                4
            } else {
                8
            };
            Ok((o % 16, size, o >= 64, next))
        }
        Err(x) => Err(x),
    }
}

/// Two registers and a size.
fn read_register(bytes: &[u8], at: usize) -> Result<(u8, u8, u8, usize), PointError> {
    match read_operand(bytes, at) {
        Ok((a, size, long, next)) => {
            if long {
                return Err(PointError::BadRecord);
            }
            match read_u8(bytes, next) {
                Ok((b, end)) => {
                    if b > 15 {
                        Err(PointError::BadRegister(b))
                    } else {
                        Ok((a, b, size, end))
                    }
                }
                Err(x) => Err(x),
            }
        }
        Err(x) => Err(x),
    }
}

/// A register, a constant and a size.
fn read_constant(bytes: &[u8], at: usize) -> Result<(u8, i32, u8, usize), PointError> {
    match read_operand(bytes, at) {
        Ok((a, size, long, next)) => {
            if long {
                match read_u32(bytes, next) {
                    Ok((v, end)) => Ok((a, (v as i64 - 0x8000_0000) as i32, size, end)),
                    Err(x) => Err(x),
                }
            } else {
                match read_u8(bytes, next) {
                    Ok((b, end)) => Ok((a, b as i32 - 128, size, end)),
                    Err(x) => Err(x),
                }
            }
        }
        Err(x) => Err(x),
    }
}

fn read_flags(bytes: &[u8], at: usize, kind: u8) -> Result<(FlagsAt, usize), PointError> {
    if kind == 0 {
        Ok((FlagsAt::Host, at))
    } else if kind == 1 {
        Ok((FlagsAt::Saved, at))
    } else if kind == 2 || kind == 4 {
        match read_register(bytes, at) {
            Ok((a, b, size, end)) => {
                let b = Term::Reg(b);
                Ok((if kind == 2 { FlagsAt::Compare { a, b, size } } else { FlagsAt::Test { a, b, size } }, end))
            }
            Err(x) => Err(x),
        }
    } else if kind == 7 {
        match read_operand(bytes, at) {
            Ok((result, size, long, end)) => {
                if long {
                    Err(PointError::BadRecord)
                } else {
                    Ok((FlagsAt::Logic { result, size }, end))
                }
            }
            Err(x) => Err(x),
        }
    } else {
        match read_constant(bytes, at) {
            Ok((a, v, size, end)) => {
                let flags = if kind == 3 {
                    FlagsAt::Compare { a, b: Term::Imm(v), size }
                } else if kind == 5 {
                    FlagsAt::Test { a, b: Term::Imm(v), size }
                } else {
                    FlagsAt::Added { result: a, term: v, size }
                };
                Ok((flags, end))
            }
            Err(x) => Err(x),
        }
    }
}

/// The point at `at` in a table, and where the next one starts. `prev` is the point before.
pub fn next_point(bytes: &[u8], at: usize, prev: Previous) -> Result<(Point, usize), PointError> {
    match read_u8(bytes, at) {
        Ok((head, at)) => match read_step(bytes, at, head >= 128) {
            Ok((step, at)) => {
                if step > u32::MAX - prev.host {
                    return Err(PointError::TooFar);
                }
                match read_guest(bytes, at, prev.guest, head / 8 % 16) {
                    Ok((guest, at)) => match read_flags(bytes, at, head % 8) {
                        Ok((flags, end)) => Ok((Point { host: prev.host + step, guest, flags }, end)),
                        Err(x) => Err(x),
                    },
                    Err(x) => Err(x),
                }
            }
            Err(x) => Err(x),
        },
        Err(x) => Err(x),
    }
}

/// The point a fault at `host` belongs to: the last whose host offset isn't above it, or `None`
/// before the first. Bytes past the answer aren't looked at.
pub fn find_point(bytes: &[u8], host: u32) -> Result<Option<Point>, PointError> {
    let mut at = 0;
    let mut prev = START;
    let mut found = None;
    while at < bytes.len() {
        match next_point(bytes, at, prev) {
            Ok((p, next)) => {
                if p.host > host {
                    return Ok(found);
                }
                found = Some(p);
                prev = Previous::of(p);
                at = next;
            }
            Err(x) => return Err(x),
        }
    }
    Ok(found)
}
