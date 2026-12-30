//! 32 interrupts as one word of each of the per-interrupt registers holds them (IHI 0069
//! `GICD_IGROUPR` to `GICD_ICFGR`): the SGIs and PPIs of one vCPU, or 32 SPIs. INTID `base + i` is
//! bit `i`.

/// The priority bits there are: 5, so 32 levels.
pub const PRIORITY_MASK: u8 = 0xf8;

/// The state of 32 interrupts. The fields are public to save and restore it; no function panics for
/// any value of them.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub struct Bank {
    /// Group 1, not group 0.
    pub group: u32,
    pub enabled: u32,
    /// Made pending by an edge, an SGI or a write, until it is taken or cleared.
    pub latched: u32,
    /// The input lines.
    pub line: u32,
    pub active: u32,
    /// Edge-triggered, not level-sensitive.
    pub edge: u32,
    pub priority: [u8; 32],
}

/// A register with one bit an interrupt.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum BankField {
    Group,
    SetEnable,
    ClearEnable,
    SetPending,
    ClearPending,
    SetActive,
    ClearActive,
}

/// The register at `offset`, a multiple of 0x80 from `GICD_IGROUPR` (0x80) to `GICD_ICACTIVER`
/// (0x380).
pub fn field_at(offset: u32) -> Option<BankField> {
    let n = offset / 0x80;
    if n == 1 {
        Some(BankField::Group)
    } else if n == 2 {
        Some(BankField::SetEnable)
    } else if n == 3 {
        Some(BankField::ClearEnable)
    } else if n == 4 {
        Some(BankField::SetPending)
    } else if n == 5 {
        Some(BankField::ClearPending)
    } else if n == 6 {
        Some(BankField::SetActive)
    } else if n == 7 {
        Some(BankField::ClearActive)
    } else {
        None
    }
}

/// An interrupt that could be taken.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub struct Candidate {
    pub intid: u32,
    pub priority: u8,
    pub group1: bool,
}

impl Bank {
    /// Every interrupt off, in group 0, with priority 0; `edge` says which are edge-triggered.
    pub const fn new(edge: u32) -> Bank {
        Bank { group: 0, enabled: 0, latched: 0, line: 0, active: 0, edge, priority: [0; 32] }
    }

    /// Latched, or level-sensitive with its line up.
    pub fn pending(&self) -> u32 {
        self.latched | (self.line & !self.edge)
    }

    /// Those that can be taken: pending, enabled, not active, and of a group that is enabled.
    pub fn candidates(&self, group0: bool, group1: bool) -> u32 {
        let mut groups = 0u32;
        if group0 {
            groups |= !self.group;
        }
        if group1 {
            groups |= self.group;
        }
        self.pending() & self.enabled & !self.active & groups
    }

    /// Drives the line of interrupt `n % 32`. A rising edge of an edge-triggered one latches it.
    pub fn set_line(&mut self, n: u32, high: bool) {
        let bit = 1u32 << (n % 32);
        if high {
            if self.line & bit == 0 {
                self.latched |= self.edge & bit;
            }
            self.line |= bit;
        } else {
            self.line &= !bit;
        }
    }

    pub fn read(&self, field: BankField) -> u32 {
        match field {
            BankField::Group => self.group,
            BankField::SetEnable | BankField::ClearEnable => self.enabled,
            BankField::SetPending | BankField::ClearPending => self.pending(),
            BankField::SetActive | BankField::ClearActive => self.active,
        }
    }

    pub fn write(&mut self, field: BankField, value: u32) {
        match field {
            BankField::Group => self.group = value,
            BankField::SetEnable => self.enabled |= value,
            BankField::ClearEnable => self.enabled &= !value,
            BankField::SetPending => self.latched |= value,
            BankField::ClearPending => self.latched &= !value,
            BankField::SetActive => self.active |= value,
            BankField::ClearActive => self.active &= !value,
        }
    }

    /// `size` (1 or 4) bytes of the priority registers from interrupt `n`; 0 for another size, a
    /// misaligned `n` or one past 31.
    pub fn read_priority(&self, n: u32, size: u8) -> u32 {
        if n >= 32 {
            return 0;
        }
        let i = n as usize;
        if size == 1 {
            self.priority[i] as u32
        } else if size == 4 && i % 4 == 0 {
            self.priority[i] as u32
                | (self.priority[i + 1] as u32) << 8
                | (self.priority[i + 2] as u32) << 16
                | (self.priority[i + 3] as u32) << 24
        } else {
            0
        }
    }

    pub fn write_priority(&mut self, n: u32, size: u8, value: u32) {
        if n >= 32 {
            return;
        }
        let i = n as usize;
        if size == 1 {
            self.priority[i] = value as u8 & PRIORITY_MASK;
        } else if size == 4 && i % 4 == 0 {
            self.priority[i] = value as u8 & PRIORITY_MASK;
            self.priority[i + 1] = (value >> 8) as u8 & PRIORITY_MASK;
            self.priority[i + 2] = (value >> 16) as u8 & PRIORITY_MASK;
            self.priority[i + 3] = (value >> 24) as u8 & PRIORITY_MASK;
        }
    }

    /// A configuration register: two bits each for interrupts 0 to 15, or 16 to 31 when `high`; the
    /// upper bit of each pair says edge.
    pub fn read_config(&self, high: bool) -> u32 {
        let half = if high { self.edge >> 16 } else { self.edge & 0xffff };
        let mut out = 0u32;
        let mut i = 0u32;
        while i < 16 {
            if half & (1u32 << i) != 0 {
                out |= 1u32 << (2 * i + 1);
            }
            i += 1;
        }
        out
    }

    pub fn write_config(&mut self, high: bool, value: u32) {
        let mut half = 0u32;
        let mut i = 0u32;
        while i < 16 {
            if value & (1u32 << (2 * i + 1)) != 0 {
                half |= 1u32 << i;
            }
            i += 1;
        }
        if high {
            self.edge = (self.edge & 0xffff) | (half << 16);
        } else {
            self.edge = (self.edge & 0xffff_0000) | half;
        }
    }
}

/// The better of `found` and the highest priority interrupt of `mask` in `b`, whose bit 0 is INTID
/// `base` (at most 992). The lowest priority number wins, and among equals `found`, then the lowest
/// INTID.
pub fn best(b: &Bank, base: u32, mask: u32, found: Option<Candidate>) -> Option<Candidate> {
    let mut out = found;
    let mut i = 0u32;
    while i < 32 {
        if mask & (1u32 << i) != 0 {
            let priority = b.priority[i as usize];
            let better = match out {
                Some(c) => priority < c.priority,
                None => true,
            };
            if better {
                out = Some(Candidate { intid: base + i, priority, group1: b.group & (1u32 << i) != 0 });
            }
        }
        i += 1;
    }
    out
}
