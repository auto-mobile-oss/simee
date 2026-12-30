//! A page and what an access asks of it, each in the bits of the table entry that maps a page, so that one comparison answers for all
//! of `emu_x86walk`'s rules.

use emu_x86walk::{
    ACCESSED, ADDRESS, Access, By, DIRTY, GLOBAL, NO_EXECUTE, Operation, PRESENT, Page, Paging, Size, USER, WRITABLE, address_beyond,
};

/// A [`Page`] but for its size: the frame, and R/W, U/S, XD, G and D as they are there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Leaf(pub u64);

impl Leaf {
    pub fn new(page: Page) -> Leaf {
        let bit = |is: bool, bit: u64| if is { bit } else { 0 };
        Leaf(
            page.frame
                | bit(page.writable, WRITABLE)
                | bit(page.user, USER)
                | bit(page.no_execute, NO_EXECUTE)
                | bit(page.global, GLOBAL)
                | bit(page.dirty, DIRTY),
        )
    }

    pub fn page(self, size: Size) -> Page {
        let has = |bit| self.0 & bit != 0;
        Page {
            frame: self.0 & ADDRESS,
            size,
            writable: has(WRITABLE),
            user: has(USER),
            no_execute: has(NO_EXECUTE),
            global: has(GLOBAL),
            dirty: has(DIRTY),
        }
    }

    /// The page, of an entry that has all it [needs](Needs::of_an_entry).
    pub fn page_in(self, paging: &Paging, size: Size) -> Page {
        let page = self.page(size);
        Page { global: page.global && paging.global_pages, ..page }
    }
}

/// The rights that the entries on the way to a table leave to those in it (SDM 5.6.1): R/W and U/S have to be 1 in all, XD in any.
#[derive(Clone, Copy, Debug)]
pub(super) struct Way {
    all: u64,
    any: u64,
}

impl Way {
    pub const ROOT: Way = Way { all: !0, any: 0 };

    pub fn through(self, entry: u64) -> Way {
        Way { all: self.all & (entry | !(WRITABLE | USER)), any: self.any | entry & NO_EXECUTE }
    }

    /// `entry` with no more rights than the way has.
    pub fn to(self, entry: u64) -> Leaf {
        Leaf(entry & self.all | self.any)
    }
}

/// The bits that an access wants set in an entry, and those that it looks at, which are these and the ones it wants clear.
#[derive(Clone, Copy, Debug)]
pub(super) struct Needs {
    set: u64,
    looked: u64,
}

impl Needs {
    /// Of a page in a TLB: what `emu_x86walk::tlb::usable` asks.
    pub fn of_a_page(paging: &Paging, access: Access) -> Needs {
        let user = access.by == By::User;
        let mut set = if user { USER } else { 0 };
        let mut clear = 0;
        if access.kind == Operation::Fetch {
            if !user && paging.smep {
                clear |= USER;
            }
            if paging.no_execute {
                clear |= NO_EXECUTE;
            }
        } else {
            // EFLAGS.AC lifts SMAP for explicit accesses only.
            if !user && paging.smap && !(paging.alignment_check && access.by == By::Supervisor) {
                clear |= USER;
            }
            if access.kind == Operation::Write {
                set |= DIRTY;
                if user || paging.write_protect {
                    set |= WRITABLE;
                }
            }
        }
        Needs { set, looked: set | clear }
    }

    /// Of an entry in a table of the last level, after [`Way::to`]: that `emu_x86walk::step` finds a page
    /// there, `allows` lets the access use it, and the walk would have no bit to set.
    pub fn of_an_entry(paging: &Paging, access: Access) -> Needs {
        let Needs { set, looked } = Needs::of_a_page(paging, access);
        let set = set | PRESENT | ACCESSED;
        Needs { set, looked: looked | set | reserved(paging) }
    }

    pub fn met(self, leaf: Leaf) -> bool {
        leaf.0 & self.looked == self.set
    }
}

/// The bits that are reserved in every present entry.
pub(super) fn reserved(paging: &Paging) -> u64 {
    address_beyond(paging.cpu.physical_bits) | if paging.no_execute { 0 } else { NO_EXECUTE }
}

#[cfg(test)]
mod tests;
