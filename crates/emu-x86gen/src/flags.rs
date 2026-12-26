//! Where the guest's six arithmetic flags are at each host instruction, and how a check keeps or
//! restores them (docs/design/x86-translator.md section 1).
//!
//! They live in the host's flags. A TLB check destroys those, and may turn into a fault that shows the
//! guest's to its kernel, so they have to be known at every check. [`Flags`] holds every way there is to
//! get them back at the moment. In order of cost:
//!
//! 1. **Put off.** A `cmp` or `test` of registers changes nothing else, so it isn't emitted where it
//!    stands but where its flags are wanted: past the checks in between.
//! 2. **Recomputed** from registers that still hold the operands ([`Source`]). In line where an
//!    instruction reads them, and out of line, for nothing on the hot path, where only a fault would.
//! 3. **Saved** in the vCPU's area with `lahf` and `seto`: the flags of shifts, `inc`, `adc` and of
//!    operations on memory, when a check follows before they are overwritten.

use emu_x86math::{FlagsAt, Term};

use crate::area;
use crate::emit::{Alu, Asm, Bytes, Opcode, RAX, Rm};
use crate::regs::{Home, SCRATCH2, bit, home};
use crate::size::Part;

/// CF PF AF ZF SF OF in RFLAGS.
pub(crate) const ARITHMETIC: u64 = 0x8d5;

/// An operation that gives the guest's flags again, on guest registers by number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    /// `a - b`.
    Compare { a: u8, b: Term, size: u8 },
    /// `a & b`.
    Test { a: u8, b: Term, size: u8 },
    /// The addition of `b` that gave `result`.
    Add { result: u8, b: Term, size: u8 },
    /// The subtraction of `b` that gave `result`.
    Sub { result: u8, b: Term, size: u8 },
    /// `and`, `or` or `xor`.
    Logic { result: u8, size: u8 },
}

fn term(t: Term) -> u16 {
    if let Term::Reg(r) = t { bit(r) } else { 0 }
}

impl Source {
    /// The registers that have to keep their values.
    pub fn uses(self) -> u16 {
        match self {
            Source::Compare { a, b, .. } | Source::Test { a, b, .. } => bit(a) | term(b),
            Source::Add { result, b, .. } | Source::Sub { result, b, .. } => bit(result) | term(b),
            Source::Logic { result, .. } => bit(result),
        }
    }

    /// As a point's record, for the ones it has a name for.
    pub fn record(self) -> Option<FlagsAt> {
        match self {
            Source::Compare { a, b, size } => Some(FlagsAt::Compare { a, b, size }),
            Source::Test { a, b, size } => Some(FlagsAt::Test { a, b, size }),
            Source::Add { result, b: Term::Imm(term), size } => Some(FlagsAt::Added { result, term, size }),
            Source::Logic { result, size } => Some(FlagsAt::Logic { result, size }),
            Source::Add { .. } | Source::Sub { .. } => None,
        }
    }

    /// Emits it. Changes the flags and `temp`.
    pub fn emit(self, asm: &mut Asm, temp: u8) {
        match self {
            Source::Compare { a, b, size } => operate(asm, temp, Operation::Alu(Alu::Cmp), a, b, size),
            Source::Test { a, b, size } => operate(asm, temp, Operation::Test, a, b, size),
            // Against 0 a compare gives a logic operation's flags: CF and OF are 0, and AF is one the
            // manual leaves undefined (SDM 2A, AND).
            Source::Logic { result, size } => match home(result) {
                Home::Host(_) => operate(asm, temp, Operation::Test, result, Term::Reg(result), size),
                Home::Area(_) => operate(asm, temp, Operation::Alu(Alu::Cmp), result, Term::Imm(0), size),
            },
            Source::Add { result, b, size } => {
                copy(asm, temp, result);
                scratch(asm, temp, Alu::Sub, b, size);
                scratch(asm, temp, Alu::Add, b, size);
            }
            Source::Sub { result, b, size } => {
                copy(asm, temp, result);
                scratch(asm, temp, Alu::Add, b, size);
                scratch(asm, temp, Alu::Cmp, b, size);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Operation {
    Alu(Alu),
    Test,
}

impl Operation {
    /// The opcode with a ModRM register operand as its second, and the one with a constant.
    fn opcodes(self) -> (u8, u8, u8) {
        match self {
            Operation::Alu(a) => ((a as u8) << 3 | 1, 0x81, a as u8),
            Operation::Test => (0x85, 0xf7, 0),
        }
    }
}

fn low_byte(size: u8, regs: &[u8]) -> Bytes {
    if size == 1 && regs.iter().any(|r| (4..8).contains(r)) { Bytes::Low } else { Bytes::None }
}

/// `o a, b` on operands wherever they are.
fn on(asm: &mut Asm, temp: u8, o: Operation, a: Rm, b: Term, size: u8) {
    let (by_reg, by_imm, digit) = o.opcodes();
    let narrow = u8::from(size == 1);
    let a_reg = if let Rm::Reg(r) = a { r } else { 0 };
    match b {
        Term::Reg(b) => {
            // `cmp` and `test` allow one operand in memory: the other is brought to the scratch register.
            let b = match (home(b), a) {
                (Home::Host(b), _) => b,
                (Home::Area(b), _) => {
                    asm.load(temp, b, 8);
                    temp
                }
            };
            asm.modrm(Opcode::sized(by_reg - narrow, size), b, a, low_byte(size, &[a_reg, b]), &[]);
        }
        Term::Imm(v) => {
            let imm = v.to_le_bytes();
            let short = matches!(o, Operation::Alu(_)) && size > 1 && i8::try_from(v).is_ok();
            let (op, len) = match size {
                1 => (by_imm - 1, 1),
                _ if short => (0x83, 1),
                2 => (by_imm, 2),
                _ => (by_imm, 4),
            };
            asm.modrm(Opcode::sized(op, size), digit, a, low_byte(size, &[a_reg]), &imm[..len]);
        }
    }
}

fn operate(asm: &mut Asm, temp: u8, o: Operation, a: u8, b: Term, size: u8) {
    let a = match home(a) {
        Home::Host(r) => Rm::Reg(r),
        Home::Area(m) => m,
    };
    on(asm, temp, o, a, b, size);
}

/// `temp` takes a guest register's value.
fn copy(asm: &mut Asm, temp: u8, guest: u8) {
    match home(guest) {
        Home::Host(r) => asm.mov(temp, r),
        Home::Area(m) => asm.load(temp, m, 8),
    }
}

/// `op temp, b`, where `b` may be in the area.
fn scratch(asm: &mut Asm, temp: u8, op: Alu, b: Term, size: u8) {
    match b {
        Term::Reg(b) => {
            let b = match home(b) {
                Home::Host(r) => Rm::Reg(r),
                Home::Area(m) => m,
            };
            let from = if let Rm::Reg(r) = b { r } else { 0 };
            asm.modrm(Opcode::sized(((op as u8) << 3 | 3) - u8::from(size == 1), size), temp, b, low_byte(size, &[from]), &[]);
        }
        Term::Imm(_) => on(asm, temp, Operation::Alu(op), Rm::Reg(temp), b, size),
    }
}

/// How the flags were kept, over the blocks translated so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub blocks: u64,
    pub instructions: u64,
    /// Bytes of host code up to what is out of line.
    pub hot: u64,
    /// TLB checks, by kind of operand.
    pub table: u64,
    pub fixed: u64,
    pub stack: u64,
    /// Checks and polls that found the flags in the host's only, so they were saved first.
    pub saved: u64,
    /// The ones that didn't: another way to them was known.
    pub recoverable: u64,
    /// Compares put off to where their flags are read.
    pub deferred: u64,
    /// Emitted in line, for a compare put off or to get flags back.
    pub recomputed: u64,
    /// `sahf` after a check.
    pub restored: u64,
    /// Polls that left the flags alone.
    pub flagless: u64,
    /// TEMPORARY. The block's number and one more, 0 for none.
    pub block: u32,
    /// The instruction that set the flags last: its opcode, map and digit.
    pub set_by: u32,
    /// What is about to change them: 1 table, 2 stack, 3 fixed, 4 the ones an earlier check covers, 5 a poll, 0 another.
    pub why: u32,
    pub table_covered: u64,
    pub table_covered_ahead: u64,
    pub table_groups: u64,
    pub stack_covered: u64,
    pub stack_covered_ahead: u64,
    pub stack_groups: u64,
}

/// Every place the guest's flags can be had from now. One of them at least, unless nothing will look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Flags {
    pub host: bool,
    /// In [`area::SAVED_FLAGS`].
    pub saved: bool,
    pub source: Option<Source>,
}

impl Flags {
    /// At a block's entry.
    pub const HOST: Flags = Flags { host: true, saved: false, source: None };

    /// The translator's own code changes the host's flags between an instruction's checks and its last step. They are
    /// elsewhere too: a check before it saw to that, and may have brought them back for its record.
    pub fn lose(&mut self) {
        debug_assert!(!self.only_host(), "flags lost that are nowhere else");
        self.host = false;
    }

    /// Whether the host's flags are the only place.
    pub fn only_host(self) -> bool {
        self.host && !self.saved && self.source.is_none()
    }

    /// For a point on the way out, when host flags are lost: `None` when they have to be recomputed first.
    pub fn record(self) -> Option<FlagsAt> {
        if self.host {
            Some(FlagsAt::Host)
        } else if self.saved {
            Some(FlagsAt::Saved)
        } else {
            self.source.and_then(Source::record)
        }
    }

    /// The host's flags are about to be overwritten by the translator's own code. `record`: a point after
    /// it needs one ([`Flags::recorded`]).
    pub fn clobber(&mut self, record: bool, asm: &mut Asm, counts: &mut Counts) {
        let known = self.source.is_some_and(|s| !record || s.record().is_some());
        if !self.host || known || self.saved {
            counts.recoverable += 1;
        } else {
            counts.saved += 1;
            crate::size::saved(counts.block, counts.set_by, counts.why);
            let was = asm.turn(Part::Flags);
            save(asm);
            asm.turn(was);
            self.saved = true;
        }
        self.host = false;
    }

    /// The host's flags and the registers in `writes` are about to change, with points in between.
    pub fn put_away(&mut self, writes: u16, asm: &mut Asm, counts: &mut Counts) {
        if self.source.is_some_and(|s| s.uses() & writes != 0) {
            if !self.saved {
                self.bring_back(asm, counts);
            }
            self.source = None;
        }
        self.recorded(asm, counts);
        self.clobber(true, asm, counts);
    }

    /// Brings them into the host's flags. Changes [`SCRATCH2`].
    pub fn bring_back(&mut self, asm: &mut Asm, counts: &mut Counts) {
        self.bring_back_with(SCRATCH2, asm, counts);
    }

    /// The same, changing `temp`.
    pub fn bring_back_with(&mut self, temp: u8, asm: &mut Asm, counts: &mut Counts) {
        if self.host {
            needed(asm);
            return;
        }
        let was = asm.turn(Part::Flags);
        if let Some(source) = self.source {
            counts.recomputed += 1;
            source.emit(asm, temp);
        } else {
            debug_assert!(self.saved, "flags that were given up are read");
            counts.restored += 1;
            restore(asm, temp);
        }
        asm.turn(was);
        given(asm);
        self.host = true;
    }

    /// The registers in `writes` are about to change, in the instruction's last step. `needed`: somebody
    /// may still look at the flags.
    pub fn before_change(&mut self, writes: u16, needed: bool, asm: &mut Asm, counts: &mut Counts) {
        if needed && !self.saved && self.source.is_some_and(|s| s.uses() & writes != 0) {
            self.bring_back(asm, counts);
        }
    }

    /// They have changed.
    pub fn after_change(&mut self, writes: u16) {
        if self.source.is_some_and(|s| s.uses() & writes != 0) {
            self.source = None;
        }
    }

    /// Makes a record possible: for a point at a host instruction that may fault, where no code runs
    /// before the record is read. Changes [`SCRATCH2`].
    pub fn recorded(&mut self, asm: &mut Asm, counts: &mut Counts) {
        if self.record().is_none() {
            self.bring_back(asm, counts);
        }
    }
}

/// The host's flags are the guest's from here on: something has just put them there. For `tests/rules.rs`, which follows them
/// through the code, and doesn't take this module's word for it when they get lost.
pub(crate) fn given(asm: &Asm) {
    #[cfg(test)]
    trace::TRACE.with_borrow_mut(|t| t.given.insert(asm.here().into()));
    let _ = asm;
}

/// And here they have to be, for what comes next.
pub(crate) fn needed(asm: &Asm) {
    #[cfg(test)]
    trace::TRACE.with_borrow_mut(|t| t.needed.insert(asm.here().into()));
    let _ = asm;
}

/// Puts the host's flags in the area: AH as `lahf` has it (SF ZF 0 AF 0 PF 1 CF), and OF in AL. Changes
/// [`SCRATCH2`]. `pushf` would do it in one, but `popf` costs over 20 cycles.
pub(crate) fn save(asm: &mut Asm) {
    // mov r11, rax; lahf; seto al; mov gs:[SAVED_FLAGS], ax; mov rax, r11
    asm.template(
        [0x49, 0x89, 0xc3, 0x9f, 0x0f, 0x90, 0xc0, 0x65, 0x66, 0x89, 0x04, 0x25, 0, 0, 0, 0, 0x4c, 0x89, 0xd8],
        [(12, area::SAVED_FLAGS as u32)],
    );
}

/// The way back. Changes `temp`.
pub(crate) fn restore(asm: &mut Asm, temp: u8) {
    asm.mov(temp, RAX);
    // movzx eax, word ptr gs:[SAVED_FLAGS]
    asm.modrm(Opcode { map: 1, ..Opcode::sized(0xb7, 4) }, RAX, Rm::area(area::SAVED_FLAGS), Bytes::None, &[]);
    // add al, 7fh gives OF for 1 and not for 0; sahf sets the others and leaves OF.
    asm.bytes(&[0x04, 0x7f, 0x9e]);
    asm.mov(RAX, temp);
}

#[cfg(test)]
pub(crate) mod trace {
    use std::cell::RefCell;
    use std::collections::BTreeSet;

    /// Offsets in the block's code.
    #[derive(Debug, Default)]
    pub struct Trace {
        pub given: BTreeSet<u64>,
        pub needed: BTreeSet<u64>,
    }

    thread_local! {
        /// Of the block this thread generated last. `tests::block` empties it before.
        pub static TRACE: RefCell<Trace> = RefCell::default();
    }
}
