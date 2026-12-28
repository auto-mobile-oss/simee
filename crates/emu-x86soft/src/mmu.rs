//! The memory a vCPU sees ([`Bus`], the interpreter's `Env`): its TLB ([`Tlb`]) and the walk behind it, guest RAM, and the
//! devices and the local APIC where there is no RAM.
//!
//! The interpreter runs through this alone, on every host. Translated code has a TLB of its own in its area; the vCPU's
//! loop takes the entries for that from here ([`Bus::translate`]) and passes on what [`Bus::flushes`] collected.

use std::collections::VecDeque;

use emu_lapic::{Access as ApicAccess, Effect, Ended};
use emu_x86cache::{Grace, Inside, Removed};
use emu_x86cpu::{CpuModel, CpuState, Exception, cr0, rflags};
use emu_x86dec::{Insn, Model};
use emu_x86interp::{By, Env, Flush, Random};
use emu_x86run::{Memory, Vector, aligned_pieces};
use emu_x86walk::tlb::{current_pcid, drops, entry, usable};
use emu_x86walk::{
    Access, Cpu, FAULT_PRESENT, FAULT_RESERVED, Operation, Outcome, PRESENT, Page, Paging, Size, fault_code, physical, walk,
};

use crate::irq::{self, Irq};
use crate::mailbox::{Mail, request};
use crate::spent::Part;
use crate::time::Source;
use crate::translate::Code;
use crate::{Board, Counters, Inner};

mod known;
mod leaf;
mod shortcuts;
mod tlb;

use known::Known;
pub(crate) use shortcuts::Shortcuts;
pub(crate) use tlb::Tlb;

const PAGE: usize = 4096;
/// As the guest's CPUID says, and as every x86-64 host has them.
const CACHE_LINE: u64 = 64;
/// No page begins there.
const NOWHERE: u64 = 1;
/// How many invalidations are kept for a report.
const DROPPED: usize = 4096;
/// The bits of an entry, or of CR3, that say where the next table is.
const FRAME: u64 = 0x000f_ffff_ffff_f000;
/// How many pages [`Known`] holds before all go: a guest that never drops one would fill memory.
const KNOWN: usize = 1 << 17;

// The MSRs that are the local APIC's (SDM 13.4.4 and 13.5.4.1), with 800H to 8FFH in x2APIC mode.
const IA32_APIC_BASE: u32 = 0x1b;
const IA32_TSC_DEADLINE: u32 = 0x6e0;

/// Memory for a page walk. The accessed and dirty bits it sets may be in a page that holds code, like any other store.
struct Tables<'a, 'b> {
    memory: &'a Memory,
    code: Option<Code<'a>>,
    unsettled: &'b mut Vec<Removed>,
    stored: &'b mut bool,
}

impl emu_x86walk::Memory for Tables<'_, '_> {
    fn read(&mut self, at: u64) -> Option<u64> {
        emu_x86walk::Memory::read(&mut &*self.memory, at)
    }

    fn compare_exchange(&mut self, at: u64, old: u64, new: u64) -> bool {
        *self.stored = true;
        let mut done = false;
        let mut write = || done = emu_x86walk::Memory::compare_exchange(&mut &*self.memory, at, old, new);
        match self.code {
            None => write(),
            Some(code) => {
                let removed = code.store(at, 8, write);
                if removed.has_told() {
                    self.unsettled.push(removed);
                }
            }
        }
        done
    }
}

/// A page that may be fetched from: `linear` by 4 KiB, with everything that [`Tlb::usable`] and the walk look at.
struct Here {
    linear: u64,
    registers: [u64; 5],
    page: Page,
}

/// Everything a vCPU's instructions reach outside its registers.
pub(crate) struct Bus<'a> {
    pub cpu: usize,
    pub board: &'a dyn Board,
    pub memory: &'a Memory,
    pub model: &'a CpuModel,
    pub decodes: &'static Model,
    pub source: &'a Source,
    pub mail: &'a [Mail],
    grace: &'a Grace,
    /// While the vCPU runs guest instructions, in either engine: it may be using any page of guest memory.
    pub inside: Option<Inside<'a>>,
    /// With translated code only.
    pub code: Option<Code<'a>>,
    pub irq: Irq,
    pub tlb: Tlb,
    /// While blocks are checked.
    known: Option<Box<Known>>,
    /// Then also the guest's last invalidations, each with where it was made and how many there had been.
    dropped: VecDeque<(u64, u64, Flush)>,
    /// What has left `tlb` and has to leave the area's TLB too, when there is one.
    pub flushes: Vec<Flush>,
    pub counters: Counters,
    /// The vCPU's `tsc_offset`: the local APIC's accesses come without the registers. The loop keeps it so.
    pub offset: u64,
    /// The guest went where this CPU doesn't follow.
    pub unsupported: Option<&'static str>,
    /// [`Irq::page`], or [`NOWHERE`]. Only a write of IA32_APIC_BASE moves it.
    apic: u64,
    walks_as: Cpu,
    shortcuts: Shortcuts<'a>,
    /// The page of the last fetch.
    here: Option<Here>,
    /// Blocks that a walk took away, and that nobody has waited for yet: [`Bus::settle`].
    unsettled: Vec<Removed>,
    /// A walk has set a bit in a table since somebody made this false.
    pub walk_stored: bool,
    /// Runs SSE, MMX and x87 instructions, where the host can.
    vectors: Option<Vector>,
}

impl<'a> Bus<'a> {
    pub fn new(inner: &'a Inner, cpu: usize, board: &'a dyn Board, irq: Irq) -> Bus<'a> {
        let model = &inner.model;
        let apic = irq.page().unwrap_or(NOWHERE);
        Bus {
            apic,
            cpu,
            board,
            memory: &inner.memory,
            model,
            decodes: inner.decodes,
            source: &inner.source,
            mail: &inner.mail,
            grace: &inner.grace,
            inside: None,
            code: inner.code(),
            irq,
            tlb: Tlb::new(),
            dropped: VecDeque::new(),
            known: inner.code().filter(|c| c.translator.check != 0).map(|_| Box::default()),
            flushes: Vec::new(),
            counters: Counters::default(),
            offset: 0,
            unsupported: None,
            walks_as: Cpu { physical_bits: model.physical_bits, huge_pages: model.huge_pages() },
            shortcuts: Shortcuts::new(),
            here: None,
            unsettled: Vec::new(),
            walk_stored: false,
            vectors: Vector::new(inner.decodes).ok(),
        }
    }

    pub fn enter(&mut self) {
        while self.inside.is_none() {
            self.inside = self.grace.enter(self.cpu);
            if self.inside.is_none() {
                self.grace.park(self.cpu);
            }
        }
    }

    /// Does what may take long, or wait for this very vCPU to be out of the guest.
    pub fn outside<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let was_inside = self.inside.take().is_some();
        let result = f(self);
        if was_inside {
            self.enter();
        }
        result
    }

    /// Has a device do something.
    fn on_board<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        self.outside(|b| {
            let before = b.counters.spent.enter(Part::Board);
            let result = f(b);
            b.counters.spent.leave(before);
            result
        })
    }

    pub fn paging(&self, s: &CpuState) -> Paging {
        Paging::new(self.walks_as, s.cr0, s.cr3, s.cr4, s.msr.efer, s.rflags)
    }

    /// The page behind `va`, for one access that may go ahead. Without paging, `None`: the address is the physical one.
    pub fn page(&mut self, s: &CpuState, va: u64, access: Access) -> Result<Option<Page>, Exception> {
        if s.cr0 & cr0::PG == 0 {
            return Ok(None);
        }
        if let Some(page) = self.tlb.usable(va, current_pcid(s.cr3, s.cr4), &self.paging(s), access) {
            return Ok(Some(page));
        }
        self.miss(s, va, access)
    }

    /// [`Bus::page`] where the TLB has no answer. By itself, so that the many times it has one have less to save.
    #[inline(never)]
    fn miss(&mut self, s: &CpuState, va: u64, access: Access) -> Result<Option<Page>, Exception> {
        let paging = self.paging(s);
        let pcid = current_pcid(s.cr3, s.cr4);
        self.counters.tlb_misses += 1;
        if let Some(page) = self.known.as_ref().and_then(|k| k.find(va, pcid))
            && usable(&paging, page, access)
        {
            self.tlb.insert(va, pcid, page);
            return Ok(Some(page));
        }
        if let Some(page) = self.shortcuts.find(self.memory, &paging, va, access) {
            self.counters.walks += 1;
            self.learn(va, pcid, page);
            return Ok(Some(page));
        }
        loop {
            self.counters.walks += 1;
            let mut tables = Tables { memory: self.memory, code: self.code, unsettled: &mut self.unsettled, stored: &mut self.walk_stored };
            let outcome = walk(&mut tables, &paging, va, access);
            // In the middle of a block the vCPU leaves that first.
            if self.inside.is_some() {
                self.settle();
            }
            return match outcome {
                Outcome::Mapped(page) => {
                    self.learn(va, pcid, page);
                    Ok(Some(page))
                }
                Outcome::NotCanonical => Err(Exception::protection(0)),
                Outcome::Fault(code) => Err(Exception::page_fault(code, va)),
                // Reads where nothing is give ones, and an entry of all ones sets reserved bits.
                Outcome::NoMemory(_) => Err(Exception::page_fault(fault_code(&paging, access, FAULT_PRESENT | FAULT_RESERVED), va)),
                // Somebody else changed the entry in between, so somebody gets on. Who wants this vCPU out meanwhile waits a round or
                // two: an exclusive step has stopped the others by then.
                Outcome::Again => continue,
            };
        }
    }

    /// Puts a page in the TLB that a walk has found.
    fn learn(&mut self, va: u64, pcid: u16, page: Page) {
        if self.known.as_mut().is_some_and(|k| k.insert(va, pcid, page)) {
            // The guest changed the entry and hasn't said so yet. Everybody goes on with the new one, or a block and its check could
            // each have another.
            let what = if page.global { Flush::All } else { Flush::Page { va, pcid } };
            self.tlb.flush(what);
            self.here = None;
            self.flushes.push(what);
        }
        self.tlb.insert(va, pcid, page);
    }

    /// What leads from `va` to memory now, and what the interpreter knows of it: for a report of a block that went wrong.
    pub fn shown(&mut self, s: &CpuState, va: u64) -> String {
        let pcid = current_pcid(s.cr3, s.cr4);
        let mut text = format!("tables from cr3 {:x}:", s.cr3);
        let mut table = s.cr3 & FRAME;
        for level in (0..if self.paging(s).la57 { 5 } else { 4 }).rev() {
            let mut bytes = [0; 8];
            if !self.memory.read(table + (va >> (12 + 9 * level) & 511) * 8, &mut bytes) {
                text += " no memory";
                break;
            }
            let found = u64::from_le_bytes(bytes);
            text += &format!(" {found:x}");
            // Bit 7 is a large page's in the two levels that have them (SDM 5.5.4).
            if found & PRESENT == 0 || (1..3).contains(&level) && found & 1 << 7 != 0 {
                break;
            }
            table = found & FRAME;
        }
        let page = |p: Option<Page>| p.map_or("nothing".into(), |p| format!("{:x} {:?}", p.frame, p.size));
        text += &format!("; interpreter's TLB: {}", page(self.tlb.find(va, pcid)));
        text += &format!("; known: {}", page(self.known.as_ref().and_then(|k| k.find(va, pcid))));
        let small = Page { frame: 0, size: Size::Small, writable: false, user: false, no_execute: false, global: false, dirty: false };
        let its = self.dropped.iter().rfind(|d| drops(d.2, entry(va, pcid, small)));
        text + &format!("; its last invalidation of the last {}: {its:x?}", self.dropped.len())
    }

    /// The vCPU's last invalidation: its number, where it was made, and what it dropped.
    pub fn last_dropped(&self) -> Option<&(u64, u64, Flush)> {
        self.dropped.back()
    }

    /// Before a block is looked for: it and its check have to know the same.
    pub fn limit_known(&mut self) {
        if let Some(known) = self.known.as_mut().filter(|k| k.len() > KNOWN) {
            known.flush(Flush::All);
            self.tlb.flush(Flush::All);
            self.here = None;
            self.flushes.push(Flush::All);
        }
    }

    /// [`Bus::page`] for the TLB of translated code, which has asked its own tables: the interpreter's TLB is left alone where a shortcut will do.
    /// But not while blocks are checked ([`Known`]).
    pub fn page_for_area(&mut self, s: &CpuState, va: u64, access: Access) -> Option<Page> {
        if self.known.is_none()
            && s.cr0 & cr0::PG != 0
            && let Some(page) = self.shortcuts.find(self.memory, &self.paging(s), va, access)
        {
            self.counters.tlb_misses += 1;
            self.counters.walks += 1;
            return Some(page);
        }
        self.page(s, va, access).ok()?
    }

    /// The page that the instruction at `at` is fetched from, with paging. It stays good until something is flushed. `None` for the
    /// local APIC's.
    pub fn code_page(&mut self, s: &CpuState, at: u64) -> Option<Page> {
        let registers = [s.cr0, s.cr3, s.cr4, s.msr.efer, s.rflags & rflags::AC | u64::from(s.cpl())];
        if let Some(here) = &self.here
            && here.linear == at >> 12
            && here.registers == registers
        {
            return Some(here.page);
        }
        let by = if s.cpl() == 3 { By::User } else { By::Supervisor };
        let page = self.page(s, at, Access { kind: Operation::Fetch, by }).ok()??;
        if self.is_apic(physical(page, at)) {
            return None;
        }
        self.here = Some(Here { linear: at >> 12, registers, page });
        Some(page)
    }

    /// The physical address of `va`, for one access that may go ahead.
    pub fn translate(&mut self, s: &CpuState, va: u64, access: Access) -> Result<u64, Exception> {
        Ok(self.page(s, va, access)?.map_or(va & 0xffff_ffff, |page| physical(page, va)))
    }

    /// Where the `len` bytes at `va` are: the first piece, how long it is, and the second where a page ends in between.
    fn pieces(&mut self, s: &CpuState, va: u64, len: usize, access: Access) -> Result<(u64, usize, u64), Exception> {
        let first = self.translate(s, va, access)?;
        let room = PAGE - (va as usize & (PAGE - 1));
        if len <= room {
            return Ok((first, len, 0));
        }
        Ok((first, room, self.translate(s, va.wrapping_add(room as u64), access)?))
    }

    /// Whether the page at `at` is the local APIC's. It hides what else is there, RAM too (SDM 13.4.1), so everything asks this first.
    pub fn is_apic(&self, at: u64) -> bool {
        self.apic == at & !0xfff
    }

    /// Reads physical memory or a device, inside a page.
    fn load(&mut self, at: u64, into: &mut [u8]) {
        if into.is_empty() {
            return;
        }
        if self.is_apic(at) {
            return self.apic_read(at as u16 & 0xfff, into);
        }
        if !self.memory.read(at, into) {
            // Nothing is where the APIC would be but for being off or in x2APIC mode, and reads of nothing are all ones.
            if self.irq.lapic.base & emu_x86walk::ADDRESS == at & !0xfff {
                return into.fill(0xff);
            }
            self.on_board(|b| {
                for (from, len) in device_parts(at, into.len()) {
                    b.board.mmio_read(b.cpu, at + from as u64, &mut into[from..from + len]);
                }
            });
        }
    }

    /// Waits until nobody is in the blocks that a walk took away.
    pub fn settle(&mut self) {
        while let Some(removed) = self.unsettled.pop() {
            self.taken_away(&removed);
        }
    }

    pub fn has_unsettled(&self) -> bool {
        !self.unsettled.is_empty()
    }

    fn taken_away(&mut self, removed: &Removed) {
        let Some(code) = self.code else { return };
        self.counters.watched_writes += 1;
        self.counters.invalidated += removed.gone().len() as u64;
        self.counters.after_retired += u64::from(removed.has_told() && removed.gone().is_empty());
        self.outside(|b| code.settle(removed, Some(b.cpu)));
    }

    /// Runs `write`, a store to physical memory, and has the blocks made from those bytes taken away.
    fn watched(&mut self, at: u64, len: usize, write: &mut dyn FnMut()) {
        // Blocks come from RAM alone (`Vcpu::make`).
        let Some(code) = self.code.filter(|_| self.memory.is_ram(at)) else { return write() };
        let removed = code.store(at, len as u64, write);
        if removed.has_told() {
            self.taken_away(&removed);
        } else if code.translator.cache.watched(at & !(PAGE as u64 - 1)) != 0 {
            self.counters.beside_code += 1;
        }
    }

    /// Writes physical memory or a device, inside a page.
    fn store(&mut self, at: u64, from: &[u8]) {
        if from.is_empty() {
            return;
        }
        if self.is_apic(at) {
            return self.apic_write(at as u16 & 0xfff, from);
        }
        let mut done = false;
        self.watched(at, from.len(), &mut || done |= self.memory.write(at, from));
        if !done {
            self.on_board(|b| {
                for (to, len) in device_parts(at, from.len()) {
                    b.board.mmio_write(b.cpu, at + to as u64, &from[to..to + len]);
                }
            });
        }
    }

    /// A locked access that no locked instruction of the host's may make: `first` bytes at `at`, and the others at `rest`. It is one
    /// step because no other vCPU is inside meanwhile, where all of a guest's own accesses are made. A device that writes the same bytes
    /// may still come between.
    #[cold]
    fn split(&mut self, at: u64, first: usize, rest: u64, size: usize, f: &mut dyn FnMut(u128) -> Option<u128>) {
        self.counters.split_locks += 1;
        let (grace, mail) = (self.grace, self.mail);
        self.outside(|b| {
            let _stopped = grace.exclusive(Some(b.cpu), &|cpu| mail[cpu].bell.request(request::POKE));
            let mut bytes = [0; 16];
            b.load(at, &mut bytes[..first]);
            b.load(rest, &mut bytes[first..size]);
            if let Some(new) = f(u128::from_le_bytes(bytes)) {
                b.store(at, &new.to_le_bytes()[..first]);
                b.store(rest, &new.to_le_bytes()[first..size]);
            }
        });
    }

    /// Registers are 32 bits, each at a multiple of 16, and software reads them whole (SDM 13.4.1). A part of one reads as that
    /// part, and the bytes between them as 0.
    fn apic_read(&mut self, offset: u16, into: &mut [u8]) {
        into.fill(0);
        let first = usize::from(offset & 15);
        if first < 4 {
            let now = self.source.at(self.source.now(), self.offset);
            let value = self.irq.change().mmio_read(offset & !15, now).to_le_bytes();
            for (to, from) in into.iter_mut().zip(&value[first..]) {
                *to = *from;
            }
        }
    }

    fn apic_write(&mut self, offset: u16, from: &[u8]) {
        // Only whole ones are written.
        let Some(value) = from.first_chunk::<4>().filter(|_| offset & 15 == 0) else { return };
        let now = self.source.at(self.source.now(), self.offset);
        if offset == APIC_SVR {
            self.irq.receive(&self.mail[self.cpu]);
        }
        let effect = self.irq.change().mmio_write(offset, u32::from_le_bytes(*value), now);
        self.act(effect);
    }

    /// Ends the level-triggered interrupts that the APIC was turned off for: see [`Irq::refused`].
    pub fn end_refused(&mut self) {
        for vector in self.irq.refused() {
            self.on_board(|b| b.board.eoi(vector));
        }
    }

    /// Does what a register write asks for.
    fn act(&mut self, effect: Effect) {
        self.irq.publish(&self.mail[self.cpu]);
        self.end_refused();
        match effect {
            Effect::None => {}
            Effect::Eoi(Ended { vector, broadcast, .. }) => {
                if broadcast {
                    self.on_board(|b| b.board.eoi(vector));
                }
            }
            Effect::Send(ipi) => {
                irq::send(self.mail, Some(self.cpu), ipi.target, ipi.delivery, ipi.vector, false);
            }
        }
    }
}

/// The accesses that a board gets for one of `len` bytes at `at`: where each begins, from there, and its size. That is 1, 2, 4 or 8
/// bytes, which is all that a [`Board`] has to know. The guest makes others with a 16-byte operand and over the end of a page.
fn device_parts(at: u64, len: usize) -> impl Iterator<Item = (usize, usize)> {
    let whole = matches!(len, 1 | 2 | 4 | 8).then_some((0, len));
    let rest = if whole.is_some() { 0 } else { len };
    whole.into_iter().chain(aligned_pieces(at as usize, rest))
}

/// The spurious-interrupt vector register, which has the APIC's switch, in its page and as an MSR in x2APIC mode (SDM volume 3A, 13.9 and
/// table 13-6).
const APIC_SVR: u16 = 0xf0;
const X2APIC_SVR: u32 = 0x80f;

/// #GP(0).
const REFUSED: Exception = Exception::protection(0);

impl Env for Bus<'_> {
    fn fetch(&mut self, s: &CpuState, at: u64, into: &mut [u8; 15]) -> Result<usize, Exception> {
        let by = if s.cpl() == 3 { By::User } else { By::Supervisor };
        let from = self.translate(s, at, Access { kind: Operation::Fetch, by })?;
        let len = into.len().min(PAGE - (at as usize & (PAGE - 1)));
        if self.is_apic(from) || !self.memory.read(from, &mut into[..len]) {
            // No code in devices: what isn't memory reads as ones, which are no instruction.
            into[..len].fill(0xff);
        }
        Ok(len)
    }

    fn read(&mut self, s: &CpuState, at: u64, by: By, into: &mut [u8]) -> Result<(), Exception> {
        let (at, first, rest) = self.pieces(s, at, into.len(), Access { kind: Operation::Read, by })?;
        let (a, b) = into.split_at_mut(first);
        self.load(at, a);
        self.load(rest, b);
        Ok(())
    }

    fn write(&mut self, s: &CpuState, at: u64, by: By, from: &[u8]) -> Result<(), Exception> {
        let (at, first, rest) = self.pieces(s, at, from.len(), Access { kind: Operation::Write, by })?;
        let (a, b) = from.split_at(first);
        self.store(at, a);
        self.store(rest, b);
        Ok(())
    }

    fn update(
        &mut self,
        s: &CpuState,
        va: u64,
        by: By,
        size: usize,
        locked: bool,
        f: &mut dyn FnMut(u128) -> Option<u128>,
    ) -> Result<(), Exception> {
        let (at, first, rest) = self.pieces(s, va, size, Access { kind: Operation::Write, by })?;
        if locked && at % CACHE_LINE + size as u64 > CACHE_LINE {
            // The end of a page is the end of a line too.
            self.split(at, first, rest, size, f);
            return Ok(());
        }
        let mut bytes = [0; 16];
        self.load(at, &mut bytes[..first]);
        if first < size {
            self.load(rest, &mut bytes[first..size]);
            if let Some(new) = f(u128::from_le_bytes(bytes)) {
                self.store(at, &new.to_le_bytes()[..first]);
                self.store(rest, &new.to_le_bytes()[first..size]);
            }
            return Ok(());
        }
        let mut old = u128::from_le_bytes(bytes);
        let in_apic = self.is_apic(at);
        loop {
            let new = f(old);
            if !locked {
                if let Some(new) = new {
                    self.store(at, &new.to_le_bytes()[..size]);
                }
                return Ok(());
            }
            // One that stores nothing is a full barrier as well (SDM 9.2.3.9), and 16 bytes weren't loaded in one step: so
            // it stores what is there, as a CPU does (SDM 2A, CMPXCHG).
            let mut done = None;
            let mut exchange = || done = self.memory.compare_exchange(at, size, old, new.unwrap_or(old));
            match new {
                _ if in_apic => {}
                Some(_) => self.watched(at, size, &mut exchange),
                None => exchange(),
            }
            match (done, new) {
                (Some(Ok(())), _) => return Ok(()),
                (Some(Err(now)), _) => old = now,
                // The host has no instruction for it.
                (None, _) if !in_apic && self.memory.page(at).is_some() => {
                    self.split(at, size, 0, size, f);
                    return Ok(());
                }
                // A device, which takes its reads and writes as they come.
                (None, Some(new)) => {
                    self.store(at, &new.to_le_bytes()[..size]);
                    return Ok(());
                }
                (None, None) => return Ok(()),
            }
        }
    }

    fn plain(&mut self, s: &CpuState, at: u64, write: bool) -> bool {
        let access = Access {
            kind: if write { Operation::Write } else { Operation::Read },
            by: if s.cpl() == 3 { By::User } else { By::Supervisor },
        };
        self.translate(s, at, access).is_ok_and(|at| !self.is_apic(at) && self.memory.page(at).is_some())
    }

    fn port_read(&mut self, port: u16, into: &mut [u8]) {
        self.on_board(|b| b.board.port_read(b.cpu, port, into));
    }

    fn port_write(&mut self, port: u16, from: &[u8]) {
        self.on_board(|b| b.board.port_write(b.cpu, port, from));
    }

    fn msr_read(&mut self, number: u32) -> Result<u64, Exception> {
        let now = self.source.at(self.source.now(), self.offset);
        match number {
            IA32_APIC_BASE => Ok(self.irq.lapic.base),
            IA32_TSC_DEADLINE => Ok(self.irq.change().tsc_deadline(now)),
            _ => self.irq.change().msr_read(number, now).map_err(|_| REFUSED),
        }
    }

    fn msr_write(&mut self, number: u32, value: u64) -> Result<(), Exception> {
        let now = self.source.at(self.source.now(), self.offset);
        if matches!(number, IA32_APIC_BASE | X2APIC_SVR) {
            self.irq.receive(&self.mail[self.cpu]);
        }
        let effect = match number {
            IA32_APIC_BASE => {
                let was = self.apic;
                self.irq.change().set_base(value, self.model.physical_bits).map_err(|_| REFUSED)?;
                self.apic = self.irq.page().unwrap_or(NOWHERE);
                if self.apic != was {
                    // There may be RAM behind the old page or the new one, which translated code gets to by itself.
                    self.here = None;
                    if self.code.is_some() {
                        self.flushes.push(Flush::All);
                    }
                }
                Effect::None
            }
            IA32_TSC_DEADLINE => {
                self.irq.change().set_tsc_deadline(value, now);
                return Ok(());
            }
            _ => self.irq.change().msr_write(number, value, now).map_err(|_| REFUSED)?,
        };
        self.act(effect);
        Ok(())
    }

    fn cr8(&mut self) -> u8 {
        self.irq.lapic.cr8()
    }

    fn set_cr8(&mut self, value: u8) {
        self.irq.change().set_cr8(value);
    }

    fn flush(&mut self, s: &CpuState, what: Flush) {
        if s.cr0 & cr0::PG != 0 && !s.in_long_mode() {
            self.unsupported = Some("paging outside long mode");
        }
        self.tlb.flush(what);
        if let Some(known) = &mut self.known {
            known.flush(what);
            let n = self.dropped.back().map_or(0, |d| d.0 + 1);
            if self.dropped.len() == DROPPED {
                self.dropped.pop_front();
            }
            self.dropped.push_back((n, s.rip, what));
        }
        self.shortcuts.forget();
        self.here = None;
        if self.code.is_some() && what != Flush::Nothing {
            self.flushes.push(what);
        }
    }

    fn tsc(&mut self) -> u64 {
        self.source.now()
    }

    /// The loop sees the change too, before the next instruction, and sets the timer again.
    fn set_tsc_offset(&mut self, offset: u64) {
        self.offset = offset;
    }

    /// The host has what the guest is offered: `Machine::new` looks.
    fn random(&mut self, from: Random) -> Option<u64> {
        match from {
            Random::Rdrand => emu_x86run::rdrand(),
            Random::Rdseed => emu_x86run::rdseed(),
        }
    }

    fn cpuid(&mut self, leaf: u32, subleaf: u32) -> [u32; 4] {
        let mut out = self.model.cpuid(leaf, subleaf, self.cpu as u32, self.mail.len() as u32);
        // The CPU works as if it had no local APIC while that is off (SDM 13.4.3).
        if leaf == 1 && matches!(self.irq.lapic.access(), ApicAccess::Disabled) {
            out[3] &= !(1 << 9);
        }
        out
    }

    fn vector(&mut self, s: &mut CpuState, insn: &Insn, memory: Option<&mut [u8]>) -> Result<(), Exception> {
        match &mut self.vectors {
            Some(vectors) => vectors.run(s, insn, memory),
            None => {
                self.unsupported = Some("an SSE, MMX or x87 instruction, which this host can't run");
                Err(Exception::undefined())
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
