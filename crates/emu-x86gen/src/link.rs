//! From one block to the next: the forms of an exit, polls, the check of a page's number, and a guest's
//! calls and returns on the host's `call` and `ret`. The crate's description has the rules, under
//! "Polls" and "Exits".
//!
//! The guest's flags are in the host's at every exit, so what is compared here is compared with `lea` and
//! `jrcxz`, which leave them alone.

use emu_x86math::{align_padding, page_tag};

use crate::count::Site;
use crate::emit::{Address, Alu, Asm, Bytes, NE, Opcode, Rm};
use crate::flags::{given, needed};
use crate::flow::Cold;
use crate::regs::{RCX, SCRATCH, SCRATCH2};
use crate::{Exit, ExitKind, Gen, Tally, area};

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
        needed(&self.asm);
        // A link is to a block of this one's mode. The one behind a returned call has looked.
        if self.mode != self.key.mode && how != Go::Returned {
            let opcode: &[u8] = match how {
                Go::If(c) => &[0x0f, 0x80 | c],
                Go::Call => &[0xe8],
                _ => &[0xe9],
            };
            self.asm.bytes(opcode);
            self.asm.bytes(&[0; 4]);
            self.out_of_line(Cold::Away(self.asm.here() - 4, target));
            return;
        }
        let opcode: &[u8] = match how {
            Go::If(c) => &[0x0f, 0x80 | c],
            Go::Jump | Go::Returned => &[0xe9],
            Go::Call => &[0xe8],
        };
        let same = how != Go::Returned && page_tag(target) == page_tag(self.key.pc);
        let kind = if same { ExitKind::SamePage } else { ExitKind::OtherPage };
        pad(&mut self.asm, opcode.len() as u32);
        self.asm.bytes(opcode);
        let number = self.exits.len() as u16;
        self.exits.push(Exit { at: self.asm.here(), kind, target });
        self.asm.bytes(&[0; 4]);
        self.out_of_line(Cold::Landing(number));
    }

    /// Leaves for the address in [`SCRATCH2`], with the guest's flags in the host's.
    pub fn indirect(&mut self) {
        needed(&self.asm);
        self.constant_mode();
        self.jump(area::stub::INDIRECT);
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
        self.tally(Tally::Poll, 1);
        let request = Rm::area(area::REQUEST);
        if !checked && self.flags.only_host() {
            self.counts.flagless += 1;
            self.tally_flagless();
            self.asm.mov(SCRATCH2, RCX);
            self.asm.load(RCX, request, 4);
            // jrcxz past the jump
            self.asm.bytes(&[0xe3, 5, 0xe9, 0, 0, 0, 0]);
            let at = self.asm.here() - 4;
            self.asm.mov(RCX, SCRATCH2);
            let on = self.asm.here();
            self.out_of_line(Cold::Poll { at, on, spared: true });
        } else {
            self.tally_clobber(Site::Poll, checked, None);
            self.flags.clobber(checked, &mut self.asm, self.counts);
            self.asm.alu_imm(Alu::Cmp, request, 0, 4);
            let at = self.asm.jcc(NE);
            let on = self.asm.here();
            self.out_of_line(Cold::Poll { at, on, spared: false });
        }
    }

    /// Where the callee's `ret` arrives, or another's: r11 is the address the guest returned to and r10 the
    /// mode it did so in. Goes on at `next` if they are this call's.
    pub fn returned(&mut self, next: u64) {
        self.mode = self.key.mode;
        given(&self.asm);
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
    }

    /// The entry for links from other pages: goes on to the block, which comes right behind, if its page, `number`, is the one this
    /// process has here. Returns its offset. The block starts at a multiple of 16.
    pub fn outer(&mut self, number: u32) -> u32 {
        let from = self.asm.here();
        self.arrive(number);
        let len = self.asm.here() - from;
        self.asm.code.truncate(from as usize);
        self.cold.clear();
        for _ in 0..len.wrapping_neg() % 16 {
            self.asm.bytes(&[0x90]);
        }
        let at = self.asm.here();
        self.arrive(number);
        at
    }

    fn arrive(&mut self, number: u32) {
        given(&self.asm);
        let table = if self.key.mode.cpl() == 3 { area::USER_PAGES } else { area::KERNEL_PAGES };
        self.tally(Tally::Outer, 1);
        self.tally_outer();
        self.asm.mov(SCRATCH2, RCX);
        self.asm.load(RCX, Rm::area(table + area::page_offset(self.key.pc)), 4);
        self.asm.lea(RCX, Address { base: Some(RCX), index: None, disp: number.wrapping_neg() as i32 }, 4);
        // jrcxz past the jump
        self.asm.bytes(&[0xe3, 5, 0xe9, 0, 0, 0, 0]);
        self.out_of_line(Cold::Outer(self.asm.here() - 4));
        self.asm.mov(RCX, SCRATCH2);
    }

    /// Another page is here now.
    pub fn arrived_wrong(&mut self) {
        self.asm.mov(RCX, SCRATCH2);
        self.tally(Tally::OuterWrong, 1);
        self.asm.constant(SCRATCH2, self.key.pc);
        self.indirect();
    }
}

/// Makes the displacement of a jump with `opcode` bytes of opcode a multiple of 4.
fn pad(asm: &mut Asm, opcode: u32) {
    let nops: &[u8] = match align_padding(asm.here(), opcode) {
        0 => &[],
        1 => &[0x90],
        2 => &[0x66, 0x90],
        _ => &[0x0f, 0x1f, 0x00],
    };
    asm.bytes(nops);
}
