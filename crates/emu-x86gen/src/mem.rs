//! Memory operands: where one is, the check that finds its page in the software TLB, and the way out of
//! line when it isn't there (docs/design/x86-translator.md section 2).
//!
//! The check, `emu_x86math::check` in host instructions:
//!
//! ```text
//! lea r10, [guest address]
//! mov r11, r10
//! shr r11, 7
//! and r11d, 0x3fe0            ; 512 entries of 32 bytes
//! xor r10, gs:[r11 + TAG]     ; the read or the write tag
//! cmp r10, 4096 - size        ; another page, or an access that crosses its end
//! ja  slow
//! add r10, gs:[r11 + PAGE]
//! ```
//!
//! After it the operand is `[r10]`, r11 is free, and the host's flags are gone. The two other kinds
//! have no index to compute: an address known now has its slot built in, and one off rsp uses the entry
//! kept for the stack.

use emu_x86cpu::offset;
use emu_x86dec::{Mem, Reg};
use emu_x86math::{ENTRY, INDEX_SHIFT, PAGE, page_tag, tlb_offset};

use crate::emit::{A, Address, Alu, Asm, Bytes, NE, Opcode, Rm};
use crate::regs::{Home, RSP, SCRATCH, SCRATCH2, STACK, home};
use crate::{Gen, area};

/// The TLB's entries. Piece 11 may try others: only this and the area's layout change.
pub(crate) const SLOTS: u32 = 512;
/// `emu_x86math::tlb_mask(SLOTS)`.
pub(crate) const MASK: u32 = (SLOTS - 1) * ENTRY;
/// The fields of an entry.
const READ_TAG: usize = 0;
const WRITE_TAG: usize = 8;
const HOST_PAGE: usize = 16;

/// What an instruction does to its memory operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Access {
    /// Also for one that reads first: it faults as a write.
    pub write: bool,
    /// 1 to 16 bytes.
    pub size: u16,
}

/// A linear address, as the generator tells them apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// rsp and a constant.
    Stack(i32),
    /// Known when the block is translated: relative to RIP, or absolute.
    Fixed(u64),
    Other(Sum),
}

/// A sum of guest registers, by number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sum {
    base: Option<u8>,
    /// With the scale's logarithm.
    index: Option<(u8, u8)>,
    disp: i32,
    /// Where the base of FS or GS is in the area.
    segment: Option<usize>,
    /// The sum before the segment's base wraps at 4 GiB.
    narrow: bool,
}

impl Place {
    /// Of a 64-bit instruction's operand. `None` for a form this doesn't know.
    pub fn new(m: &Mem) -> Option<Place> {
        let segment = match m.seg {
            Reg::FS => Some(emu_x86cpu::seg::FS),
            Reg::GS => Some(emu_x86cpu::seg::GS),
            _ => None,
        };
        let segment = segment.map(|s| area::STATE + offset::SEG + s * offset::SEGMENT_SIZE + offset::SEGMENT_BASE);
        let narrow = m.addr_size == 4;
        let number = |r: Reg| r.is_gpr().then(|| r.number() as u8);
        let base = m.base.map(number);
        let index = m.index.map(number);
        if base == Some(None) || index == Some(None) || m.addr_size == 2 {
            return None;
        }
        let (base, index) = (base.flatten(), index.flatten());
        match (base, index, segment) {
            (None, None, None) => return Some(Place::Fixed(m.disp)),
            (Some(RSP), None, None) if !narrow => return Some(Place::Stack(m.disp as i32)),
            // Relative to RIP and to a segment: the sum doesn't fit a displacement. Compilers don't write it.
            (None, None, Some(_)) if i32::try_from(m.disp as i64).is_err() => return None,
            _ => {}
        }
        let index = index.map(|r| (r, m.scale.trailing_zeros() as u8));
        Some(Place::Other(Sum { base, index, disp: m.disp as i32, segment, narrow }))
    }

    /// Whether an access of `size` bytes can be checked at all: one at a fixed place that crosses a page
    /// can't pass.
    pub fn fits(self, size: u16) -> bool {
        if let Place::Fixed(va) = self { va % PAGE + u64::from(size) <= PAGE } else { true }
    }

    /// Puts the address in [`SCRATCH`]. Leaves the flags, and changes [`SCRATCH2`].
    pub fn address(self, asm: &mut Asm) {
        match self {
            Place::Stack(disp) => add_constant(asm, STACK, disp),
            Place::Fixed(va) => asm.constant(SCRATCH, va),
            Place::Other(s) => s.address(asm),
        }
    }
}

/// `lea r10, [from + disp]`.
fn add_constant(asm: &mut Asm, from: u8, disp: i32) {
    if disp == 0 {
        asm.mov(SCRATCH, from);
    } else {
        asm.lea(SCRATCH, Address { base: Some(from), index: None, disp }, 8);
    }
}

impl Sum {
    fn address(self, asm: &mut Asm) {
        // Registers kept in the area come to the scratch ones.
        let mut to = |guest: u8, scratch: u8| match home(guest) {
            Home::Host(r) => r,
            Home::Area(m) => {
                asm.load(scratch, m, 8);
                scratch
            }
        };
        let base = self.base.map(|r| to(r, SCRATCH));
        let index = self.index.map(|(r, scale)| (to(r, SCRATCH2), scale));
        let sum = Address { base, index, disp: self.disp };
        match (self.segment, base, index) {
            // The segment's base is the one register more that `lea` takes.
            (Some(s), _, None) if !self.narrow => {
                asm.load(SCRATCH2, Rm::area(s), 8);
                asm.lea(SCRATCH, Address { index: base.map(|b| (b, 0)), base: Some(SCRATCH2), ..sum }, 8);
            }
            (segment, _, _) => {
                asm.lea(SCRATCH, sum, if self.narrow { 4 } else { 8 });
                if let Some(s) = segment {
                    asm.load(SCRATCH2, Rm::area(s), 8);
                    asm.lea(SCRATCH, Address { base: Some(SCRATCH), index: Some((SCRATCH2, 0)), disp: 0 }, 8);
                }
            }
        }
    }
}

impl Gen<'_> {
    /// Checks an access and returns its operand on the host. Before anything of the instruction has
    /// changed the guest's state. Changes both scratch registers and the host's flags.
    pub fn check(&mut self, place: Place, access: Access) -> Rm {
        self.flags.clobber(&mut self.asm, &mut self.counts);
        // Where the way out of line comes back to: it finds the registers as they are here.
        let again = self.asm.here();
        let tag = if access.write { WRITE_TAG } else { READ_TAG };
        let limit = PAGE as i32 - i32::from(access.size);
        let (slow, operand) = match place {
            Place::Stack(_) => {
                self.counts.stack += 1;
                place.address(&mut self.asm);
                let entry = area::STACK_ENTRY[usize::from(self.key.mode.cpl() == 3)];
                (self.compare(Rm::area(entry + tag), limit, Rm::area(entry + HOST_PAGE)), Rm::at(SCRATCH, 0))
            }
            Place::Fixed(va) => {
                self.counts.fixed += 1;
                (self.fixed(va, tag), Rm::at(SCRATCH, (va % PAGE) as i32))
            }
            Place::Other(_) => {
                self.counts.table += 1;
                place.address(&mut self.asm);
                let table = self.table();
                self.asm.mov(SCRATCH2, SCRATCH);
                // shr r11, INDEX_SHIFT
                self.asm.modrm(Opcode::sized(0xc1, 8), 5, Rm::Reg(SCRATCH2), Bytes::None, &[INDEX_SHIFT as u8]);
                self.asm.alu_imm(Alu::And, Rm::Reg(SCRATCH2), MASK as i32, 4);
                (
                    self.compare(Rm::area_at(SCRATCH2, table + tag), limit, Rm::area_at(SCRATCH2, table + HOST_PAGE)),
                    Rm::at(SCRATCH, 0),
                )
            }
        };
        self.miss(slow, again, place, access);
        operand
    }

    /// The table this block's accesses use: user code has only user pages, and so has the kernel for the
    /// accesses it makes between `stac` and `clac`, as far as anyone can tell from here.
    fn table(&self) -> usize {
        let mode = self.key.mode;
        if mode.cpl() == 3 || mode.has(emu_x86cpu::CodeMode::USER_PAGES) { area::USER_TLB } else { area::KERNEL_TLB }
    }

    /// From the address in [`SCRATCH`] to the host's. Returns the jump that is taken when it fails.
    fn compare(&mut self, tag: Rm, limit: i32, page: Rm) -> u32 {
        self.asm.alu(Alu::Xor, SCRATCH, tag, 8);
        self.asm.alu_imm(Alu::Cmp, Rm::Reg(SCRATCH), limit, 8);
        let slow = self.asm.jcc(A);
        self.asm.alu(Alu::Add, SCRATCH, page, 8);
        slow
    }

    /// The check of an address known now, whose access stays in its page: the tag is a constant, and so
    /// is the slot. Leaves the host page in [`SCRATCH`].
    fn fixed(&mut self, va: u64, tag: usize) -> u32 {
        let slot = self.table() + tlb_offset(va, MASK) as usize;
        let page = page_tag(va);
        if let Ok(short) = i32::try_from(page as i64) {
            self.asm.modrm(Opcode::sized(0x81, 8), Alu::Cmp as u8, Rm::area(slot + tag), Bytes::None, &short.to_le_bytes());
        } else {
            self.asm.constant(SCRATCH, page);
            self.asm.alu(Alu::Cmp, SCRATCH, Rm::area(slot + tag), 8);
        }
        let slow = self.asm.jcc(NE);
        self.asm.load(SCRATCH, Rm::area(slot + HOST_PAGE), 8);
        slow
    }
}
