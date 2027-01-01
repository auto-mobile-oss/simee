//! Which pages of a guest address space a stub has, and what keeps that true of the guest's page
//! tables (#6234). Data only: the walk and the mappings are the caller's, so it builds and is tested
//! on every host.
//!
//! A stub is a TLB of the guest's: a page is mapped when guest code faults on it, and what an
//! invalidation (`TLBI`) covers is looked up again before the stub next runs guest code
//! (`emu_a64walk::stale`). A page stays only as the tables now have it. So no mapping outlives the invalidation that the
//! architecture requires for taking it away, and one added with no invalidation is found at its
//! fault.
use std::collections::BTreeMap;

pub(super) const READ: u8 = 1;
pub(super) const WRITE: u8 = 2;
pub(super) const EXEC: u8 = 4;

/// The guest page a stub maps. A stub maps 4 KiB pages.
pub(super) const PAGE: u64 = 0x1000;
use super::native_options::AROUND;
/// The most one request to a stub covers.
const MOST: u64 = 0x20_0000;

/// One page as a stub has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Mapping {
    /// Where in guest RAM.
    pub offset: u64,
    /// [`READ`], [`WRITE`] and [`EXEC`].
    pub prot: u8,
    /// The size of the guest's page or block it is part of, `1 << shift` bytes.
    pub shift: u8,
    /// Whether it answers every ASID.
    pub global: bool,
}

/// What the guest's tables say of a page, for EL0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Translated {
    Page(Mapping),
    /// It translates, to something a stub can't map: a device, memory that isn't the guest's RAM,
    /// an address of the stub's own.
    Elsewhere,
    /// No access of EL0's goes ahead.
    Nothing,
}

/// A stub's mappings. `false`: refused or not done.
pub(super) trait Host {
    fn map(&mut self, address: u64, len: u64, mapping: Mapping) -> bool;
    fn protect(&mut self, address: u64, len: u64, mapping: Mapping) -> bool;
    fn unmap(&mut self, address: u64, len: u64) -> bool;
}

/// What a fault of native code came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fault {
    /// Pages were mapped: run on.
    Mapped,
    /// The stub has what the tables allow: the instruction is for the interpreter, which finds the
    /// guest's own fault.
    Guest,
    /// The page can't be in a stub: the interpreter has to run what reaches it.
    Elsewhere,
}

/// A mapping couldn't be taken away: the stub must not run again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Broken;

/// Pages of one request: what starts at `address`, `len` bytes, the first of them as `first`.
#[derive(Clone, Copy)]
struct Run {
    address: u64,
    len: u64,
    first: Mapping,
}

impl Run {
    /// Takes the page at `address` into the run, if it goes on from it.
    fn takes(&mut self, address: u64, mapping: Mapping) -> bool {
        let next = self.address + self.len == address && self.first.offset + self.len == mapping.offset;
        let alike = self.first.shift == mapping.shift && self.first.global == mapping.global;
        let same = self.first.prot == mapping.prot && alike && self.len < MOST;
        if next && same {
            self.len += PAGE;
        }
        next && same
    }
}

fn gather(runs: &mut Vec<Run>, address: u64, mapping: Mapping) {
    if !runs.last_mut().is_some_and(|run| run.takes(address, mapping)) {
        runs.push(Run { address, len: PAGE, first: mapping });
    }
}

/// What a stub has, by page address.
pub(super) struct Pages {
    /// A power of two: the pages looked up around a fault, and aligned to that.
    around: u64,
    held: BTreeMap<u64, Mapping>,
    /// The largest block any of them has been part of.
    largest: u8,
    /// Whether any of them has been global.
    global: bool,
}

impl Default for Pages {
    fn default() -> Pages {
        Pages::around(AROUND)
    }
}

impl Pages {
    /// No pages, looking `around` of them up at each fault (rounded down to a power of two, at
    /// least one).
    pub(super) fn around(around: u64) -> Pages {
        let around = if around == 0 { 1 } else { 1 << around.ilog2() };
        Pages { around, held: BTreeMap::new(), largest: 0, global: false }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    /// Whether an invalidation of any ASID's concerns these pages.
    pub(super) fn holds_global(&self) -> bool {
        self.global
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.held.len()
    }

    fn keep(&mut self, run: Run) {
        for at in (0..run.len).step_by(PAGE as usize) {
            self.held.insert(run.address + at, Mapping { offset: run.first.offset + at, ..run.first });
        }
        self.largest = self.largest.max(run.first.shift);
        self.global |= run.first.global;
    }

    /// Native code faulted at `address`.
    pub(super) fn fault(&mut self, host: &mut impl Host, address: u64, translate: &mut impl FnMut(u64) -> Translated) -> Fault {
        let page = address & !(PAGE - 1);
        let wanted = match translate(page) {
            Translated::Page(mapping) => mapping,
            Translated::Elsewhere => return Fault::Elsewhere,
            Translated::Nothing => return Fault::Guest,
        };
        if self.held.get(&page) == Some(&wanted) {
            return Fault::Guest;
        }
        let first = page & !(self.around * PAGE - 1);
        let mut runs = Vec::new();
        for at in (0..self.around).map(|i| first + i * PAGE) {
            let found = if at == page { Translated::Page(wanted) } else { translate(at) };
            if let Translated::Page(mapping) = found
                && self.held.get(&at) != Some(&mapping)
            {
                gather(&mut runs, at, mapping);
            }
        }
        let mut mapped = false;
        for run in runs {
            let ours = page >= run.address && page - run.address < run.len;
            if host.map(run.address, run.len, run.first) {
                self.keep(run);
                mapped |= ours;
            }
        }
        if mapped {
            return Fault::Mapped;
        }
        // The host has a limit on how many mappings a process holds: start the stub's over.
        if self.clear(host).is_ok() && host.map(page, PAGE, wanted) {
            self.keep(Run { address: page, len: PAGE, first: wanted });
            return Fault::Mapped;
        }
        Fault::Elsewhere
    }

    /// Takes every mapping away.
    pub(super) fn clear(&mut self, host: &mut impl Host) -> Result<(), Broken> {
        self.check(host, 0, u64::MAX, |_, _| true, &mut |_| Translated::Nothing)
    }

    /// After invalidations by addresses from `first` to `last`: what is in a block that holds one
    /// of them is looked up again.
    pub(super) fn invalidated_in(
        &mut self,
        host: &mut impl Host,
        first: u64,
        last: u64,
        translate: &mut impl FnMut(u64) -> Translated,
    ) -> Result<(), Broken> {
        let reach = (1u64 << self.largest.clamp(12, 40)) - 1;
        // A page's block, whatever its size, holds an address of the range.
        let within = move |at: u64, held: &Mapping| at >> held.shift >= first >> held.shift && at >> held.shift <= last >> held.shift;
        self.check(host, first & !reach, last | reach, within, translate)
    }

    /// After an invalidation of the whole address space: everything is looked up again.
    pub(super) fn invalidated(&mut self, host: &mut impl Host, translate: &mut impl FnMut(u64) -> Translated) -> Result<(), Broken> {
        self.check(host, 0, u64::MAX, |_, _| true, translate)
    }

    /// Takes away every page that may be executed: the guest invalidated all of its instruction
    /// cache, so each is made coherent again when its next fault maps it.
    pub(super) fn forget_code(&mut self, host: &mut impl Host) -> Result<(), Broken> {
        self.check(host, 0, u64::MAX, |_, held| held.prot & EXEC != 0, &mut |_| Translated::Nothing)
    }

    /// Looks up the pages from `first` to `last` that `which` picks, and takes away or changes what
    /// the tables no longer have so.
    fn check(
        &mut self,
        host: &mut impl Host,
        first: u64,
        last: u64,
        which: impl Fn(u64, &Mapping) -> bool,
        translate: &mut impl FnMut(u64) -> Translated,
    ) -> Result<(), Broken> {
        let (mut gone, mut changed): (Vec<Run>, Vec<Run>) = (Vec::new(), Vec::new());
        for (&at, held) in self.held.range(first..=last) {
            if !which(at, held) {
                continue;
            }
            match translate(at) {
                Translated::Page(now) if now == *held => {}
                // The same memory, allowed otherwise. Code that may now run is mapped anew, so that it
                // is made coherent.
                Translated::Page(now) if now.offset == held.offset && now.prot & !held.prot & EXEC == 0 => gather(&mut changed, at, now),
                _ => gather(&mut gone, at, *held),
            }
        }
        for run in changed {
            if !host.protect(run.address, run.len, run.first) {
                return Err(Broken);
            }
            self.keep(run);
        }
        // Pages taken away are one request when they follow each other, whatever they were.
        let mut spans: Vec<(u64, u64)> = Vec::new();
        for run in gone {
            for at in (0..run.len).step_by(PAGE as usize) {
                self.held.remove(&(run.address + at));
            }
            match spans.last_mut() {
                Some((address, len)) if *address + *len == run.address && *len + run.len <= MOST => *len += run.len,
                _ => spans.push((run.address, run.len)),
            }
        }
        for (address, len) in spans {
            if !host.unmap(address, len) {
                return Err(Broken);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
