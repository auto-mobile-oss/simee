//! Guest physical memory map.
//!
//! Matches the stock Android emulator's arm64 board ("ranchu", a QEMU `virt` derivative) so the
//! unmodified system images find their devices where they expect them: the fstab names
//! `a003600.virtio_mmio` (boot device) and `a003c00.virtio_mmio` (metadata) by address. The one
//! deliberate difference is the interrupt controller: a GICv3 handled inside Hypervisor.framework
//! instead of a userspace GICv2, which removes an exit per interrupt acknowledge and EOI.

pub const GIC_DIST_BASE: u64 = 0x0800_0000;
pub const GIC_REDIST_BASE: u64 = 0x080a_0000;
/// The GICv2 board variant's CPU interface (stock's GICv2 puts it here too), for GICv2-only hosts.
pub const GIC_V2_CPU_BASE: u64 = 0x0801_0000;
/// A GICv2 guest has at most this many vCPUs (its CPU-target bitmask is 8 bits).
pub const GIC_V2_MAX_CPUS: u32 = 8;
/// Redistributors must end before the first peripheral.
pub const GIC_REDIST_LIMIT: u64 = 0x0900_0000;

pub const UART_BASE: u64 = 0x0900_0000;
pub const UART_SPI: u32 = 1;
pub const RTC_BASE: u64 = 0x0901_0000;
pub const RTC_SPI: u32 = 2;
pub const PERIPH_SIZE: u64 = 0x1000;

pub const VIRTIO_MMIO_BASE: u64 = 0x0a00_0000;
pub const VIRTIO_MMIO_STRIDE: u64 = 0x200;
pub const VIRTIO_MMIO_SLOTS: u32 = 32;
/// SPI of slot 0; slot N uses `VIRTIO_MMIO_SPI_BASE + N`.
pub const VIRTIO_MMIO_SPI_BASE: u32 = 32;

pub const RAM_BASE: u64 = 0x4000_0000;
/// Device tree blob, at the start of RAM.
pub const DTB_ADDR: u64 = RAM_BASE;
pub const DTB_MAX: u64 = 0x20_0000;
/// Kernel image (2 MiB aligned, after the DTB).
pub const KERNEL_ADDR: u64 = RAM_BASE + 0x20_0000;
/// Initrd, far enough above the kernel for its image, BSS and early page tables.
pub const INITRD_ADDR: u64 = RAM_BASE + 0x0800_0000;

/// Host-visible GPU memory (virtio-gpu shared memory region 1): blobs the guest maps get
/// mapped here, above RAM, inside a 36-bit guest physical address space.
pub const GPU_SHM_BASE: u64 = 0xc_0000_0000;
pub const GPU_SHM_SIZE: u64 = 8 << 30;

/// Goldfish pipe (stock address and interrupt).
pub const GOLDFISH_BATTERY_BASE: u64 = 0x0a04_0000;
pub const GOLDFISH_BATTERY_SPI: u32 = 17;
pub const GOLDFISH_PIPE_BASE: u64 = 0x0a06_0000;
pub const GOLDFISH_PIPE_SIZE: u64 = 0x2000;
pub const GOLDFISH_PIPE_SPI: u32 = 20;

/// PCIe (ECAM) host, like stock: config space, a 32-bit MMIO window and a 64-bit window.
pub const PCI_ECAM_BASE: u64 = 0x3f00_0000;
pub const PCI_ECAM_SIZE: u64 = 0x0100_0000;
pub const PCI_MMIO32_BASE: u64 = 0x1000_0000;
pub const PCI_MMIO32_SIZE: u64 = 0x2eff_0000;
pub const PCI_MMIO64_BASE: u64 = 0x8_0000_0000;
pub const PCI_MMIO64_SIZE: u64 = 0x4_0000_0000;
/// Goldfish address space: control registers (BAR0) and host-memory area (BAR1, 16 GiB).
pub const GOLDFISH_AS_REGS: u64 = PCI_MMIO32_BASE;
pub const GOLDFISH_AS_AREA: u64 = PCI_MMIO64_BASE;
pub const GOLDFISH_AS_AREA_SIZE: u64 = 16 << 30;

/// PCI INTx: stock's interrupt-map sends device d's pin p (1 = INTA) to SPI `3 + (d + p - 1) % 4`,
/// level high (QEMU `virt`'s four lines).
pub const PCI_INTX_SPI_BASE: u32 = 3;

pub const fn pci_intx_spi(dev: u8, pin: u8) -> u32 {
    PCI_INTX_SPI_BASE + (dev as u32 + pin as u32 + 3) % 4
}

/// Intel HDA (API 29 to 31, #2269, #2094), where stock has it: 00:01.0, BAR0 at the 32-bit window's
/// start, INTA (SPI 4).
pub const HDA_DEV: u8 = 1;
pub const HDA_REGS: u64 = PCI_MMIO32_BASE;
/// Beside HDA the goldfish address space moves where stock has it: 00:0b.0, BAR0 at `0x1000_d000`.
/// Without HDA it keeps 00:01.0 and [`GOLDFISH_AS_REGS`].
pub const GOLDFISH_AS_DEV_STOCK: u8 = 0x0b;
pub const GOLDFISH_AS_REGS_STOCK: u64 = PCI_MMIO32_BASE + 0xd000;

/// Converts an SPI number (as written in the device tree) to a GIC interrupt ID.
pub const fn spi_intid(spi: u32) -> u32 {
    32 + spi
}

pub fn virtio_slot_addr(slot: u32) -> u64 {
    VIRTIO_MMIO_BASE + u64::from(slot) * VIRTIO_MMIO_STRIDE
}

/// Stock slot assignment (from a running stock emulator's `/proc/iomem` and `/sys/block`).
pub mod slots {
    /// virtio-gpu (stock uses goldfish pipe + address space instead).
    pub const GPU: u32 = 23;
    /// virtio-input: touchscreen, keyboard, rotary (stock puts 11 input devices on PCI).
    pub const TOUCH: u32 = 20;
    pub const KEYBOARD: u32 = 21;
    pub const ROTARY: u32 = 22;
    /// virtio-input dual-mode mouse, Android XR images only (stock: on PCI like its other inputs).
    pub const MOUSE: u32 = 17;
    /// virtio-input touchpad (`hw.touchpad0`: the display glasses' temple), a multi-touch device
    /// named `virtio_input_multi_touch_touchpad_0` (stock: on PCI like its other inputs).
    pub const TOUCHPAD: u32 = 16;
    /// virtio-input stylus (`hw.stylus`), simee's addition: stock's pen rides on its touch screen,
    /// which gives the screen the `STYLUS` source (#4182). Not on the stock board; an empty slot
    /// without `hw.stylus`.
    pub const STYLUS: u32 = 12;
    /// Not on the stock board (which puts vsock on PCI); the guest driver doesn't care.
    pub const VSOCK: u32 = 24;
    pub const RNG: u32 = 25;
    pub const NET: u32 = 26;
    /// The second virtio-net, `net-segment`'s NIC on a link subnet (#539). Not on the stock board.
    /// Below `NET`, so the board describes it after the others (`BoardInfo::late_slots`): the guest
    /// then names the NAT's NIC `eth0` (the radio HAL configures that name) and this one `eth1`.
    pub const SEGMENT: u32 = 15;
    /// virtio mac80211_hwsim, the Wi-Fi radio (#836); stock puts it on PCI (`virtio-wifi-pci`)
    /// and the guest driver binds on either transport.
    pub const WIFI: u32 = 13;
    /// virtio-console with named ports (`modem`); stock puts its consoles on PCI.
    pub const VPORTS: u32 = 19;
    /// virtio-snd (images that enable `VirtioSndCard`, and Automotive); stock puts it on PCI, and the guest driver
    /// doesn't care which transport.
    pub const SOUND: u32 = 18;
    /// virtio-balloon (free page reporting), only with `-balloon`. Not on the stock board, which
    /// has no balloon; the slot is empty there, and the device tree describes every slot anyway.
    pub const BALLOON: u32 = 14;
    /// vdf: `-sdcard`'s disk (`hw.sdCard=yes`), described last (`BoardInfo::late_slots`) so it takes
    /// that name and the others keep theirs: `fstab.ranchu` has vold manage `vdf` as the SD card. Stock
    /// 37.2.13 gives the card slot 31 and moves every other disk down one while `boot_devices` still
    /// names slot 27, so an API 30 image never finds `super` and reboots forever (#3592).
    pub const SDCARD: u32 = 11;
    /// vda: system.img (GPT: vbmeta, super). `androidboot.boot_devices` points here.
    pub const SYSTEM: u32 = 27;
    /// vdb: cache.img.
    pub const CACHE: u32 = 28;
    /// vdc: userdata (the fstab mounts /dev/block/vdc on /data).
    pub const USERDATA: u32 = 29;
    /// vdd: encryptionkey.img (GPT: metadata), mounted by path on /metadata.
    pub const METADATA: u32 = 30;
    /// vde: vendor.img (GPT: vendor).
    pub const VENDOR: u32 = 31;
}

/// Stock's x86 board (`pc`), which software mode gives x86_64 images under QEMU (#55): from a
/// running stock emulator's `/proc/bootconfig` and the images' fstab.
pub mod x86 {
    /// `androidboot.boot_devices`: system (00:03.0) and metadata (00:06.0).
    pub const BOOT_DEVICES: &str = "pci0000:00/0000:00:03.0 pci0000:00/0000:00:06.0";
    /// virtio-rng's PCI slot, after the disks.
    pub const RNG_SLOT: u8 = 8;
    /// The goldfish pipe's PCI function (emu's carrier for it), out of the way of stock's slots.
    pub const PIPE_SLOT: u8 = 0x1e;

    /// The PCI slot of each disk, by serial. The guest names disks in slot order, so the SD card's is
    /// the highest (`vdf`).
    pub fn disk_slot(serial: &str) -> Option<u8> {
        match serial {
            "system" => Some(3),
            "cache" => Some(4),
            "userdata" => Some(5),
            "metadata" => Some(6),
            "vendor" => Some(7),
            "sdcard" => Some(23),
            _ => None,
        }
    }

    /// The PCI slot of the virtio device that has [`slots`](super::slots) number `slot` on arm64:
    /// the disks and the rng as above, then what QEMU gives the devices emu serves it in software
    /// mode, in the order it starts them (the first free slot is 2; 9 is the goldfish address
    /// space's). The guest names input devices and NICs in slot order. `None`: no such device.
    pub fn virtio_slot(slot: u32) -> Option<u8> {
        use super::slots::*;
        Some(match slot {
            VSOCK => 2,
            SYSTEM => 3,
            CACHE => 4,
            USERDATA => 5,
            METADATA => 6,
            VENDOR => 7,
            RNG => RNG_SLOT,
            VPORTS => 10,
            NET => 11,
            TOUCH => 12,
            KEYBOARD => 13,
            ROTARY => 14,
            GPU => 15,
            // Not in software mode yet.
            SOUND => 16,
            WIFI => 17,
            SEGMENT => 18,
            BALLOON => 19,
            MOUSE => 20,
            TOUCHPAD => 21,
            STYLUS => 22,
            SDCARD => 23,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_slot_is_taken_once() {
        use slots::*;
        let mut all = [
            GPU, TOUCH, KEYBOARD, ROTARY, MOUSE, TOUCHPAD, STYLUS, VSOCK, RNG, NET, SEGMENT, WIFI, VPORTS, SOUND, BALLOON, SYSTEM, CACHE,
            USERDATA, METADATA, VENDOR, SDCARD,
        ];
        all.sort_unstable();
        assert!(all.windows(2).all(|w| w[0] != w[1]) && all.iter().all(|s| *s < 32), "{all:?}");
    }

    #[test]
    fn every_device_has_its_own_x86_pci_slot_and_disks_have_software_modes() {
        let placed: Vec<u8> = (0..VIRTIO_MMIO_SLOTS).filter_map(x86::virtio_slot).collect();
        let mut unique = placed.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!((placed.len(), unique.len()), (21, 21), "every number in `slots`, once");
        // 0 and 1 are the host and ISA bridges, 9 the goldfish address space.
        assert!(placed.iter().all(|s| ![0, 1, 9, x86::PIPE_SLOT].contains(s) && *s < 32), "{placed:?}");
        for (n, serial) in [
            (slots::SYSTEM, "system"),
            (slots::CACHE, "cache"),
            (slots::USERDATA, "userdata"),
            (slots::METADATA, "metadata"),
            (slots::VENDOR, "vendor"),
            (slots::SDCARD, "sdcard"),
        ] {
            assert_eq!(x86::virtio_slot(n), x86::disk_slot(serial), "{serial}");
        }
    }

    #[test]
    fn stock_addresses() {
        assert_eq!(virtio_slot_addr(slots::SYSTEM), 0x0a00_3600);
        assert_eq!(virtio_slot_addr(slots::METADATA), 0x0a00_3c00);
        assert_eq!(spi_intid(VIRTIO_MMIO_SPI_BASE + slots::SYSTEM), 91);
    }

    #[test]
    fn stock_pci_intx_routing() {
        // From stock API 30's /proc/device-tree/pcie@10000000/interrupt-map (2026-12-07).
        assert_eq!((pci_intx_spi(0, 1), pci_intx_spi(0, 2), pci_intx_spi(0, 4)), (3, 4, 6));
        assert_eq!((pci_intx_spi(HDA_DEV, 1), pci_intx_spi(1, 4)), (4, 3));
        assert_eq!((pci_intx_spi(3, 1), pci_intx_spi(3, 2)), (6, 3));
        assert_eq!(HDA_REGS, 0x1000_0000);
        const { assert!(GOLDFISH_AS_REGS_STOCK >= HDA_REGS + crate::devices::intel_hda::BAR_SIZE) };
    }

    // The initrd area leaves 64 MiB for the decompressed kernel, its BSS and early page tables.
    const _: () = assert!(INITRD_ADDR > KERNEL_ADDR + 0x0400_0000);
}
