//! The x86_64 machine model, backend-neutral: what a guest sees of an x86 board no matter which
//! hypervisor runs its CPUs (WHPX on Windows, Hypervisor.framework's VMX on Intel Macs, KVM on
//! x86_64 Linux). Pure data and byte layouts, so it builds and tests on every host; the
//! hypervisor seam that will consume it is described in `docs/design/x86-machine-model.md`.
//!
//! - [`layout`]: where the board's fixed devices, the boot structures and RAM sit.
//! - [`acpi`]: the tables the firmware would hand the kernel (RSDP, XSDT, FADT, FACS, DSDT, MADT,
//!   HPET), built for a CPU count and placed at a guest address.
//! - [`boot`]: the 64-bit Linux boot protocol: reading a bzImage's setup header, the e820 map, the
//!   zero page, the GDT and identity page tables, and the vCPU state the kernel is entered with.
//! - [`pio`]: the port-I/O bus beside the MMIO bus, and the guest time the legacy timers count.
//! - The legacy devices on it: [`pit`] (8254 and port `0x61`), [`pic`] (the 8259 pair and ELCR),
//!   [`rtc`] (CMOS RTC), [`pm`] (PM1 event and control, the PM timer, reset on `0xcf9`) and
//!   [`uart`] (the 16550 on COM1).
//! - [`inject`]: the injection seam: [`inject::Interrupt`] messages a WHPX or VMM local APIC delivers.
//! - [`ioapic`]: the IOAPIC's registers and redirection table, and `gsi(n)` lines into it.
//! - [`hpet`]: the HPET's counter and comparators on the guest clock, raising IOAPIC inputs.
pub mod acpi;
pub mod boot;
pub mod hpet;
pub mod inject;
pub mod ioapic;
pub mod layout;
pub mod pic;
pub mod pio;
pub mod pit;
pub mod pm;
pub mod rtc;
pub mod uart;
