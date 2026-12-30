//! The distributor's frame (IHI 0069, "The GIC Distributor register map"), with one Security state
//! and affinity routing: the SPIs. The words and bytes for SGIs and PPIs read 0 and ignore writes,
//! as those are the redistributors'.

use crate::bank::{Bank, field_at};
use crate::{IIDR, INTID_LIMIT, PIDR2, SPI_COUNT};

/// `GICD_CTLR`: the group enables, which are the writable bits.
pub const CTLR_GROUP0: u32 = 1 << 0;
pub const CTLR_GROUP1: u32 = 1 << 1;
/// Affinity routing and one Security state, both always 1.
const CTLR_FIXED: u32 = 1 << 4 | 1 << 6;
/// `GICD_TYPER`: 9 words of interrupts, 10-bit INTIDs, nonzero affinity 3, and SGI range selectors.
const TYPER: u32 = 8 | 9 << 19 | 1 << 24 | 1 << 26;
/// The bits of `GICD_IROUTER`: affinity 3 to 0, and "any participating PE".
const ROUTE_MASK: u64 = 0x0000_00ff_80ff_ffff;
const ROUTE_ANY: u64 = 1 << 31;

/// The distributor. The fields are public to save and restore it; no function panics for any value
/// of them.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub struct Distributor {
    /// The group enables of `GICD_CTLR`.
    pub ctlr: u32,
    /// INTIDs 32 and up, 32 a bank.
    pub spis: [Bank; 8],
    /// `GICD_IROUTER`, from INTID 32.
    pub route: [u64; 256],
}

impl Default for Distributor {
    fn default() -> Distributor {
        Distributor::new()
    }
}

/// Where the route of `affinity` (`Aff3.Aff2.Aff1.Aff0`) is in a `GICD_IROUTER` value.
pub fn route_of(affinity: u32) -> u64 {
    ((affinity >> 24) as u64) << 32 | (affinity & 0x00ff_ffff) as u64
}

impl Distributor {
    pub fn new() -> Distributor {
        Distributor { ctlr: 0, spis: [Bank::new(0); 8], route: [0; 256] }
    }

    /// A device drives SPI `intid`; other INTIDs are ignored.
    pub fn set_line(&mut self, intid: u32, high: bool) {
        if intid >= 32 && intid < INTID_LIMIT {
            let w = ((intid - 32) / 32) as usize;
            let mut b = self.spis[w];
            b.set_line(intid % 32, high);
            self.spis[w] = b;
        }
    }

    /// SPI `intid` goes from pending to active; other INTIDs are ignored.
    pub fn activate(&mut self, intid: u32) {
        if intid >= 32 && intid < INTID_LIMIT {
            let w = ((intid - 32) / 32) as usize;
            let mut b = self.spis[w];
            let bit = 1u32 << (intid % 32);
            b.active |= bit;
            b.latched &= !bit;
            self.spis[w] = b;
        }
    }

    pub fn deactivate(&mut self, intid: u32) {
        if intid >= 32 && intid < INTID_LIMIT {
            let w = ((intid - 32) / 32) as usize;
            let mut b = self.spis[w];
            b.active &= !(1u32 << (intid % 32));
            self.spis[w] = b;
        }
    }

    /// Which of bank `w`'s SPIs go to the vCPU with this affinity. A 1-of-N one goes to every vCPU,
    /// and the first to acknowledge it takes it. 0 for `w` over 7.
    pub fn routed(&self, w: u32, affinity: u32) -> u32 {
        if w >= 8 {
            return 0;
        }
        let own = route_of(affinity);
        let mut out = 0u32;
        let mut i = 0u32;
        while i < 32 {
            let r = self.route[(w * 32 + i) as usize];
            if r & ROUTE_ANY != 0 || r == own {
                out |= 1u32 << i;
            }
            i += 1;
        }
        out
    }

    /// A read of `size` bytes at `offset` in the distributor's frame.
    pub fn read(&self, offset: u32, size: u8) -> u64 {
        if offset >= 0x6000 && offset < 0x8000 {
            return self.read_route(offset - 0x6000, size);
        }
        if offset >= 0x400 && offset < 0x800 {
            let n = offset - 0x400;
            if n >= 32 && n < INTID_LIMIT {
                return self.spis[((n - 32) / 32) as usize].read_priority(n % 32, size) as u64;
            }
            return 0;
        }
        if size != 4 || offset % 4 != 0 {
            return 0;
        }
        let value = if offset == 0 {
            self.ctlr & (CTLR_GROUP0 | CTLR_GROUP1) | CTLR_FIXED
        } else if offset == 0x4 {
            TYPER
        } else if offset == 0x8 {
            IIDR
        } else if offset >= 0x80 && offset < 0x400 {
            // Word `n` holds INTIDs `32 n` to `32 n + 31`.
            let n = (offset % 0x80) / 4;
            match field_at(offset) {
                Some(field) if n >= 1 && n <= 8 => self.spis[(n - 1) as usize].read(field),
                _ => 0,
            }
        } else if offset >= 0xc00 && offset < 0xd00 {
            // Register `n` holds INTIDs `16 n` to `16 n + 15`.
            let n = (offset - 0xc00) / 4;
            if n >= 2 && n < 18 { self.spis[(n / 2 - 1) as usize].read_config(n % 2 == 1) } else { 0 }
        } else if offset == 0xffe8 {
            PIDR2
        } else {
            0
        };
        value as u64
    }

    /// A write of `size` bytes at `offset` in the distributor's frame.
    pub fn write(&mut self, offset: u32, size: u8, value: u64) {
        if offset >= 0x6000 && offset < 0x8000 {
            self.write_route(offset - 0x6000, size, value);
            return;
        }
        if offset >= 0x400 && offset < 0x800 {
            let n = offset - 0x400;
            if n >= 32 && n < INTID_LIMIT {
                let w = ((n - 32) / 32) as usize;
                let mut b = self.spis[w];
                b.write_priority(n % 32, size, value as u32);
                self.spis[w] = b;
            }
            return;
        }
        if size != 4 || offset % 4 != 0 {
            return;
        }
        let value = value as u32;
        if offset == 0 {
            self.ctlr = value & (CTLR_GROUP0 | CTLR_GROUP1);
        } else if offset >= 0x80 && offset < 0x400 {
            let n = (offset % 0x80) / 4;
            match field_at(offset) {
                Some(field) if n >= 1 && n <= 8 => {
                    let w = (n - 1) as usize;
                    let mut b = self.spis[w];
                    b.write(field, value);
                    self.spis[w] = b;
                }
                _ => {}
            }
        } else if offset >= 0xc00 && offset < 0xd00 {
            let n = (offset - 0xc00) / 4;
            if n >= 2 && n < 18 {
                let w = (n / 2 - 1) as usize;
                let mut b = self.spis[w];
                b.write_config(n % 2 == 1, value);
                self.spis[w] = b;
            }
        }
    }

    /// `GICD_IROUTER`, `at` bytes into the array of them: 8 bytes, or either half.
    fn read_route(&self, at: u32, size: u8) -> u64 {
        let n = at / 8;
        if n < 32 || n - 32 >= SPI_COUNT {
            return 0;
        }
        let r = self.route[(n - 32) as usize];
        if size == 8 && at % 8 == 0 {
            r
        } else if size == 4 && at % 8 == 0 {
            r & 0xffff_ffff
        } else if size == 4 && at % 8 == 4 {
            r >> 32
        } else {
            0
        }
    }

    fn write_route(&mut self, at: u32, size: u8, value: u64) {
        let n = at / 8;
        if n < 32 || n - 32 >= SPI_COUNT {
            return;
        }
        let i = (n - 32) as usize;
        let old = self.route[i];
        let new = if size == 8 && at % 8 == 0 {
            value
        } else if size == 4 && at % 8 == 0 {
            (old & 0xffff_ffff_0000_0000) | (value & 0xffff_ffff)
        } else if size == 4 && at % 8 == 4 {
            (old & 0xffff_ffff) | value << 32
        } else {
            old
        };
        self.route[i] = new & ROUTE_MASK;
    }
}
