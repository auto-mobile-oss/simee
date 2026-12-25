//! Which of a block's accesses are at a known distance from each other, so that one check of the whole range could
//! do for them.
//!
//! A register's value is a *root*, something nobody changes, and a distance from it. At the block's start each register
//! is a root of its own; a load or a sum that isn't by a constant makes a new one.


use emu_x86dec::Op;

use crate::alu::{Kind, NONE, Use as How};
use crate::flow::Flow;
use crate::mem::{Access, Place};
use crate::regs::{RBP, RSP};
use crate::Decoded;

/// The root of constants.
const CONSTANT: u16 = u16::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Value {
    /// Below 16: what the register of that number held at the block's start.
    pub root: u16,
    pub plus: i64,
}

impl Value {
    fn and(self, by: i64) -> Value {
        Value { plus: self.plus.wrapping_add(by), ..self }
    }
}

/// What an address is a sum of, but for a constant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Root {
    pub base: Option<u16>,
    pub index: Option<(u16, u8)>,
    pub segment: Option<u16>,
    /// Counts what ends every proof: another table, or the call of a stub in the middle of a block.
    pub epoch: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Which {
    Table,
    Stack,
    Fixed,
    /// A bit that a register numbers.
    Bit,
}

/// A checked access.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Used {
    /// The instruction, counted from the block's start.
    pub at: u16,
    pub which: Which,
    /// `None`: its place is known to nobody else.
    pub root: Option<Root>,
    pub off: i64,
    pub size: u16,
    pub write: bool,
    pub locked: bool,
    /// The instruction before which its address can be known first.
    pub from: u16,
    /// Nothing since the access before it in the block has used r10.
    pub clean: bool,
}

/// The registers' values on the way through a block.
pub(crate) struct Values {
    pub now: [Value; 16],
    /// Where each root from 16 on was born.
    born: Vec<u16>,
    epoch: u8,
    epoch_from: u16,
    x87: bool,
    held: bool,
}

impl Values {
    pub fn new() -> Values {
        Values {
            now: std::array::from_fn(|r| Value { root: r as u16, plus: 0 }),
            born: Vec::new(),
            epoch: 0,
            epoch_from: 0,
            x87: false,
            held: false,
        }
    }

    fn fresh(&mut self, at: u16) -> Value {
        self.born.push(at + 1);
        Value { root: 15 + self.born.len() as u16, plus: 0 }
    }

    fn since(&self, root: u16) -> u16 {
        if (16..CONSTANT).contains(&root) { self.born[usize::from(root) - 16] } else { 0 }
    }

    /// An address as its root and the distance from it.
    pub fn address(&self, place: Place) -> (Which, Option<Root>, i64, u16) {
        let value = |r: u8| self.now[usize::from(r)];
        match place {
            Place::Stack(disp) => {
                let v = value(RSP).and(disp.into());
                let root = Root { base: Some(v.root), index: None, segment: None, epoch: self.epoch };
                (Which::Stack, Some(root), v.plus, self.since(v.root).max(self.epoch_from))
            }
            Place::Fixed(va) => {
                let root = Root { base: Some(CONSTANT), index: None, segment: None, epoch: self.epoch };
                (Which::Fixed, Some(root), va as i64, self.epoch_from)
            }
            Place::Other(s) if !s.narrow => {
                let mut from = self.epoch_from;
                let mut off = i64::from(s.disp);
                let base = s.base.map(|b| {
                    let v = value(b);
                    off = off.wrapping_add(v.plus);
                    from = from.max(self.since(v.root));
                    v.root
                });
                let index = s.index.map(|(x, scale)| {
                    let v = value(x);
                    off = off.wrapping_add(v.plus << scale);
                    from = from.max(self.since(v.root));
                    (v.root, scale)
                });
                (Which::Table, Some(Root { base, index, segment: s.segment.map(|s| s as u16), epoch: self.epoch }), off, from)
            }
            Place::Other(_) => (Which::Table, None, 0, 0),
            Place::Bit(..) => (Which::Bit, None, 0, 0),
        }
    }

    fn end_proofs(&mut self, from: u16) {
        self.epoch = self.epoch.saturating_add(1);
        self.epoch_from = from;
    }

    /// Before the instruction numbered `at` makes its first access.
    pub fn begin(&mut self, at: u16, d: &Decoded) {
        if d.shape.x87 && !self.x87 {
            self.x87 = true;
            self.end_proofs(at);
        }
    }

    /// After the instruction numbered `at`.
    pub fn step(&mut self, at: u16, d: &Decoded) {
        let s = &d.shape;
        let value = |r: u8| self.now[usize::from(r)];
        let rsp = value(RSP);
        let moved = match s.kind {
            Kind::Push(_) | Kind::PushFlags | Kind::Flow(Flow::Call(_) | Flow::Indirect { call: true }) => Some(rsp.and(-8)),
            Kind::Pop if s.rm == RSP => None,
            Kind::Pop | Kind::PopTo | Kind::PopFlags => Some(rsp.and(8)),
            Kind::Leave => Some(value(RBP).and(8)),
            _ => None,
        };
        // The one register that gets a value known from others.
        let known = match (s.kind, d.insn.op()) {
            (Kind::Lea, _) if s.reg_is.size == 8 => match s.memory {
                Some((Place::Stack(disp), _)) => Some((s.reg, rsp.and(disp.into()))),
                Some((Place::Fixed(va), _)) => Some((s.reg, Value { root: CONSTANT, plus: va as i64 })),
                Some((Place::Other(sum), _)) => sum.simple().map(|(b, disp)| (s.reg, value(b).and(disp.into()))),
                _ => None,
            },
            (Kind::Constant(v), _) if s.rm_is.size == 8 => Some((s.rm, Value { root: CONSTANT, plus: v as i64 })),
            (Kind::Constant(v), _) if s.rm_is.size == 4 => Some((s.rm, Value { root: CONSTANT, plus: (v & 0xffff_ffff) as i64 })),
            (Kind::Modrm, op) if s.memory.is_none() && s.rm_is.size == 8 => match op {
                Op::Mov if s.rm_is.how == How::Write => Some((s.rm, value(s.reg))),
                Op::Mov if s.reg_is.how == How::Write => Some((s.reg, value(s.rm))),
                Op::Add if s.reg_is == NONE => Some((s.rm, value(s.rm).and(d.raw.value(s.imm)))),
                Op::Sub if s.reg_is == NONE => Some((s.rm, value(s.rm).and(d.raw.value(s.imm).wrapping_neg()))),
                Op::Inc => Some((s.rm, value(s.rm).and(1))),
                Op::Dec => Some((s.rm, value(s.rm).and(-1))),
                _ => None,
            },
            _ => None,
        };
        let mut writes = s.writes(&d.raw);
        if let Some(to) = moved {
            self.now[usize::from(RSP)] = to;
            writes &= !(1 << RSP);
        }
        if let Some((r, to)) = known {
            self.now[usize::from(r)] = to;
            writes &= !(1 << r);
        }
        for r in (0..16).filter(|r| writes & 1 << r != 0) {
            self.now[r] = self.fresh(at);
        }
        // What comes after an `sti` is kept apart too: the block then has something to undo.
        let held = std::mem::replace(&mut self.held, s.kind == Kind::Release);
        if held || matches!(s.kind, Kind::Access(_) | Kind::String { .. } | Kind::Release) {
            self.end_proofs(at + 1);
        }
    }
}

/// Each place an instruction checks, in order.
pub(crate) fn places(d: &Decoded) -> impl Iterator<Item = (Place, Access)> {
    let word = |write| Access { write, size: 8, locked: false };
    let (push, top) = (Some((Place::Stack(-8), word(true))), Some((Place::Stack(0), word(false))));
    let memory = d.shape.memory;
    let two = match d.shape.kind {
        Kind::Lea => [None, None],
        Kind::Push(_) | Kind::Flow(Flow::Indirect { call: true }) => [memory, push],
        Kind::PushFlags | Kind::Flow(Flow::Call(_)) => [push, None],
        Kind::Pop | Kind::PopFlags | Kind::Flow(Flow::Return(_)) => [top, None],
        Kind::PopTo => [top, memory],
        Kind::Leave => [Some((Place::FRAME, word(false))), None],
        _ => [memory, None],
    };
    two.into_iter().flatten()
}

/// All of a block's, and the registers at its end.
pub(crate) fn used(block: &[Decoded]) -> (Vec<Used>, Values) {
    let mut values = Values::new();
    let mut all = Vec::new();
    let mut clean = false;
    for (at, d) in block.iter().enumerate() {
        values.begin(at as u16, d);
        for (place, access) in places(d) {
            let (which, root, off, from) = values.address(place);
            all.push(Used { at: at as u16, which, root, off, size: access.size, write: access.write, locked: access.locked, from, clean });
            clean = true;
        }
        let s = &d.shape;
        let in_area = |o: crate::alu::Operand, r: u8| o.how != How::None && matches!(r, 10 | 11 | 13);
        if s.memory.is_none() && in_area(s.rm_is, s.rm) || matches!(s.kind, Kind::PushFlags | Kind::PopFlags | Kind::SwapGs | Kind::String { .. }) {
            clean = false;
        }
        values.step(at as u16, d);
    }
    (all, values)
}

/// Accesses that one check could do for.
#[derive(Clone, Debug)]
pub(crate) struct Group {
    pub which: Which,
    pub root: Option<Root>,
    pub lo: i64,
    pub hi: i64,
    /// The check is for a write.
    pub write: bool,
    /// By number in the block's list, in order.
    pub members: Vec<u16>,
}

/// `limit`: the most bytes from a range's first to its last. `early`: a write may join a read's check, which then asks for a
/// page that may be written.
/// `mixed`: an access in the frame off another register joins one off rsp, and the other way round.
pub(crate) fn groups(all: &[Used], limit: i64, early: bool, mixed: bool) -> Vec<Group> {
    let mut found: Vec<Group> = Vec::new();
    for (n, u) in all.iter().enumerate() {
        let (lo, hi) = (u.off, u.off.wrapping_add(u.size.into()));
        let alone = u.root.is_none() || u.locked;
        let joins = |g: &&mut Group| {
            !alone && g.root == u.root && (mixed || g.which == u.which) && g.hi.max(hi).wrapping_sub(g.lo.min(lo)) as u64 <= limit as u64 && (early || g.write || !u.write)
        };
        if let Some(g) = found.iter_mut().find(joins) {
            (g.lo, g.hi) = (g.lo.min(lo), g.hi.max(hi));
            g.write |= u.write;
            g.members.push(n as u16);
        } else {
            found.push(Group { which: u.which, root: if alone { None } else { u.root }, lo, hi, write: u.write, members: vec![n as u16] });
        }
    }
    found
}

