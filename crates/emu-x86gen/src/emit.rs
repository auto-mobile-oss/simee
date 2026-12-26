//! Host instructions as bytes. A small encoder of its own, not iced-x86's: most of what a block emits is
//! the guest's own opcode with other operands, so all that has to be built is a prefix, REX, ModRM and a
//! displacement (SDM 2A chapter 2), and nothing has to be looked up by form.

use crate::size::{PARTS, Part, Path, path};
use crate::{SHARED_PAGE, area};

/// Host registers with a role, by the number instructions encode.
pub(crate) const RAX: u8 = 0;

/// An opcode with the prefixes that belong to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Opcode {
    pub lock: bool,
    /// The 66 prefix.
    pub osize: bool,
    /// F2, F3 or 0.
    pub rep: u8,
    /// REX.W.
    pub w: bool,
    /// 0 for one byte, 1 for 0F, 2 for 0F 38, 3 for 0F 3A.
    pub map: u8,
    pub byte: u8,
}

impl Opcode {
    /// A one-byte opcode with operands of `size` bytes. A byte-sized one is another opcode: the caller's.
    pub const fn sized(byte: u8, size: u8) -> Opcode {
        Opcode { lock: false, osize: size == 2, rep: 0, w: size == 8, map: 0, byte }
    }
}

/// `base + index * 2^scale + disp`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Address {
    pub base: Option<u8>,
    /// A register that isn't rsp, and the scale's logarithm.
    pub index: Option<(u8, u8)>,
    pub disp: i32,
}

/// The operand ModRM's low bits name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rm {
    Reg(u8),
    Mem(Address),
    /// In the vCPU's area.
    Gs(Address),
}

impl Rm {
    pub const fn at(base: u8, disp: i32) -> Rm {
        Rm::Mem(Address { base: Some(base), index: None, disp })
    }

    pub const fn area(disp: usize) -> Rm {
        Rm::Gs(Address { base: None, index: None, disp: disp as i32 })
    }
}

/// What the byte registers 4 to 7 of an instruction are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Bytes {
    /// No operand is a byte register from 4 to 7.
    None,
    /// spl, bpl, sil or dil: there has to be a REX prefix.
    Low,
    /// ah, ch, dh or bh: there can't be one.
    High,
}

/// The digits of the one-byte ALU opcodes: 81 /n, and the opcode `n * 8 + form`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Alu {
    Add = 0,
    Or = 1,
    And = 4,
    Sub = 5,
    Cmp = 7,
}

/// Condition codes (SDM 2D table B-10, tttn).
pub(crate) const E: u8 = 4;
pub(crate) const NE: u8 = 5;
pub(crate) const A: u8 = 7;

/// Up to 8 bytes of an instruction while they are put together, as a number: the first is in the low bits.
#[derive(Clone, Copy, Default)]
struct Piece {
    value: u64,
    bits: u32,
}

impl Piece {
    #[inline(always)]
    fn push(&mut self, b: u8) {
        self.value |= u64::from(b) << self.bits;
        self.bits += 8;
    }

    #[inline(always)]
    fn push_4(&mut self, v: i32) {
        self.value |= u64::from(v as u32) << self.bits;
        self.bits += 32;
    }
}

/// The code of a block.
#[derive(Debug)]
pub(crate) struct Asm<'a> {
    pub code: &'a mut Vec<u8>,
    /// For every virtual address: the block's own come from the area.
    pub shared: bool,
    /// One of those was too far away, and the code is of no use.
    pub far: bool,
    pub bill: [u32; PARTS],
    pub now: Part,
    pub since: u32,
}

impl Asm<'_> {
    /// What comes from here on is for `part`. Answers what came before.
    pub fn turn(&mut self, part: Part) -> Part {
        let here = self.here();
        self.bill[self.now as usize] += here - self.since;
        self.since = here;
        std::mem::replace(&mut self.now, part)
    }

    /// Says that a path ran. Changes [`SCRATCH2`](crate::regs::SCRATCH2), and leaves the flags.
    pub fn mark(&mut self, what: Path) {
        let Some((at, byte)) = path(what) else { return };
        let was = self.turn(Part::Counting);
        self.constant(11, at);
        // mov byte ptr [r11], byte
        self.bytes(&[0x41, 0xc6, 0x03, byte]);
        self.turn(was);
    }

    pub fn here(&self) -> u32 {
        self.code.len() as u32
    }

    #[inline(always)]
    pub fn bytes(&mut self, b: &[u8]) {
        self.code.extend_from_slice(b);
    }

    /// The low `len` bytes of `value`, up to 8. All are written, a fixed number, and the rest taken off again: that is faster than a
    /// call of `memcpy`.
    #[inline(always)]
    pub fn low(&mut self, value: u64, len: usize) {
        let end = self.code.len() + len;
        self.code.extend_from_slice(&value.to_le_bytes());
        self.code.truncate(end);
    }

    /// An instruction with a ModRM byte, and `imm` after it, up to 8 bytes.
    #[inline(always)]
    pub fn modrm(&mut self, o: Opcode, reg: u8, rm: Rm, bytes: Bytes, imm: &[u8]) {
        let mut last = Piece::default();
        for b in imm {
            last.push(*b);
        }
        self.encode(o, reg, rm, bytes, last);
    }

    fn encode(&mut self, o: Opcode, reg: u8, rm: Rm, bytes: Bytes, imm: Piece) {
        // At most four prefixes, REX and three bytes of opcode; then ModRM, SIB and a displacement.
        let (mut i, mut operand) = (Piece::default(), Piece::default());
        let (gs, address) = match rm {
            Rm::Reg(_) => (false, None),
            Rm::Mem(a) => (false, Some(a)),
            Rm::Gs(a) => (true, Some(a)),
        };
        if o.lock {
            i.push(0xf0);
        }
        if gs {
            i.push(0x65);
        }
        if o.osize {
            i.push(0x66);
        }
        if o.rep != 0 {
            i.push(o.rep);
        }
        let (x, b) = match (rm, address) {
            (Rm::Reg(r), _) => (0, r),
            (_, Some(a)) => (a.index.map_or(0, |(r, _)| r), a.base.unwrap_or(0)),
            _ => unreachable!("memory has an address"),
        };
        let rex = u8::from(o.w) << 3 | reg >> 3 << 2 | x >> 3 << 1 | b >> 3;
        if rex != 0 || bytes == Bytes::Low {
            debug_assert!(bytes != Bytes::High, "ah to bh don't go with a REX prefix");
            i.push(0x40 | rex);
        }
        match o.map {
            0 => {}
            1 => i.push(0x0f),
            map => {
                i.push(0x0f);
                i.push(if map == 2 { 0x38 } else { 0x3a });
            }
        }
        i.push(o.byte);
        let reg = (reg & 7) << 3;
        match address {
            None => operand.push(0xc0 | reg | b & 7),
            Some(a) => memory(&mut operand, reg, a),
        }
        // 14 bytes at most, and the constant, of which the first 16 have a part.
        let before = i.bits + operand.bits;
        let first = u128::from(i.value) | u128::from(operand.value) << i.bits | u128::from(imm.value) << before;
        let rest = if before + imm.bits > 128 { imm.value >> (128 - before) } else { 0 };
        let mut all = [0; 24];
        all[..16].copy_from_slice(&first.to_le_bytes());
        all[16..].copy_from_slice(&rest.to_le_bytes());
        // As in `low`.
        let end = self.code.len() + ((before + imm.bits) / 8) as usize;
        self.code.extend_from_slice(&all);
        self.code.truncate(end);
    }

    /// `mov to, from`, both 64-bit registers.
    pub fn mov(&mut self, to: u8, from: u8) {
        let modrm = 0xc0 | (from & 7) << 3 | to & 7;
        self.low(u64::from_le_bytes([0x48 | from >> 3 << 2 | to >> 3, 0x89, modrm, 0, 0, 0, 0, 0]), 3);
    }

    /// `mov to, rm`. 4 bytes clear the rest of the register.
    pub fn load(&mut self, to: u8, from: Rm, size: u8) {
        self.modrm(Opcode::sized(0x8b, size), to, from, Bytes::None, &[]);
    }

    pub fn store(&mut self, to: Rm, from: u8) {
        self.modrm(Opcode::sized(0x89, 8), from, to, Bytes::None, &[]);
    }

    pub fn lea(&mut self, to: u8, from: Address, size: u8) {
        self.modrm(Opcode::sized(0x8d, size), to, Rm::Mem(from), Bytes::None, &[]);
    }

    /// `mov to, value`, the shortest that leaves the flags.
    pub fn constant(&mut self, to: u8, value: u64) {
        let (rex_b, low) = (to >> 3, to & 7);
        if let Ok(v) = u32::try_from(value) {
            let short = u64::from(0xb8 | low) | u64::from(v) << 8;
            if rex_b != 0 { self.low(0x41 | short << 8, 6) } else { self.low(short, 5) }
        } else if let Ok(v) = i32::try_from(value as i64) {
            self.modrm(Opcode::sized(0xc7, 8), 0, Rm::Reg(to), Bytes::None, &v.to_le_bytes());
        } else {
            let [a, b, c, d, e, f, g, h] = value.to_le_bytes();
            self.bytes(&[0x48 | rex_b, 0xb8 | low, a, b, c, d, e, f, g, h]);
        }
    }

    /// `mov to, value` for an address that moves with the block's page: worked out from the area's word in a shared block. Leaves the flags.
    pub fn own_address(&mut self, to: u8, value: u64) {
        if !self.shared {
            return self.constant(to, value);
        }
        let away = i32::try_from(value.wrapping_sub(SHARED_PAGE) as i64);
        self.far |= away.is_err();
        self.load(to, Rm::area(area::PAGE_BASE), 8);
        self.lea(to, Address { base: Some(to), index: None, disp: away.unwrap_or(0) }, 8);
    }

    /// `op rm, value` with 2, 4 or 8 bytes.
    pub fn alu_imm(&mut self, op: Alu, rm: Rm, value: i32, size: u8) {
        if let Ok(v) = i8::try_from(value) {
            self.modrm(Opcode::sized(0x83, size), op as u8, rm, Bytes::None, &v.to_le_bytes());
        } else {
            let v = value.to_le_bytes();
            self.modrm(Opcode::sized(0x81, size), op as u8, rm, Bytes::None, if size == 2 { &v[..2] } else { &v });
        }
    }

    /// `op reg, rm` with 2, 4 or 8 bytes.
    pub fn alu(&mut self, op: Alu, reg: u8, rm: Rm, size: u8) {
        self.modrm(Opcode::sized((op as u8) << 3 | 3, size), reg, rm, Bytes::None, &[]);
    }

    /// Bytes with 32-bit fields to fill in, by their offsets: what is emitted often is made once, by hand.
    #[inline(always)]
    pub fn template<const N: usize, const F: usize>(&mut self, mut bytes: [u8; N], fields: [(usize, u32); F]) {
        for (at, value) in fields {
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        self.code.extend_from_slice(&bytes);
    }

    /// `jcc` to a place not known yet. Returns where its displacement is, for [`Asm::land`].
    #[must_use]
    pub fn jcc(&mut self, condition: u8) -> u32 {
        self.bytes(&[0x0f, 0x80 | condition, 0, 0, 0, 0]);
        self.here() - 4
    }

    /// `jmp` to a place that is known.
    pub fn jmp_back(&mut self, to: u32) {
        let short = i64::from(to) - i64::from(self.here()) - 2;
        if let Ok(d) = i8::try_from(short) {
            self.bytes(&[0xeb, d as u8]);
        } else {
            let at = self.here() + 1;
            let [a, b, c, d] = displacement(at, to);
            self.bytes(&[0xe9, a, b, c, d]);
        }
    }

    /// Makes the 32-bit displacement at `at` lead here.
    pub fn land(&mut self, at: u32) {
        let d = displacement(at, self.here());
        self.code[at as usize..at as usize + 4].copy_from_slice(&d);
    }

    /// Makes the 8-bit displacement at `at` lead here.
    pub fn land_short(&mut self, at: u32) {
        let d = self.here() - at - 1;
        debug_assert!(d < 128, "a short jump over {d} bytes");
        self.code[at as usize] = d as u8;
    }
}

/// Inside one block, which is far shorter than 2 GiB.
fn displacement(at: u32, to: u32) -> [u8; 4] {
    emu_x86math::displacement(at.into(), to.into()).unwrap_or(0).to_le_bytes()
}

/// ModRM, SIB and displacement of a memory operand (SDM 2A tables 2-2 and 2-3). `reg` is in place.
#[inline(always)]
fn memory(i: &mut Piece, reg: u8, a: Address) {
    let sib = |base: u8| match a.index {
        Some((x, scale)) => scale << 6 | (x & 7) << 3 | base & 7,
        None => 0b100 << 3 | base & 7,
    };
    let Some(base) = a.base else {
        // Without a base: an absolute address needs a SIB byte, or it would be RIP-relative.
        i.push(reg | 0b100);
        i.push(sib(0b101));
        i.push_4(a.disp);
        return;
    };
    let short = i8::try_from(a.disp);
    let mode = match short {
        // Base 101 without a displacement means something else.
        Ok(0) if base & 7 != 0b101 => 0,
        Ok(_) => 0x40,
        Err(_) => 0x80,
    };
    if a.index.is_some() || base & 7 == 0b100 {
        i.push(mode | reg | 0b100);
        i.push(sib(base));
    } else {
        i.push(mode | reg | base & 7);
    }
    match (mode, short) {
        (0, _) => {}
        (0x40, Ok(d)) => i.push(d as u8),
        _ => i.push_4(a.disp),
    }
}
