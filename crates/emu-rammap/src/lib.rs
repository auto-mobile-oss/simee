//! Where a guest's RAM is: which addresses a device may reach, what the x86 board's e820 map calls
//! RAM, and where the loader puts a kernel and its initrd. No I/O and no dependencies.
//!
//! The guest picks every address and length a device reaches ([`ram_offset`]), and a kernel image's
//! header picks its load address, alignment, size and initrd limit, so nothing here assumes either is
//! sensible. `emu-hvf`'s `GuestRam` turns an address into host memory only with [`ram_offset`], and
//! `emu-vmm`'s `x86::boot` places what it loads only with [`load_addr`], [`kernel_end`] and
//! [`initrd_addr`]. Charon and Aeneas translate this crate to Lean, and `verify/` proves, for every
//! value:
//!
//! - no function panics or overflows;
//! - [`ram_offset`] accepts a range exactly when all of it is RAM, and its offset is the address's
//!   distance from the base, inside the reservation;
//! - [`split`] leaves two pieces in order with a hole between;
//! - [`e820`]'s entries are in order, don't overlap, and are RAM only where there is some;
//! - a kernel is at or above 1 MiB, past everything the loader puts below it, its memory ends in low
//!   RAM, and an initrd is past that end and in low RAM too.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"). `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]
// Aeneas has no model of `is_multiple_of`.
#![allow(clippy::manual_is_multiple_of)]

/// A guest page.
pub const PAGE: u64 = 0x1000;
/// What a [`split`] RAM's four values are multiples of.
pub const GRANULE: u64 = 0x4000;
/// The legacy video and BIOS window up to [`KERNEL_MIN_ADDR`]: not RAM to the kernel.
pub const LEGACY_HOLE: u64 = 0xa_0000;
/// The ACPI tables, at the window's top.
pub const ACPI_ADDR: u64 = 0xe_0000;
/// 1 MiB: the lowest address a kernel loads at.
pub const KERNEL_MIN_ADDR: u64 = 0x10_0000;
/// The end of RAM below the device hole.
pub const LOW_RAM_END: u64 = 0x8000_0000;
/// 4 GiB: where RAM above the hole starts.
pub const HIGH_RAM_START: u64 = 0x1_0000_0000;
/// The least RAM a machine takes.
pub const MIN_RAM: u64 = 0x100_0000;

/// Guest RAM from `base`, `len` bytes with the hole in it. Offsets are from the base, and
/// `hole_start..hole_end` of them have no memory.
#[derive(Clone, Copy)]
pub struct Ram {
    pub base: u64,
    pub len: u64,
    pub hole_start: u64,
    pub hole_end: u64,
}

/// The offset of guest `addr` when all of the `n` bytes from it are RAM, else `None`.
#[inline]
pub const fn ram_offset(ram: Ram, addr: u64, n: u64) -> Option<u64> {
    if addr < ram.base {
        return None;
    }
    let off = addr - ram.base;
    if off > ram.len || n > ram.len - off {
        return None;
    }
    if off < ram.hole_end && off + n > ram.hole_start { None } else { Some(off) }
}

/// RAM in two pieces: `low` bytes at `base` and `high` at `high_base`. `None` unless both hold
/// something, in that order with a gap between, all four are multiples of [`GRANULE`], and the end is
/// an address.
pub const fn split(base: u64, low: u64, high_base: u64, high: u64) -> Option<Ram> {
    if base % GRANULE != 0 || low % GRANULE != 0 || high_base % GRANULE != 0 || high % GRANULE != 0 {
        return None;
    }
    if low == 0 || high == 0 || high_base <= base || high_base - base <= low || high > u64::MAX - high_base {
        return None;
    }
    let hole_end = high_base - base;
    Some(Ram { base, len: hole_end + high, hole_start: low, hole_end })
}

/// The bytes of `ram` below the device hole. The rest are from [`HIGH_RAM_START`].
pub const fn low_ram(ram: u64) -> u64 {
    if ram < LOW_RAM_END { ram } else { LOW_RAM_END }
}

/// What the kernel may do with a range of addresses.
#[derive(Clone, Copy)]
pub enum Kind {
    Ram,
    Reserved,
    Acpi,
}

/// One entry of the e820 map.
#[derive(Clone, Copy)]
pub struct Entry {
    pub addr: u64,
    pub size: u64,
    pub kind: Kind,
}

/// The e820 map for a machine with `ram` bytes: RAM below the legacy window, the window (its top the
/// ACPI tables), RAM to the device hole and, when there is more, RAM from 4 GiB. The last entry is
/// empty when there isn't. `None` when `ram` is below [`MIN_RAM`], isn't whole pages, or ends past
/// the last address.
pub const fn e820(ram: u64) -> Option<[Entry; 5]> {
    if ram < MIN_RAM || ram % PAGE != 0 {
        return None;
    }
    let low = low_ram(ram);
    if ram - low > u64::MAX - HIGH_RAM_START {
        return None;
    }
    Some([
        Entry { addr: 0, size: LEGACY_HOLE, kind: Kind::Ram },
        Entry { addr: LEGACY_HOLE, size: ACPI_ADDR - LEGACY_HOLE, kind: Kind::Reserved },
        Entry { addr: ACPI_ADDR, size: KERNEL_MIN_ADDR - ACPI_ADDR, kind: Kind::Acpi },
        Entry { addr: KERNEL_MIN_ADDR, size: low - KERNEL_MIN_ADDR, kind: Kind::Ram },
        Entry { addr: HIGH_RAM_START, size: ram - low, kind: Kind::Ram },
    ])
}

/// `v` up to a multiple of `to`, or `None` past the last address. `to` 0 counts as 1.
pub const fn align_up(v: u64, to: u64) -> Option<u64> {
    if to == 0 {
        return Some(v);
    }
    let over = v % to;
    if over == 0 {
        return Some(v);
    }
    let more = to - over;
    if more > u64::MAX - v { None } else { Some(v + more) }
}

/// Where a kernel is loaded: a relocatable one at its preferred address, up to its alignment and
/// never below 1 MiB; any other where it was linked for. `None` when that is below 1 MiB or past the
/// last address.
pub const fn load_addr(relocatable: bool, preferred: u64, alignment: u32, linked: u32) -> Option<u64> {
    if relocatable {
        let want = if preferred < KERNEL_MIN_ADDR { KERNEL_MIN_ADDR } else { preferred };
        align_up(want, alignment as u64)
    } else if (linked as u64) < KERNEL_MIN_ADDR {
        None
    } else {
        Some(linked as u64)
    }
}

/// What a kernel needs from its load address: the memory its header asks for, or the image's bytes
/// where the header asks for less than is copied.
pub const fn kernel_need(image: u64, init_size: u32) -> u64 {
    let init = init_size as u64;
    if init < image { image } else { init }
}

/// The address past `need` bytes from `load`, or `None` when they don't fit in the low RAM of a
/// machine with `ram` bytes.
pub const fn kernel_end(load: u64, need: u64, ram: u64) -> Option<u64> {
    let low = low_ram(ram);
    if load > low || need > low - load { None } else { Some(load + need) }
}

/// Where an initrd of `size` bytes goes: a page boundary as high as low RAM and the kernel's last
/// usable address (`max`) allow, or `None` when that is below `kernel_end`.
pub const fn initrd_addr(size: u64, kernel_end: u64, max: u32, ram: u64) -> Option<u64> {
    let low = low_ram(ram);
    let limit = max as u64 + 1;
    let ceil = if low < limit { low } else { limit };
    if size > ceil {
        return None;
    }
    let top = ceil - size;
    let at = top - top % PAGE;
    if at < kernel_end { None } else { Some(at) }
}

/// Where a guest's user code, run natively, may have pages in its host process (#6234): at or below
/// `low_top`, and from `high_bottom` to `high_top`. Between them is the process's own stub.
#[derive(Clone, Copy)]
pub struct Windows {
    pub low_top: u64,
    pub high_bottom: u64,
    pub high_top: u64,
}

/// The offset in `ram` of the page a stub maps at `va` for the guest page at physical `pa`. `None`
/// unless both are page addresses, `va` is in one of the windows and all of the page at `pa` is
/// RAM. Both come from the guest: `va` from what its code did, `pa` from its page tables.
pub const fn stub_page(ram: Ram, windows: Windows, va: u64, pa: u64) -> Option<u64> {
    if va % PAGE != 0 || pa % PAGE != 0 {
        return None;
    }
    if va > windows.low_top && (va < windows.high_bottom || va > windows.high_top) {
        return None;
    }
    ram_offset(ram, pa, PAGE)
}

#[cfg(test)]
mod tests;
