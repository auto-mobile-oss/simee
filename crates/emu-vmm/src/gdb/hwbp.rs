//! Hardware breakpoint and watchpoint encodings and the per-VM slot table (#3497, part of #2570).
//!
//! An A64 core has `BRPs + 1` breakpoint register pairs (`DBGBCR<n>_EL1`, `DBGBVR<n>_EL1`) and
//! `WRPs + 1` watchpoint pairs (`DBGWCR<n>_EL1`, `DBGWVR<n>_EL1`), both counts read from
//! `ID_AA64DFR0_EL1` ([`HwSlots::from_dfr0`]). This module is the pure half: the control and value
//! words, gdb's `Z1`..`Z4` mapped onto them, an unaligned watch split into the fewest slots, and a
//! slot allocator. Programming the registers is the backend's job (`hv_vcpu_set_sys_reg` on HVF).
//! `KVM_SET_GUEST_DEBUG`'s `dbg_bcr/bvr/wcr/wvr` arrays take the same values.
//!
//! Slots are VM-wide: a backend programs the same table into every vCPU.

use std::fmt;

/// Which accesses a watchpoint traps; gdb's `Z2` (write), `Z3` (read) and `Z4` (access).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchKind {
    Write,
    Read,
    Access,
}

impl WatchKind {
    /// `Z2`, `Z3`, `Z4` to a kind; `None` for any other packet type.
    pub fn from_z(ty: u8) -> Option<Self> {
        match ty {
            2 => Some(Self::Write),
            3 => Some(Self::Read),
            4 => Some(Self::Access),
            _ => None,
        }
    }

    /// DBGWCR's LSC field: bit 0 loads, bit 1 stores.
    pub const fn lsc(self) -> u64 {
        match self {
            Self::Read => 0b01,
            Self::Write => 0b10,
            Self::Access => 0b11,
        }
    }
}

/// E, bit 0.
const ENABLE: u64 = 1;
/// DBGBCR's PMC and DBGWCR's PAC, bits `[2:1]`: match at EL1 and EL0.
const PRIV_EL1_EL0: u64 = 0b11 << 1;
/// DBGBCR's BAS, bits `[8:5]`: all four instruction bytes.
const BP_BAS: u64 = 0b1111 << 5;

/// DBGBCR for an address breakpoint: enabled, EL1 and EL0, BAS=0b1111, BT=0 (unlinked address
/// match). The value register is the address with bits `[1:0]` clear ([`bp_value`]).
pub const fn bp_control() -> u64 {
    ENABLE | PRIV_EL1_EL0 | BP_BAS
}

/// DBGBVR for a breakpoint at `va`.
pub const fn bp_value(va: u64) -> u64 {
    va & !0b11
}

/// The smallest and largest watched range one slot's MASK field can cover: 2^3 to 2^31 bytes.
const MASK_MIN: u32 = 3;
const MASK_MAX: u32 = 31;

/// One watchpoint register pair's contents and the bytes it watches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchSlot {
    pub wcr: u64,
    pub wvr: u64,
    /// First byte watched, and how many.
    pub addr: u64,
    pub len: u64,
}

impl WatchSlot {
    /// Whether `addr` is one of the watched bytes.
    pub fn covers(&self, addr: u64) -> bool {
        addr.wrapping_sub(self.addr) < self.len
    }
}

fn wcr(kind: WatchKind, bas: u64, mask: u32) -> u64 {
    ENABLE | PRIV_EL1_EL0 | (kind.lsc() << 3) | (bas << 5) | (u64::from(mask) << 24)
}

/// A watch of 1, 2, 4 or 8 bytes (any length 1..=8 that fits) inside one aligned doubleword:
/// BAS selects the bytes, WVR is the doubleword. `None` if it crosses the doubleword.
pub fn watch_in_doubleword(addr: u64, len: u64, kind: WatchKind) -> Option<WatchSlot> {
    let off = addr & 7;
    if len == 0 || off + len > 8 {
        return None;
    }
    let bas = ((1u64 << len) - 1) << off;
    Some(WatchSlot { wcr: wcr(kind, bas, 0), wvr: addr & !7, addr, len })
}

/// A watch of `len` bytes, a power of two from 8 up to 2 GiB, aligned to its size: BAS=0xff and
/// MASK=log2(len). `None` otherwise.
pub fn watch_masked(addr: u64, len: u64, kind: WatchKind) -> Option<WatchSlot> {
    if !len.is_power_of_two() {
        return None;
    }
    let mask = len.trailing_zeros();
    if !(MASK_MIN..=MASK_MAX).contains(&mask) || addr & (len - 1) != 0 {
        return None;
    }
    Some(WatchSlot { wcr: wcr(kind, 0xff, mask), wvr: addr, addr, len })
}

/// Splits a watch of `len` bytes at `addr` into the fewest slots: from each position, the largest
/// naturally aligned power-of-two range (MASK) of 8 bytes or more that fits, otherwise the bytes
/// up to the end of the doubleword (BAS). `None` for an empty watch or one that wraps the address
/// space.
pub fn split_watch(addr: u64, len: u64, kind: WatchKind) -> Option<Vec<WatchSlot>> {
    if len == 0 || addr.checked_add(len).is_none() {
        return None;
    }
    let mut slots = Vec::new();
    let (mut at, mut left) = (addr, len);
    while left > 0 {
        let piece = if at & 7 == 0 && left >= 8 {
            let align = if at == 0 { 1 << MASK_MAX } else { 1u64 << at.trailing_zeros().min(MASK_MAX) };
            let fit = 1u64 << left.ilog2().min(MASK_MAX);
            align.min(fit)
        } else {
            left.min(8 - (at & 7))
        };
        slots.push(if piece >= 8 { watch_masked(at, piece, kind)? } else { watch_in_doubleword(at, piece, kind)? });
        at += piece;
        left -= piece;
    }
    Some(slots)
}

/// Why a slot could not be allocated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HwError {
    /// Not enough free slots: `need` wanted, `free` available.
    NoSlots { need: usize, free: usize },
    /// The watch is empty or wraps the address space.
    BadRange,
    /// The breakpoint or watch is already set.
    Duplicate,
}

impl fmt::Display for HwError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSlots { need, free } => {
                write!(f, "no free hardware slots: need {need}, {free} free")
            }
            Self::BadRange => f.write_str("empty or wrapping watch range"),
            Self::Duplicate => f.write_str("already set"),
        }
    }
}

impl std::error::Error for HwError {}

/// A breakpoint slot's registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BpSlot {
    pub bcr: u64,
    pub bvr: u64,
}

struct Watch {
    addr: u64,
    len: u64,
    kind: WatchKind,
    /// The slot indexes it holds.
    slots: Vec<usize>,
}

/// A watchpoint exit mapped back to the gdb watch that owns it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchHit {
    /// The DBGWCR/DBGWVR slot that matched.
    pub slot: usize,
    /// The watch's address, length and kind as gdb set it (what a `watch:` stop reply names).
    pub addr: u64,
    pub len: u64,
    pub kind: WatchKind,
}

/// The VM's hardware slots.
pub struct HwSlots {
    bps: Vec<Option<u64>>,
    wps: Vec<Option<WatchSlot>>,
    watches: Vec<Watch>,
}

impl HwSlots {
    /// A table with `brps` breakpoint and `wrps` watchpoint slots (the counts, not the `-1` field).
    pub fn new(brps: usize, wrps: usize) -> Self {
        Self { bps: vec![None; brps], wps: vec![None; wrps], watches: Vec::new() }
    }

    /// Sized from `ID_AA64DFR0_EL1`: BRPs in bits `[15:12]` and WRPs in `[23:20]`, each one less
    /// than the count.
    pub fn from_dfr0(dfr0: u64) -> Self {
        let (brps, wrps) = dfr0_counts(dfr0);
        Self::new(brps, wrps)
    }

    pub fn breakpoint_slots(&self) -> usize {
        self.bps.len()
    }

    pub fn watchpoint_slots(&self) -> usize {
        self.wps.len()
    }

    pub fn free_breakpoints(&self) -> usize {
        self.bps.iter().filter(|s| s.is_none()).count()
    }

    pub fn free_watchpoints(&self) -> usize {
        self.wps.iter().filter(|s| s.is_none()).count()
    }

    /// Claims a breakpoint slot for `va` (`Z1`); the slot index.
    pub fn add_breakpoint(&mut self, va: u64) -> Result<usize, HwError> {
        if self.bps.contains(&Some(bp_value(va))) {
            return Err(HwError::Duplicate);
        }
        let i = self.bps.iter().position(Option::is_none).ok_or(HwError::NoSlots { need: 1, free: 0 })?;
        self.bps[i] = Some(bp_value(va));
        Ok(i)
    }

    /// Frees the breakpoint at `va` (`z1`); false if there was none.
    pub fn remove_breakpoint(&mut self, va: u64) -> bool {
        match self.bps.iter_mut().find(|s| **s == Some(bp_value(va))) {
            Some(s) => {
                *s = None;
                true
            }
            None => false,
        }
    }

    /// The registers of breakpoint slot `i`, if in use.
    pub fn breakpoint(&self, i: usize) -> Option<BpSlot> {
        self.bps.get(i).copied().flatten().map(|bvr| BpSlot { bcr: bp_control(), bvr })
    }

    /// Claims the fewest slots that watch `len` bytes at `addr` (`Z2`/`Z3`/`Z4`), all or none;
    /// the slot indexes.
    pub fn add_watch(&mut self, addr: u64, len: u64, kind: WatchKind) -> Result<Vec<usize>, HwError> {
        if self.watches.iter().any(|w| (w.addr, w.len, w.kind) == (addr, len, kind)) {
            return Err(HwError::Duplicate);
        }
        let parts = split_watch(addr, len, kind).ok_or(HwError::BadRange)?;
        let free: Vec<usize> = (0..self.wps.len()).filter(|&i| self.wps[i].is_none()).take(parts.len()).collect();
        if free.len() < parts.len() {
            let free = self.free_watchpoints();
            return Err(HwError::NoSlots { need: parts.len(), free });
        }
        for (&i, p) in free.iter().zip(parts) {
            self.wps[i] = Some(p);
        }
        self.watches.push(Watch { addr, len, kind, slots: free.clone() });
        Ok(free)
    }

    /// Frees every slot of the watch (`z2`/`z3`/`z4`); false if there was none.
    pub fn remove_watch(&mut self, addr: u64, len: u64, kind: WatchKind) -> bool {
        let Some(n) = self.watches.iter().position(|w| (w.addr, w.len, w.kind) == (addr, len, kind)) else {
            return false;
        };
        for i in self.watches.remove(n).slots {
            self.wps[i] = None;
        }
        true
    }

    /// The registers of watchpoint slot `i`, if in use.
    pub fn watchpoint(&self, i: usize) -> Option<WatchSlot> {
        self.wps.get(i).copied().flatten()
    }

    /// Maps a watchpoint exit's fault address back to its watch. FAR is imprecise: the Arm ARM
    /// only says it lies between the lowest address the access touched and the highest watched
    /// one, within a 16-byte aligned block (an 8-byte store at 0x2000 that hits a watch on
    /// 0x2006 may report 0x2000). An exact match wins, first slot first when watches overlap;
    /// otherwise the slot whose watched range starts nearest above `far` in the same block does,
    /// as Linux's `get_distance_from_watchpoint` picks.
    pub fn hit(&self, far: u64) -> Option<WatchHit> {
        let exact = self.wps.iter().position(|s| s.is_some_and(|s| s.covers(far)));
        let slot = exact.or_else(|| {
            self.wps
                .iter()
                .enumerate()
                .filter_map(|(i, s)| s.map(|s| (i, s.addr)))
                .filter(|&(_, start)| start > far && start >> 4 == far >> 4)
                .min_by_key(|&(_, start)| start - far)
                .map(|(i, _)| i)
        })?;
        let w = self.watches.iter().find(|w| w.slots.contains(&slot))?;
        Some(WatchHit { slot, addr: w.addr, len: w.len, kind: w.kind })
    }
}

/// `(breakpoint slots, watchpoint slots)` from `ID_AA64DFR0_EL1`.
pub const fn dfr0_counts(dfr0: u64) -> (usize, usize) {
    (((dfr0 >> 12) & 0xf) as usize + 1, ((dfr0 >> 20) & 0xf) as usize + 1)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn breakpoint_words() {
        assert_eq!(bp_control(), 0x1e7);
        assert_eq!(bp_value(0xffff_0000_1235), 0xffff_0000_1234);
    }

    #[test]
    fn dbgwcr_bits_for_every_length_and_offset() {
        for (len, offs) in [(1u64, 0..8u64), (2, 0..7), (4, 0..5), (8, 0..1)] {
            for off in offs {
                let s = watch_in_doubleword(0x1000 + off, len, WatchKind::Write).unwrap();
                let bas = ((1u64 << len) - 1) << off;
                assert_eq!(s.wcr, 1 | 0b11 << 1 | 0b10 << 3 | bas << 5, "len {len} off {off}");
                assert_eq!(s.wvr, 0x1000);
            }
        }
        assert_eq!(watch_in_doubleword(0x1004, 8, WatchKind::Read), None);
        assert_eq!(watch_in_doubleword(0x1000, 0, WatchKind::Read), None);
        // 4 bytes at offset 4: BAS 0xf0, store.
        assert_eq!(watch_in_doubleword(0x1004, 4, WatchKind::Write).unwrap().wcr, 0x1e17);
    }

    #[test]
    fn lsc_from_z_packets() {
        assert_eq!(WatchKind::from_z(2), Some(WatchKind::Write));
        assert_eq!(WatchKind::from_z(3), Some(WatchKind::Read));
        assert_eq!(WatchKind::from_z(4), Some(WatchKind::Access));
        assert_eq!(WatchKind::from_z(1), None);
        let lsc = |k| (watch_in_doubleword(0, 8, k).unwrap().wcr >> 3) & 3;
        assert_eq!(lsc(WatchKind::Write), 0b10);
        assert_eq!(lsc(WatchKind::Read), 0b01);
        assert_eq!(lsc(WatchKind::Access), 0b11);
    }

    #[test]
    fn aligned_range_uses_mask() {
        let s = split_watch(0x4000_2000, 8192, WatchKind::Access).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].wcr >> 24 & 0x1f, 13);
        assert_eq!(s[0].wcr >> 5 & 0xff, 0xff);
        assert_eq!(s[0].wvr, 0x4000_2000);
        assert_eq!(watch_masked(0x4000_2008, 8192, WatchKind::Read), None);
        assert_eq!(watch_masked(0x1000, 24, WatchKind::Read), None);
        assert_eq!(watch_masked(0x1000, 4, WatchKind::Read), None);
    }

    #[test]
    fn unaligned_watch_splits() {
        // 6 bytes across a doubleword boundary: 4 bytes + 2 bytes.
        let s = split_watch(0x1004, 6, WatchKind::Write).unwrap();
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].wvr, s[0].wcr >> 5 & 0xff), (0x1000, 0xf0));
        assert_eq!((s[1].wvr, s[1].wcr >> 5 & 0xff), (0x1008, 0x03));
        // 0x1004 + 28: head 4, 8 at 0x1008, then 16 aligned at 0x1010.
        let s = split_watch(0x1004, 28, WatchKind::Write).unwrap();
        assert_eq!(s.iter().map(|s| s.len).collect::<Vec<_>>(), [4, 8, 16]);
        assert_eq!(s.iter().map(|s| s.len).sum::<u64>(), 28);
        assert_eq!(split_watch(0x1000, 0, WatchKind::Write), None);
        assert_eq!(split_watch(u64::MAX, 2, WatchKind::Write), None);
    }

    #[test]
    fn slot_counts_from_dfr0() {
        // BRPs = 5, WRPs = 3.
        let dfr0 = 0x0000_0000_0030_5000 | 0x6;
        let h = HwSlots::from_dfr0(dfr0);
        assert_eq!((h.breakpoint_slots(), h.watchpoint_slots()), (6, 4));
        assert_eq!(dfr0_counts(0), (1, 1));
    }

    #[test]
    fn running_out_of_slots_and_reuse() {
        let mut h = HwSlots::new(1, 2);
        assert_eq!(h.add_breakpoint(0x1000), Ok(0));
        assert_eq!(h.add_breakpoint(0x1000), Err(HwError::Duplicate));
        assert_eq!(h.add_breakpoint(0x2000), Err(HwError::NoSlots { need: 1, free: 0 }));
        assert!(h.remove_breakpoint(0x1000));
        assert!(!h.remove_breakpoint(0x1000));
        assert_eq!(h.add_breakpoint(0x2000), Ok(0));
        assert_eq!(h.breakpoint(0), Some(BpSlot { bcr: 0x1e7, bvr: 0x2000 }));

        assert_eq!(h.add_watch(0x1004, 6, WatchKind::Write), Ok(vec![0, 1]));
        // All or none: nothing was taken by the failed call.
        assert_eq!(h.add_watch(0x3000, 8, WatchKind::Read), Err(HwError::NoSlots { need: 1, free: 0 }));
        assert_eq!(h.add_watch(0x1004, 6, WatchKind::Write), Err(HwError::Duplicate));
        assert!(h.remove_watch(0x1004, 6, WatchKind::Write));
        assert_eq!(h.free_watchpoints(), 2);
        assert_eq!(h.add_watch(0x3000, 8, WatchKind::Read), Ok(vec![0]));
    }

    #[test]
    fn watch_exit_maps_to_slot() {
        let mut h = HwSlots::new(0, 4);
        h.add_watch(0x1000, 8, WatchKind::Write).unwrap();
        h.add_watch(0x2006, 4, WatchKind::Access).unwrap();
        assert_eq!(h.hit(0x1003).map(|x| x.slot), Some(0));
        let hit = h.hit(0x2008).unwrap();
        assert_eq!((hit.slot, hit.addr, hit.len, hit.kind), (2, 0x2006, 4, WatchKind::Access));
        // FAR below the watch, in its 16-byte block: the nearest watch above.
        assert_eq!(h.hit(0x2005).map(|x| (x.slot, x.addr)), Some((1, 0x2006)));
        assert_eq!(h.hit(0x2000).map(|x| (x.slot, x.addr)), Some((1, 0x2006)));
        // Outside the block, or above every watch in it.
        assert_eq!(h.hit(0x1ff0), None);
        assert_eq!(h.hit(0x1008), None);
        assert_eq!(h.hit(0x200a), None);
    }
}
