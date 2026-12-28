//! The x86-64 half of loading an Android library: which files a caller that asks for x86-64 accepts, which
//! relocation kinds an Android x86-64 library holds and what each may write, and where code may be called.
//!
//! Bionic's linker is the reference (`linker_relocate.cpp`, `linker_relocs.h`, Android 16): x86-64 has no
//! `TLSDESC` there (it is for arm64 and riscv64 only), so thread-local variables are `DTPMOD64`/`DTPOFF64`
//! through `__tls_get_addr`, or `TPOFF64` for code built to the initial-exec model. Bionic writes the 32-bit kinds
//! with no check; here a value that doesn't fit is refused. The 8-byte writes go through
//! [`Layout::slot`](crate::Layout::slot), which doesn't depend on the CPU. What arm64 does
//! to instructions (`arm64.rs`) has no x86-64 half: instructions have no fixed width to scan, a library's own
//! `syscall` is a Linux system call on a Linux host as on Android, and `%fs`'s slots are the thread block's concern.

use crate::image::{Segment, SegmentKind, holder};

/// `e_machine` of an x86-64 file.
pub const EM_X86_64: u16 = 62;
/// `e_machine` of an arm64 file.
pub const EM_AARCH64: u16 = 183;
/// A 32-bit signed distance reaches this far forward, plus one: 2 GB.
const FORWARD: u64 = 0x8000_0000;

/// The CPU whose libraries a caller loads. (`Debug` only in tests: Aeneas has no model of the code it derives for an enum.)
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum Machine {
    Arm64,
    X86_64,
}

/// The `e_machine` of `m`'s files.
pub fn machine_code(m: Machine) -> u16 {
    match m {
        Machine::Arm64 => EM_AARCH64,
        Machine::X86_64 => EM_X86_64,
    }
}

/// The machine whose files have this `e_machine`, or `None` for any other.
pub fn machine_of(e_machine: u16) -> Option<Machine> {
    if e_machine == EM_X86_64 {
        Some(Machine::X86_64)
    } else if e_machine == EM_AARCH64 {
        Some(Machine::Arm64)
    } else {
        None
    }
}

/// Whether a file with these ELF header fields is a shared object (3) of 64 bits (class 2), little-endian (data 1),
/// version 1, for `wanted`: the file of another machine is refused, whatever else it says.
pub fn header_ok(wanted: Machine, class: u8, data: u8, version: u8, e_type: u16, e_machine: u16) -> bool {
    class == 2 && data == 1 && version == 1 && e_type == 3 && e_machine == machine_code(wanted)
}

/// A relocation of an x86-64 library, by its type.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum RelocKind {
    /// `R_X86_64_NONE` (0): nothing.
    None,
    /// `R_X86_64_64` (1): `S + A`, a pointer to a symbol.
    Abs64,
    /// `R_X86_64_PC32` (2): `S + A - P` in 32 bits.
    Pc32,
    /// `R_X86_64_GLOB_DAT` (6): `S + A`, a global offset table entry.
    GlobDat,
    /// `R_X86_64_JUMP_SLOT` (7): `S + A`, a procedure linkage table entry.
    JumpSlot,
    /// `R_X86_64_RELATIVE` (8): `B + A`, a pointer into the image.
    Relative,
    /// `R_X86_64_DTPMOD64` (16): the module number of the library that has the symbol.
    DtpMod64,
    /// `R_X86_64_DTPOFF64` (17): the symbol's offset in its module's thread-local block, plus `A`.
    DtpOff64,
    /// `R_X86_64_TPOFF64` (18): the symbol's distance from the thread pointer (negative).
    TpOff64,
    /// `R_X86_64_IRELATIVE` (37): the result of calling the function at `B + A`.
    Irelative,
}

/// The kind of relocation type `r_type`, or `None` for one a library of Android's shouldn't hold or bionic
/// doesn't take: `COPY` (executables only), `R_X86_64_32` and `_32S` (a 64-bit library has no use for them),
/// `TLSDESC` (bionic has it for no x86), `GOTPCREL` and the rest.
pub fn kind(r_type: u32) -> Option<RelocKind> {
    match r_type {
        0 => Some(RelocKind::None),
        1 => Some(RelocKind::Abs64),
        2 => Some(RelocKind::Pc32),
        6 => Some(RelocKind::GlobDat),
        7 => Some(RelocKind::JumpSlot),
        8 => Some(RelocKind::Relative),
        16 => Some(RelocKind::DtpMod64),
        17 => Some(RelocKind::DtpOff64),
        18 => Some(RelocKind::TpOff64),
        37 => Some(RelocKind::Irelative),
        _ => None,
    }
}

/// Whether a relocation of this kind names a symbol (its `r_info`'s upper half), as opposed to the image or nothing.
/// `DtpMod64` names one too, but 0 there means the library's own module.
pub fn uses_symbol(k: RelocKind) -> bool {
    match k {
        RelocKind::None | RelocKind::Relative | RelocKind::Irelative => false,
        _ => true,
    }
}

/// The type in a relocation's `r_info`: its low 32 bits.
pub fn info_type(info: u64) -> u32 {
    (info % 0x1_0000_0000) as u32
}

/// The symbol number in a relocation's `r_info`: its high 32 bits.
pub fn info_symbol(info: u64) -> u32 {
    (info / 0x1_0000_0000) as u32
}

/// `base + addend` for an addend that is signed, or `None` when it would be below 0 or past 2^64. Bionic lets
/// that wrap; a pointer that did is the file's mistake.
pub fn plus(base: u64, addend: i64) -> Option<u64> {
    if addend >= 0 {
        let a = addend as u64;
        if a <= u64::MAX - base { Some(base + a) } else { None }
    } else {
        // -addend without the overflow of i64::MIN.
        let back = (-(addend + 1)) as u64 + 1;
        if back <= base { Some(base - back) } else { None }
    }
}

/// The 32 bits `R_X86_64_PC32` writes at `place` for a symbol at `target`: `target + addend - place` as a signed
/// number, or `None` when it needs more than 32 bits.
pub fn pc32(target: u64, addend: i64, place: u64) -> Option<u32> {
    match plus(target, addend) {
        Some(t) => {
            if t >= place {
                let ahead = t - place;
                if ahead < FORWARD { Some(ahead as u32) } else { None }
            } else {
                let back = place - t;
                if back <= FORWARD { Some((0x1_0000_0000 - back) as u32) } else { None }
            }
        }
        None => None,
    }
}

/// The word `R_X86_64_DTPOFF64` writes: where the symbol at `value` in its module's block, with `addend`, is
/// from the block's start. `None` when that is past the block's `size` (its end itself is allowed, as C allows
/// a pointer there).
pub fn dtpoff(value: u64, addend: i64, size: u64) -> Option<u64> {
    match plus(value, addend) {
        Some(at) => {
            if at <= size {
                Some(at)
            } else {
                None
            }
        }
        None => None,
    }
}

/// The word `R_X86_64_TPOFF64` writes. The thread pointer is at the end of the static thread-local area, which is
/// `area` bytes, and the module's block starts `start` bytes into it; a symbol at `value` with `addend` is
/// then at `start + value + addend` and the answer is that less `area`, a negative number, as two's complement.
/// `None` when the variable is outside the area, or `start + value + addend` doesn't fit in 64 bits.
pub fn tpoff(start: u64, area: u64, value: u64, addend: i64) -> Option<u64> {
    match start_plus(start, value, addend) {
        Some(at) => {
            if at > area {
                None
            } else if at == area {
                Some(0)
            } else {
                // 2^64 - (area - at), written so that no step passes 2^64.
                Some(u64::MAX - (area - at) + 1)
            }
        }
        None => None,
    }
}

/// `start + value + addend`, or `None` when that is below 0 or past 2^64. The sum is exact whatever the order of the
/// additions: a negative addend comes off `value` first when it can, else off `start`, so that a result in range is never refused
/// for a step that passed 2^64 or 0 on the way.
fn start_plus(start: u64, value: u64, addend: i64) -> Option<u64> {
    if addend >= 0 {
        if value > u64::MAX - start { None } else { plus(start + value, addend) }
    } else {
        // -addend without the overflow of i64::MIN.
        let back = (-(addend + 1)) as u64 + 1;
        if value >= back {
            let v = value - back;
            if v > u64::MAX - start { None } else { Some(start + v) }
        } else {
            let need = back - value;
            if need <= start { Some(start - need) } else { None }
        }
    }
}

/// Four bytes that a relocation may write: aligned, and all in one writable segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot32 {
    at: u64,
}

impl Slot32 {
    pub fn at(self) -> u64 {
        self.at
    }
}

/// Where `R_X86_64_PC32` writes, at `at` in the image, for these segments.
pub fn slot32(segments: &[Segment], at: u64) -> Option<Slot32> {
    if at % 4 != 0 {
        return None;
    }
    match holder(segments, at, 4, false) {
        Some(i) => {
            if matches!(segments[i].kind, SegmentKind::Variable) {
                Some(Slot32 { at })
            } else {
                None
            }
        }
        None => None,
    }
}

/// A byte of the file's code that a loader may call: x86-64 instructions start at any byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    at: u64,
}

impl Entry {
    pub fn at(self) -> u64 {
        self.at
    }
}

/// The entry at `at` in the image: a byte that the file has in a segment of code, not the zeros behind it.
pub fn entry(segments: &[Segment], at: u64) -> Option<Entry> {
    match holder(segments, at, 1, true) {
        Some(i) => {
            if matches!(segments[i].kind, SegmentKind::Code) {
                Some(Entry { at })
            } else {
                None
            }
        }
        None => None,
    }
}

/// The entry at the address `value` for an image mapped at `base`.
pub fn mapped_entry(segments: &[Segment], base: u64, value: u64) -> Option<Entry> {
    if value < base { None } else { entry(segments, value - base) }
}
