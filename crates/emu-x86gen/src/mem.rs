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
//! kept for the stack. An access through that entry can fault on the host ([`crate`], "The kept stack
//! entry"), so it gets a point of its own ([`Gen::touch`]).

use emu_x86cpu::{CodeMode, offset};
use emu_x86dec::{Mem, Reg};
use emu_x86math::{ENTRY, INDEX_SHIFT, PAGE, page_tag, tlb_offset};

use crate::emit::{A, Address, Alu, Asm, Bytes, NE, Opcode, Rm};
use crate::flow::Cold;
use crate::regs::{Home, RBP, RSP, SCRATCH, SCRATCH2, STACK, home};
use crate::size::{Part, Path};
use crate::{Gen, Tally, area};

/// `emu_x86math::tlb_mask`, which can't make a constant.
pub(crate) const MASK: u32 = (area::TLB_ENTRIES - 1) * ENTRY;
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
    /// In one step with the write. Across two cache lines that stops every CPU of the host, and Linux slows the
    /// thread down for it or ends the process (split_lock_detect): the interpreter does those.
    pub locked: bool,
}

/// Bytes in a cache line.
const LINE: u16 = 64;

/// A linear address, as the generator tells them apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// rsp and a constant.
    Stack(i32),
    /// Known when the block is translated: relative to RIP, or absolute.
    Fixed(u64),
    /// Relative to RIP in a shared block: as if that were in [`SHARED_PAGE`](crate::SHARED_PAGE).
    Near(u64),
    Other(Sum),
    /// The 4 or 8 bytes with the bit that a register numbers, from a sum on.
    Bit(Sum, u8, u8),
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
    /// Where rbp points.
    pub const FRAME: Place = Place::Other(Sum { base: Some(RBP), index: None, disp: 0, segment: None, narrow: false });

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

    /// Whether an access can be checked at all: one at a fixed place that crosses a page can't pass, nor a
    /// locked one that crosses a line.
    pub fn fits(self, access: Access) -> bool {
        let within = if access.locked { LINE.into() } else { PAGE };
        if let Place::Fixed(va) | Place::Near(va) = self { va % within + u64::from(access.size) <= within } else { true }
    }

    /// Where bit `number` is, a register's value, counted from here in words of `size` bytes. `None` where this doesn't know a form.
    pub fn bit(self, number: u8, size: u8) -> Option<Place> {
        let sum = |base| Sum { base, index: None, disp: 0, segment: None, narrow: false };
        Some(match self {
            Place::Stack(disp) => Place::Bit(Sum { disp, ..sum(Some(RSP)) }, number, size),
            Place::Fixed(va) => Place::Bit(Sum { disp: i32::try_from(va as i64).ok()?, ..sum(None) }, number, size),
            Place::Other(s) => Place::Bit(s, number, size),
            Place::Near(_) | Place::Bit(..) => return None,
        })
    }

    /// Puts the address in [`SCRATCH`]. Leaves the flags but for [`Place::Bit`], and changes [`SCRATCH2`].
    pub fn address(self, asm: &mut Asm) {
        match self {
            Place::Stack(disp) => add_constant(asm, STACK, disp),
            Place::Fixed(va) => asm.constant(SCRATCH, va),
            Place::Near(va) => asm.own_address(SCRATCH, va),
            Place::Other(s) => s.address(asm),
            Place::Bit(s, number, size) => {
                s.address(asm);
                bit_word(asm, number, size);
            }
        }
    }

    /// Puts the address without the segment's base in `to`, cut to `size` bytes, as `lea` does. Leaves the
    /// flags, and changes both scratch registers.
    pub fn offset(self, asm: &mut Asm, to: u8, size: u8) {
        match self {
            Place::Stack(disp) => asm.lea(to, Address { base: Some(STACK), index: None, disp }, size),
            Place::Fixed(va) => asm.constant(to, if size == 4 { va & 0xffff_ffff } else { va }),
            Place::Near(va) => {
                // Not in `to`, which may be two bytes that leave the others.
                asm.own_address(SCRATCH, va);
                asm.lea(to, Address { base: Some(SCRATCH), index: None, disp: 0 }, size);
            }
            Place::Other(s) | Place::Bit(s, ..) => {
                let sum = s.registers(asm);
                asm.lea(to, sum, if s.narrow { 4 } else { size });
            }
        }
    }
}

/// Adds to [`SCRATCH`] the distance of the word that has bit `number`, which has a sign (SDM 2A, BT). Changes [`SCRATCH2`] and the flags.
fn bit_word(asm: &mut Asm, number: u8, size: u8) {
    let from = match home(number) {
        Home::Host(r) => Rm::Reg(r),
        Home::Area(m) => m,
    };
    // movsxd r11, r32 for a 32-bit one
    asm.modrm(Opcode::sized(if size == 8 { 0x8b } else { 0x63 }, 8), SCRATCH2, from, Bytes::None, &[]);
    let (bits, scale) = if size == 8 { (6, 3) } else { (5, 2) };
    asm.modrm(Opcode::sized(0xc1, 8), 7, Rm::Reg(SCRATCH2), Bytes::None, &[bits]);
    asm.lea(SCRATCH, Address { base: Some(SCRATCH), index: Some((SCRATCH2, scale)), disp: 0 }, 8);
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
    /// The base register and the distance from it, if there is nothing else.
    pub fn simple(self) -> Option<(u8, i32)> {
        if self.index.is_some() || self.segment.is_some() || self.narrow { None } else { self.base.map(|b| (b, self.disp)) }
    }

    /// Brings the registers kept in the area to the scratch ones. The segment's base is left out.
    fn registers(self, asm: &mut Asm) -> Address {
        let mut to = |guest: u8, scratch: u8| match home(guest) {
            Home::Host(r) => r,
            Home::Area(m) => {
                asm.load(scratch, m, 8);
                scratch
            }
        };
        let base = self.base.map(|r| to(r, SCRATCH));
        let index = self.index.map(|(r, scale)| (to(r, SCRATCH2), scale));
        Address { base, index, disp: self.disp }
    }

    fn address(self, asm: &mut Asm) {
        let sum = self.registers(asm);
        match self.segment {
            // The segment's base is the one register more that `lea` takes.
            Some(s) if sum.index.is_none() && !self.narrow => {
                asm.load(SCRATCH2, Rm::area(s), 8);
                asm.lea(SCRATCH, Address { base: Some(SCRATCH2), index: sum.base.map(|b| (b, 0)), disp: sum.disp }, 8);
            }
            segment => {
                asm.lea(SCRATCH, sum, if self.narrow { 4 } else { 8 });
                if let Some(s) = segment {
                    asm.load(SCRATCH2, Rm::area(s), 8);
                    asm.lea(SCRATCH, Address { base: Some(SCRATCH), index: Some((SCRATCH2, 0)), disp: 0 }, 8);
                }
            }
        }
    }
}

/// A check that failed, out of line.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Miss {
    /// The displacement of the jump that comes here.
    at: u32,
    /// Where the access is.
    done: u32,
    place: Place,
    access: Access,
}

impl Gen<'_> {
    /// TEMPORARY. Whether an earlier check of the block could have been this one's too, and counts it.
    fn covered(&mut self, place: Place, access: Access) -> bool {
        let (stack, base, at) = match place {
            Place::Stack(disp) => (true, 4, self.moved.wrapping_add(disp)),
            Place::Other(sum) => match sum.simple() {
                Some((base, disp)) => (false, base, disp),
                None => return false,
            },
            _ => return false,
        };
        if access.locked {
            return false;
        }
        let near = |s: &crate::Seen| s.base == base && s.at.abs_diff(at) < 512;
        let ahead = self.seen.iter().any(near);
        let covered = self.seen.iter().any(|s| near(s) && (s.write || !access.write));
        let first = self.seen.iter_mut().find(|s| near(s));
        let group = first.is_some_and(|s| !std::mem::replace(&mut s.used, true));
        let c = &mut self.counts;
        let (of, of_ahead, groups) = if stack {
            (&mut c.stack_covered, &mut c.stack_covered_ahead, &mut c.stack_groups)
        } else {
            (&mut c.table_covered, &mut c.table_covered_ahead, &mut c.table_groups)
        };
        *of += u64::from(covered);
        *of_ahead += u64::from(ahead);
        *groups += u64::from(group);
        // One group a stretch: what isn't the first of its own stretch joins it.
        self.seen.push(crate::Seen { base, at, write: access.write, used: ahead });
        ahead
    }

    /// Checks an access and returns its operand on the host. Before anything of the instruction has
    /// changed the guest's state. Changes both scratch registers and the host's flags.
    pub fn check(&mut self, place: Place, access: Access) -> Rm {
        self.kept = matches!(place, Place::Stack(_));
        self.tally(
            match place {
                Place::Stack(_) => Tally::Stack,
                Place::Fixed(_) => Tally::Fixed,
                Place::Near(_) | Place::Other(_) | Place::Bit(..) => Tally::Table,
            },
            1,
        );
        // A bit's address is worked out with the flags gone, on the way out too: a point there needs a record, which a source without one
        // whose host copy an earlier check has lost doesn't give.
        if matches!(place, Place::Bit(..)) {
            self.flags.recorded(&mut self.asm, self.counts);
        }
        let covered = self.covered(place, access);
        self.counts.why = match place {
            _ if covered => 4,
            Place::Stack(_) => 2,
            Place::Fixed(_) => 3,
            _ => 1,
        };
        self.flags.clobber(self.kept || matches!(place, Place::Bit(..)), &mut self.asm, self.counts);
        self.counts.why = 0;
        let tag = if access.write { WRITE_TAG } else { READ_TAG };
        let limit = PAGE as u32 - u32::from(access.size);
        let was = self.asm.turn(match place {
            Place::Stack(_) => Part::Stack,
            Place::Fixed(_) => Part::Fixed,
            _ => Part::Address,
        });
        let (at, operand) = match place {
            Place::Stack(_) => {
                self.counts.stack += 1;
                place.address(&mut self.asm);
                self.in_a_line(access);
                let entry = area::STACK_ENTRY[usize::from(self.mode.cpl() == 3)] as u32;
                // xor r10, gs:[entry]; cmp r10, limit; ja; add r10, gs:[entry + HOST_PAGE]
                self.asm.template(
                    [
                        0x65, 0x4c, 0x33, 0x14, 0x25, 0, 0, 0, 0, 0x49, 0x81, 0xfa, 0, 0, 0, 0, 0x0f, 0x87, 0, 0, 0, 0, 0x65, 0x4c, 0x03,
                        0x14, 0x25, 0, 0, 0, 0,
                    ],
                    [(5, entry), (12, limit), (27, entry + HOST_PAGE as u32)],
                );
                (self.asm.here() - 13, Rm::at(SCRATCH, 0))
            }
            Place::Fixed(va) => {
                self.counts.fixed += 1;
                (self.fixed(va, tag), Rm::at(SCRATCH, (va % PAGE) as i32))
            }
            Place::Near(_) | Place::Other(_) | Place::Bit(..) => {
                self.counts.table += 1;
                place.address(&mut self.asm);
                self.in_a_line(access);
                let table = self.table();
                self.asm.turn(Part::Table);
                // mov r11, r10; shr r11, INDEX_SHIFT; and r11d, MASK; xor r10, gs:[r11 + tag]; cmp r10, limit; ja;
                // add r10, gs:[r11 + page]
                self.asm.template(
                    [
                        0x4d,
                        0x89,
                        0xd3,
                        0x49,
                        0xc1,
                        0xeb,
                        INDEX_SHIFT as u8,
                        0x41,
                        0x81,
                        0xe3,
                        0,
                        0,
                        0,
                        0,
                        0x65,
                        0x4d,
                        0x33,
                        0x93,
                        0,
                        0,
                        0,
                        0,
                        0x49,
                        0x81,
                        0xfa,
                        0,
                        0,
                        0,
                        0,
                        0x0f,
                        0x87,
                        0,
                        0,
                        0,
                        0,
                        0x65,
                        0x4d,
                        0x03,
                        0x93,
                        0,
                        0,
                        0,
                        0,
                    ],
                    [(10, MASK), (18, (table + tag) as u32), (25, limit), (39, (table + HOST_PAGE) as u32)],
                );
                (self.asm.here() - 12, Rm::at(SCRATCH, 0))
            }
        };
        self.asm.turn(was);
        let miss = Miss { at, done: self.asm.here(), place, access };
        self.out_of_line(Cold::Miss(miss));
        if self.kept {
            self.flags.recorded(&mut self.asm, self.counts);
        }
        operand
    }

    /// Leaves a locked access at the address in [`SCRATCH`] to the interpreter if it crosses into another cache line. One
    /// at a multiple of its size doesn't, and nearly all are: only the others are looked at closely. The
    /// host's flags are lost. 16 bytes need no look: `cmpxchg16b` faults unless they are aligned.
    fn in_a_line(&mut self, access: Access) {
        if access.locked && matches!(access.size, 2 | 4 | 8) {
            // test r10b, size - 1
            self.asm.bytes(&[0x41, 0xf6, 0xc2, access.size as u8 - 1]);
            let at = self.asm.jcc(NE);
            self.out_of_line(Cold::Line { at, on: self.asm.here(), size: access.size as u8 });
        }
    }

    /// The closer look. Changes [`SCRATCH2`].
    pub fn misaligned(&mut self, on: u32, size: u8) {
        self.asm.mov(SCRATCH2, SCRATCH);
        // and r11d, 63; cmp r11d, 64 - size; ja
        self.asm.bytes(&[0x41, 0x83, 0xe3, LINE as u8 - 1]);
        self.asm.alu_imm(Alu::Cmp, Rm::Reg(SCRATCH2), i32::from(LINE) - i32::from(size), 4);
        let crosses = self.asm.jcc(A);
        self.asm.jmp_back(on);
        self.asm.land(crosses);
        self.interpret();
    }

    /// Right before the host instruction that makes the access: through the kept entry it can fault.
    pub fn touch(&mut self) {
        if self.kept {
            self.point();
        }
    }

    /// The table this block's accesses use: user code has only user pages, and kernel code only its own, unless it is between `stac` and
    /// `clac` or SMAP is off.
    pub fn table(&self) -> usize {
        let mode = self.mode;
        if mode.cpl() == 3 {
            area::USER_TLB
        } else if mode.has(CodeMode::USER_PAGES) {
            area::BOTH_TLB
        } else {
            area::KERNEL_TLB
        }
    }

    /// The check of an address known now, whose access stays in its page: the tag is a constant, and so
    /// is the slot. Leaves the host page in [`SCRATCH`].
    fn fixed(&mut self, va: u64, tag: usize) -> u32 {
        let slot = self.table() + tlb_offset(va, MASK) as usize;
        let page = page_tag(va);
        if let Ok(short) = i32::try_from(page as i64) {
            self.asm.alu_imm(Alu::Cmp, Rm::area(slot + tag), short, 8);
        } else {
            self.asm.constant(SCRATCH, page);
            self.asm.alu(Alu::Cmp, SCRATCH, Rm::area(slot + tag), 8);
        }
        let slow = self.asm.jcc(NE);
        self.asm.load(SCRATCH, Rm::area(slot + HOST_PAGE), 8);
        slow
    }

    /// The call of `MISS`, which answers with the offset in the page and the host page. Its point is
    /// placed already.
    pub fn missed(&mut self, m: &Miss) {
        self.asm.mark(match m.place {
            Place::Stack(_) => Path::MissStack,
            Place::Fixed(_) => Path::MissFixed,
            _ => Path::MissTable,
        });
        m.place.address(&mut self.asm);
        let kept = matches!(m.place, Place::Stack(_));
        let word = area::access(self.mode, m.access.size.into(), m.access.write, kept);
        self.asm.constant(SCRATCH2, word.into());
        self.call(area::stub::MISS);
        if let Place::Fixed(_) = m.place {
            self.asm.mov(SCRATCH, SCRATCH2);
        } else {
            self.asm.lea(SCRATCH, Address { base: Some(SCRATCH), index: Some((SCRATCH2, 0)), disp: 0 }, 8);
        }
        self.asm.jmp_back(m.done);
    }

    /// The jumps that come here.
    pub fn land_miss(&mut self, m: &Miss) {
        self.asm.land(m.at);
    }
}
