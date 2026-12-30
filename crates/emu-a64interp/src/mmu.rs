//! Virtual addresses: the software TLB over `emu-a64walk`, alignment and aborts.

use emu_a64cpu::{CpuState, Exception, class, sctlr};
use emu_a64walk::tlb::{self, Entry, Tlbi};
use emu_a64walk::{Abort, Access, Cause, Memory, Page, Reach, Walked};

use crate::{Cx, Env};

/// TLB slots: the page number's low bits pick one.
const SLOTS: usize = 1024;

/// One vCPU's TLB. The caller keeps it beside the [`CpuState`] and flushes it for another vCPU's
/// broadcast invalidation.
#[derive(Clone)]
pub struct Mmu {
    slots: [Option<Entry>; SLOTS],
}

impl Default for Mmu {
    fn default() -> Mmu {
        Mmu::new()
    }
}

impl Mmu {
    pub const fn new() -> Mmu {
        Mmu { slots: [None; SLOTS] }
    }

    pub fn flush(&mut self, what: Tlbi) {
        tlb::flush(&mut self.slots, what);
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
    /// Translates `va`, walking when the TLB has nothing that allows the access.
    pub(crate) fn translate(&mut self, va: u64, access: Access) -> Result<Mapped, Fault> {
        let write = access.reach == Reach::Write;
        if self.cpu.sys.sctlr & sctlr::M == 0 {
            if va >> emu_a64cpu::id::PHYSICAL_BITS != 0 {
                return Err(Fault { status: emu_a64walk::status(Cause::AddressSize, 0), write });
            }
            // Data is Device-nGnRnE, instructions Normal (Arm ARM D8.2.3).
            return Ok(Mapped { address: va, device: access.reach != Reach::Fetch, page: None });
        }
        let translation = self.cpu.translation();
        let slot = ((va >> 12) as usize) % SLOTS;
        if let Some(entry) = self.mmu.slots[slot]
            && emu_a64walk::in_range(&translation, va)
            && tlb::answers(entry, va, translation.asid)
            && emu_a64walk::allows(&translation, entry.page, access)
        {
            return Ok(self.mapped(entry.page, va));
        }
        match emu_a64walk::walk(&mut Tables(self.env), &translation, va, access) {
            Walked::Mapped(page) => {
                self.mmu.slots[slot] = Some(tlb::entry(va, translation.asid, page));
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
    pub(crate) fn span(&mut self, va: u64, size: u8, kind: Kind, unprivileged: bool, aligned: bool) -> Result<Span, Exception> {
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
    pub(crate) fn load(&mut self, span: Span) -> Result<u128, Exception> {
        let mut bytes = [0; 16];
        let size = usize::from(span.size.min(16));
        let split = span.second.map_or(size, |(_, at)| usize::from(at).min(size));
        let mut ok = self.env.read(span.first, &mut bytes[..split]);
        if let Some((address, _)) = span.second {
            ok = ok && self.env.read(address, &mut bytes[split..size]);
        }
        if ok { Ok(u128::from_le_bytes(bytes)) } else { Err(self.abort(span.va, EXTERNAL, false, Kind::Read)) }
    }

    pub(crate) fn store(&mut self, span: Span, value: u128) -> Result<(), Exception> {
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
        let access = Access { reach: Reach::Fetch, unprivileged: self.cpu.pstate.el == 0 };
        let abort = |cpu: &CpuState, status: u8| {
            let class = if cpu.pstate.el == 0 { class::INSTRUCTION_ABORT_LOWER } else { class::INSTRUCTION_ABORT };
            Exception::new(class, u32::from(status)).at(pc)
        };
        let mapped = self.translate(pc, access).map_err(|f| abort(self.cpu, f.status))?;
        let mut word = [0; 4];
        if !self.env.read(mapped.address, &mut word) {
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
