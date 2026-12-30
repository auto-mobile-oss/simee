//! The ACPI tables of the x86 board, built for a CPU count and placed at a guest address: RSDP
//! (revision 2) → XSDT → FADT (revision 6) → FACS and DSDT, with a MADT and an HPET table. The
//! kernel is handed the RSDP through the zero page's `acpi_rsdp_addr` (and finds it by scanning
//! 0xe0000–0xfffff when the boot protocol is older), and there is no RSDT: a revision 2 RSDP
//! points at the XSDT alone, which every kernel since ACPI 2.0 reads first.
//!
//! The hardware the FADT names is the stock `pc` board's: PM1a event, control and timer ports,
//! SCI on IRQ 9, a reset register on port 0xcf9, legacy devices present, no VGA. The DSDT carries
//! the `\_S5` object that lets the guest power off through PM1a control and COM1 (`PNP0501`, I/O
//! 0x3f8, IRQ 4) under `\_SB`, which the kernel's 8250 driver needs to register `ttyS0`. The PCI root bridge (`PNP0A03` with `_CRS` windows and a static `_PRT` of
//! GSIs for the virtio-pci functions' INTx) sits beside it.
//!
//! The byte encoders are `crate::acpi`'s; the table layouts are ACPI 6.5 (chapters 5 and 20),
//! the HPET table is IA-PC HPET Specification 1.0a.
use crate::acpi::{DEVICE, EXT, NAME, ROOT, SCOPE, ZERO, buffer, byte, dword, name, name_seg, pkg, table};
use crate::x86::layout::{
    ACPI_ADDR, HPET_BASE, HPET_TIMERS, HighWindow, IOAPIC_BASE, IOAPIC_ID, LAPIC_BASE, PCI_MEM_END, PCI_MEM_START, PM_TMR, PM1A_CNT,
    PM1A_EVT, RESET_PORT, RESET_VALUE, SCI_IRQ, SLP_TYP_S3, SLP_TYP_S5, pci_intx_gsi,
};
use crate::x86::rtc::{MDAY_ALARM, MONTH_ALARM};
use crate::x86::uart::{COM1, COM1_IRQ};

/// The most CPUs: APIC IDs are one byte in the MADT's local APIC entries and 0xff is broadcast.
pub const MAX_CPUS: u32 = 254;

/// What the tables describe.
#[derive(Debug, Clone)]
pub struct AcpiConfig {
    /// Enabled CPUs, with APIC IDs `0..cpus`.
    pub cpus: u32,
    /// The PCI window above RAM, when a function has a BAR there.
    pub high: Option<HighWindow>,
    /// The guest may suspend to RAM: the DSDT names `\_S3`, and the FADT the CMOS bytes that let an alarm be more than a day ahead.
    pub sleep: bool,
    /// Further tables (an SSDT for a device the board doesn't have built in), each a complete
    /// table with its header, listed in the XSDT after the built-in ones.
    pub extra: Vec<Vec<u8>>,
}

/// The tables as one image, to be copied to guest address `base`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpiImage {
    pub base: u64,
    pub bytes: Vec<u8>,
    /// Where the RSDP is: `base`.
    pub rsdp: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AcpiError {
    #[error("{0} CPUs: ACPI's local APIC entries take 1 to {MAX_CPUS}")]
    Cpus(u32),
    #[error("the tables take {0:#x} bytes: more than the BIOS area has room for")]
    TooBig(usize),
    #[error("an extra table of {0} bytes is shorter than a table header, or its length field says otherwise")]
    Extra(usize),
}

/// A Generic Address Structure: `space` 0 is memory, 1 is port I/O; the access size follows the
/// width for port I/O and is undefined (0) for memory.
fn gas(space: u8, width: u8, addr: u64) -> [u8; 12] {
    let mut g = [0u8; 12];
    g[0] = space;
    g[1] = width;
    if space == 1 {
        g[3] = match width {
            8 => 1,
            16 => 2,
            _ => 3,
        };
    }
    g[4..].copy_from_slice(&addr.to_le_bytes());
    g
}

fn io_gas(width: u8, port: u16) -> [u8; 12] {
    gas(1, width, u64::from(port))
}

/// The FACS: 64 bytes, a signature and a length, no checksum, the waking vectors zero.
fn facs() -> Vec<u8> {
    let mut t = vec![0u8; 64];
    t[0..4].copy_from_slice(b"FACS");
    t[4..8].copy_from_slice(&64u32.to_le_bytes());
    t[32] = 2; // version
    t
}

/// The COM1 device, modeled on QEMU's `pc` DSDT (`hw/i386/acpi-build.c`, `build_isa_devices_aml`).
/// Diffed against a running stock emulator's (#2301; docs/reference/stock-board.md, "The x86_64
/// board"): the same `_HID`, `_UID` value and `_CRS`; stock adds a `_STA` that says what having none does:
///
/// ```text
/// Device (COM1) {
///     Name (_HID, EisaId ("PNP0501"))
///     Name (_UID, 1)
///     Name (_CRS, ResourceTemplate () {
///         IO (Decode16, 0x03F8, 0x03F8, 0x00, 0x08)
///         IRQNoFlags () { 4 }
///     })
/// }
/// ```
///
/// Without it the kernel's 8250 driver finds no ACPI/PNP serial port and registers no `ttyS0`
/// (the legacy probe is off in this config), so `/dev/console` stays the `ttynull` fallback.
fn com1() -> Vec<u8> {
    let mut rbuf = vec![0x47, 0x01]; // IO descriptor, Decode16
    rbuf.extend(COM1.to_le_bytes()); // minimum
    rbuf.extend(COM1.to_le_bytes()); // maximum
    rbuf.extend([0x00, 0x08]); // alignment, length
    rbuf.extend([0x22]); // IRQ descriptor, no flags byte
    rbuf.extend((1u16 << COM1_IRQ).to_le_bytes());
    rbuf.extend([0x79, 0x00]); // end tag, checksum 0 (read as always valid)
    let mut dev = name_seg("COM1");
    // EisaId("PNP0501"): a DWordConst of the compressed ID, 0x0105d041.
    dev.extend(name("_HID", [&[0x0c][..], &[0x41, 0xd0, 0x05, 0x01]].concat()));
    dev.extend(name("_UID", byte(1)));
    dev.extend(name("_CRS", buffer(&rbuf)));
    let mut out = vec![EXT, DEVICE];
    out.extend(pkg(dev));
    out
}

/// One `_PRT` entry, `Package () { slot << 16 | 0xffff, pin, 0, gsi }`: `Source` zero means the
/// `SourceIndex` is a global system interrupt, with no PCI interrupt link device in between.
fn prt_entry(slot: u8, pin: u8) -> Vec<u8> {
    let mut items = vec![4u8]; // NumElements
    items.extend(dword(u32::from(slot) << 16 | 0xffff)); // any function of the device
    items.extend(if pin == 0 { vec![ZERO] } else { byte(pin) });
    items.push(ZERO);
    items.extend(dword(pci_intx_gsi(slot, pin)));
    let mut out = vec![0x12];
    out.extend(pkg(items));
    out
}

/// The PCI root bridge, as QEMU's `pc` DSDT writes `\_SB.PCI0` (`build_pci_host_bridge`, less the
/// ISA bridge's children, which stay under `\_SB` with COM1):
///
/// ```text
/// Device (PCI0) {
///     Name (_HID, EisaId ("PNP0A03"))
///     Name (_ADR, 0)
///     Name (_UID, 0)
///     Name (_BBN, 0)
///     Name (_CRS, ResourceTemplate () {
///         WordBusNumber (ResourceProducer, MinFixed, MaxFixed, PosDecode, 0, 0, 0xff, 0, 0x100)
///         IO (Decode16, 0xcf8, 0xcf8, 1, 8)
///         WordIO (..., 0x0000, 0x0000, 0x0cf7, 0, 0x0cf8)
///         WordIO (..., 0x0000, 0x0d00, 0xffff, 0, 0xf300)
///         DWordMemory (..., 0, PCI_MEM_START, PCI_MEM_END, 0, len)
///         QWordMemory (..., 0, high.start, high.end - 1, 0, len) // with a high window
///     })
///     Name (_PRT, Package () { 32 slots x 4 pins of { slot << 16 | 0xffff, pin, 0, gsi } })
/// }
/// ```
///
/// Without a root bridge the kernel finds no PCI bus from ACPI and, with the legacy BIOS probe off,
/// no virtio-pci function; without `_PRT` it cannot route a function's INTx pin (the interrupt pin
/// register says INTA, the line register stays 0xff) and a driver that cannot use MSI-X gets no
/// interrupt. The GSIs are [`pci_intx_gsi`]'s. The bytes are this encoder's, not a stock capture.
fn pci0(high: Option<HighWindow>) -> Vec<u8> {
    let word_space = |kind: u8, flags: u8, min: u16, max: u16, len: u16| {
        let mut d = vec![0x88, 13, 0, kind, 0x0c, flags];
        for v in [0, min, max, 0, len] {
            d.extend(v.to_le_bytes());
        }
        d
    };
    let mut rbuf = word_space(2, 0, 0, 0xff, 0x100); // bus numbers 0..=255
    rbuf.extend([0x47, 0x01, 0xf8, 0x0c, 0xf8, 0x0c, 0x01, 0x08]); // IO (Decode16, 0xcf8, 0xcf8, 1, 8)
    rbuf.extend(word_space(1, 3, 0, 0x0cf7, 0x0cf8)); // port I/O below the config ports
    rbuf.extend(word_space(1, 3, 0x0d00, 0xffff, 0xf300)); // and above them
    // DWordMemory (ResourceProducer, PosDecode, MinFixed, MaxFixed, NonCacheable, ReadWrite)
    rbuf.extend([0x87, 23, 0, 0, 0x0c, 0x01]);
    for v in [0u32, PCI_MEM_START as u32, PCI_MEM_END as u32, 0, (PCI_MEM_END - PCI_MEM_START + 1) as u32] {
        rbuf.extend(v.to_le_bytes());
    }
    if let Some(w) = high {
        // QWordMemory (ResourceProducer, PosDecode, MinFixed, MaxFixed, Cacheable, ReadWrite), as
        // QEMU describes its 64-bit window.
        rbuf.extend([0x8a, 43, 0, 0, 0x0c, 0x03]);
        for v in [0, w.start(), w.end() - 1, 0, w.end() - w.start()] {
            rbuf.extend(v.to_le_bytes());
        }
    }
    rbuf.extend([0x79, 0x00]);

    let mut prt = vec![128u8]; // NumElements: 32 slots x 4 pins
    for slot in 0..32 {
        for pin in 0..4 {
            prt.extend(prt_entry(slot, pin));
        }
    }
    let mut package = vec![0x12];
    package.extend(pkg(prt));

    let mut dev = name_seg("PCI0");
    // EisaId("PNP0A03") is 0x030ad041.
    dev.extend(name("_HID", [&[0x0c][..], &[0x41, 0xd0, 0x0a, 0x03]].concat()));
    for n in ["_ADR", "_UID", "_BBN"] {
        dev.extend(name(n, vec![ZERO]));
    }
    dev.extend(name("_CRS", buffer(&rbuf)));
    dev.extend(name("_PRT", package));
    let mut out = vec![EXT, DEVICE];
    out.extend(pkg(dev));
    out
}

/// `Name (\<state>, Package () { typ, 0, 0, 0 })`: the `SLP_TYP` of a sleep state.
fn sleep_state(state: &str, typ: u8) -> Vec<u8> {
    let mut items = vec![4u8]; // NumElements
    items.extend(byte(typ));
    items.extend([ZERO; 3]);
    let mut out = vec![NAME, ROOT];
    out.extend(name_seg(state));
    out.push(0x12);
    out.extend(pkg(items));
    out
}

/// A DSDT holding `\_S5`, `\_S3` for a guest that may `sleep`, and `Scope (\_SB) { COM1 PCI0 }`.
fn dsdt(high: Option<HighWindow>, sleep: bool) -> Vec<u8> {
    let mut body = sleep_state("_S5_", SLP_TYP_S5);
    if sleep {
        body.extend(sleep_state("_S3_", SLP_TYP_S3));
    }
    let mut scope = vec![ROOT];
    scope.extend(name_seg("_SB_"));
    scope.extend(com1());
    scope.extend(pci0(high));
    body.push(SCOPE);
    body.extend(pkg(scope));
    table(*b"DSDT", 2, *b"SIMEEX86", &body)
}

/// The FADT, 276 bytes (ACPI 6.5 table 5.9 up to the sleep registers), pointing at the FACS and
/// DSDT at `facs` and `dsdt`.
fn fadt(facs: u64, dsdt: u64, sleep: bool) -> Vec<u8> {
    let mut b = vec![0u8; 240]; // the body: offsets below are the table's, less the 36-byte header
    let put16 = |b: &mut Vec<u8>, at: usize, v: u16| b[at - 36..at - 34].copy_from_slice(&v.to_le_bytes());
    let put32 = |b: &mut Vec<u8>, at: usize, v: u32| b[at - 36..at - 32].copy_from_slice(&v.to_le_bytes());
    let put64 = |b: &mut Vec<u8>, at: usize, v: u64| b[at - 36..at - 28].copy_from_slice(&v.to_le_bytes());
    let put_gas = |b: &mut Vec<u8>, at: usize, g: [u8; 12]| b[at - 36..at - 24].copy_from_slice(&g);
    put32(&mut b, 36, facs as u32); // FIRMWARE_CTRL (the 64-bit field below is the one that counts)
    put32(&mut b, 40, dsdt as u32);
    // The preferred PM profile stays 0: unspecified.
    put16(&mut b, 46, u16::from(SCI_IRQ));
    // SMI_CMD, ACPI_ENABLE and ACPI_DISABLE stay zero: no SMM, ACPI is always on (the kernel
    // sees SCI_EN set in PM1a control).
    put32(&mut b, 56, u32::from(PM1A_EVT));
    put32(&mut b, 64, u32::from(PM1A_CNT));
    put32(&mut b, 76, u32::from(PM_TMR));
    b[88 - 36] = 4; // PM1_EVT_LEN: status and enable, two bytes each
    b[89 - 36] = 2; // PM1_CNT_LEN
    b[91 - 36] = 4; // PM_TMR_LEN
    put16(&mut b, 96, 0x0fff); // P_LVL2_LAT, P_LVL3_LAT above 100: no C2, no C3
    put16(&mut b, 98, 0x0fff);
    if sleep {
        b[106 - 36] = MDAY_ALARM;
        b[107 - 36] = MONTH_ALARM;
    }
    // IAPC_BOOT_ARCH: bit 0 legacy devices (PIC, PIT, CMOS RTC), bit 2 no VGA.
    put16(&mut b, 109, 0b101);
    // Flags: WBINVD, PROC_C1, PWR_BUTTON and SLP_BUTTON (no fixed-feature buttons), FIX_RTC,
    // RESET_REG_SUP.
    put32(&mut b, 112, (1 << 0) | (1 << 2) | (1 << 4) | (1 << 5) | (1 << 6) | (1 << 10));
    put_gas(&mut b, 116, io_gas(8, RESET_PORT));
    b[128 - 36] = RESET_VALUE;
    b[131 - 36] = 5; // FADT minor version: ACPI 6.5
    put64(&mut b, 132, facs);
    put64(&mut b, 140, dsdt);
    put_gas(&mut b, 148, io_gas(32, PM1A_EVT));
    put_gas(&mut b, 172, io_gas(16, PM1A_CNT));
    put_gas(&mut b, 208, io_gas(32, PM_TMR));
    table(*b"FACP", 6, *b"SIMEEX86", &b)
}

/// The MADT: the local APIC window, one enabled local APIC per CPU, the IOAPIC, ISA IRQ 0 on
/// GSI 2 (the PIT's wire goes to the IOAPIC's input 2), the SCI as a level, active-high input,
/// and the NMI on every CPU's LINT1.
fn madt(cpus: u32) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&(LAPIC_BASE as u32).to_le_bytes());
    b.extend_from_slice(&1u32.to_le_bytes()); // flags: PCAT_COMPAT, dual 8259 present
    for id in 0..cpus as u8 {
        // Processor Local APIC: type 0, length 8, ACPI processor UID, APIC ID, flags (enabled).
        b.extend_from_slice(&[0, 8, id, id, 1, 0, 0, 0]);
    }
    // I/O APIC: type 1, length 12, ID, reserved, address, GSI base.
    b.extend_from_slice(&[1, 12, IOAPIC_ID, 0]);
    b.extend_from_slice(&(IOAPIC_BASE as u32).to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    // Interrupt source overrides: type 2, length 10, bus 0 (ISA), source IRQ, GSI, flags.
    let mut iso = |irq: u8, gsi: u32, flags: u16| {
        b.extend_from_slice(&[2, 10, 0, irq]);
        b.extend_from_slice(&gsi.to_le_bytes());
        b.extend_from_slice(&flags.to_le_bytes());
    };
    iso(0, 2, 0); // bus defaults: edge, active high
    iso(SCI_IRQ, u32::from(SCI_IRQ), 0b1101); // level (bits 2-3 = 3), active high (bits 0-1 = 1)
    // Local APIC NMI: type 4, length 6, processor 0xff (all), flags, LINT 1.
    b.extend_from_slice(&[4, 6, 0xff, 0, 0, 1]);
    table(*b"APIC", 6, *b"SIMEEX86", &b)
}

/// The HPET description table: one block of [`HPET_TIMERS`] 64-bit-capable comparators at
/// [`HPET_BASE`].
fn hpet() -> Vec<u8> {
    // Event timer block ID: hardware revision 1, comparators - 1 in bits 8..13, 64-bit counter
    // (bit 13), legacy replacement capable (bit 15), PCI vendor 0x8086.
    let id = 1u32 | (u32::from(HPET_TIMERS - 1) << 8) | (1 << 13) | (1 << 15) | (0x8086 << 16);
    let mut b = Vec::new();
    b.extend_from_slice(&id.to_le_bytes());
    b.extend_from_slice(&gas(0, 64, HPET_BASE));
    b.push(0); // HPET number
    b.extend_from_slice(&0x80u16.to_le_bytes()); // minimum clock tick in periodic mode, in ticks
    b.push(0); // page protection: none
    table(*b"HPET", 1, *b"SIMEEX86", &b)
}

/// The RSDP, 36 bytes: the signature, the 20-byte checksum, the OEM ID, revision 2, no RSDT, the
/// length, the XSDT's address and the checksum over all 36 bytes.
fn rsdp(xsdt: u64) -> Vec<u8> {
    let mut r = vec![0u8; 36];
    r[0..8].copy_from_slice(b"RSD PTR ");
    r[9..15].copy_from_slice(b"SIMEE ");
    r[15] = 2;
    r[20..24].copy_from_slice(&36u32.to_le_bytes());
    r[24..32].copy_from_slice(&xsdt.to_le_bytes());
    let sum = |b: &[u8]| b.iter().fold(0u8, |a, &x| a.wrapping_add(x));
    r[8] = 0u8.wrapping_sub(sum(&r[..20]));
    r[32] = 0u8.wrapping_sub(sum(&r));
    r
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn align_up(v: usize, to: usize) -> usize {
    v.div_ceil(to) * to
}

/// Builds the tables for `config`, placed from `base` (16-aligned; [`ACPI_ADDR`] on the board).
/// Order in the image: RSDP, XSDT, FACS, DSDT, FADT, MADT, HPET, then the extra tables, each
/// 16-aligned (the FACS 64-aligned, as the specification asks).
pub fn build(config: &AcpiConfig, base: u64) -> Result<AcpiImage, AcpiError> {
    if !(1..=MAX_CPUS).contains(&config.cpus) {
        return Err(AcpiError::Cpus(config.cpus));
    }
    for t in &config.extra {
        if t.len() < 36 || le32(t, 4) as usize != t.len() {
            return Err(AcpiError::Extra(t.len()));
        }
    }
    let n_tables = 3 + config.extra.len(); // FADT, MADT, HPET and the extras
    let xsdt_len = 36 + 8 * n_tables;

    // Addresses first (the FADT and XSDT name them), then the bytes.
    let rsdp_at = 0usize;
    let xsdt_at = align_up(rsdp_at + 36, 16);
    let facs_at = align_up(xsdt_at + xsdt_len, 64);
    let dsdt_t = dsdt(config.high, config.sleep);
    let dsdt_at = align_up(facs_at + 64, 16);
    let fadt_at = align_up(dsdt_at + dsdt_t.len(), 16);
    let fadt_t = fadt(base + facs_at as u64, base + dsdt_at as u64, config.sleep);
    let madt_at = align_up(fadt_at + fadt_t.len(), 16);
    let madt_t = madt(config.cpus);
    let hpet_at = align_up(madt_at + madt_t.len(), 16);
    let hpet_t = hpet();
    let mut at = align_up(hpet_at + hpet_t.len(), 16);
    let mut extras = Vec::new();
    for t in &config.extra {
        extras.push((at, t));
        at = align_up(at + t.len(), 16);
    }

    let mut bytes = vec![0u8; at];
    let mut put = |off: usize, t: &[u8]| bytes[off..off + t.len()].copy_from_slice(t);
    put(rsdp_at, &rsdp(base + xsdt_at as u64));
    let mut ptrs = vec![fadt_at, madt_at, hpet_at];
    ptrs.extend(extras.iter().map(|e| e.0));
    let body: Vec<u8> = ptrs.iter().flat_map(|p| (base + *p as u64).to_le_bytes()).collect();
    put(xsdt_at, &table(*b"XSDT", 1, *b"SIMEEX86", &body));
    put(facs_at, &facs());
    put(dsdt_at, &dsdt_t);
    put(fadt_at, &fadt_t);
    put(madt_at, &madt_t);
    put(hpet_at, &hpet_t);
    for (off, t) in extras {
        put(off, t);
    }
    Ok(AcpiImage { base, bytes, rsdp: base })
}

/// The tables at the board's [`ACPI_ADDR`].
pub fn build_for_board(config: &AcpiConfig) -> Result<AcpiImage, AcpiError> {
    let img = build(config, ACPI_ADDR)?;
    if ACPI_ADDR + img.bytes.len() as u64 > 0x10_0000 {
        return Err(AcpiError::TooBig(img.bytes.len()));
    }
    Ok(img)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acpi::BYTE_PREFIX;

    fn sum(b: &[u8]) -> u8 {
        b.iter().fold(0u8, |a, &x| a.wrapping_add(x))
    }

    fn le64(b: &[u8], at: usize) -> u64 {
        u64::from_le_bytes(b[at..at + 8].try_into().unwrap_or_default())
    }

    /// The table at guest address `addr`, found by its length field.
    fn at(img: &AcpiImage, addr: u64) -> &[u8] {
        let off = (addr - img.base) as usize;
        let len = le32(&img.bytes, off + 4) as usize;
        &img.bytes[off..off + len]
    }

    fn image(cpus: u32, extra: Vec<Vec<u8>>) -> AcpiImage {
        build_for_board(&AcpiConfig { cpus, high: None, sleep: false, extra }).expect("build")
    }

    /// Every table listed by the XSDT, by signature.
    fn listed(img: &AcpiImage) -> Vec<([u8; 4], u64)> {
        let xsdt = at(img, le64(&img.bytes, 24));
        assert_eq!(&xsdt[0..4], b"XSDT");
        xsdt[36..]
            .chunks(8)
            .map(|p| {
                let a = u64::from_le_bytes(p.try_into().unwrap_or_default());
                (at(img, a)[0..4].try_into().unwrap_or_default(), a)
            })
            .collect()
    }

    #[test]
    fn the_rsdp_is_valid_and_points_at_the_xsdt() {
        let img = image(2, vec![]);
        let r = &img.bytes[..36];
        assert_eq!(&r[0..8], b"RSD PTR ");
        assert_eq!(sum(&r[..20]), 0, "first checksum");
        assert_eq!(sum(r), 0, "extended checksum");
        assert_eq!((r[15], le32(r, 20), le32(r, 16)), (2, 36, 0), "revision 2, length, no RSDT");
        assert_eq!(img.rsdp, ACPI_ADDR);
        assert_eq!(img.rsdp % 16, 0);
        assert_eq!(&at(&img, le64(r, 24))[0..4], b"XSDT");
    }

    #[test]
    fn every_table_checksums_and_is_aligned() {
        let img = image(4, vec![crate::acpi::fixed_goldfish_pipe_ssdt(0xfed8_0000, 0x2000, 20)]);
        let tables = listed(&img);
        let sigs: Vec<_> = tables.iter().map(|t| t.0).collect();
        assert_eq!(sigs, [*b"FACP", *b"APIC", *b"HPET", *b"SSDT"]);
        for (sig, addr) in &tables {
            let t = at(&img, *addr);
            assert_eq!(sum(t), 0, "{}", String::from_utf8_lossy(sig));
            assert_eq!(addr % 16, 0);
        }
        let xsdt = at(&img, le64(&img.bytes, 24));
        assert_eq!(sum(xsdt), 0);
        assert!(img.bytes.len() as u64 + ACPI_ADDR <= 0x10_0000, "fits the BIOS area");
    }

    #[test]
    fn the_fadt_names_the_facs_dsdt_and_ports() {
        let img = image(1, vec![]);
        let (_, a) = listed(&img)[0];
        let f = at(&img, a);
        assert_eq!((f.len(), f[8]), (276, 6), "ACPI 6.x length and revision");
        let facs = le64(f, 132);
        let dsdt = le64(f, 140);
        assert_eq!(le32(f, 36) as u64, facs);
        assert_eq!(le32(f, 40) as u64, dsdt);
        assert_eq!(facs % 64, 0);
        let facs_t = &img.bytes[(facs - img.base) as usize..][..64];
        assert_eq!((&facs_t[0..4], le32(facs_t, 4)), (&b"FACS"[..], 64));
        assert_eq!(&at(&img, dsdt)[0..4], b"DSDT");
        assert_eq!(le32(f, 56), 0x600);
        assert_eq!(le32(f, 64), 0x604);
        assert_eq!(le32(f, 76), 0x608);
        assert_eq!((f[88], f[89], f[91]), (4, 2, 4));
        assert_eq!(u16::from_le_bytes([f[46], f[47]]), 9, "SCI");
        // The extended copies of the ports: a port-I/O GAS each.
        assert_eq!(&f[148..152], &[1, 32, 0, 3]);
        assert_eq!(le64(f, 152), 0x600);
        assert_eq!(le64(f, 176), 0x604);
        assert_eq!(le64(f, 212), 0x608);
        // The reset register: port 0xcf9, value 6, supported (flag bit 10).
        assert_eq!((f[116], f[117], le64(f, 120), f[128]), (1, 8, 0xcf9, 6));
        assert_ne!(le32(f, 112) & (1 << 10), 0);
        // Hardware-reduced is not set: the PM1 blocks above are real.
        assert_eq!(le32(f, 112) & (1 << 20), 0);
    }

    #[test]
    fn only_a_guest_that_may_sleep_is_told_of_s3() {
        let s3 = [&[NAME, ROOT][..], b"_S3_", &[0x12, 7, 4, BYTE_PREFIX, 1, 0, 0, 0]].concat();
        for sleep in [false, true] {
            let offered = dsdt(None, sleep).windows(s3.len()).any(|w| w == s3);
            let alarm = fadt(0, 0, sleep)[106..109].to_vec();
            assert_eq!((offered, alarm), (sleep, if sleep { vec![MDAY_ALARM, MONTH_ALARM, 0] } else { vec![0; 3] }));
        }
    }

    #[test]
    fn the_dsdt_defines_s5() {
        let img = image(1, vec![]);
        let (_, a) = listed(&img)[0];
        let d = at(&img, le64(at(&img, a), 140));
        // Name(\_S5_, Package(4) {5, 0, 0, 0}) first, then Scope(\_SB_) holding COM1.
        let s5 = [&[NAME, ROOT][..], b"_S5_", &[0x12, 7, 4, BYTE_PREFIX, 5, 0, 0, 0]].concat();
        assert_eq!(&d[36..36 + s5.len()], s5);
    }

    /// Decodes a `PkgLength` at the start of `b`: (value, bytes it takes).
    fn pkg_len(b: &[u8]) -> (usize, usize) {
        let extra = (b[0] >> 6) as usize;
        if extra == 0 {
            return ((b[0] & 0x3f) as usize, 1);
        }
        let v = b[1..=extra].iter().enumerate().fold((b[0] & 0x0f) as usize, |v, (i, &x)| v | (x as usize) << (4 + 8 * i));
        (v, extra + 1)
    }

    #[test]
    fn the_dsdt_describes_com1() {
        let img = image(1, vec![]);
        let (_, a) = listed(&img)[0];
        let d = at(&img, le64(at(&img, a), 140));
        assert_eq!(d.iter().fold(0u8, |a, &b| a.wrapping_add(b)), 0, "checksum");
        // The scope after \_S5_ spans the rest of the table and names \_SB_.
        let scope = 36 + 2 + 4 + 8;
        assert_eq!(d[scope], SCOPE);
        let (len, w) = pkg_len(&d[scope + 1..]);
        assert_eq!(scope + 1 + len, d.len());
        assert_eq!(&d[scope + 1 + w..scope + 1 + w + 5], b"\\_SB_");
        // Device (COM1): ExtOp DeviceOp, PkgLength, "COM1", then the three objects.
        let dev = scope + 1 + w + 5;
        assert_eq!(&d[dev..dev + 2], [0x5b, 0x82]);
        let (dlen, dw) = pkg_len(&d[dev + 2..]);
        let body = &d[dev + 2 + dw..dev + 2 + dlen];
        // Name(_HID, EisaId("PNP0501")), Name(_UID, 1), Name(_CRS, Buffer(13) {...}); the
        // buffer is IO(Decode16, 0x3f8, 0x3f8, 0, 8), IRQNoFlags {4} and the end tag, the
        // resources QEMU's COM1 declares, and stock's `_CRS` byte for byte.
        let want = [
            &b"COM1"[..],
            &[0x08],
            b"_HID",
            &[0x0c, 0x41, 0xd0, 0x05, 0x01],
            &[0x08],
            b"_UID",
            &[0x0a, 0x01],
            &[0x08],
            b"_CRS",
            &[0x11, 0x10, 0x0a, 0x0d],
            &[0x47, 0x01, 0xf8, 0x03, 0xf8, 0x03, 0x00, 0x08, 0x22, 0x10, 0x00, 0x79, 0x00],
        ]
        .concat();
        assert_eq!(body, want);
    }

    #[test]
    fn the_dsdt_describes_the_pci_root_bridge_and_routes_every_intx_pin() {
        let img = image(1, vec![]);
        let (_, a) = listed(&img)[0];
        let d = at(&img, le64(at(&img, a), 140));
        assert_eq!(d.iter().fold(0u8, |a, &b| a.wrapping_add(b)), 0, "checksum");
        // Device (PCI0): ExtOp DeviceOp, PkgLength, "PCI0", ... It is the last thing in the
        // table, so its package ends where the table does.
        let at_name = d.windows(4).position(|w| w == b"PCI0").expect("PCI0 in the DSDT");
        let w =
            (1..=3).find(|&w| d[at_name - w - 2..at_name - w] == [0x5b, 0x82] && pkg_len(&d[at_name - w..]).1 == w).expect("a PkgLength");
        assert_eq!(at_name - w + pkg_len(&d[at_name - w..]).0, d.len());
        let body = &d[at_name..];
        let has = |needle: &[u8]| body.windows(needle.len()).any(|x| x == needle);
        // _HID EisaId("PNP0A03"), then _ADR, _UID and _BBN of zero.
        assert!(has(&[b'_', b'H', b'I', b'D', 0x0c, 0x41, 0xd0, 0x0a, 0x03]));
        for n in [b"_ADR", b"_UID", b"_BBN"] {
            assert!(has(&[&[NAME][..], n, &[ZERO]].concat()));
        }
        // _CRS: buses 0..=255, the config ports, I/O either side of them, and the BAR window.
        assert!(has(&[0x88, 13, 0, 2, 0x0c, 0, 0, 0, 0, 0, 0xff, 0, 0, 0, 0, 1]));
        assert!(has(&[0x47, 0x01, 0xf8, 0x0c, 0xf8, 0x0c, 0x01, 0x08]));
        assert!(has(&[0x88, 13, 0, 1, 0x0c, 3, 0, 0, 0, 0, 0xf7, 0x0c, 0, 0, 0xf8, 0x0c]));
        assert!(has(&[0x88, 13, 0, 1, 0x0c, 3, 0, 0, 0, 0x0d, 0xff, 0xff, 0, 0, 0x00, 0xf3]));
        let mut mem = vec![0x87, 23, 0, 0, 0x0c, 0x01];
        for v in [0u32, 0x8000_0000, 0xfebf_ffff, 0, 0x7ec0_0000] {
            mem.extend(v.to_le_bytes());
        }
        assert!(has(&mem));
        // _PRT: a package of 128 packages, one per (slot, pin), each {slot << 16 | 0xffff, pin, 0, gsi}.
        let prt = body.windows(4).position(|w| w == b"_PRT").expect("_PRT");
        let p = &body[prt + 4..];
        assert_eq!(p[0], 0x12);
        let (plen, pw) = pkg_len(&p[1..]);
        assert_eq!(1 + plen, p.len(), "the _PRT package ends the device");
        assert_eq!(p[1 + pw], 128, "NumElements");
        let mut e = &p[1 + pw + 1..];
        for slot in 0..32u8 {
            for pin in 0..4u8 {
                let want_pin = if pin == 0 { vec![ZERO] } else { vec![BYTE_PREFIX, pin] };
                let gsi = 16 + ((u32::from(pin) + u32::from(slot)).wrapping_sub(1) & 3);
                let want = [
                    &[0x12, 14 + u8::from(pin != 0), 4, 0x0c][..],
                    &(u32::from(slot) << 16 | 0xffff).to_le_bytes(),
                    &want_pin,
                    &[ZERO, 0x0c],
                    &gsi.to_le_bytes(),
                ]
                .concat();
                assert_eq!(&e[..want.len()], want, "slot {slot} pin {pin}");
                e = &e[want.len()..];
            }
        }
        assert!(e.is_empty());
    }

    #[test]
    fn a_high_window_is_one_more_memory_range_of_the_root_bridge() {
        let dsdt_of = |high| {
            let img = build_for_board(&AcpiConfig { cpus: 1, high, sleep: false, extra: vec![] }).expect("tables");
            let (_, a) = listed(&img)[0];
            at(&img, le64(at(&img, a), 140)).to_vec()
        };
        let mut range = vec![0x8a, 43, 0, 0, 0x0c, 0x03];
        for v in [0u64, 0x2_0000_0000, 0x7_ffff_ffff, 0, 0x6_0000_0000] {
            range.extend(v.to_le_bytes());
        }
        let has = |d: &[u8]| d.windows(range.len()).any(|x| x == range);
        let with = dsdt_of(Some(HighWindow { gpu: 0x2_0000_0000, area: 0x4_0000_0000 }));
        assert!(has(&with));
        assert_eq!(sum(&with), 0);
        // The end tag follows the range, and the lengths around it grew with it.
        let at_range = with.windows(range.len()).position(|x| x == range).expect("range");
        assert_eq!(with[at_range + range.len()..][..2], [0x79, 0x00]);
        assert!(!dsdt_of(None).windows(2).any(|x| x == [0x8a, 43]));
    }

    #[test]
    fn the_madt_has_one_local_apic_per_cpu() {
        for cpus in [1u32, 4, MAX_CPUS] {
            let img = image(cpus, vec![]);
            let (_, a) = listed(&img)[1];
            let m = at(&img, a);
            assert_eq!(&m[0..4], b"APIC");
            assert_eq!(le32(m, 36), 0xfee0_0000);
            assert_eq!(le32(m, 40), 1, "PCAT_COMPAT");
            // Walk the entries by their lengths.
            let (mut lapics, mut ioapics, mut overrides, mut nmis) = (vec![], 0, vec![], 0);
            let mut p = 44;
            while p < m.len() {
                let (ty, len) = (m[p], m[p + 1] as usize);
                match ty {
                    0 => {
                        assert_eq!((len, m[p + 4]), (8, 1), "enabled");
                        lapics.push((m[p + 2], m[p + 3]));
                    }
                    1 => {
                        ioapics += 1;
                        assert_eq!((len, le32(m, p + 4), le32(m, p + 8)), (12, 0xfec0_0000, 0));
                    }
                    2 => overrides.push((m[p + 3], le32(m, p + 4), u16::from_le_bytes([m[p + 8], m[p + 9]]))),
                    4 => nmis += 1,
                    other => panic!("unexpected entry type {other}"),
                }
                assert!(len >= 6);
                p += len;
            }
            assert_eq!(p, m.len(), "entries tile the table");
            let ids: Vec<u8> = (0..cpus as u8).collect();
            assert_eq!(lapics, ids.iter().map(|&i| (i, i)).collect::<Vec<_>>());
            assert_eq!((ioapics, nmis), (1, 1));
            assert_eq!(overrides, [(0, 2, 0), (9, 9, 0b1101)]);
        }
    }

    #[test]
    fn the_hpet_table_describes_the_block() {
        let img = image(1, vec![]);
        let (_, a) = listed(&img)[2];
        let h = at(&img, a);
        assert_eq!((h.len(), &h[0..4]), (56, &b"HPET"[..]));
        let id = le32(h, 36);
        assert_eq!((id >> 16, (id >> 8) & 0x1f, id & 0xff), (0x8086, 2, 1), "vendor, comparators - 1, revision");
        assert_ne!(id & (1 << 13), 0, "64-bit counter");
        assert_eq!((h[40], h[41], le64(h, 44)), (0, 64, 0xfed0_0000), "memory GAS at the HPET window");
    }

    #[test]
    fn bad_inputs_are_errors() {
        for cpus in [0, MAX_CPUS + 1] {
            assert_eq!(build_for_board(&AcpiConfig { cpus, high: None, sleep: false, extra: vec![] }), Err(AcpiError::Cpus(cpus)));
        }
        let ssdt = crate::acpi::fixed_goldfish_pipe_ssdt(0xfed8_0000, 0x2000, 20);
        assert!(
            build_for_board(&AcpiConfig { cpus: 1, high: None, sleep: false, extra: vec![ssdt.clone()] }).is_ok(),
            "a length that isn't a multiple of 4"
        );
        for t in [vec![], vec![0; 35], ssdt[..ssdt.len() - 1].to_vec()] {
            let len = t.len();
            assert_eq!(build_for_board(&AcpiConfig { cpus: 1, high: None, sleep: false, extra: vec![t] }), Err(AcpiError::Extra(len)));
        }
    }

    #[test]
    fn the_image_does_not_depend_on_its_base_but_for_pointers() {
        let a = build(&AcpiConfig { cpus: 2, high: None, sleep: false, extra: vec![] }, 0xe_0000).expect("a");
        let b = build(&AcpiConfig { cpus: 2, high: None, sleep: false, extra: vec![] }, 0xf_0000).expect("b");
        assert_eq!(a.bytes.len(), b.bytes.len());
        assert_ne!(a.bytes, b.bytes);
        assert_eq!(&at(&b, le64(&b.bytes, 24))[0..4], b"XSDT");
    }

    #[test]
    fn tables_that_overflow_the_bios_area_are_refused() {
        let mut big = crate::acpi::fixed_goldfish_pipe_ssdt(0xfed8_0000, 0x2000, 20);
        big.resize(0x2_0000, 0);
        big[4..8].copy_from_slice(&0x2_0000u32.to_le_bytes());
        let cfg = AcpiConfig { cpus: 1, high: None, sleep: false, extra: vec![big] };
        assert!(matches!(build_for_board(&cfg), Err(AcpiError::TooBig(_))));
    }
}
