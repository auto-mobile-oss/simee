//! One TLB check for several accesses (docs/design/x86-translator.md section 2, "One check for several accesses", which says why
//! that is right). This finds the groups before a block is emitted; `mem.rs` emits their checks and accesses.
//!
//! A group is of accesses off one register that has the value it had at the first, or off rsp, whose known moves are
//! followed. All of it lies within [`REACH`] bytes, and the first access checks for all.

use emu_x86dec::Op;

use crate::alu::{Decoded, Kind, READ, TOP, Use, WRITE};
use crate::flow::Flow;
use crate::mem::{Access, Place};
use crate::regs::{RSP, bit};
use crate::{Counts, area};

/// How far apart a group's first and last byte may be. The larger it is, the more often a page ends in between.
const REACH: i32 = 512;

/// What an access is to the groups.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    /// It has its own check.
    Own,
    /// It checks for all of the group.
    First(Group),
    /// The group's first has checked for it. The difference between the host's address and the guest's is at this offset in the area,
    /// or in the entry kept for the stack.
    Covered(Option<usize>),
}

/// What a group's check has to know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Group {
    /// The distances from the register, as it is at the first access, of the first byte and of the one after the last.
    pub low: i32,
    pub high: i32,
    /// One of them writes.
    pub write: bool,
    /// Where the difference goes. `None` for the stack: the kept entry has it.
    pub slot: Option<usize>,
    index: usize,
}

/// One access, in the order in which they are emitted.
#[derive(Clone, Copy, Debug)]
struct Member {
    /// Its instruction's offset, and what the generator asks for.
    guest: u16,
    place: Place,
    access: Access,
    group: Option<usize>,
}

/// A group while it is put together.
#[derive(Clone, Copy, Debug)]
struct Found {
    base: u8,
    /// How far rsp had moved at the first access.
    moved: i32,
    low: i32,
    high: i32,
    write: bool,
    /// Its first and last access.
    first: usize,
    last: usize,
    /// More may join.
    open: bool,
    slot: Option<usize>,
    /// Its check was emitted.
    made: bool,
}

impl Found {
    fn several(&self) -> bool {
        self.first != self.last
    }
}

/// The groups of a block. Empty for one without.
#[derive(Debug, Default)]
pub(crate) struct Plan {
    members: Vec<Member>,
    groups: Vec<Found>,
    /// The next access to be asked about.
    next: usize,
}

impl Plan {
    pub const NONE: Plan = Plan { members: Vec::new(), groups: Vec::new(), next: 0 };

    pub fn clear(&mut self) {
        self.members.clear();
        self.groups.clear();
        self.next = 0;
    }

    /// Finds the groups of `block`.
    pub fn make(&mut self, block: &[Decoded]) {
        self.clear();
        // Many blocks have one access or none. This look is much of what they cost here.
        let most: usize = block.iter().map(|d| most_accesses(d.shape.kind, d.shape.memory.is_some())).sum();
        if most < 2 {
            debug_assert!(block.iter().flat_map(accesses).flatten().count() <= most, "{block:?}");
            return;
        }
        let mut guest = 0;
        // How far rsp is from where it was at the block's start.
        let mut moved = 0;
        for d in block {
            for (place, access) in accesses(d).into_iter().flatten() {
                self.add(guest, place, access, moved, joins(d, access));
            }
            let by = stack_moves(d).and_then(|by| i32::checked_add(moved, by));
            moved = by.unwrap_or(moved);
            if self.groups.iter().any(|g| g.open) {
                let writes = d.shape.writes(&d.raw) & if by.is_some() { !bit(RSP) } else { !0 };
                // The code after `stac` and `clac` looks in another table.
                let all = matches!(d.shape.kind, Kind::Access(_));
                for g in self.groups.iter_mut().filter(|g| all || writes & bit(g.base) != 0) {
                    g.open = false;
                }
            }
            guest += d.insn.len() as u16;
        }
        if self.groups.iter().any(Found::several) {
            self.give_slots();
        } else {
            self.clear();
        }
    }

    fn add(&mut self, guest: u16, place: Place, access: Access, moved: i32, joins: bool) {
        let at = self.members.len();
        let mut group = None;
        if let Some((base, disp)) = place.simple()
            && let Some((low, high)) = range(base, disp, moved, access)
        {
            let near = |g: &Found| g.open && g.base == base && g.high.max(high) - g.low.min(low) <= REACH;
            if !joins {
            } else if let Some(i) = self.groups.iter().position(near) {
                let g = &mut self.groups[i];
                (g.low, g.high, g.write, g.last) = (g.low.min(low), g.high.max(high), g.write | access.write, at);
                group = Some(i);
            } else {
                self.end_stack(place);
                group = Some(self.groups.len());
                self.groups.push(Found {
                    base,
                    moved: if base == RSP { moved } else { 0 },
                    low,
                    high,
                    write: access.write,
                    first: at,
                    last: at,
                    open: true,
                    slot: None,
                    made: false,
                });
            }
        }
        if group.is_none() {
            self.end_stack(place);
        }
        self.members.push(Member { guest, place, access, group });
    }

    /// An access off rsp that isn't covered may put another page in the kept entry.
    fn end_stack(&mut self, place: Place) {
        if let Place::Stack(_) = place {
            for g in self.groups.iter_mut().filter(|g| g.base == RSP) {
                g.open = false;
            }
        }
    }

    /// Each group that isn't the stack's has a slot from its first access to its last. One that finds none left is no group.
    fn give_slots(&mut self) {
        let mut until = [None; area::GROUPS];
        for i in 0..self.groups.len() {
            let g = self.groups[i];
            if !g.several() || g.base == RSP {
                continue;
            }
            match until.iter().position(|u| u.is_none_or(|last| last < g.first)) {
                Some(slot) => {
                    until[slot] = Some(g.last);
                    self.groups[i].slot = Some(area::GROUP + 8 * slot);
                }
                // As if it had one access: each of them checks.
                None => self.groups[i].last = g.first,
            }
        }
    }

    /// What the access that is emitted next is. Each is asked about once, in order.
    pub fn part(&mut self, guest: u16, place: Place, access: Access) -> Part {
        let is = |m: &Member| (m.guest, m.place, m.access) == (guest, place, access);
        let Some(at) = self.members.get(self.next..).and_then(|rest| rest.iter().position(is)).map(|n| self.next + n) else {
            // Also a block without any groups.
            debug_assert!(self.members.is_empty(), "an access that isn't in the plan: {guest} {place:?} {access:?}");
            return Part::Own;
        };
        self.next = at + 1;
        let Some(index) = self.members[at].group else { return Part::Own };
        let g = self.groups[index];
        if !g.several() {
            return Part::Own;
        }
        if at == g.first {
            let (low, high) = (g.low - g.moved, g.high - g.moved);
            return Part::First(Group { low, high, write: g.write, slot: g.slot, index });
        }
        if g.made { Part::Covered(g.slot) } else { Part::Own }
    }

    /// The group's check is there. Without it every access keeps its own.
    pub fn made(&mut self, group: Group) {
        self.groups[group.index].made = true;
    }

    pub fn count(&self, counts: &mut Counts) {
        let several = |g: &&Found| g.several();
        counts.groups += self.groups.iter().filter(several).count() as u64;
    }
}

/// The first byte and the one after the last, from the register or, for rsp, from where it was at the block's start. `None` near the end of
/// what a displacement holds.
fn range(base: u8, disp: i32, moved: i32, access: Access) -> Option<(i32, i32)> {
    const FAR: i32 = 1 << 30;
    let low = if base == RSP { disp.checked_add(moved)? } else { disp };
    let near = |d: i32| (-FAR..FAR).contains(&d);
    (near(low) && near(moved)).then(|| (low, low + i32::from(access.size)))
}

/// Whether the access can be in a group at all. A locked one has to look at its cache line anyway. One with ah to bh is made with
/// that register's halves exchanged, and what may fault on the host finds every register where it belongs.
fn joins(d: &Decoded, access: Access) -> bool {
    let s = &d.shape;
    let high = s.reg_is.how != Use::None && s.reg_is.size == 1 && d.raw.rex == 0 && (4..8).contains(&s.reg);
    !access.locked && !(high && s.kind == Kind::Modrm)
}

/// The accesses that have a check, in the order in which the generator makes them.
fn accesses(d: &Decoded) -> [Option<(Place, Access)>; 2] {
    const POP: Option<(Place, Access)> = Some((Place::Stack(0), READ));
    const PUSH: Option<(Place, Access)> = Some((TOP, WRITE));
    let memory = d.shape.memory;
    match d.shape.kind {
        Kind::Push(_) | Kind::Flow(Flow::Indirect { call: true }) => [memory, PUSH],
        Kind::Pop | Kind::PopFlags | Kind::Flow(Flow::Return(_)) => [POP, None],
        Kind::PopTo => [POP, memory],
        Kind::PushFlags | Kind::Flow(Flow::Call(_)) => [PUSH, None],
        Kind::Leave => [Some((Place::FRAME, READ)), None],
        Kind::Modrm | Kind::Selector(_) | Kind::LoadMxcsr | Kind::Flow(Flow::Indirect { call: false }) => [memory, None],
        // `lea` has an operand and no access, and the stubs for the strings have their own checks.
        _ => [None; 2],
    }
}

/// No fewer than [`accesses`] has.
fn most_accesses(kind: Kind, memory: bool) -> usize {
    let stack = matches!(
        kind,
        Kind::Push(_)
            | Kind::PushFlags
            | Kind::Pop
            | Kind::PopTo
            | Kind::PopFlags
            | Kind::Leave
            | Kind::Flow(Flow::Call(_) | Flow::Return(_) | Flow::Indirect { call: true })
    );
    usize::from(stack) + usize::from(memory)
}

/// By how much an instruction moves rsp, if that is known.
fn stack_moves(d: &Decoded) -> Option<i32> {
    let s = &d.shape;
    match s.kind {
        Kind::Push(_) | Kind::PushFlags => Some(-8),
        Kind::PopTo | Kind::PopFlags => Some(8),
        // `pop rsp` takes it from memory.
        Kind::Pop if s.rm != RSP => Some(8),
        Kind::Lea if s.reg == RSP && s.reg_is.size == 8 => match s.memory {
            Some((Place::Stack(disp), _)) => Some(disp),
            _ => None,
        },
        Kind::Modrm if s.memory.is_none() && s.rm == RSP && s.rm_is.size == 8 && s.reg_is.how == Use::None && s.imm != 0 => {
            let by = i32::try_from(d.raw.value(s.imm)).ok()?;
            match d.insn.op() {
                Op::Add => Some(by),
                Op::Sub => by.checked_neg(),
                _ => None,
            }
        }
        _ => None,
    }
}
