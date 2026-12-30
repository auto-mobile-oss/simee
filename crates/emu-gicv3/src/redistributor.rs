//! A vCPU's two redistributor frames (IHI 0069, "The GIC Redistributor register map"): `RD_base`,
//! and `SGI_base` 64 KiB after it with the SGIs' and PPIs' registers.

use crate::bank::field_at;
use crate::{Cpu, IIDR, PIDR2};

const WAKER_PROCESSOR_SLEEP: u32 = 1 << 1;
const WAKER_CHILDREN_ASLEEP: u32 = 1 << 2;
const SGI_BASE: u32 = 0x1_0000;

impl Cpu {
    /// `GICR_TYPER`: the affinity, the processor number and whether this is the last redistributor.
    /// No LPIs.
    pub fn gicr_typer(&self) -> u64 {
        let last = if self.last { 1u64 << 4 } else { 0 };
        (self.affinity as u64) << 32 | (self.number as u64) << 8 | last
    }

    /// A read of `size` bytes at `offset` in the two frames.
    pub fn gicr_read(&self, offset: u32, size: u8) -> u64 {
        if size == 8 {
            return if offset == 0x8 { self.gicr_typer() } else { 0 };
        }
        if offset >= SGI_BASE + 0x400 && offset < SGI_BASE + 0x420 {
            return self.private.read_priority(offset - SGI_BASE - 0x400, size) as u64;
        }
        if size != 4 || offset % 4 != 0 {
            return 0;
        }
        let value = if offset == 0x4 {
            IIDR
        } else if offset == 0x8 {
            self.gicr_typer() as u32
        } else if offset == 0xc {
            (self.gicr_typer() >> 32) as u32
        } else if offset == 0x14 {
            if self.asleep { WAKER_PROCESSOR_SLEEP | WAKER_CHILDREN_ASLEEP } else { 0 }
        } else if offset == 0xffe8 || offset == SGI_BASE + 0xffe8 {
            PIDR2
        } else if offset >= SGI_BASE + 0x80 && offset < SGI_BASE + 0x400 && offset % 0x80 == 0 {
            match field_at(offset - SGI_BASE) {
                Some(field) => self.private.read(field),
                None => 0,
            }
        } else if offset == SGI_BASE + 0xc00 {
            self.private.read_config(false)
        } else if offset == SGI_BASE + 0xc04 {
            self.private.read_config(true)
        } else {
            0
        };
        value as u64
    }

    /// A write of `size` bytes at `offset` in the two frames. Waking is immediate: `ChildrenAsleep`
    /// follows `ProcessorSleep`.
    pub fn gicr_write(&mut self, offset: u32, size: u8, value: u64) {
        let value = value as u32;
        if offset >= SGI_BASE + 0x400 && offset < SGI_BASE + 0x420 {
            self.private.write_priority(offset - SGI_BASE - 0x400, size, value);
            return;
        }
        if size != 4 || offset % 4 != 0 {
            return;
        }
        if offset == 0x14 {
            self.asleep = value & WAKER_PROCESSOR_SLEEP != 0;
        } else if offset >= SGI_BASE + 0x80 && offset < SGI_BASE + 0x400 && offset % 0x80 == 0 {
            if let Some(field) = field_at(offset - SGI_BASE) {
                self.private.write(field, value);
            }
        } else if offset == SGI_BASE + 0xc04 {
            // `ICFGR0` is the SGIs', which are always edge-triggered.
            self.private.write_config(true, value);
        }
    }
}
