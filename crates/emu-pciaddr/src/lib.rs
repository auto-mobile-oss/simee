//! What a guest's PCI access names: the function and register behind x86's config ports, a byte of
//! config space, a byte of the MSI-X table or its pending bits, a virtio doorbell, and where a
//! slot's BARs go. No I/O and no dependencies.
//!
//! The guest picks every address, offset and width, and config accesses also reach the BARs through
//! virtio's config access window, so nothing here assumes an offset is inside anything. `emu-vmm`'s
//! `devices::pci` and `virtio::pci` index their registers only with what these return. Charon and
//! Aeneas translate this crate to Lean, and `verify/` proves, for every value:
//!
//! - no function panics or overflows;
//! - [`config_target`] and [`config_byte`] stay inside a function's 256 bytes, and
//!   [`device_byte`] inside the registers past its header;
//! - [`merge`] changes the bytes an access names and no other;
//! - [`msix_byte`] names an entry the table has, or a pending bit byte, or nothing;
//! - [`doorbell`] names a queue the device has, or nothing;
//! - two slots' BARs never overlap, and none reaches past the window for 32 slots ([`slot_bars`]).
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]
// Aeneas has no model of `is_multiple_of`.
#![allow(clippy::manual_is_multiple_of)]

/// A function's config space, in bytes.
pub const CONFIG_LEN: usize = 256;
/// Where the header ends, and capabilities and device registers start.
pub const HEADER_LEN: usize = 64;
/// The pending bits' offset in the MSI-X BAR, and their length: one 64-bit word.
pub const PENDING: u64 = 0x800;
pub const PENDING_LEN: u64 = 8;
/// Each slot's part of the PCI window, and the virtio structures' offset and length in it. The MSI-X
/// BAR is at its start.
pub const SLOT_WINDOW: u64 = 0x1_0000;
pub const SLOT_CFG: u64 = 0x4000;
pub const SLOT_CFG_LEN: u64 = 0x4000;

/// The function and dword a config address selects on bus 0.
#[derive(Clone, Copy)]
pub struct Target {
    /// Device number, below 32.
    pub dev: u8,
    /// Function, below 8.
    pub func: u8,
    /// Dword-aligned register.
    pub reg: u8,
}

/// Decodes a config address (`0xcf8`): enable bit, bus, device, function, register. `None` with the
/// enable bit clear or on a bus other than 0.
pub fn config_target(address: u32) -> Option<Target> {
    if address >> 31 == 0 || (address >> 16) & 0xff != 0 {
        return None;
    }
    Some(Target { dev: ((address >> 11) & 0x1f) as u8, func: ((address >> 8) & 7) as u8, reg: (address & 0xfc) as u8 })
}

/// One byte of config space: its dword, and the shift that brings it to the dword's low byte.
#[derive(Clone, Copy)]
pub struct ConfigByte {
    pub word: usize,
    pub shift: u32,
}

/// Byte `i` of an access at `offset`; `None` past config space's end, for an access that starts
/// near it.
pub fn config_byte(offset: usize, i: usize) -> Option<ConfigByte> {
    if offset >= CONFIG_LEN || i >= CONFIG_LEN - offset {
        return None;
    }
    let at = offset + i;
    Some(ConfigByte { word: at - at % 4, shift: (at % 4) as u32 * 8 })
}

/// Byte `i` of an access at `offset`, as an index into the registers past the header; `None` in the
/// header or past config space's end.
pub fn device_byte(offset: usize, i: usize) -> Option<usize> {
    if offset >= CONFIG_LEN || i >= CONFIG_LEN - offset {
        return None;
    }
    let at = offset + i;
    if at < HEADER_LEN { None } else { Some(at - HEADER_LEN) }
}

/// `old` with the `len` bytes from byte `at % 4` on replaced by `v`'s low bytes. Bytes past the dword
/// are dropped.
pub fn merge(old: u32, at: usize, len: usize, v: u32) -> u32 {
    let shift = (at % 4) as u32 * 8;
    let bytes: u32 = if len == 0 {
        0
    } else if len == 1 {
        0xff
    } else if len == 2 {
        0xffff
    } else if len == 3 {
        0xff_ffff
    } else {
        0xffff_ffff
    };
    let mask = bytes << shift;
    (old & !mask) | ((v << shift) & mask)
}

/// What a byte of the MSI-X BAR is.
#[derive(Clone, Copy)]
pub enum MsixByte {
    /// Byte `byte` (below 16) of table entry `entry`.
    Entry { entry: usize, byte: usize },
    /// The pending bits from bit `shift` (below 64) on.
    Pending { shift: u32 },
    /// Nothing: reads as 0, and writes do nothing.
    Reserved,
}

/// Byte `i` of an access at `offset` in the MSI-X BAR of a function with `vectors` table entries.
pub fn msix_byte(offset: u64, i: usize, vectors: usize) -> MsixByte {
    let at = match offset.checked_add(i as u64) {
        Some(at) => at,
        None => return MsixByte::Reserved,
    };
    if at < PENDING {
        let entry = (at / 16) as usize;
        if entry < vectors { MsixByte::Entry { entry, byte: (at % 16) as usize } } else { MsixByte::Reserved }
    } else if at - PENDING < PENDING_LEN {
        MsixByte::Pending { shift: (at - PENDING) as u32 * 8 }
    } else {
        MsixByte::Reserved
    }
}

/// The queue whose doorbell is at `offset` in the notify area, `multiplier` bytes each, of a device
/// with `queues` queues; `None` between doorbells and past the last.
pub fn doorbell(offset: u64, multiplier: u32, queues: u16) -> Option<u16> {
    if multiplier == 0 || offset % (multiplier as u64) != 0 {
        return None;
    }
    let queue = offset / (multiplier as u64);
    if queue < queues as u64 { Some(queue as u16) } else { None }
}

/// Where a slot's virtio-pci BARs go.
#[derive(Clone, Copy)]
pub struct SlotBars {
    pub msix: u64,
    pub cfg: u64,
}

/// The BARs of `slot` in a PCI window that starts at `start`; `None` for a slot no bus has, or a
/// window that runs off the address space.
pub const fn slot_bars(start: u64, slot: u8) -> Option<SlotBars> {
    if slot >= 32 || start > u64::MAX - 32 * SLOT_WINDOW {
        return None;
    }
    let msix = start + slot as u64 * SLOT_WINDOW;
    Some(SlotBars { msix, cfg: msix + SLOT_CFG })
}

#[cfg(test)]
mod tests;
