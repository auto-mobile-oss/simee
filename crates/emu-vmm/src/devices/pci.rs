//! PCI config space and the two host bridges that reach it on bus 0.
//!
//! - [`PciHost`]: arm64's PCIe host (ECAM, "pci-host-ecam-generic"). BARs are assigned by us and
//!   the guest keeps them (`linux,pci-probe-only`), so BAR-backed MMIO sits at fixed addresses on
//!   the ordinary bus and RAM-like BARs are mapped once at boot.
//! - [`PciBus`]: x86's type 1 config mechanism (an address register at `0xcf8`, data at
//!   `0xcfc`), with the functions stock's `pc` board has at fixed slots: the i440FX host bridge at
//!   00:00.0, the PIIX3 ISA bridge at 00:01.0, and whatever the machine adds (virtio-pci at
//!   00:03.0 onwards). The VMM assigns BARs before boot and the guest keeps them.
//!
//! Only what's needed for config cycles is modeled: IDs, command/status, class, BAR sizing, a
//! capability list and the writable bytes a function declares.
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use crate::bus::{MmioDevice, le_value, set_le};

#[derive(Clone, Copy, Debug)]
pub enum BarKind {
    Mem32,
    /// 64-bit, prefetchable; occupies two BAR registers.
    Mem64Prefetch,
}

#[derive(Clone, Copy, Debug)]
pub struct Bar {
    pub kind: BarKind,
    pub addr: u64,
    pub size: u64,
}

#[derive(Clone, Debug)]
pub struct PciFunction {
    pub vendor: u16,
    pub device: u16,
    /// class << 16 | subclass << 8 | prog-if
    pub class: u32,
    /// Up to 6 BAR registers; a 64-bit BAR at index i also uses i + 1.
    pub bars: Vec<(usize, Bar)>,
}

struct FnState {
    f: PciFunction,
    command: u16,
    /// Current BAR register values (what the guest wrote, masked by size).
    bar_regs: [u32; 6],
    /// Size masks per BAR register (0 for unused registers).
    bar_masks: [u32; 6],
    bar_flags: [u32; 6],
    /// Interrupt pin (1 = INTA; 0: none) and subsystem IDs, for a function on [`PciHost`].
    irq_pin: u8,
    subsystem: (u16, u16),
}

impl FnState {
    fn new(f: PciFunction) -> FnState {
        let (mut regs, mut masks, mut flags) = ([0u32; 6], [0u32; 6], [0u32; 6]);
        for &(i, b) in &f.bars {
            match b.kind {
                BarKind::Mem32 => {
                    regs[i] = b.addr as u32;
                    masks[i] = !(b.size as u32 - 1);
                    flags[i] = 0;
                }
                BarKind::Mem64Prefetch => {
                    let mask = !(b.size - 1);
                    regs[i] = b.addr as u32;
                    regs[i + 1] = (b.addr >> 32) as u32;
                    masks[i] = mask as u32;
                    masks[i + 1] = (mask >> 32) as u32;
                    flags[i] = 0b1100; // 64-bit, prefetchable
                }
            }
        }
        let subsystem = (f.vendor, f.device);
        FnState { f, command: 0, bar_regs: regs, bar_masks: masks, bar_flags: flags, irq_pin: 0, subsystem }
    }

    fn read(&self, reg: usize) -> u32 {
        match reg {
            0x00 => u32::from(self.f.vendor) | (u32::from(self.f.device) << 16),
            0x04 => u32::from(self.command) | (0x0010 << 16), // status: capabilities list off, ok
            0x08 => self.f.class << 8 | 0x01,                 // revision 1
            0x0c => 0,                                        // header type 0, single function
            0x10..=0x24 => {
                let i = (reg - 0x10) / 4;
                (self.bar_regs[i] & self.bar_masks[i]) | self.bar_flags[i]
            }
            0x2c => u32::from(self.subsystem.0) | (u32::from(self.subsystem.1) << 16),
            // No interrupt pin, or the pin; the line is the device tree's business on arm64.
            0x3c if self.irq_pin == 0 => 0x0000_00ff,
            0x3c => u32::from(self.irq_pin) << 8,
            _ => 0,
        }
    }

    /// A config write of `data` (1, 2 or 4 bytes) at `reg`, merged into its 32-bit word.
    fn write_bytes(&mut self, reg: usize, data: &[u8]) {
        let v = le_value(data) as u32;
        if data.len() >= 4 {
            self.write(reg & !3, v);
        } else {
            let shift = (reg & 3) * 8;
            let mask = ((1u32 << (data.len() * 8)) - 1) << shift;
            let old = self.read(reg & !3);
            self.write(reg & !3, (old & !mask) | ((v << shift) & mask));
        }
    }

    /// The guest-physical address BAR `i` decodes now (both halves of a 64-bit BAR).
    fn bar_addr(&self, i: usize) -> u64 {
        let lo = u64::from(self.bar_regs[i] & self.bar_masks[i]);
        let wide = self.f.bars.iter().any(|&(j, b)| j == i && matches!(b.kind, BarKind::Mem64Prefetch));
        let hi = if wide && i + 1 < 6 { u64::from(self.bar_regs[i + 1] & self.bar_masks[i + 1]) } else { 0 };
        lo | (hi << 32)
    }

    fn write(&mut self, reg: usize, v: u32) {
        match reg {
            0x04 => self.command = v as u16,
            0x10..=0x24 => {
                let i = (reg - 0x10) / 4;
                if self.bar_masks[i] != 0 {
                    self.bar_regs[i] = v;
                }
            }
            _ => {}
        }
    }
}

/// The ECAM window: 1 MiB per bus, 32 KiB per device, 4 KiB per function.
pub struct PciHost {
    /// Device number and function, on bus 0, function 0.
    fns: Mutex<Vec<(u64, FnState)>>,
}

/// A function on [`PciHost`] at a fixed device number, with its interrupt pin (1 = INTA; 0: none,
/// which the device tree's interrupt-map routes) and subsystem IDs (None: its own IDs).
pub struct Placed {
    pub dev: u8,
    pub function: PciFunction,
    pub irq_pin: u8,
    pub subsystem: Option<(u16, u16)>,
}

impl PciHost {
    /// Devices land at 00:01.0, 00:02.0, ... in order, with no interrupt pin.
    pub fn new(functions: Vec<PciFunction>) -> Arc<PciHost> {
        PciHost::placed(
            functions
                .into_iter()
                .enumerate()
                .map(|(i, function)| Placed { dev: i as u8 + 1, function, irq_pin: 0, subsystem: None })
                .collect(),
        )
    }

    /// Each function at its own device number.
    pub fn placed(functions: Vec<Placed>) -> Arc<PciHost> {
        let fns = functions
            .into_iter()
            .map(|p| {
                let mut f = FnState::new(p.function);
                f.irq_pin = p.irq_pin;
                if let Some(s) = p.subsystem {
                    f.subsystem = s;
                }
                (u64::from(p.dev), f)
            })
            .collect();
        Arc::new(PciHost { fns: Mutex::new(fns) })
    }

    fn locate(offset: u64) -> (u64, u64, u64, usize) {
        let bus = offset >> 20;
        let dev = (offset >> 15) & 0x1f;
        let func = (offset >> 12) & 0x7;
        (bus, dev, func, (offset & 0xfff) as usize)
    }
}

impl MmioDevice for PciHost {
    fn read(&self, offset: u64, data: &mut [u8]) {
        let (bus, dev, func, reg) = Self::locate(offset);
        let fns = self.fns.lock().unwrap_or_else(|e| e.into_inner());
        let v = match fns.iter().find(|(d, _)| (bus, func) == (0, 0) && *d == dev) {
            Some((_, f)) => u64::from(f.read(reg & !3) >> ((reg & 3) * 8)),
            None => u64::MAX, // no device: all ones
        };
        set_le(data, v);
    }

    fn write(&self, offset: u64, data: &[u8]) {
        let (bus, dev, func, reg) = Self::locate(offset);
        let mut fns = self.fns.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, f)) = fns.iter_mut().find(|(d, _)| (bus, func) == (0, 0) && *d == dev) {
            // Sub-word writes (the command register is written as u16) merge into the word.
            f.write_bytes(reg, data);
        }
    }
}

/// One function's config space on its own, for a transport that delivers config cycles itself
/// (vfio-user: the frontend forwards every config read and write).
pub struct ConfigSpace {
    f: FnState,
    /// Interrupt pin (1 = INTA; 0: none) and the line the guest writes there.
    irq_pin: u8,
    irq_line: u8,
    revision: u8,
    /// Bit 7: multi-function (the guest probes functions 1-7 too).
    header_type: u8,
    /// Subsystem vendor and device.
    subsystem: (u16, u16),
    /// Bytes 0x40..0x100 (capabilities, device-specific registers), their power-on values, and
    /// which bits of each the guest may write.
    ext: [u8; EXT_LEN],
    ext_init: [u8; EXT_LEN],
    ext_wmask: [u8; EXT_LEN],
    /// The first capability (0: none), the last one (to chain the next), where the next goes.
    cap_ptr: u8,
    last_cap: usize,
    cap_end: usize,
}

/// Capabilities pointer.
const REG_CAP_PTR: usize = 0x34;
/// Interrupt line and pin.
const REG_INTERRUPT: usize = 0x3c;
/// Where the header ends and capabilities and device registers start.
const EXT_START: usize = 0x40;
const EXT_LEN: usize = 0x100 - EXT_START;

impl ConfigSpace {
    pub fn new(f: PciFunction) -> ConfigSpace {
        let subsystem = (f.vendor, f.device);
        ConfigSpace {
            f: FnState::new(f),
            irq_pin: 0,
            irq_line: 0xff,
            revision: 1,
            header_type: 0,
            subsystem,
            ext: [0; EXT_LEN],
            ext_init: [0; EXT_LEN],
            ext_wmask: [0; EXT_LEN],
            cap_ptr: 0,
            last_cap: 0,
            cap_end: EXT_START,
        }
    }

    /// The same, with an interrupt on `pin` (1 = INTA).
    pub fn with_interrupt_pin(f: PciFunction, pin: u8) -> ConfigSpace {
        ConfigSpace { irq_pin: pin, ..ConfigSpace::new(f) }
    }

    /// Revision ID (default 1).
    pub fn with_revision(mut self, revision: u8) -> ConfigSpace {
        self.revision = revision;
        self
    }

    /// Header type (default 0; bit 7 says the device has more functions).
    pub fn with_header_type(mut self, header_type: u8) -> ConfigSpace {
        self.header_type = header_type;
        self
    }

    /// Subsystem vendor and device (default: the function's own IDs).
    pub fn with_subsystem(mut self, vendor: u16, device: u16) -> ConfigSpace {
        self.subsystem = (vendor, device);
        self
    }

    /// Device-specific registers at `offset` (0x40 or above, outside any capability): their
    /// power-on values and the bits the guest may write.
    pub fn with_registers(mut self, offset: usize, values: &[u8], wmask: &[u8]) -> ConfigSpace {
        assert!(offset >= EXT_START && offset + values.len() <= 0x100 && wmask.len() == values.len(), "{offset:#x}");
        let at = offset - EXT_START;
        self.ext_init[at..at + values.len()].copy_from_slice(values);
        self.ext_wmask[at..at + values.len()].copy_from_slice(wmask);
        self.ext = self.ext_init;
        self
    }

    /// Appends capability `id` to the list: `body` is what follows its ID and next pointer, and
    /// `wmask` (as long as `body`) the bits of it the guest may write. Returns its offset.
    pub fn add_capability(&mut self, id: u8, body: &[u8], wmask: &[u8]) -> usize {
        assert_eq!(body.len(), wmask.len());
        let at = self.cap_end;
        let end = at + 2 + body.len();
        assert!(end <= 0x100, "capabilities overflow config space");
        let i = at - EXT_START;
        self.ext_init[i] = id;
        self.ext_init[i + 2..i + 2 + body.len()].copy_from_slice(body);
        self.ext_wmask[i + 2..i + 2 + body.len()].copy_from_slice(wmask);
        if self.cap_ptr == 0 {
            self.cap_ptr = at as u8;
        } else {
            self.ext_init[self.last_cap - EXT_START + 1] = at as u8;
        }
        self.last_cap = at;
        self.cap_end = (end + 3) & !3;
        self.ext = self.ext_init;
        at
    }

    fn word(&self, reg: usize) -> u32 {
        match reg {
            0x08 => self.f.f.class << 8 | u32::from(self.revision),
            0x0c => u32::from(self.header_type) << 16,
            0x2c => u32::from(self.subsystem.0) | (u32::from(self.subsystem.1) << 16),
            REG_CAP_PTR => u32::from(self.cap_ptr),
            REG_INTERRUPT => u32::from(self.irq_line) | (u32::from(self.irq_pin) << 8),
            0x100.. => 0,
            EXT_START.. => {
                let i = reg - EXT_START;
                u32::from_le_bytes([self.ext[i], self.ext[i + 1], self.ext[i + 2], self.ext[i + 3]])
            }
            _ => self.f.read(reg),
        }
    }

    /// Reads `data.len()` bytes at `offset`.
    pub fn read(&self, offset: usize, data: &mut [u8]) {
        for (i, b) in data.iter_mut().enumerate() {
            let at = offset + i;
            *b = (self.word(at & !3) >> ((at & 3) * 8)) as u8;
        }
    }

    /// Writes 1, 2 or 4 bytes at `offset`.
    pub fn write(&mut self, offset: usize, data: &[u8]) {
        if offset >= EXT_START {
            for (i, &b) in data.iter().enumerate() {
                let Some(at) = (offset + i).checked_sub(EXT_START).filter(|&at| at < EXT_LEN) else { continue };
                let m = self.ext_wmask[at];
                self.ext[at] = (self.ext[at] & !m) | (b & m);
            }
            return;
        }
        if offset & !3 == REG_INTERRUPT {
            // Only the line is writable (the guest records the IRQ it routed the pin to).
            if offset == REG_INTERRUPT && !data.is_empty() {
                self.irq_line = data[0];
            }
            return;
        }
        self.f.write_bytes(offset, data);
    }

    /// The address BAR `i` decodes now.
    pub fn bar_addr(&self, i: usize) -> u64 {
        self.f.bar_addr(i)
    }

    /// The command register (bit 1: memory decoding on).
    pub fn command(&self) -> u16 {
        self.f.command
    }

    /// Back to power-on state: BARs unassigned, decoding off.
    pub fn reset(&mut self) {
        self.f = FnState::new(self.f.f.clone());
        self.irq_line = 0xff;
        self.ext = self.ext_init;
    }
}

/// A function's config space as a host bridge reaches it: any offset in the 256-byte space,
/// 1, 2 or 4 bytes. Functions with registers of their own behind config cycles (virtio-pci's
/// MSI-X control) implement it themselves; a plain [`ConfigSpace`] serves through its lock.
pub trait PciConfig: Send + Sync {
    fn config_read(&self, offset: usize, data: &mut [u8]);
    fn config_write(&self, offset: usize, data: &[u8]);
}

impl PciConfig for Mutex<ConfigSpace> {
    fn config_read(&self, offset: usize, data: &mut [u8]) {
        self.lock().unwrap_or_else(|p| p.into_inner()).read(offset, data);
    }

    fn config_write(&self, offset: usize, data: &[u8]) {
        self.lock().unwrap_or_else(|p| p.into_inner()).write(offset, data);
    }
}

/// Intel's PCI vendor ID.
pub const VENDOR_INTEL: u16 = 0x8086;
/// The subsystem IDs QEMU gives every device it emulates (Red Hat / Qumranet, "QEMU").
pub const SUBSYSTEM_QEMU: (u16, u16) = (0x1af4, 0x1100);

/// The i440FX host bridge (8086:1237, class 06:00:00, revision 2) at 00:00.0, as stock's `pc`
/// board presents it. Linux's type 1 probe (`pci_sanity_check`) looks for a host bridge's class.
pub fn i440fx_host_bridge() -> ConfigSpace {
    ConfigSpace::new(PciFunction { vendor: VENDOR_INTEL, device: 0x1237, class: 0x06_00_00, bars: vec![] })
        .with_revision(2)
        .with_subsystem(SUBSYSTEM_QEMU.0, SUBSYSTEM_QEMU.1)
}

/// PIIX3's PIRQA-D route registers: bits 0-3 the ISA IRQ, bit 7 set while a route is disabled.
pub const PIIX3_PIRQ_ROUTES: usize = 0x60;

/// The PIIX3 PCI-to-ISA bridge (8086:7000, class 06:01:00) at 00:01.0, multi-function as on stock
/// (its IDE and ACPI functions aren't modeled: the guest finds nothing at 00:01.1-7). The PIRQ
/// route registers power on disabled; firmware, or the VMM in its place, routes them.
pub fn piix3_isa_bridge() -> ConfigSpace {
    ConfigSpace::new(PciFunction { vendor: VENDOR_INTEL, device: 0x7000, class: 0x06_01_00, bars: vec![] })
        .with_revision(0)
        .with_header_type(0x80)
        .with_subsystem(SUBSYSTEM_QEMU.0, SUBSYSTEM_QEMU.1)
        .with_registers(PIIX3_PIRQ_ROUTES, &[0x80; 4], &[0x8f; 4])
}

/// A function on bus 0: (device, function, config space).
type Slot = (u8, u8, Arc<dyn PciConfig>);

/// Type 1 config address register: enable bit, then bus, device, function, register.
const CONFIG_ENABLE: u32 = 1 << 31;

/// Bus 0 behind x86's type 1 config mechanism: the guest writes a function's address to
/// `0xcf8` and reads or writes its config space through `0xcfc`-`0xcff`.
///
/// The port bus calls [`PciBus::config_address_write`]/[`PciBus::config_address_read`] for
/// 32-bit accesses at `0xcf8` only (narrower accesses there are other registers: `0xcf9` is the
/// reset port) and [`PciBus::config_data_read`]/[`PciBus::config_data_write`] for any access at
/// `0xcfc`-`0xcff`, with the offset from `0xcfc`.
pub struct PciBus {
    address: AtomicU32,
    /// (device, function, config space), at most one per pair.
    fns: RwLock<Vec<Slot>>,
}

impl PciBus {
    /// An empty bus 0.
    pub fn empty() -> PciBus {
        PciBus { address: AtomicU32::new(0), fns: RwLock::new(Vec::new()) }
    }

    /// Stock's `pc` board's bus 0: the i440FX host bridge at 00:00.0 and the PIIX3 ISA bridge
    /// at 00:01.0. The machine adds its own functions with [`PciBus::add`].
    pub fn pc() -> PciBus {
        let bus = PciBus::empty();
        bus.add(0, 0, Arc::new(Mutex::new(i440fx_host_bridge())));
        bus.add(1, 0, Arc::new(Mutex::new(piix3_isa_bridge())));
        bus
    }

    /// Puts `f` at `dev`.`func` on bus 0. Panics on a taken or out-of-range slot: the board is
    /// static. Takes `&self` so a bus already behind the port bus can still be populated before
    /// the guest runs.
    pub fn add(&self, dev: u8, func: u8, f: Arc<dyn PciConfig>) {
        assert!(dev < 32 && func < 8, "no slot {dev:02x}.{func}");
        let mut fns = self.fns.write().unwrap_or_else(|p| p.into_inner());
        assert!(!fns.iter().any(|(d, g, _)| (*d, *g) == (dev, func)), "slot 00:{dev:02x}.{func} is taken");
        fns.push((dev, func, f));
    }

    fn find(&self, dev: u8, func: u8) -> Option<Arc<dyn PciConfig>> {
        let fns = self.fns.read().unwrap_or_else(|p| p.into_inner());
        fns.iter().find(|(d, f, _)| (*d, *f) == (dev, func)).map(|(_, _, c)| c.clone())
    }

    /// The function a config address selects, and the dword-aligned register; `None` with the
    /// enable bit clear, on another bus or at an empty slot.
    fn select(&self, address: u32) -> Option<(Arc<dyn PciConfig>, usize)> {
        if address & CONFIG_ENABLE == 0 || (address >> 16) & 0xff != 0 {
            return None;
        }
        let dev = ((address >> 11) & 0x1f) as u8;
        let func = ((address >> 8) & 0x7) as u8;
        Some((self.find(dev, func)?, (address & 0xfc) as usize))
    }

    /// A 32-bit write to `0xcf8`.
    pub fn config_address_write(&self, v: u32) {
        self.address.store(v & !0x7f00_0003, Ordering::Relaxed);
    }

    /// A 32-bit read of `0xcf8`: the address as written (reserved bits clear).
    pub fn config_address_read(&self) -> u32 {
        self.address.load(Ordering::Relaxed)
    }

    /// A read of `data.len()` bytes at `0xcfc + offset`: all ones where nothing answers.
    pub fn config_data_read(&self, offset: u8, data: &mut [u8]) {
        match self.select(self.address.load(Ordering::Relaxed)) {
            Some((f, reg)) => f.config_read(reg + usize::from(offset & 3), data),
            None => data.fill(0xff),
        }
    }

    /// A write of `data` at `0xcfc + offset`: dropped where nothing answers.
    pub fn config_data_write(&self, offset: u8, data: &[u8]) {
        if let Some((f, reg)) = self.select(self.address.load(Ordering::Relaxed)) {
            f.config_write(reg + usize::from(offset & 3), data);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rd(h: &PciHost, off: u64) -> u32 {
        let mut b = [0u8; 4];
        h.read(off, &mut b);
        u32::from_le_bytes(b)
    }

    fn wr(h: &PciHost, off: u64, v: u32) {
        h.write(off, &v.to_le_bytes());
    }

    #[test]
    fn ids_and_bar_sizing() {
        let h = PciHost::new(vec![PciFunction {
            vendor: 0x607d,
            device: 0xf153,
            class: 0x05_00_00,
            bars: vec![
                (0, Bar { kind: BarKind::Mem32, addr: 0x1000_0000, size: 0x1000 }),
                (1, Bar { kind: BarKind::Mem64Prefetch, addr: 0x8_0000_0000, size: 16 << 30 }),
            ],
        }]);
        let dev1 = 1 << 15;
        assert_eq!(rd(&h, dev1), 0xf153_607d);
        assert_eq!(rd(&h, 0), u32::MAX, "00:00.0 is empty");
        assert_eq!(rd(&h, dev1 + 0x10), 0x1000_0000);
        assert_eq!(rd(&h, dev1 + 0x14), 0x0000_000c, "64-bit prefetchable, low bits of 0x8_0000_0000");
        assert_eq!(rd(&h, dev1 + 0x18), 0x8);
        // Sizing: write all ones, read the mask back.
        wr(&h, dev1 + 0x10, u32::MAX);
        assert_eq!(rd(&h, dev1 + 0x10), 0xffff_f000);
        wr(&h, dev1 + 0x14, u32::MAX);
        wr(&h, dev1 + 0x18, u32::MAX);
        assert_eq!(rd(&h, dev1 + 0x14), 0x0000_000c);
        assert_eq!(rd(&h, dev1 + 0x18), 0xffff_fffc);
        // Restore and enable memory decoding with a 16-bit write.
        wr(&h, dev1 + 0x10, 0x1000_0000);
        h.write(dev1 + 0x04, &6u16.to_le_bytes());
        assert_eq!(rd(&h, dev1 + 0x04) & 0xffff, 6);
    }

    /// Stock API 29 to 31's layout: Intel HDA at 00:01.0 with INTA and its subsystem, the goldfish
    /// address space at 00:0b.0 with no pin; the slots between answer all ones.
    #[test]
    fn placed_functions_keep_their_slots_pins_and_subsystems() {
        let f = |vendor, device| PciFunction { vendor, device, class: 0, bars: vec![] };
        let h = PciHost::placed(vec![
            Placed { dev: 1, function: f(0x8086, 0x2668), irq_pin: 1, subsystem: Some((0x1af4, 0x1100)) },
            Placed { dev: 0x0b, function: f(0x607d, 0xf153), irq_pin: 0, subsystem: None },
        ]);
        let dev = |d: u64| d << 15;
        assert_eq!(rd(&h, dev(1)), 0x2668_8086);
        assert_eq!(rd(&h, dev(1) + 0x2c), 0x1100_1af4);
        assert_eq!(rd(&h, dev(1) + 0x3c), 0x0100, "INTA");
        assert_eq!(rd(&h, dev(0x0b)), 0xf153_607d);
        assert_eq!((rd(&h, dev(0x0b) + 0x2c), rd(&h, dev(0x0b) + 0x3c)), (0xf153_607d, 0xff), "own subsystem, no pin");
        assert_eq!(rd(&h, dev(2)), u32::MAX);
        assert_eq!(rd(&h, dev(1) + (1 << 12)), u32::MAX, "function 1");
        // `new` keeps its numbering: in order from 00:01.0, no pins.
        let h = PciHost::new(vec![f(1, 2), f(3, 4)]);
        assert_eq!((rd(&h, dev(1)), rd(&h, dev(2)), rd(&h, dev(2) + 0x3c)), (0x0002_0001, 0x0004_0003, 0xff));
    }

    /// The same function served alone: byte reads, and the address a 64-bit BAR decodes after the
    /// guest assigns it.
    #[test]
    fn a_config_space_alone_tracks_where_the_guest_put_its_bars() {
        let mut c = ConfigSpace::new(PciFunction {
            vendor: 0x607d,
            device: 0xf153,
            class: 0x05_00_00,
            bars: vec![
                (0, Bar { kind: BarKind::Mem32, addr: 0, size: 0x1000 }),
                (1, Bar { kind: BarKind::Mem64Prefetch, addr: 0, size: 16 << 30 }),
            ],
        });
        let mut id = [0u8; 4];
        c.read(0, &mut id);
        assert_eq!(u32::from_le_bytes(id), 0xf153_607d);
        let mut b = [0u8; 2];
        c.read(2, &mut b);
        assert_eq!(u16::from_le_bytes(b), 0xf153, "unaligned sub-word read");
        c.write(0x14, &0x0u32.to_le_bytes());
        c.write(0x18, &0x8u32.to_le_bytes());
        assert_eq!(c.bar_addr(1), 0x8_0000_0000);
        c.write(0x10, &0xfe00_0000u32.to_le_bytes());
        assert_eq!(c.bar_addr(0), 0xfe00_0000);
        let mut irq = [0u8; 4];
        c.read(0x3c, &mut irq);
        assert_eq!(irq, [0xff, 0, 0, 0], "no interrupt pin");
    }

    #[test]
    fn an_interrupt_pin_is_reported_and_its_line_kept() {
        let f = PciFunction { vendor: 0x607d, device: 0xf154, class: 0xff_00_00, bars: vec![] };
        let mut c = ConfigSpace::with_interrupt_pin(f, 1);
        let mut b = [0u8; 2];
        c.read(0x3c, &mut b);
        assert_eq!(b, [0xff, 1], "line unset, pin INTA");
        c.write(0x3c, &[11]);
        c.write(0x3d, &[4]);
        c.read(0x3c, &mut b);
        assert_eq!(b, [11, 1], "the line is the guest's, the pin is fixed");
    }

    /// The type 1 address of `dev`.`func` register `reg` on `bus`, enable bit set.
    fn addr(bus: u8, dev: u8, func: u8, reg: u8) -> u32 {
        CONFIG_ENABLE | u32::from(bus) << 16 | u32::from(dev) << 11 | u32::from(func) << 8 | u32::from(reg)
    }

    fn data_read32(b: &PciBus) -> u32 {
        let mut d = [0u8; 4];
        b.config_data_read(0, &mut d);
        u32::from_le_bytes(d)
    }

    fn plain(vendor: u16, device: u16) -> PciFunction {
        PciFunction { vendor, device, class: 0xff_00_00, bars: vec![] }
    }

    #[test]
    fn the_bus_answers_only_an_enabled_bus_0_slot_that_is_populated() {
        let b = PciBus::pc();
        b.config_address_write(addr(0, 0, 0, 0));
        assert_eq!(data_read32(&b), 0x1237_8086);
        b.config_address_write(addr(0, 0, 0, 0) & !CONFIG_ENABLE);
        assert_eq!(data_read32(&b), !0, "enable bit clear");
        b.config_address_write(addr(1, 0, 0, 0));
        assert_eq!(data_read32(&b), !0, "another bus");
        b.config_address_write(addr(0, 5, 0, 0));
        assert_eq!(data_read32(&b), !0, "empty slot");
        b.config_address_write(addr(0, 0, 1, 0));
        assert_eq!(data_read32(&b), !0, "empty function");
    }

    #[test]
    fn writes_to_nothing_are_dropped() {
        let b = PciBus::empty();
        let c = Arc::new(Mutex::new(ConfigSpace::new(plain(0x1234, 0x5678))));
        b.add(3, 0, c.clone());
        for a in [addr(0, 3, 0, 0x3c) & !CONFIG_ENABLE, addr(2, 3, 0, 0x3c), addr(0, 4, 0, 0x3c)] {
            b.config_address_write(a);
            b.config_data_write(0, &[7]);
        }
        let mut d = [0u8; 1];
        c.config_read(0x3c, &mut d);
        assert_eq!(d, [0xff], "the line is untouched");
        b.config_address_write(addr(0, 3, 0, 0x3c));
        b.config_data_write(0, &[7]);
        c.config_read(0x3c, &mut d);
        assert_eq!(d, [7], "an addressed write lands");
    }

    #[test]
    fn the_address_register_reads_back_without_reserved_bits() {
        let b = PciBus::empty();
        b.config_address_write(0xffff_ffff);
        assert_eq!(b.config_address_read(), 0x80ff_fffc);
        b.config_address_write(addr(0, 1, 2, 0x40));
        assert_eq!(b.config_address_read(), addr(0, 1, 2, 0x40));
    }

    #[test]
    fn data_port_byte_lanes_reach_the_right_bytes() {
        let b = PciBus::empty();
        let c = Arc::new(Mutex::new(ConfigSpace::new(plain(0x1234, 0x5678)).with_registers(0x40, &[0; 4], &[0xff; 4])));
        b.add(2, 0, c.clone());
        b.config_address_write(addr(0, 2, 0, 0x40));
        for (lane, v) in [(0u8, 0xa1u8), (1, 0xb2), (2, 0xc3), (3, 0xd4)] {
            b.config_data_write(lane, &[v]);
        }
        assert_eq!(data_read32(&b), 0xd4c3_b2a1);
        for (lane, v) in [(0u8, 0xa1u8), (1, 0xb2), (2, 0xc3), (3, 0xd4)] {
            let mut d = [0u8; 1];
            b.config_data_read(lane, &mut d);
            assert_eq!(d, [v], "lane {lane}");
        }
        let mut w = [0u8; 2];
        b.config_data_read(2, &mut w);
        assert_eq!(w, [0xc3, 0xd4], "a word at 0xcfe");
        b.config_data_write(2, &[0x11, 0x22]);
        assert_eq!(data_read32(&b), 0x2211_b2a1);
        b.config_address_write(addr(0, 2, 0, 0x01));
        let mut d = [0u8; 1];
        b.config_data_read(1, &mut d);
        assert_eq!(d, [0x12], "the register is dword aligned, the lane picks the byte (vendor high byte)");
    }

    #[test]
    fn the_pc_board_has_the_i440fx_and_the_piix3() {
        let b = PciBus::pc();
        b.config_address_write(addr(0, 0, 0, 0));
        assert_eq!(data_read32(&b), 0x1237_8086, "i440FX at 00:00.0");
        b.config_address_write(addr(0, 1, 0, 0));
        assert_eq!(data_read32(&b), 0x7000_8086, "PIIX3 at 00:01.0");
        b.config_address_write(addr(0, 1, 0, 0x0c));
        assert_eq!(data_read32(&b) >> 16 & 0xff, 0x80, "PIIX3 is multi-function");
    }

    #[test]
    #[should_panic(expected = "no slot 20.0")]
    fn adding_to_an_out_of_range_device_panics() {
        PciBus::empty().add(32, 0, Arc::new(Mutex::new(ConfigSpace::new(plain(1, 2)))));
    }

    #[test]
    #[should_panic(expected = "no slot 00.8")]
    fn adding_to_an_out_of_range_function_panics() {
        PciBus::empty().add(0, 8, Arc::new(Mutex::new(ConfigSpace::new(plain(1, 2)))));
    }

    #[test]
    #[should_panic(expected = "is taken")]
    fn adding_to_a_taken_slot_panics() {
        let b = PciBus::pc();
        b.add(1, 0, Arc::new(Mutex::new(ConfigSpace::new(plain(1, 2)))));
    }

    #[test]
    fn capabilities_chain_from_the_pointer_and_set_the_status_bit() {
        let mut c = ConfigSpace::new(plain(0x1234, 0x5678));
        let mut b = [0u8; 1];
        c.read(0x34, &mut b);
        assert_eq!(b, [0], "no list yet");
        let a = c.add_capability(0x09, &[1, 2, 3], &[0; 3]);
        let z = c.add_capability(0x11, &[4; 6], &[0; 6]);
        assert_eq!((a, z), (0x40, 0x48), "each starts on a dword");
        let mut w = [0u8; 2];
        c.read(0x06, &mut w);
        assert_ne!(w[0] & 0x10, 0, "status bit 4: capabilities list (FnState sets it for every function)");
        c.read(0x34, &mut b);
        assert_eq!(b, [0x40]);
        let mut cap = [0u8; 5];
        c.read(0x40, &mut cap);
        assert_eq!(cap, [0x09, 0x48, 1, 2, 3]);
        c.read(0x48, &mut cap[..2]);
        assert_eq!(&cap[..2], [0x11, 0], "the last capability ends the chain");
    }

    #[test]
    fn registers_keep_their_read_only_bits() {
        let mut c = ConfigSpace::new(plain(0x1234, 0x5678)).with_registers(0x60, &[0x80, 0x55], &[0x8f, 0x00]);
        let mut d = [0u8; 2];
        c.read(0x60, &mut d);
        assert_eq!(d, [0x80, 0x55]);
        c.write(0x60, &[0x0b, 0xaa]);
        c.read(0x60, &mut d);
        assert_eq!(d, [0x0b, 0x55], "masked bits take the write, the rest stay");
        c.write(0x60, &[0xff]);
        c.read(0x60, &mut d);
        assert_eq!(d[0], 0x8f, "read-only bits 4-6 keep their power-on zeros");
    }

    #[test]
    fn reset_clears_the_command_and_bars_and_restores_registers() {
        let f = PciFunction {
            vendor: 0x1234,
            device: 0x5678,
            class: 0xff_00_00,
            bars: vec![(0, Bar { kind: BarKind::Mem32, addr: 0, size: 0x1000 })],
        };
        let mut c = ConfigSpace::new(f).with_registers(0x60, &[0x80], &[0xff]);
        c.write(0x10, &0xfe00_0000u32.to_le_bytes());
        c.write(0x04, &[2, 0]);
        c.write(0x60, &[0x01]);
        assert_eq!((c.command(), c.bar_addr(0)), (2, 0xfe00_0000));
        c.reset();
        assert_eq!((c.command(), c.bar_addr(0)), (0, 0));
        let mut d = [0u8; 1];
        c.read(0x60, &mut d);
        assert_eq!(d, [0x80]);
    }
}
