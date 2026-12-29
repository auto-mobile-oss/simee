//! The x86 board's address map. Device addresses follow the stock `pc` machine where a guest can
//! tell (the local APIC, IOAPIC and HPET windows, the ACPI power-management ports, the reset
//! port); the low-memory boot structures are emu's own, since the VMM places them and tells the
//! kernel where they are.

/// The local APIC's register window; the same address on every CPU (architectural default).
pub const LAPIC_BASE: u64 = 0xfee0_0000;
/// The IOAPIC's register window (`IOREGSEL` at +0, `IOWIN` at +0x10).
pub const IOAPIC_BASE: u64 = 0xfec0_0000;
/// The PCI memory window the root bridge's `_CRS` hands the kernel for BARs: the device hole from
/// the end of low RAM up to the IOAPIC window (inclusive end), 32-bit BARs only.
pub const PCI_MEM_START: u64 = LOW_RAM_END;
pub const PCI_MEM_END: u64 = IOAPIC_BASE - 1;
/// PCI INTx wires go to IOAPIC inputs `PCI_GSI_BASE..PCI_GSI_BASE + PCI_INTX_LINES`, as the
/// DSDT's `_PRT` says (emu's choice: stock's PIIX3 PIRQ routes need link devices and a guest
/// that programs them; a static `_PRT` of GSIs is what a PCIe board such as `q35` publishes).
pub const PCI_GSI_BASE: u32 = 16;
pub const PCI_INTX_LINES: u32 = 4;

/// The GSI a PCI function's INTx pin reaches: `slot` is the device number, `pin` 0 for INTA to 3
/// for INTD. The swizzle is the i440FX one (`pc_pci_slot_get_pirq`: `(pin + slot - 1) & 3`), so
/// consecutive slots' INTA land on different lines.
pub const fn pci_intx_gsi(slot: u8, pin: u8) -> u32 {
    PCI_GSI_BASE + ((pin as u32 + slot as u32).wrapping_sub(1) & (PCI_INTX_LINES - 1))
}

/// Each PCI slot's BARs sit in its own window of the PCI hole, from its start: a virtio-pci
/// function's MSI-X BAR at the window's base, its virtio structures `0x4000` in. The guest keeps
/// them (the VMM assigns them before boot, as on arm64). [`emu_pciaddr::slot_bars`] places them.
///
/// Where slot `slot`'s virtio-pci BARs go: (MSI-X BAR, virtio structures BAR).
pub const fn pci_slot_bars(slot: u8) -> (u64, u64) {
    match emu_pciaddr::slot_bars(PCI_MEM_START, slot) {
        Some(b) => (b.msix, b.cfg),
        None => panic!("no such PCI slot"),
    }
}

/// The goldfish pipe's registers, between the HPET and the local APIC, and its interrupt, past the
/// PCI lines: a platform device the guest finds through an ACPI table, not a PCI function. Emu's
/// choice.
pub const GOLDFISH_PIPE_BASE: u64 = 0xfed8_0000;
pub const GOLDFISH_PIPE_GSI: u32 = PCI_GSI_BASE + PCI_INTX_LINES;
/// The goldfish battery's registers and interrupt, after the pipe's and found the same way.
pub const GOLDFISH_BATTERY_BASE: u64 = GOLDFISH_PIPE_BASE + crate::layout::GOLDFISH_PIPE_SIZE;
pub const GOLDFISH_BATTERY_GSI: u32 = GOLDFISH_PIPE_GSI + 1;
/// The PCI slot of the goldfish address space, which virtio leaves free.
pub const GOLDFISH_AS_SLOT: u8 = 9;
/// The PCI slot of the Intel HDA sound card (API 29 to 31, #6080), after the last virtio device's.
pub const HDA_SLOT: u8 = 24;

/// The HPET's register window.
pub const HPET_BASE: u64 = 0xfed0_0000;
/// Four pages below the BIOS area that KVM keeps for itself on Intel hosts (QEMU's address for
/// them). Nothing the guest is told about sits there.
pub const KVM_RESERVED_BASE: u64 = 0xfffb_c000;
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
/// `SLP_TYP` of `\_S3`, which the DSDT names only for a guest that may sleep: suspend to RAM.
pub const SLP_TYP_S3: u8 = 1;

/// The PM timer's frequency, in hertz.
pub const PM_TMR_HZ: u32 = 3_579_545;

/// Guest page size, and the 2 MiB large page the identity map uses.
pub const PAGE: u64 = emu_rammap::PAGE;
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
pub const LEGACY_HOLE: u64 = emu_rammap::LEGACY_HOLE;
/// The RSDP, 16-aligned in the BIOS area a kernel without `acpi_rsdp_addr` scans (0xe0000–0xfffff),
/// and the ACPI tables after it.
pub const ACPI_ADDR: u64 = emu_rammap::ACPI_ADDR;
/// The first byte of the kernel's default load address (a non-relocatable kernel's
/// `code32_start`, and the floor for any).
pub const KERNEL_MIN_ADDR: u64 = emu_rammap::KERNEL_MIN_ADDR;
/// The end of RAM below the PCI and APIC windows. Everything from here to 4 GiB is a hole: the
/// IOAPIC, HPET and local APIC windows sit in it, and PCI BARs go there. Emu's choice (a guest
/// reads the e820 map, not this constant), not stock's.
pub const LOW_RAM_END: u64 = emu_rammap::LOW_RAM_END;
/// The least RAM a machine takes: the kernel, its initrd and the boot structures need it.
pub const MIN_RAM: u64 = emu_rammap::MIN_RAM;
/// 4 GiB: where RAM above the hole starts.
pub const HIGH_RAM_START: u64 = emu_rammap::HIGH_RAM_START;

/// The GPU's host-visible memory (its shared memory BAR) and the goldfish address space's area:
/// what they take on arm64.
pub const GPU_SHM_LEN: u64 = crate::layout::GPU_SHM_SIZE;
pub const AS_AREA_LEN: u64 = crate::layout::GOLDFISH_AS_AREA_SIZE;

/// The PCI window above RAM, for the two regions too large for the hole below 4 GiB: the GPU's
/// memory, then the goldfish address space's area. A PCI BAR sits at a multiple of its size, so
/// each does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HighWindow {
    pub gpu: u64,
    pub area: u64,
}

/// No room for the [`HighWindow`] in the guest-physical addresses the host's CPU has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "a guest with {ram_mib} MiB of RAM needs guest addresses up to {end:#x} for its graphics memory, past the {phys_bits} address bits this CPU has: give it less memory"
)]
pub struct NoHighWindow {
    ram_mib: u64,
    end: u64,
    phys_bits: u8,
}

impl HighWindow {
    /// The window for `ram` bytes of RAM on a CPU with `phys_bits` guest-physical address bits.
    pub const fn above(ram: u64, phys_bits: u8) -> Result<HighWindow, NoHighWindow> {
        let ram_end = HIGH_RAM_START.saturating_add(ram.saturating_sub(LOW_RAM_END));
        let gpu = align_up(ram_end, GPU_SHM_LEN);
        let w = HighWindow { gpu, area: align_up(gpu.saturating_add(GPU_SHM_LEN), AS_AREA_LEN) };
        let end = w.area.saturating_add(AS_AREA_LEN);
        let bits = if phys_bits > 52 { 52 } else { phys_bits };
        if end > 1 << bits { Err(NoHighWindow { ram_mib: ram >> 20, end, phys_bits }) } else { Ok(w) }
    }

    pub const fn start(&self) -> u64 {
        self.gpu
    }

    /// The address after the window's last byte.
    pub const fn end(&self) -> u64 {
        self.area + AS_AREA_LEN
    }
}

/// `v` up to a multiple of `to` (a power of two), or the largest multiple there is.
const fn align_up(v: u64, to: u64) -> u64 {
    match v.checked_next_multiple_of(to) {
        Some(v) => v,
        None => !(to - 1),
    }
}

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
    fn intx_lines_swizzle_by_slot_and_stay_on_the_ioapic() {
        assert_eq!(pci_intx_gsi(1, 0), 16);
        assert_eq!(pci_intx_gsi(3, 0), 18);
        assert_eq!(pci_intx_gsi(5, 0), 16, "four lines, so slot 5 wraps to slot 1's");
        assert_eq!(pci_intx_gsi(3, 1), pci_intx_gsi(4, 0), "INTB of one slot is INTA of the next");
        for slot in 0..32u8 {
            for pin in 0..4 {
                assert!((PCI_GSI_BASE..PCI_GSI_BASE + PCI_INTX_LINES).contains(&pci_intx_gsi(slot, pin)));
            }
        }
        const { assert!(PCI_GSI_BASE + PCI_INTX_LINES <= IOAPIC_GSIS) };
    }

    #[test]
    fn the_high_window_is_above_ram_aligned_and_within_the_cpus_addresses() {
        const GIB: u64 = 1 << 30;
        for gib in 1..=16 {
            let ram = gib * GIB;
            let ram_end = if ram > LOW_RAM_END { HIGH_RAM_START + ram - LOW_RAM_END } else { HIGH_RAM_START };
            for bits in [36, 39, 46] {
                let w = HighWindow::above(ram, bits).unwrap_or_else(|e| panic!("{gib} GiB at {bits} bits: {e}"));
                assert!(w.start() >= ram_end, "{gib} GiB: {w:x?} overlaps RAM up to {ram_end:#x}");
                assert!(w.gpu.is_multiple_of(GPU_SHM_LEN) && w.area.is_multiple_of(AS_AREA_LEN), "{w:x?}");
                assert!(w.gpu + GPU_SHM_LEN <= w.area && w.end() <= 1 << bits, "{w:x?}");
            }
        }
        assert_eq!(HighWindow::above(2 * GIB, 36), Ok(HighWindow { gpu: 8 * GIB, area: 16 * GIB }));
        // 36 bits are 64 GiB: the last RAM size that fits ends where the GPU's memory can start.
        assert_eq!(HighWindow::above(38 * GIB, 36), Ok(HighWindow { gpu: 40 * GIB, area: 48 * GIB }));
        let why = HighWindow::above(39 * GIB, 36).expect_err("no room").to_string();
        assert!(why.contains("39936 MiB") && why.contains("36 address bits"), "{why}");
        assert!(HighWindow::above(39 * GIB, 39).is_ok());
        for (ram, bits) in [(u64::MAX, 52), (u64::MAX, 255), (GIB, 0)] {
            assert!(HighWindow::above(ram, bits).is_err(), "{ram:#x} at {bits}");
        }
    }

    #[test]
    fn the_device_windows_sit_in_the_hole() {
        for base in [LAPIC_BASE, IOAPIC_BASE, HPET_BASE, KVM_RESERVED_BASE] {
            assert!((LOW_RAM_END..HIGH_RAM_START).contains(&base), "{base:#x}");
        }
        const { assert!(PCI_MEM_START < PCI_MEM_END && PCI_MEM_END < HPET_BASE) };
        // What the proof that slots' BARs stay in the window leaves to the layout.
        const { assert!(PCI_MEM_START + 32 * emu_pciaddr::SLOT_WINDOW <= PCI_MEM_END) };
        const { assert!(HPET_BASE + 0x1000 <= GOLDFISH_PIPE_BASE) };
        const { assert!(GOLDFISH_BATTERY_BASE + crate::layout::PERIPH_SIZE <= LAPIC_BASE) };
        const { assert!(GOLDFISH_BATTERY_GSI < IOAPIC_GSIS) };
        for pin in 0..4 {
            assert!((0..32).all(|slot| pci_intx_gsi(slot, pin) < GOLDFISH_PIPE_GSI), "the goldfish devices' interrupts are their own");
        }
        const { assert!(ACPI_ADDR >= LEGACY_HOLE && ACPI_ADDR.is_multiple_of(16)) };
    }
}
