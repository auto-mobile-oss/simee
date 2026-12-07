//! The x86 board's address map. Device addresses follow the stock `pc` machine where a guest can
//! tell (the local APIC, IOAPIC and HPET windows, the ACPI power-management ports, the reset
//! port); the low-memory boot structures are emu's own, since the VMM places them and tells the
//! kernel where they are.

/// The local APIC's register window; the same address on every CPU (architectural default).
pub const LAPIC_BASE: u64 = 0xfee0_0000;
/// The IOAPIC's register window (`IOREGSEL` at +0, `IOWIN` at +0x10).
pub const IOAPIC_BASE: u64 = 0xfec0_0000;
/// The HPET's register window.
pub const HPET_BASE: u64 = 0xfed0_0000;
/// The IOAPIC's ID, and how many global system interrupts it routes.
pub const IOAPIC_ID: u8 = 0;
pub const IOAPIC_GSIS: u32 = 24;
/// Timers in the HPET block (QEMU's default is 3; the kernel needs two).
pub const HPET_TIMERS: u8 = 3;

/// The ACPI fixed-hardware ports: PM1a event block (status at +0, enable at +2), PM1a control
/// block and the 24-bit PM timer, at stock's addresses (the guest logs `PM-Timer IO Port: 0x608`).
pub const PM1A_EVT: u16 = 0x600;
pub const PM1A_CNT: u16 = 0x604;
pub const PM_TMR: u16 = 0x608;
/// The system control interrupt: the ISA IRQ the PM1 events raise.
pub const SCI_IRQ: u8 = 9;
/// Reset control register (`RESET_REG` in the FADT): writing [`RESET_VALUE`] resets the machine.
pub const RESET_PORT: u16 = 0xcf9;
pub const RESET_VALUE: u8 = 0x06;
/// `SLP_TYP` the DSDT's `\_S5` object names: a write of `SLP_EN | SLP_TYP << 10` to PM1a control
/// with it powers the machine off.
pub const SLP_TYP_S5: u8 = 5;

/// The PM timer's frequency, in hertz.
pub const PM_TMR_HZ: u32 = 3_579_545;

/// Guest page size, and the 2 MiB large page the identity map uses.
pub const PAGE: u64 = 0x1000;
pub const LARGE_PAGE: u64 = 0x20_0000;

/// The GDT the kernel is entered with (a handful of descriptors).
pub const GDT_ADDR: u64 = 0x500;
/// The zero page (`struct boot_params`): one page.
pub const BOOT_PARAMS_ADDR: u64 = 0x7000;
/// The initial stack's top (the kernel switches to its own at once).
pub const STACK_ADDR: u64 = 0x8ff0;
/// The identity map's PML4; its PDPT and page directories follow it.
pub const PAGE_TABLES_ADDR: u64 = 0x9000;
/// The kernel command line, NUL-terminated, up to the kernel's `cmdline_size`.
pub const CMDLINE_ADDR: u64 = 0x2_0000;
/// The legacy video and BIOS window, [`LEGACY_HOLE`] to 1 MiB: not RAM to the kernel, but backed
/// by memory here so the VMM can put the ACPI tables in it.
pub const LEGACY_HOLE: u64 = 0xa_0000;
/// The RSDP, 16-aligned in the BIOS area a kernel without `acpi_rsdp_addr` scans (0xe0000–0xfffff),
/// and the ACPI tables after it.
pub const ACPI_ADDR: u64 = 0xe_0000;
/// The first byte of the kernel's default load address (a non-relocatable kernel's
/// `code32_start`, and the floor for any).
pub const KERNEL_MIN_ADDR: u64 = 0x10_0000;
/// The end of RAM below the PCI and APIC windows. Everything from here to 4 GiB is a hole: the
/// IOAPIC, HPET and local APIC windows sit in it, and PCI BARs go there. Emu's choice (a guest
/// reads the e820 map, not this constant), not stock's.
pub const LOW_RAM_END: u64 = 0x8000_0000;
/// The least RAM a machine takes: the kernel, its initrd and the boot structures need it.
pub const MIN_RAM: u64 = 0x100_0000;
/// 4 GiB: where RAM above the hole starts.
pub const HIGH_RAM_START: u64 = 0x1_0000_0000;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_boot_structures_do_not_overlap() {
        // (start, end) of each, in low memory.
        let pages = (PAGE_TABLES_ADDR, PAGE_TABLES_ADDR + 6 * PAGE);
        let spans = [
            (GDT_ADDR, GDT_ADDR + 0x40),
            (BOOT_PARAMS_ADDR, BOOT_PARAMS_ADDR + PAGE),
            (BOOT_PARAMS_ADDR + PAGE, STACK_ADDR),
            pages,
            (CMDLINE_ADDR, CMDLINE_ADDR + 0x1000),
            (ACPI_ADDR, 0x10_0000),
        ];
        for (i, a) in spans.iter().enumerate() {
            assert!(a.0 < a.1 && a.1 <= LEGACY_HOLE.max(0x10_0000), "{a:x?}");
            for b in &spans[i + 1..] {
                assert!(a.1 <= b.0 || b.1 <= a.0, "{a:x?} overlaps {b:x?}");
            }
        }
    }

    #[test]
    fn the_device_windows_sit_in_the_hole() {
        for base in [LAPIC_BASE, IOAPIC_BASE, HPET_BASE] {
            assert!((LOW_RAM_END..HIGH_RAM_START).contains(&base), "{base:#x}");
        }
        const { assert!(ACPI_ADDR >= LEGACY_HOLE && ACPI_ADDR.is_multiple_of(16)) };
    }
}
