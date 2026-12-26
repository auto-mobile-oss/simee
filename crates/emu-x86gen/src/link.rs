//! From one block to the next: the forms of an exit, polls, the check of a page's number, and a guest's
//! calls and returns on the host's `call` and `ret`. The crate's description has the rules, under
//! "Polls" and "Exits".
//!
//! The guest's flags are in the host's at every exit, so what is compared here is compared with `lea` and
//! `jrcxz`, which leave them alone.

use emu_x86math::{PAGE, align_padding, page_tag};

use crate::emit::{Address, Alu, Asm, Bytes, NE, Opcode, Rm};
use crate::flags::{given, needed};
use crate::flow::Cold;
use crate::regs::{RCX, SCRATCH, SCRATCH2};
use crate::size::{Part, Path};
use crate::{Beyond, Exit, ExitKind, Gen, SHARED_INNER, Tally, area};

/// How an exit leaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Go {
    Jump,
    /// On a condition code.
    If(u8),
    /// A guest's call.
    Call,
    /// Where a call came back. The page may be another by now, even at the same address.
    Returned,
}

impl Gen<'_> {
    /// Leaves for `target`, with the guest's flags in the host's.
    pub fn exit(&mut self, how: Go, target: u64) {
        let was = self.asm.turn(Part::Exit);
        needed(&self.asm);
        // The displacement's four bytes are zeros for now.
        let (opcode, len) = match how {
            Go::If(c) => (0x800f | u64::from(c) << 8, 2),
            Go::Jump | Go::Returned => (0xe9, 1),
            Go::Call => (0xe8, 1),
        };
        // A link is to a block of this one's mode. The one behind a returned call has looked. A shared block doesn't know what is at its
        // address in another page.
        if self.mode != self.key.mode && how != Go::Returned || self.asm.shared && self.leaves(target) {
            self.asm.low(opcode, len as usize + 4);
            self.out_of_line(Cold::Away(self.asm.here() - 4, target));
            self.asm.turn(was);
            return;
        }
        let same = how != Go::Returned && page_tag(target) == page_tag(self.key.pc);
        let kind = if same { ExitKind::SamePage } else { ExitKind::OtherPage };
        let exit = self.asm.turn(Part::Pad);
        pad(&mut self.asm, len);
        self.asm.turn(exit);
        self.asm.low(opcode, len as usize + 4);
        let number = self.exits.len() as u16;
        self.exits.push(Exit { at: self.asm.here() - 4, kind, target });
        self.out_of_line(Cold::Landing(number));
        self.asm.turn(was);
    }

    /// Leaves for the address in [`SCRATCH2`], with the guest's flags in the host's.
    pub fn indirect(&mut self) {
        let was = self.asm.turn(Part::Indirect);
        needed(&self.asm);
        self.constant_mode();
        self.jump(area::stub::INDIRECT);
        self.asm.turn(was);
    }

    /// What `INDIRECT` and a returned call take beside the address.
    pub fn constant_mode(&mut self) {
        self.asm.constant(SCRATCH, self.mode.0.into());
    }

    /// `jmp gs:[stub]`.
    pub fn jump(&mut self, stub: usize) {
        self.asm.modrm(Opcode::sized(0xff, 4), 4, Rm::area(stub), Bytes::None, &[]);
    }

    pub fn leaves(&self, target: u64) -> bool {
        page_tag(target) != page_tag(self.key.pc)
    }

    /// Whether a branch to `target` takes a poll: backward in the page, itself included, or out of it.
    pub fn polls(&self, target: u64) -> bool {
        self.leaves(target) || target <= self.key.pc.wrapping_add(self.guest.into())
    }

    /// Asks whether somebody wants the vCPU, before the instruction being translated does anything.
    /// `checked`: a TLB check follows, which takes the host's flags anyway.
    pub fn poll(&mut self, checked: bool) {
        let was = self.asm.turn(Part::Poll);
        self.tally(Tally::Poll, 1);
        let request = Rm::area(area::REQUEST);
        if !checked && self.flags.only_host() {
            self.counts.flagless += 1;
            self.asm.mov(SCRATCH2, RCX);
            self.asm.load(RCX, request, 4);
            // jrcxz past the jump
            self.asm.bytes(&[0xe3, 5, 0xe9, 0, 0, 0, 0]);
            let at = self.asm.here() - 4;
            self.asm.mov(RCX, SCRATCH2);
            let on = self.asm.here();
            self.out_of_line(Cold::Poll { at, on, spared: true });
        } else {
            self.counts.why = 5;
            self.flags.clobber(checked, &mut self.asm, self.counts);
            self.counts.why = 0;
            self.asm.alu_imm(Alu::Cmp, request, 0, 4);
            let at = self.asm.jcc(NE);
            let on = self.asm.here();
            self.out_of_line(Cold::Poll { at, on, spared: false });
        }
        self.asm.turn(was);
    }

    /// Where the callee's `ret` arrives, or another's: r11 is the address the guest returned to and r10 the
    /// mode it did so in. Goes on at `next` if they are this call's.
    pub fn returned(&mut self, next: u64) {
        let was = self.asm.turn(Part::Returned);
        self.mode = self.key.mode;
        given(&self.asm);
        // It could compare the offset, but not whose page this is: another's word is in the area by now.
        if self.asm.shared {
            self.jump(area::stub::INDIRECT);
            self.asm.turn(was);
            return;
        }
        let rcx = Rm::area(area::SPILL);
        self.asm.store(rcx, RCX);
        let away = self.key.mode.0.wrapping_neg() as i32;
        self.asm.lea(RCX, Address { base: Some(SCRATCH), index: None, disp: away }, 4);
        // jrcxz past the short jump
        self.asm.bytes(&[0xe3, 2, 0xeb, 0]);
        let another_mode = self.asm.here() - 1;
        if let Ok(away) = i32::try_from(next.wrapping_neg() as i64) {
            self.asm.lea(RCX, Address { base: Some(SCRATCH2), index: None, disp: away }, 8);
        } else {
            self.asm.constant(RCX, next.wrapping_neg());
            self.asm.lea(RCX, Address { base: Some(RCX), index: Some((SCRATCH2, 0)), disp: 0 }, 8);
        }
        self.asm.bytes(&[0xe3, 0]);
        let here = self.asm.here() - 1;
        self.asm.land_short(another_mode);
        self.tally_with(RCX, Tally::ReturnedElsewhere, 1);
        self.asm.load(RCX, rcx, 8);
        self.jump(area::stub::INDIRECT);
        self.asm.land_short(here);
        self.tally_with(RCX, Tally::Returned, 1);
        self.asm.load(RCX, rcx, 8);
        self.exit(Go::Returned, next);
        self.asm.turn(was);
    }

    /// How a shared block begins: where the jump cache leads to, which comes with the block's address in [`SCRATCH2`], and [`SHARED_INNER`]
    /// bytes on, where its own page does. One run in some asks for a block of this address.
    pub fn shared_start(&mut self) {
        let was = self.asm.turn(Part::SharedStart);
        given(&self.asm);
        let offset = (self.key.pc % PAGE) as u32;
        // lea r11, [r11 - offset]; mov gs:[PAGE_BASE], r11
        let base = area::PAGE_BASE as u32;
        self.asm
            .template([0x4d, 0x8d, 0x9b, 0, 0, 0, 0, 0x65, 0x4c, 0x89, 0x1c, 0x25, 0, 0, 0, 0], [(3, offset.wrapping_neg()), (12, base)]);
        debug_assert_eq!(self.asm.here(), SHARED_INNER);
        let left = Rm::area(area::SHARED_LEFT);
        self.asm.mov(SCRATCH2, RCX);
        self.asm.load(RCX, left, 4);
        self.asm.lea(RCX, Address { base: Some(RCX), index: None, disp: -1 }, 4);
        self.asm.modrm(Opcode::sized(0x89, 4), RCX, left, Bytes::None, &[]);
        // jrcxz to the jump past the short one
        self.asm.bytes(&[0xe3, 2, 0xeb, 5, 0xe9, 0, 0, 0, 0]);
        self.out_of_line(Cold::Own(self.asm.here() - 4));
        self.asm.mov(RCX, SCRATCH2);
        self.asm.turn(was);
    }

    /// Goes on only if the next page is the one that `beyond` says and begins with the same `len` bytes. Before anything else in the block.
    pub fn goes_on(&mut self, beyond: &Beyond<'_>, len: usize) {
        self.flags.clobber(false, &mut self.asm, self.counts);
        let table = if self.key.mode.cpl() == 3 { area::USER_PAGES } else { area::KERNEL_PAGES };
        let next = self.key.pc.wrapping_add(PAGE);
        self.asm.alu_imm(Alu::Cmp, Rm::area(table + area::page_offset(next)), beyond.number as i32, 4);
        self.interpret_if_not_equal();
        self.asm.constant(SCRATCH, beyond.host);
        let mut at = 0;
        while at < len {
            // The largest piece that is left, up to 8 bytes.
            let size = 1 << (len - at).min(8).ilog2();
            let (from, bytes) = (Rm::at(SCRATCH, at as i32), &beyond.bytes[at..at + size]);
            match size {
                8 => {
                    self.asm.constant(SCRATCH2, bytes.iter().rev().fold(0, |all, b| all << 8 | u64::from(*b)));
                    self.asm.alu(Alu::Cmp, SCRATCH2, from, 8);
                }
                1 => self.asm.modrm(Opcode::sized(0x80, 1), Alu::Cmp as u8, from, Bytes::None, bytes),
                _ => self.asm.modrm(Opcode::sized(0x81, size as u8), Alu::Cmp as u8, from, Bytes::None, bytes),
            }
            self.interpret_if_not_equal();
            at += size;
        }
    }

    fn interpret_if_not_equal(&mut self) {
        let at = self.asm.jcc(NE);
        self.out_of_line(Cold::Interpret(at));
    }

    /// The entry for links from other pages: goes on to the block if its page, `number`, is the one this process
    /// has here. Returns its offset.
    pub fn outer(&mut self, number: u32) -> u32 {
        given(&self.asm);
        let was = self.asm.turn(Part::Outer);
        let at = self.asm.here();
        self.asm.mark(Path::Outer);
        let table = if self.key.mode.cpl() == 3 { area::USER_PAGES } else { area::KERNEL_PAGES };
        self.tally(Tally::Outer, 1);
        self.asm.mov(SCRATCH2, RCX);
        self.asm.load(RCX, Rm::area(table + area::page_offset(self.key.pc)), 4);
        self.asm.lea(RCX, Address { base: Some(RCX), index: None, disp: number.wrapping_neg() as i32 }, 4);
        self.asm.bytes(&[0xe3, 0]);
        let same = self.asm.here() - 1;
        self.asm.mov(RCX, SCRATCH2);
        self.tally(Tally::OuterWrong, 1);
        self.asm.mark(Path::OuterWrong);
        self.asm.constant(SCRATCH2, self.key.pc);
        self.indirect();
        self.asm.land_short(same);
        self.asm.mov(RCX, SCRATCH2);
        self.asm.jmp_back(0);
        self.asm.turn(was);
        at
    }
}

/// Makes the displacement of a jump with `opcode` bytes of opcode a multiple of 4.
fn pad(asm: &mut Asm, opcode: u32) {
    let len = align_padding(asm.here(), opcode);
    // nop; 66 nop; nop dword ptr [rax]
    asm.low([0, 0x90, 0x9066, 0x00_1f0f][len as usize], len as usize);
}
