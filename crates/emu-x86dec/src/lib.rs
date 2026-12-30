//! x86 instruction decoding for simee's own CPU translator (#4827): one instruction in, what an
//! interpreter (#4833) and a code generator (#4836) need to know about it out.
//!
//! The decoder itself is `iced-x86`; docs/research/x86-coverage.md has the measurement behind that
//! choice and the instructions an Android guest executes. This crate adds what a CPU does around
//! decoding:
//!
//! - the [`Model`]: an instruction whose CPUID feature the guest isn't offered raises #UD, or is the
//!   older instruction with the same bytes (`tzcnt` without BMI1 is `bsf`, `endbr64` without CET a NOP);
//! - the [`Fault`] a CPU raises for bytes that are no instruction, kept apart from bytes that end too
//!   early, which are a fetch from the next page;
//! - operands with one shape for every memory form, string instructions included ([`Operand`], [`Mem`]).
//!
//! ```ignore
//! let insn = decode(&Model::ANDROID, Mode::Bits64, &[0x48, 0x8b, 0x43, 0x08], 0x1000)?;
//! assert_eq!(insn.form(), Form::Mov_r64_rm64);
//! ```

mod insn;
mod model;
#[cfg(test)]
mod tests;

/// This crate's files, by name in `src/`.
#[cfg(feature = "source")]
pub const SOURCES: [(&str, &str); 3] =
    [("lib.rs", include_str!("lib.rs")), ("insn.rs", include_str!("insn.rs")), ("model.rs", include_str!("model.rs"))];

pub use iced_x86::{Code as Form, CpuidFeature as Feature, FlowControl as Flow, Mnemonic as Op, Register as Reg};
pub use insn::{Flags, Insn, Mem, Operand, Operands, Uses};
pub use model::Model;

use iced_x86::{Decoder, DecoderError, DecoderOptions, Instruction};

/// The longest an x86 instruction may be; a longer one raises #GP.
pub const MAX_LEN: usize = 15;

/// The size of code: the code segment's L and D bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Real mode, and 16-bit code segments.
    Bits16,
    /// Protected mode, and compatibility mode (32-bit apps on a 64-bit kernel).
    Bits32,
    /// 64-bit mode.
    Bits64,
}

impl Mode {
    /// 16, 32 or 64.
    pub const fn bits(self) -> u32 {
        match self {
            Self::Bits16 => 16,
            Self::Bits32 => 32,
            Self::Bits64 => 64,
        }
    }
}

/// Why there is no instruction to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Every byte given belongs to an instruction that goes on: read the next page and decode again.
    /// If that page can't be read, its page fault is the instruction's.
    NeedMore,
    /// No instruction has these bytes: #UD.
    Undefined,
    /// An instruction the model doesn't offer: #UD. The form and its feature are for logs.
    NotOffered(Form, Feature),
    /// Longer than [`MAX_LEN`]: #GP(0).
    TooLong,
}

/// Decodes the instruction at the start of `bytes`, whose first byte is at `pc` (the offset in CS).
///
/// Give it up to [`MAX_LEN`] bytes, or fewer when the page ends sooner; more are ignored.
pub fn decode(model: &Model, mode: Mode, bytes: &[u8], pc: u64) -> Result<Insn, Fault> {
    let bytes = &bytes[..bytes.len().min(MAX_LEN)];
    let insn = raw(mode, bytes, pc, model.options())?;
    let Some(missing) = model.missing(insn.code()) else { return Ok(Insn::new(insn, bytes)) };
    // The NOP space (0F 0D, 0F 18 to 0F 1F): what a CPU without the feature does with an instruction
    // later given one of these encodings (CET's endbr64, CLDEMOTE, PREFETCHW) is nothing.
    match raw(mode, bytes, pc, model.options() | DecoderOptions::FORCE_RESERVED_NOP) {
        Ok(nop) if nop.code() != insn.code() && model.missing(nop.code()).is_none() => Ok(Insn::new(nop, bytes)),
        _ => Err(Fault::NotOffered(insn.code(), missing)),
    }
}

/// The instructions of 64-bit code one after another, each as [`decode`] gives it, for who doesn't ask what is wrong with the bytes
/// that none begins with: it ends there. Cheaper than as many calls of `decode`, whose answer to that question takes long.
pub struct Reader<'a> {
    model: &'a Model,
    decoder: Decoder<'a>,
    /// What is left, and where that is.
    bytes: &'a [u8],
    pc: u64,
    bits: u32,
}

impl<'a> Reader<'a> {
    /// `bytes` is at `pc` and goes to the end of its page, or as far as anybody will read.
    pub fn new(model: &'a Model, bytes: &'a [u8], pc: u64) -> Self {
        Reader::of(model, Mode::Bits64, bytes, pc)
    }

    /// [`Reader::new`] for code of `mode`.
    pub fn of(model: &'a Model, mode: Mode, bytes: &'a [u8], pc: u64) -> Self {
        let bits = mode.bits();
        Reader { model, decoder: Decoder::with_ip(bits, bytes, pc, model.options()), bytes, pc, bits }
    }

    /// What an instruction that the model lacks is to a CPU without it, if that is a NOP: see [`decode`].
    #[cold]
    fn older(&mut self, newer: &Instruction) -> Option<Instruction> {
        let mut decoder = Decoder::with_ip(self.bits, self.bytes, self.pc, self.model.options() | DecoderOptions::FORCE_RESERVED_NOP);
        let nop = decoder.decode();
        let known = decoder.last_error() == DecoderError::None && nop.code() != newer.code() && self.model.missing(nop.code()).is_none();
        if !known {
            return None;
        }
        let at = self.decoder.position() - newer.len() + nop.len();
        self.decoder.set_position(at).ok()?;
        self.decoder.set_ip(nop.next_ip());
        Some(nop)
    }
}

impl<'a> Reader<'a> {
    /// The next instruction, as the decoder has it, and the bytes it begins.
    #[inline]
    fn advance(&mut self) -> Option<(Instruction, &'a [u8])> {
        if self.bytes.is_empty() {
            return None;
        }
        let insn = self.decoder.decode();
        let known = match self.decoder.last_error() {
            DecoderError::None if self.model.missing(insn.code()).is_none() => Some(insn),
            DecoderError::None => self.older(&insn),
            _ => None,
        };
        let Some(insn) = known else {
            self.bytes = &[];
            return None;
        };
        let bytes = self.bytes;
        (self.bytes, self.pc) = (&bytes[insn.len()..], insn.next_ip());
        Some((insn, bytes))
    }

    /// What [`Iterator::next`] reads, with its length and, only when `byte` is one of its bytes, the instruction: for who looks
    /// closer at those and at no others, as at the instructions with a prefix, and has no use for the rest but where they end.
    #[inline]
    pub fn next_with(&mut self, byte: u8) -> Option<(usize, Option<Insn>)> {
        let (insn, bytes) = self.advance()?;
        let len = insn.len();
        let has = bytes.get(..len).is_some_and(|own| own.contains(&byte));
        Some((len, has.then(|| Insn::new(insn, bytes))))
    }
}

impl Iterator for Reader<'_> {
    type Item = Insn;

    #[inline]
    fn next(&mut self) -> Option<Insn> {
        let (insn, bytes) = self.advance()?;
        Some(Insn::new(insn, bytes))
    }
}

fn raw(mode: Mode, bytes: &[u8], pc: u64, options: u32) -> Result<Instruction, Fault> {
    let mut decoder = Decoder::with_ip(mode.bits(), bytes, pc, options);
    let insn = decoder.decode();
    match decoder.last_error() {
        DecoderError::None => Ok(insn),
        DecoderError::NoMoreBytes if bytes.len() < MAX_LEN && goes_on(mode, bytes, options) => Err(Fault::NeedMore),
        _ if bytes.len() == MAX_LEN && goes_on(mode, bytes, options) => Err(Fault::TooLong),
        _ => Err(Fault::Undefined),
    }
}

/// `bytes` without the prefixes that a later one repeals, and how many are left. Its length changes by as many
/// bytes and by nothing else, so an instruction over 15 bytes, which always has some of those, can be decoded.
fn without_repeats(mode: Mode, bytes: &[u8]) -> ([u8; MAX_LEN], usize) {
    let group = |byte: u8| match byte {
        0x26 | 0x2e | 0x36 | 0x3e | 0x64 | 0x65 => Some(0),
        0x66 => Some(1),
        0x67 => Some(2),
        0xf0 => Some(3),
        0xf2 | 0xf3 => Some(4),
        // A REX prefix before another prefix means nothing (SDM 2A 2.2.1).
        0x40..=0x4f if mode == Mode::Bits64 => Some(5),
        _ => None,
    };
    let prefixes = bytes.iter().take_while(|b| group(**b).is_some()).count();
    let mut short = [0; MAX_LEN];
    let mut len = 0;
    for (at, byte) in bytes.iter().enumerate() {
        let repealed = at + 1 < prefixes && (group(*byte) == Some(5) || bytes[at + 1..prefixes].iter().any(|b| group(*b) == group(*byte)));
        if !repealed {
            short[len] = *byte;
            len += 1;
        }
    }
    (short, len)
}

/// Whether some next byte could go on from `bytes`, were there no limit on the length. The decoder reads a ModRM byte even for opcodes
/// that have none because they aren't instructions (`06` in 64-bit mode); a CPU doesn't, so at the end
/// of a page those raise #UD and not the next page's fault.
#[cold]
fn goes_on(mode: Mode, bytes: &[u8], options: u32) -> bool {
    let (mut longer, len) = without_repeats(mode, bytes);
    // 15 bytes with nothing repealed are as long as an instruction gets.
    if len == MAX_LEN {
        return false;
    }
    // It ended before the last byte.
    let mut decoder = Decoder::new(mode.bits(), &longer[..len], options);
    let _ = decoder.decode();
    if decoder.last_error() != DecoderError::NoMoreBytes {
        return false;
    }
    (0..=u8::MAX).any(|next| {
        longer[len] = next;
        let mut decoder = Decoder::new(mode.bits(), &longer[..=len], options);
        let _ = decoder.decode();
        decoder.last_error() != DecoderError::InvalidInstruction
    })
}
