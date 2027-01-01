//! Virtual addresses: the software TLB over `emu-a64walk`, alignment and aborts.

use emu_a64cpu::{CpuState, Exception, class, sctlr};
use emu_a64dec::{Args, Feature, Insn, Op};
use emu_a64walk::tlb::{self, Entry, Tlbi};
use emu_a64walk::{Abort, Access, Cause, Memory, Page, Reach, Translation, Walked};

use crate::{Cx, Env};

/// TLB slots: the page number's low bits pick one.
const SLOTS: usize = 1024;

/// Slots of each kind of access's translations ([`Recent`]).
const RECENT: usize = 64;

/// Entries for pages larger than 4 KiB.
const BLOCKS: usize = 8;

/// The kinds of access whose permissions differ: the reach, the privilege and PSTATE.PAN.
const KINDS: usize = 16;

/// Decoded instructions kept, a power of two.
const DECODED_BITS: u32 = 12;

/// One vCPU's TLB, and what it keeps so that an instruction doesn't work out again what the last
/// one did. The caller keeps it beside the [`CpuState`] and flushes it for another vCPU's
/// broadcast invalidation.
///
/// Above the architectural TLB are caches that no guest can tell from their absence:
///
/// - `recent`: a 4 KiB page an access of one kind reached, so that an access like it needs no
///   permission check. It is emptied by every `TLBI`, and by a change of a register that a
///   translation or its permissions come from (compared at each access, whoever wrote it).
/// - `fetch`: the page the last instruction was fetched from, the same for fetches alone.
/// - `decoded`: what an instruction word decodes to, and which unit executes it. Decoding depends
///   on the word alone, and the word is read from memory at each fetch, so writing code, a
///   device's writing it and `IC` need nothing here. A translator, which skips the fetch, would.
#[derive(Clone)]
pub struct Mmu {
    decoded: [Decoded; 1 << DECODED_BITS],
    tlb: Tlb,
}

/// The translations of an [`Mmu`], apart from the decoded words, so that an instruction borrowed from
/// them can run on them.
#[derive(Clone)]
pub(crate) struct Tlb {
    slots: [Option<Entry>; SLOTS],
    /// Pages of other than 4 KiB (a block, or a 16 KiB page), which any address in them finds
    /// by a look at each, as one `slots` entry covers only the 4 KiB its number names.
    blocks: [Option<Entry>; BLOCKS],
    /// The next of `blocks` to fill.
    next_block: usize,
    registers: Registers,
    translation: Option<Translation>,
    /// Counts the emptyings of `recent`: an entry of an earlier count answers nothing.
    epoch: u64,
    recent: [[Recent; RECENT]; KINDS],
    fetch: Recent,
}

/// TCR, TTBR0, TTBR1, SCTLR and MAIR.
type Registers = [u64; 5];

#[derive(Clone, Copy)]
struct Recent {
    /// The page's virtual address, all its upper bits too. For the fetch's, the privilege (`| 1` at EL0).
    page: u64,
    epoch: u64,
    /// The page's physical address.
    address: u64,
    device: bool,
}

const NOTHING: Recent = Recent { page: 0, epoch: 0, address: 0, device: false };

/// Which unit runs an instruction, worked out once at decoding.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unit {
    /// A slot nothing has filled.
    Empty,
    Undefined,
    Branch,
    Memory,
    Atomic,
    System,
    Integer,
    /// Floating point and Advanced SIMD.
    Fp,
}

#[derive(Clone, Copy)]
pub(crate) struct Decoded {
    word: u32,
    pub(crate) unit: Unit,
    pub(crate) insn: Insn,
}

const EMPTY: Decoded = Decoded { word: 0, unit: Unit::Empty, insn: Insn { op: Op::Udf, args: Args::None } };

fn classify(word: u32) -> Decoded {
    let Some(insn) = emu_a64dec::decode(word) else { return Decoded { word, unit: Unit::Undefined, insn: EMPTY.insn } };
    let unit = match insn.feature() {
        Feature::Base | Feature::Crc32 | Feature::Lse | Feature::Lrcpc | Feature::Lrcpc2 | Feature::Sb => match insn.args {
            Args::Branch { .. }
            | Args::CondBranch { .. }
            | Args::CompareBranch { .. }
            | Args::TestBranch { .. }
            | Args::BranchReg { .. } => Unit::Branch,
            Args::Mem { .. } | Args::Pair { .. } | Args::Prefetch { .. } => Unit::Memory,
            Args::Exclusive { .. } | Args::Atomic { .. } => Unit::Atomic,
            Args::None | Args::Imm { .. } | Args::SysReg { .. } | Args::Sys { .. } | Args::PState { .. } => Unit::System,
            _ => Unit::Integer,
        },
        // Extensions of the general instructions that the ID registers don't offer.
        Feature::PAuth | Feature::Lor | Feature::FlagM | Feature::FlagM2 => Unit::Undefined,
        _ => Unit::Fp,
    };
    Decoded { word, unit, insn }
}

impl Default for Mmu {
    fn default() -> Mmu {
        Mmu::new()
    }
}

impl Mmu {
    pub const fn new() -> Mmu {
        Mmu {
            decoded: [EMPTY; 1 << DECODED_BITS],
            tlb: Tlb {
                slots: [None; SLOTS],
                blocks: [None; BLOCKS],
                next_block: 0,
                registers: [0; 5],
                translation: None,
                epoch: 1,
                recent: [[NOTHING; RECENT]; KINDS],
                fetch: NOTHING,
            },
        }
    }

    pub fn flush(&mut self, what: Tlbi) {
        self.tlb.flush(what);
    }

    /// The decoded words and the translations apart.
    #[inline]
    pub(crate) fn parts(&mut self) -> (&mut [Decoded; 1 << DECODED_BITS], &mut Tlb) {
        (&mut self.decoded, &mut self.tlb)
    }
}

/// What `word`, fetched from `pc`, decodes to. The slot comes from the address, not the word: code
/// that runs together sits together, so a loop's instructions never take each other's slots, as a
/// hash of the words would have them, and the word still tells whether the slot is the one.
#[inline]
pub(crate) fn decode(decoded: &mut [Decoded; 1 << DECODED_BITS], pc: u64, word: u32) -> &Decoded {
    let slot = &mut decoded[((pc >> 2) as usize) & ((1 << DECODED_BITS) - 1)];
    if slot.word != word || slot.unit == Unit::Empty {
        *slot = classify(word);
    }
    slot
}

impl Tlb {
    pub(crate) fn flush(&mut self, what: Tlbi) {
        self.epoch += 1;
        tlb::flush(&mut self.blocks, what);
        match what {
            // Only the slot of the page's own number can hold what an operation on one address drops.
            Tlbi::Address { va, .. } | Tlbi::EveryAsid { va } => {
                let slot = &mut self.slots[((va >> 12) as usize) % SLOTS];
                *slot = tlb::keep(*slot, what);
            }
            _ => tlb::flush(&mut self.slots, what),
        }
    }

    /// Empties what `cpu`'s registers no longer allow, however they were written.
    #[inline]
    fn sync(&mut self, cpu: &CpuState) {
        let s = &cpu.sys;
        let registers = [s.tcr, s.ttbr0, s.ttbr1, s.sctlr, s.mair];
        // Word by word: the array's `!=` is a call of `bcmp`.
        let r = &self.registers;
        if (registers[0] ^ r[0]) | (registers[1] ^ r[1]) | (registers[2] ^ r[2]) | (registers[3] ^ r[3]) | (registers[4] ^ r[4]) != 0 {
            self.registers = registers;
            self.translation = None;
            self.epoch += 1;
        }
    }

    /// The translation `cpu`'s registers make, built again only when they have changed
    /// ([`Tlb::sync`] has seen them).
    fn translation(&mut self, cpu: &CpuState) -> Translation {
        let mut translation = *self.translation.get_or_insert_with(|| cpu.translation());
        // PSTATE.PAN tells [`Recent`]s apart, so a change of it empties nothing.
        translation.privileged_access_never = cpu.pstate.pan;
        translation
    }
}

/// Where a virtual address went.
#[derive(Clone, Copy)]
pub(crate) struct Mapped {
    pub(crate) address: u64,
    /// Device memory, which takes no unaligned access.
    pub(crate) device: bool,
    /// The descriptor's fields, for `PAR_EL1`; `None` with translation off.
    pub(crate) page: Option<Page>,
}

struct Tables<'a, E>(&'a mut E);

impl<E: Env> Memory for Tables<'_, E> {
    fn read(&mut self, address: u64) -> Option<u64> {
        let mut bytes = [0; 8];
        self.0.read(address, &mut bytes).then(|| u64::from_le_bytes(bytes))
    }
}

/// A fault's status code, and whether it is the write's.
#[derive(Clone, Copy)]
pub(crate) struct Fault {
    pub(crate) status: u8,
    pub(crate) write: bool,
}

/// What kind of access, for the syndrome and alignment.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Read,
    Write,
    Atomic,
    /// A cache maintenance instruction by address, which checks permission for reading or writing.
    Cache {
        write: bool,
    },
}

const ALIGNMENT: u8 = 0x21;
const EXTERNAL: u8 = 0x10;

impl<E: Env> Cx<'_, E> {
    /// Translates `va`, walking when the TLB has nothing that allows the access. `Mapped::page` is
    /// `None` here: [`Cx::translate_page`] has it.
    #[inline]
    pub(crate) fn translate(&mut self, va: u64, access: Access) -> Result<Mapped, Fault> {
        if self.cpu.sys.sctlr & sctlr::M == 0 {
            return self.untranslated(va, access);
        }
        let tlb = &mut *self.mmu;
        // The registers were compared at this instruction's fetch, and no instruction changes them
        // between its accesses.
        let kind = access.reach as usize * 4 + usize::from(access.unprivileged) * 2 + usize::from(self.cpu.pstate.pan);
        let (kind, page_at, near) = (kind % KINDS, va & !0xfff, ((va >> 12) as usize) % RECENT);
        let held = &tlb.recent[kind][near];
        if held.page == page_at && held.epoch == tlb.epoch {
            return Ok(Mapped { address: held.address | (va & 0xfff), device: held.device, page: None });
        }
        self.translate_slowly(va, access, kind, near)
    }

    /// Stage 1 off: addresses are physical.
    fn untranslated(&self, va: u64, access: Access) -> Result<Mapped, Fault> {
        if va >> emu_a64cpu::id::PHYSICAL_BITS != 0 {
            let write = access.reach == Reach::Write;
            return Err(Fault { status: emu_a64walk::status(Cause::AddressSize, 0), write });
        }
        // Data is Device-nGnRnE, instructions Normal (Arm ARM D8.2.3).
        Ok(Mapped { address: va, device: access.reach != Reach::Fetch, page: None })
    }

    #[inline(never)]
    fn translate_slowly(&mut self, va: u64, access: Access, kind: usize, near: usize) -> Result<Mapped, Fault> {
        let mapped = self.look_up(va, access)?;
        let tlb = &mut *self.mmu;
        tlb.recent[kind][near] = Recent { page: va & !0xfff, epoch: tlb.epoch, address: mapped.address & !0xfff, device: mapped.device };
        Ok(Mapped { page: None, ..mapped })
    }

    /// [`Cx::translate`], with the page's fields for `PAR_EL1`.
    pub(crate) fn translate_page(&mut self, va: u64, access: Access) -> Result<Mapped, Fault> {
        if self.cpu.sys.sctlr & sctlr::M == 0 {
            return self.untranslated(va, access);
        }
        self.mmu.sync(self.cpu);
        self.look_up(va, access)
    }

    /// [`Cx::translate`] with translation on, from the TLB or the tables.
    #[inline(never)]
    fn look_up(&mut self, va: u64, access: Access) -> Result<Mapped, Fault> {
        let translation = &self.mmu.translation(self.cpu);
        let write = access.reach == Reach::Write;
        let slot = ((va >> 12) as usize) % SLOTS;
        if let Some(entry) = self.mmu.slots[slot]
            && emu_a64walk::in_range(translation, va)
            && !emu_a64walk::el0_blocked(translation, va, access)
            && tlb::answers(entry, va, translation.asid)
            && emu_a64walk::allows(translation, entry.page, access)
        {
            return Ok(self.mapped(entry.page, va));
        }
        if let Some(entry) = tlb::lookup(&self.mmu.blocks, va, translation.asid)
            && emu_a64walk::in_range(translation, va)
            && !emu_a64walk::el0_blocked(translation, va, access)
            && emu_a64walk::allows(translation, entry.page, access)
        {
            return Ok(self.mapped(entry.page, va));
        }
        match emu_a64walk::walk(&mut Tables(self.env), translation, va, access) {
            Walked::Mapped(page) => {
                let entry = tlb::entry(va, translation.asid, page);
                if page.shift == 12 {
                    self.mmu.slots[slot] = Some(entry);
                } else {
                    let at = self.mmu.next_block;
                    self.mmu.blocks[at] = Some(entry);
                    self.mmu.next_block = (at + 1) % BLOCKS;
                }
                Ok(self.mapped(page, va))
            }
            Walked::Fault(Abort { cause, level, write }) => Err(Fault { status: emu_a64walk::status(cause, level), write }),
            Walked::NoMemory { level, .. } => Err(Fault { status: emu_a64walk::external_status(level), write }),
        }
    }

    fn mapped(&self, page: Page, va: u64) -> Mapped {
        let attribute = (self.cpu.sys.mair >> (8 * u32::from(page.attribute & 7))) & 0xff;
        Mapped { address: emu_a64walk::physical(page, va), device: attribute >> 4 == 0, page: Some(page) }
    }

    /// Whether a data access is checked with EL0's permissions: at EL0, and `LDTR` and `STTR`.
    pub(crate) fn access(&self, kind: Kind, unprivileged: bool) -> Access {
        let reach = match kind {
            Kind::Read | Kind::Cache { write: false } => Reach::Read,
            Kind::Write | Kind::Cache { write: true } => Reach::Write,
            Kind::Atomic => Reach::Atomic,
        };
        Access { reach, unprivileged: unprivileged || self.cpu.pstate.el == 0 }
    }

    /// The data abort of a fault at `va`.
    pub(crate) fn abort(&self, va: u64, status: u8, write: bool, kind: Kind) -> Exception {
        let class = if self.cpu.pstate.el == 0 { class::DATA_ABORT_LOWER } else { class::DATA_ABORT };
        // WnR, or for cache maintenance CM with WnR set.
        let iss = match kind {
            Kind::Cache { .. } => (1 << 8) | (1 << 6),
            _ => u32::from(write) << 6,
        };
        Exception::new(class, iss | u32::from(status)).at(va)
    }

    pub(crate) fn resolve(&mut self, va: u64, kind: Kind, unprivileged: bool) -> Result<Mapped, Exception> {
        let access = self.access(kind, unprivileged);
        self.translate(va, access).map_err(|f| self.abort(va, f.status, f.write, kind))
    }

    /// The `size` bytes (at most 16) at `va`, as the one or two physical pieces they are, with the
    /// alignment rules: `aligned` says the instruction needs its address aligned to `size`.
    #[inline]
    pub(crate) fn span(&mut self, va: u64, size: u8, kind: Kind, unprivileged: bool, aligned: bool) -> Result<Span, Exception> {
        // An access aligned to its size lies in one page, and fails no alignment rule: if a recent
        // translation covers it, that is all there is to do.
        if va & (u64::from(size.max(1)) - 1) == 0 && self.cpu.sys.sctlr & sctlr::M != 0 {
            let access = self.access(kind, unprivileged);
            let tlb = &*self.mmu;
            let kind = access.reach as usize * 4 + usize::from(access.unprivileged) * 2 + usize::from(self.cpu.pstate.pan);
            let held = &tlb.recent[kind % KINDS][((va >> 12) as usize) % RECENT];
            if held.page == va & !0xfff && held.epoch == tlb.epoch {
                return Ok(Span { va, size, first: held.address | (va & 0xfff), second: None });
            }
        }
        self.span_slowly(va, size, kind, unprivileged, aligned)
    }

    #[inline(never)]
    fn span_slowly(&mut self, va: u64, size: u8, kind: Kind, unprivileged: bool, aligned: bool) -> Result<Span, Exception> {
        let misaligned = va & (u64::from(size.max(1)) - 1) != 0;
        let write = !matches!(kind, Kind::Read);
        if misaligned && (aligned || self.cpu.sys.sctlr & sctlr::A != 0) {
            return Err(self.abort(va, ALIGNMENT, write, kind));
        }
        let first = self.resolve(va, kind, unprivileged)?;
        // 4 KiB is the smallest page, so a split there is right for any.
        let room = 0x1000 - (va & 0xfff);
        let second = if u64::from(size) > room {
            let next = va.wrapping_add(room);
            let access = self.access(kind, unprivileged);
            let mapped = self.translate(next, access).map_err(|f| self.abort(next, f.status, f.write, kind))?;
            Some((mapped, room as u8))
        } else {
            None
        };
        if misaligned && (first.device || second.is_some_and(|(m, _)| m.device)) {
            return Err(self.abort(va, ALIGNMENT, write, kind));
        }
        Ok(Span { va, size, first: first.address, second: second.map(|(m, at)| (m.address, at)) })
    }

    /// Reads a span, zero-extended.
    #[inline(always)]
    pub(crate) fn load(&mut self, span: Span) -> Result<u128, Exception> {
        // The sizes of most accesses, in one piece, as constants.
        if span.second.is_none() {
            match span.size {
                8 => {
                    let mut bytes = [0; 8];
                    let ok = self.env.read(span.first, &mut bytes);
                    return if ok { Ok(u128::from(u64::from_le_bytes(bytes))) } else { Err(self.external(span.va, Kind::Read)) };
                }
                4 => {
                    let mut bytes = [0; 4];
                    let ok = self.env.read(span.first, &mut bytes);
                    return if ok { Ok(u128::from(u32::from_le_bytes(bytes))) } else { Err(self.external(span.va, Kind::Read)) };
                }
                _ => {}
            }
        }
        self.load_slowly(span)
    }

    #[inline(never)]
    fn load_slowly(&mut self, span: Span) -> Result<u128, Exception> {
        let mut bytes = [0; 16];
        let size = usize::from(span.size.min(16));
        let split = span.second.map_or(size, |(_, at)| usize::from(at).min(size));
        let mut ok = self.env.read(span.first, &mut bytes[..split]);
        if let Some((address, _)) = span.second {
            ok = ok && self.env.read(address, &mut bytes[split..size]);
        }
        if ok { Ok(u128::from_le_bytes(bytes)) } else { Err(self.abort(span.va, EXTERNAL, false, Kind::Read)) }
    }

    #[inline(always)]
    pub(crate) fn store(&mut self, span: Span, value: u128) -> Result<(), Exception> {
        if span.second.is_none() {
            match span.size {
                8 => {
                    let ok = self.env.write(span.first, &(value as u64).to_le_bytes());
                    return if ok { Ok(()) } else { Err(self.external(span.va, Kind::Write)) };
                }
                4 => {
                    let ok = self.env.write(span.first, &(value as u32).to_le_bytes());
                    return if ok { Ok(()) } else { Err(self.external(span.va, Kind::Write)) };
                }
                _ => {}
            }
        }
        self.store_slowly(span, value)
    }

    #[inline(never)]
    fn store_slowly(&mut self, span: Span, value: u128) -> Result<(), Exception> {
        let bytes = value.to_le_bytes();
        let size = usize::from(span.size.min(16));
        let split = span.second.map_or(size, |(_, at)| usize::from(at).min(size));
        let mut ok = self.env.write(span.first, &bytes[..split]);
        if let Some((address, _)) = span.second {
            ok = ok && self.env.write(address, &bytes[split..size]);
        }
        if ok { Ok(()) } else { Err(self.external(span.va, Kind::Write)) }
    }

    pub(crate) fn external(&self, va: u64, kind: Kind) -> Exception {
        self.abort(va, EXTERNAL, !matches!(kind, Kind::Read), kind)
    }

    /// The instruction at the PC.
    pub(crate) fn fetch(&mut self) -> Result<u32, Exception> {
        if self.cpu.pstate.il {
            return Err(Exception::new(class::ILLEGAL_STATE, 0));
        }
        let pc = self.cpu.pc;
        if pc & 3 != 0 {
            return Err(Exception::new(class::PC_ALIGNMENT, 0).at(pc));
        }
        let el0 = self.cpu.pstate.el == 0;
        let access = Access { reach: Reach::Fetch, unprivileged: el0 };
        let abort = |cpu: &CpuState, status: u8| {
            let class = if cpu.pstate.el == 0 { class::INSTRUCTION_ABORT_LOWER } else { class::INSTRUCTION_ABORT };
            Exception::new(class, u32::from(status)).at(pc)
        };
        let translated = self.cpu.sys.sctlr & sctlr::M != 0;
        let address = if translated {
            // The last fetch's page, if nothing it depends on has changed since.
            let tlb = &mut *self.mmu;
            tlb.sync(self.cpu);
            let (held, tag) = (&tlb.fetch, (pc & !0xfff) | u64::from(el0));
            if held.page == tag && held.epoch == tlb.epoch {
                held.address | (pc & 0xfff)
            } else {
                let mapped = self.translate(pc, access).map_err(|f| abort(self.cpu, f.status))?;
                let tlb = &mut *self.mmu;
                tlb.fetch = Recent { page: tag, epoch: tlb.epoch, address: mapped.address & !0xfff, device: false };
                mapped.address
            }
        } else {
            self.untranslated(pc, access).map_err(|f| abort(self.cpu, f.status))?.address
        };
        let mut word = [0; 4];
        if !self.env.read(address, &mut word) {
            return Err(abort(self.cpu, EXTERNAL));
        }
        Ok(u32::from_le_bytes(word))
    }
}

/// Bytes at a virtual address, translated.
#[derive(Clone, Copy)]
pub(crate) struct Span {
    pub(crate) va: u64,
    pub(crate) size: u8,
    pub(crate) first: u64,
    /// The physical address of the part in the next page, and where in the access it begins.
    pub(crate) second: Option<(u64, u8)>,
}
