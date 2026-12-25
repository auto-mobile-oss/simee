//! Which of a block's accesses are at a known distance from each other, so that one check of the whole range could
//! do for them.
//!
//! A register's value is a *root*, something nobody changes, and a distance from it. At the block's start each register
//! is a root of its own; a load or a sum that isn't by a constant makes a new one.

//!
//! In a block's own code a group's first access checks the range of all of it, and the others are made at a distance from what
//! that found, without a check. That holds until the next call of a stub. So the instructions from a group's first to its
//! last are a *region*, and nothing in a region's own code calls one: where a check or a poll there would, it goes to a *copy* of the
//! region out of line, which begins that instruction again, has a check for each access and any calls it needs, and comes back
//! behind the region.
//!
//! - A range that isn't in one page, isn't in the TLB, or can't be written yet though only a later access writes, is such a
//!   way to the copy. There the accesses are checked one after the other, so a fault is raised where the guest makes it.
//! - Nothing of an instruction has changed the guest's state at its checks, so it can begin again.
//! - The host makes the accesses in the guest's order either way.

use emu_x86cpu::CodeMode;
use emu_x86dec::Op;

use crate::alu::{Kind, NONE, Use as How};
use crate::emit::{Address, Rm};
use crate::flags::{Flags, save};
use crate::flow::Flow;
use crate::mem::{Access, Place};
use crate::regs::{Home, RBP, RSP, SCRATCH, STACK, home};
use crate::{Decoded, Gen, Tally, area};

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
    epoch: u8,
    epoch_from: u16,
    x87: bool,
    held: bool,
}

impl Values {
    pub fn new() -> Values {
        Values { now: std::array::from_fn(|r| Value { root: r as u16, plus: 0 }), epoch: 0, epoch_from: 0, x87: false, held: false }
    }

    /// What the instruction numbered `at` leaves in a register.
    fn fresh(at: u16, register: usize) -> Value {
        Value { root: 16 + at * 16 + register as u16, plus: 0 }
    }

    fn since(root: u16) -> u16 {
        if (16..CONSTANT).contains(&root) { root / 16 } else { 0 }
    }

    /// An address as its root and the distance from it.
    pub fn address(&self, place: Place) -> (Which, Option<Root>, i64, u16) {
        let value = |r: u8| self.now[usize::from(r)];
        match place {
            Place::Stack(disp) => {
                let v = value(RSP).and(disp.into());
                let root = Root { base: Some(v.root), index: None, segment: None, epoch: self.epoch };
                (Which::Stack, Some(root), v.plus, Values::since(v.root).max(self.epoch_from))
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
                    from = from.max(Values::since(v.root));
                    v.root
                });
                let index = s.index.map(|(x, scale)| {
                    let v = value(x);
                    off = off.wrapping_add(v.plus << scale);
                    from = from.max(Values::since(v.root));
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
            self.now[r] = Values::fresh(at, r);
        }
        // What comes after an `sti` is kept apart too: the block then has something to undo.
        let held = std::mem::replace(&mut self.held, s.kind == Kind::Release);
        if held || matches!(s.kind, Kind::Access(_) | Kind::String { .. } | Kind::Release | Kind::SwapGs) {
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
            let (which, mut root, off, from) = values.address(place);
            // A check of the whole range is up to that much lower.
            if place.below(REACH as i32).is_none() {
                root = None;
            }
            all.push(Used { at: at as u16, which, root, off, size: access.size, write: access.write, locked: access.locked, from, clean });
            clean = true;
        }
        let s = &d.shape;
        let in_area = |o: crate::alu::Operand, r: u8| o.how != How::None && matches!(r, 10 | 11 | 13);
        if s.memory.is_none() && in_area(s.rm_is, s.rm)
            || matches!(s.kind, Kind::PushFlags | Kind::PopFlags | Kind::SwapGs | Kind::String { .. })
        {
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
            !alone
                && g.root == u.root
                && (mixed || g.which == u.which)
                && g.hi.max(hi).wrapping_sub(g.lo.min(lo)) as u64 <= limit as u64
                && (early || g.write || !u.write)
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

/// The most bytes that one check does for.
const REACH: i64 = 512;
/// The words of [`area::SPILL`] for groups' addresses: from the second on, and the last is the lab's.
const SLOTS: usize = area::SPILL_WORDS - 2;

/// What an access is to its group.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Role {
    group: u8,
    /// It checks for all.
    lead: bool,
    /// How far it is above the group's first byte.
    pub off: i32,
}

#[derive(Clone, Copy, Debug)]
struct Shared {
    /// From the first byte to the last.
    span: u16,
    write: bool,
    /// r10 has the distance of the host's page from the guest's, and each member is at its own operand's address and that much on.
    far: bool,
    /// The word that keeps the address, for a member that finds something else in r10.
    slot: Option<u8>,
}

/// Instructions between which no stub is called, both ends included.
#[derive(Clone, Copy, Debug)]
struct Region {
    first: u16,
    last: u16,
    /// Where the copy comes back, with the flags as they are there. A number: r10 is that much below the address of a return's
    /// access, which comes next.
    back: Option<(u32, Flags, Option<i32>)>,
    mode: CodeMode,
}

/// A way to a copy: the displacement of its jump, the instruction it begins with, and the flags there.
#[derive(Clone, Copy, Debug)]
struct Way {
    at: u32,
    to: u16,
    flags: Flags,
}

/// A block's groups, and where the generator is in it.
#[derive(Debug, Default)]
pub(crate) struct Plan {
    shared: Vec<Shared>,
    /// By instruction and number of its access.
    roles: Vec<(u16, u8, Role)>,
    regions: Vec<Region>,
    ways: Vec<Way>,
    /// The instruction being translated, its next access, and the next of `roles`.
    at: u16,
    nth: u8,
    next: usize,
    /// The group whose first byte's address is in r10.
    holds: Option<u8>,
    /// It is a region's copy that is being made.
    pub copying: bool,
}

/// Whether r10 may be another after an instruction that has no check of its own.
fn disturbs(d: &Decoded) -> bool {
    let s = &d.shape;
    let away = |r: u8| matches!(home(r), Home::Area(_));
    match s.kind {
        Kind::Nop | Kind::Fixed => false,
        Kind::Modrm | Kind::Constant(_) | Kind::Push(_) | Kind::Pop => {
            s.memory.is_none() && s.rm_is.how != How::None && away(s.rm) && !matches!(s.kind, Kind::Push(_) | Kind::Pop)
        }
        Kind::Leave => false,
        Kind::Lea => {
            away(s.reg)
                || match s.memory {
                    Some((Place::Other(sum), _)) => {
                        sum.segment.is_some() || sum.base.is_some_and(away) || sum.index.is_some_and(|(r, _)| away(r))
                    }
                    _ => s.reg_is.size == 2,
                }
        }
        _ => true,
    }
}

/// A group that the next access may join.
struct Open {
    root: Root,
    lo: i64,
    hi: i64,
    write: bool,
    /// All of them are a register and a distance.
    near: bool,
    first: u16,
    last: u16,
    /// Its members in [`Plan::roles`] start here.
    roles: usize,
    /// The first one's distance from the root.
    lead: i64,
}

impl Plan {
    pub fn new(block: &[Decoded], far: bool, intact: bool) -> Plan {
        let mut plan = Plan::default();
        if block.iter().flat_map(places).nth(1).is_none() {
            return plan;
        }
        if intact {
            plan.neighbors(block, far);
            return plan;
        }
        let (mut all, _) = used(block);
        for u in &mut all {
            let kind = block[usize::from(u.at)].shape.kind;
            // The ones that take the host's flags for granted after a check, and the calls whose target is in memory.
            // `pushfq` has used r10 by then.
            if matches!(kind, Kind::LoadMxcsr | Kind::PushFlags | Kind::Flow(Flow::Indirect { .. })) || u.which == Which::Fixed {
                u.root = None;
            }
        }
        let nth = |n: usize| all[..n].iter().rev().take_while(|u| u.at == all[n].at).count() as u8;
        // Something between one of them and the next changes r10: another check, or an instruction's own use.
        let between =
            |a: u16, b: u16| b != a + 1 || (all[usize::from(a)].at..all[usize::from(b)].at).any(|i| disturbs(&block[usize::from(i)]));
        for g in groups(&all, REACH, true, true) {
            if g.members.len() < 2 || plan.shared.len() == usize::from(u8::MAX) {
                continue;
            }
            let member = |m: u16| &all[usize::from(m)];
            let interrupted = g.members.windows(2).any(|m| between(m[0], m[1]));
            let near = |m: &u16| {
                let u = member(*m);
                let d = &block[usize::from(u.at)];
                !d.has_high() && places(d).nth(nth((*m).into()).into()).is_some_and(|(p, _)| p.near().is_some())
            };
            let far = far && g.members.iter().all(near);
            let slot = plan.shared.iter().filter(|s| s.slot.is_some()).count();
            if interrupted && slot == SLOTS {
                continue;
            }
            let number = plan.shared.len() as u8;
            plan.shared.push(Shared { span: (g.hi - g.lo) as u16, write: g.write, far, slot: interrupted.then_some(slot as u8 + 1) });
            for (k, &m) in g.members.iter().enumerate() {
                let role = Role { group: number, lead: k == 0, off: (member(m).off - g.lo) as i32 };
                plan.roles.push((member(m).at, nth(m.into()), role));
            }
            let (first, last) = (member(g.members[0]).at, member(g.members[g.members.len() - 1]).at);
            plan.regions.push(Region { first, last, back: None, mode: CodeMode(0) });
        }
        plan.roles.sort_unstable_by_key(|r| (r.0, r.1));
        plan.regions.sort_unstable_by_key(|r| r.first);
        // Ones that have an instruction in common are one.
        plan.regions.dedup_by(|b, a| {
            let one = b.first <= a.last;
            if one {
                a.last = a.last.max(b.last);
            }
            one
        });
        plan
    }

    /// Groups of accesses with nothing between them that changes r10, in one pass.
    fn neighbors(&mut self, block: &[Decoded], far: bool) {
        let mut values = Values::new();
        let mut open: Option<Open> = None;
        for (at, d) in block.iter().enumerate() {
            let at = at as u16;
            values.begin(at, d);
            for (nth, (place, access)) in places(d).enumerate() {
                let alone = access.locked
                    || matches!(place, Place::Fixed(_) | Place::Bit(..))
                    || matches!(d.shape.kind, Kind::LoadMxcsr | Kind::PushFlags | Kind::Flow(Flow::Indirect { .. }))
                    || place.below(REACH as i32).is_none();
                let (_, root, off, _) = values.address(place);
                let Some(root) = root.filter(|_| !alone) else {
                    self.close(open.take());
                    continue;
                };
                let (lo, hi) = (off, off.wrapping_add(access.size.into()));
                let near = far && !d.has_high() && place.near().is_some();
                let joined = open.as_mut().is_some_and(|o| {
                    let (lo, hi) = (o.lo.min(lo), o.hi.max(hi));
                    let joins = o.root == root && hi.wrapping_sub(lo) as u64 <= REACH as u64;
                    if joins {
                        (o.lo, o.hi, o.write, o.near, o.last) = (lo, hi, o.write | access.write, o.near & near, at);
                    }
                    joins
                });
                if !joined {
                    self.close(open.take());
                    open = Some(Open { root, lo, hi, write: access.write, near, first: at, last: at, roles: self.roles.len(), lead: off });
                }
                // How far it is from the group's first, until the group is closed.
                let lead = open.as_ref().map_or(off, |o| o.lead);
                self.roles.push((at, nth as u8, Role { group: 0, lead: !joined, off: off.wrapping_sub(lead) as i32 }));
            }
            if disturbs(d) {
                self.close(open.take());
            }
            values.step(at, d);
        }
        self.close(open);
    }

    fn close(&mut self, open: Option<Open>) {
        let Some(o) = open else { return };
        if self.roles.len() - o.roles < 2 || self.shared.len() == usize::from(u8::MAX) {
            self.roles.truncate(o.roles);
            return;
        }
        let group = self.shared.len() as u8;
        for (_, _, r) in &mut self.roles[o.roles..] {
            (r.group, r.off) = (group, r.off + o.lead.wrapping_sub(o.lo) as i32);
        }
        self.shared.push(Shared { span: o.hi.wrapping_sub(o.lo) as u16, write: o.write, far: o.near, slot: None });
        match self.regions.last_mut() {
            // They have an instruction in common.
            Some(r) if o.first <= r.last => r.last = o.last,
            _ => self.regions.push(Region { first: o.first, last: o.last, back: None, mode: CodeMode(0) }),
        }
    }

    /// The instruction numbered `at` comes next.
    pub fn begin(&mut self, at: u16) {
        (self.at, self.nth) = (at, 0);
    }

    /// The next check's, if it has one.
    pub fn role(&mut self) -> Option<Role> {
        let key = (self.at, self.nth);
        self.nth += 1;
        if self.copying {
            return None;
        }
        let r = self.roles.get(self.next).filter(|r| (r.0, r.1) == key)?.2;
        self.next += 1;
        Some(r)
    }

    fn region(&self) -> Option<usize> {
        if self.copying {
            return None;
        }
        self.regions.iter().position(|r| (r.first..=r.last).contains(&self.at))
    }

    /// r10 is something else now.
    pub fn used_r10(&mut self) {
        self.holds = None;
    }
}

impl Gen<'_> {
    /// In a region a jump that would go out of line to call a stub, with its displacement at `at`, goes to the copy instead.
    pub fn to_copy(&mut self, at: u32) -> bool {
        let inside = self.plan.region().is_some();
        if inside {
            let way = Way { at, to: self.plan.at, flags: self.flags };
            self.plan.ways.push(way);
        }
        inside
    }

    /// A member's operand, when it needs no check. Leaves the flags.
    pub fn member(&mut self, role: Role, own: Option<Rm>) -> Option<Rm> {
        if role.lead {
            return None;
        }
        self.tally(Tally::Member, 1);
        if self.plan.holds != Some(role.group) {
            let slot = self.plan.shared[usize::from(role.group)].slot;
            debug_assert!(slot.is_some(), "a group's address that nobody kept");
            self.asm.load(SCRATCH, Rm::area(area::SPILL + 8 * usize::from(slot.unwrap_or(0))), 8);
            self.plan.holds = Some(role.group);
        }
        own.filter(|_| self.is_far(role)).or(Some(Rm::at(SCRATCH, role.off)))
    }

    pub fn is_far(&self, role: Role) -> bool {
        self.plan.shared[usize::from(role.group)].far
    }

    /// The place and the access to check for a whole group.
    pub fn whole(&self, role: Role, place: Place) -> (Place, Access) {
        let s = self.plan.shared[usize::from(role.group)];
        (place.below(role.off).unwrap_or(place), Access { write: s.write, size: s.span, locked: false })
    }

    /// The check of a whole group has put its address in r10.
    pub fn checked(&mut self, role: Role) {
        self.tally(Tally::Group, 1);
        self.plan.holds = Some(role.group);
        if let Some(slot) = self.plan.shared[usize::from(role.group)].slot {
            self.asm.store(Rm::area(area::SPILL + 8 * usize::from(slot)), SCRATCH);
        }
    }

    /// The instruction is done.
    pub fn end_instruction(&mut self, d: &Decoded) {
        if self.plan.shared.is_empty() || self.plan.copying {
            return;
        }
        if disturbs(d) {
            self.plan.holds = None;
        }
        self.end_region(None);
    }

    /// Where the copy of a region comes back, if the instruction being translated is its last. `off` is as in
    /// [`Region::back`].
    pub fn end_region(&mut self, off: Option<i32>) {
        if let Some(n) = self.plan.region()
            && self.plan.regions[n].last == self.plan.at
            && self.plan.regions[n].back.is_none()
        {
            self.plan.regions[n].back = Some((self.asm.here(), self.flags, off));
            // The same in all of it: no region has a `stac` or `clac`.
            self.plan.regions[n].mode = self.mode;
        }
    }

    /// Emits the regions' copies.
    pub fn copies(&mut self, block: &[Decoded]) {
        if self.plan.regions.is_empty() {
            return;
        }
        self.plan.copying = true;
        let ways = std::mem::take(&mut self.plan.ways);
        let mode = self.mode;
        for n in 0..self.plan.regions.len() {
            let Region { first, last, back, mode } = self.plan.regions[n];
            let mut starts = vec![0; usize::from(last - first) + 1];
            self.mode = mode;
            self.guest = block[..usize::from(first)].iter().map(|d| d.insn.len() as u16).sum();
            self.flags = Flags::HOST;
            crate::flags::given(&self.asm);
            for i in first..=last {
                let d = &block[usize::from(i)];
                self.plan.begin(i);
                self.high = d.has_high();
                if ways.iter().any(|w| w.to == i) {
                    self.bring_back();
                    self.flags = Flags::HOST;
                    starts[usize::from(i - first)] = self.asm.here();
                }
                if let Kind::Flow(flow) = d.shape.kind {
                    self.copy_branch(d, flow);
                } else {
                    self.instruction(d, block.get(usize::from(i) + 1));
                }
                self.guest += d.insn.len() as u16;
            }
            let Some((on, flags, off)) = back else { unreachable!("a region that didn't end") };
            if let Some(off) = off {
                // The copy's own check has left the address, or the distance from guest rsp.
                let index = self.host.far.then_some((STACK, 0));
                self.asm.lea(SCRATCH, Address { base: Some(SCRATCH), index, disp: -off }, 8);
            }
            // Unless nothing looks at them any more: what comes next in the block overwrites them.
            if !self.flags.given_up() {
                self.bring_back();
                if flags.saved && !self.flags.saved {
                    save(&mut self.asm);
                }
            }
            self.asm.jmp_back(on);
            for w in ways.iter().filter(|w| (first..=last).contains(&w.to)) {
                self.asm.land(w.at);
                self.flags = w.flags;
                self.bring_back();
                self.tally(Tally::Copy, 1);
                self.asm.jmp_back(starts[usize::from(w.to - first)]);
            }
        }
        (self.plan.copying, self.mode) = (false, mode);
    }
}
