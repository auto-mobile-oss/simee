# The x86_64 machine model and its hypervisor seam

Status: on x86_64 Linux with KVM this board boots Android and is what `emu` runs by default (#4826).
On Windows the first boot is in progress ([#247](https://github.com/auto-mobile-oss/simee/issues/247),
[#2249](https://github.com/auto-mobile-oss/simee/issues/2249)). The backend-neutral pieces in
`crates/emu-vmm/src/x86/`, the x86 machine (`x86/machine.rs`) and its WHPX backend (`hv/whpx.rs`
over `crates/emu-whpx`) exist; the `Windows x86 boot` workflow boots an Android x86_64 kernel with
a probe initramfs on hosted runners. This document says what the rest is and in what order it lands.

Owner decision (2026-12-01, #247): a native WHPX backend in `emu-vmm` for x86_64 guests, with the
x86 machine model built backend-neutral so Intel Macs ([#242](https://github.com/auto-mobile-oss/simee/issues/242))
reuse it on Hypervisor.framework's VMX. First milestone: a minimal guest (a kernel to a console
prompt) boots under WHPX on Windows, with the boot time measured.

## What exists today

| Host | x86_64 guest | How |
| --- | --- | --- |
| Linux x86_64 without KVM, or with `-accel off` | yes | this design on simee's own x86-64 CPU (`emu-vmm/src/hv/soft_x86.rs`, [x86-translator.md](x86-translator.md)), otherwise as on KVM |
| Linux x86_64 with `EMU_X86_BOARD=qemu`, for one release | yes | `emu-vmm/src/soft.rs`: QEMU runs the CPU (on KVM, or in TCG without it) on stock's `pc` board, emu serves the devices over vhost-user and vfio-user |
| Linux x86_64 with KVM | yes | this design on KVM (`emu-vmm/src/x86/android.rs`): an AVD's disks, input, network, vsock and console on virtio-pci at the slots QEMU has them at (`layout::x86::virtio_slot`), the goldfish address space on PCI, the goldfish pipe and battery as ACPI devices at fixed addresses, and the renderer in emu's process, its blobs mapped as KVM memory slots into a PCI window above RAM |
| Windows x86_64 | no | nothing runs a guest |
| Intel Mac | no | |

This design has replaced QEMU, for the CPU and the board, with emu's
own machine, so the same devices (`virtio/`, `pipe/`, `devices/`) serve the guest in-process, as they do
on arm64.

Without KVM, a CPU translator of simee's own takes the hypervisor's place on this board:
[x86-translator.md](x86-translator.md) (#4827, the default there since #4841).

## The machine

Everything below is what a guest kernel sees. The stock board is `pc` (i440FX); the layout and the
choices that deviate from it are in `emu-vmm/src/x86/layout.rs`, and
[reference/stock-board.md](../reference/stock-board.md) is the evidence for the stock side.

| Part | Choice | Why |
| --- | --- | --- |
| CPU topology | N CPUs, APIC IDs `0..N` (at most 254) | a one-byte ID in the MADT's local APIC entries; 0xff is broadcast |
| Local APIC | the hypervisor's, at `0xfee00000` | WHPX emulates it (`WHvPartitionPropertyCodeLocalApicEmulationMode`, xAPIC or x2APIC); VMX has no APIC emulation, so the Intel Mac backend needs a VMM one (below) |
| IOAPIC | emu's, at `0xfec00000`, 24 inputs | neither WHPX nor VMX emulates one; it is ~200 lines: the register file, the redirection table, and delivering a line as an MSI-style message through the hypervisor's interrupt injection |
| PIC (8259) | emu's, masked after boot | the FADT declares legacy devices (IAPC `LEGACY_DEVICES`); Linux probes it, then runs on the IOAPIC |
| Timers | PIT (8254) at ports `0x40`–`0x43` for early calibration, HPET at `0xfed00000` (3 comparators), the local APIC timer, TSC | the kernel calibrates the TSC from the PIT or HPET, and the HPET table is in the ACPI set |
| RTC | CMOS RTC at `0x70`/`0x71`, exposing the PL031-equivalent time | the FADT's `FIX_RTC` leaves the RTC to the legacy driver |
| Power | ACPI PM1a event `0x600`, control `0x604`, 24-bit PM timer `0x608` (3.579545 MHz; the FADT leaves `TMR_VAL_EXT` clear, as stock does), SCI on IRQ 9, reset on port `0xcf9` | stock's ports (the guest logs `PM-Timer IO Port: 0x608`). A write of `SLP_EN \| 5 << 10` to PM1a control powers off (`\_S5` in the DSDT); `0x06` to `0xcf9` resets |
| PCI | a host bridge at `0xcf8`/`0xcfc` and virtio-pci functions at stock's slots (`layout::x86`: disks at 00:03.0–00:07.0, rng at 00:08.0) | images hard-code `boot_devices`; the arm64 board's virtio-mmio devices become virtio-pci on x86, with the queue and device logic shared. A device's `shm_region`s (virtio-gpu's host-visible blobs) are shared memory capabilities (cfg_type 8, `virtio_pci_cap64`) in a 64-bit prefetchable BAR2 placed at the regions' base |
| Firmware | none: the VMM is the boot loader | below |
| RAM | below 2 GiB, then a device hole to 4 GiB (APIC, HPET, PCI BARs), the rest from 4 GiB | the guest reads the e820 map, so the cut is emu's choice (`LOW_RAM_END`) |

### ACPI tables (`x86/acpi.rs`)

RSDP (revision 2) → XSDT → FADT (revision 6), FACS, DSDT, MADT and HPET, at `0xe0000` in the BIOS
area, so a kernel that doesn't read `acpi_rsdp_addr` still finds the RSDP by scanning.

- The DSDT holds `\_S5` and `Device (COM1)` under `\_SB`, as stock's `pc` DSDT writes it: `_HID`
  `PNP0501`, `_UID` 1, `_CRS` of `IO (Decode16, 0x3f8, 0x3f8, 0, 8)` and `IRQNoFlags () {4}`. Without
  it the kernel's 8250 driver registers no `ttyS0` and `/dev/console` is `ttynull`, which drops
  userspace output (#2277). The command line also needs stock's `8250.nr_uarts=1`: the image's kernel
  builds the driver with no runtime ports and skips its init without it. The boot probe's `/init` writes to `/dev/console`, and the Windows boot
  check requires that line and the kernel's `00:00: ttyS0 at I/O 0x3f8 (irq = 4, ...)` registration line.
- No RSDT: a revision 2 RSDP points at the XSDT alone, which every ACPI 2.0+ kernel reads.
- The FADT is not hardware-reduced: the PM1 blocks above are real devices, as on stock, so the guest's
  poweroff, reset and PM-timer paths are the ones the images were tested with. A hardware-reduced
  FADT would drop the PM timer and PM1 emulation, at the price of sleep-control registers and a
  different shutdown path; revisit if the PM1 device proves costly.
- The MADT carries one enabled local APIC per CPU, the IOAPIC, the ISA IRQ 0 → GSI 2 override (the
  PIT's wire into the IOAPIC), IRQ 9 as the SCI (level, active high) and a local APIC NMI on LINT1.
- `AcpiConfig::extra` appends tables to the XSDT. The goldfish pipe's SSDT (`crate::acpi`) is the
  first user: native mode serves the pipe's registers as an MMIO device in the hole, with no vfio-user
  carrier, so its `_CRS` becomes a fixed `Memory32Fixed` and an interrupt on a GSI.
- The DSDT also holds `\_SB.PCI0` (`PNP0A03`, bus 0): `_CRS` of buses 0–255, the config ports, port I/O
  either side of them and the 32-bit BAR window (`PCI_MEM_START`..`PCI_MEM_END`: the device hole up to the
  IOAPIC), and `_PRT` of all 32 slots × 4 pins. `_PRT` is static: `Source` 0 and a GSI, no PIRQ link devices.
  The GSI is `layout::pci_intx_gsi` (`16 + ((pin + slot - 1) & 3)`, the i440FX swizzle onto IOAPIC inputs
  16–19), which the machine's INTx wiring uses too. Emu's choice, not a stock capture: stock routes through
  the PIIX3 PIRQ registers, and the images don't hard-code interrupts. No 64-bit window yet (a large
  host-visible GPU BAR needs one above the top of RAM).
- Not yet described: the per-device `_CRS` of anything legacy beyond COM1.

### Boot path for Android x86_64 images (`x86/boot.rs`)

There is no firmware, no bootloader and no BIOS: emu is the loader, as it is on arm64
(`boot.rs`), using the 64-bit Linux boot protocol
([kernel.org: x86 boot](https://www.kernel.org/doc/html/latest/arch/x86/boot.html)).

1. Read the `kernel` file of the system image (a bzImage; Android's x86_64 `kernel-ranchu` is one)
   with `parse_bzimage`: protocol 2.12 or later, `XLF_KERNEL_64` set.
2. Choose addresses: the kernel at its preferred address (`kernel_load_addr`), the initrd as high as
   `initrd_addr_max` and low RAM allow (`initrd_addr`), the command line at `0x20000`, the ACPI tables
   at `0xe0000`, the zero page at `0x7000`, the GDT at `0x500`, the page tables at `0x9000`.
3. Copy the protected-mode kernel (from `kernel_offset`) to its address, the initrd after it in
   memory, the command line (`cmdline_bytes`), the tables (`acpi::build_for_board`), the GDT
   (`gdt_bytes`) and the identity map of the first 4 GiB (`identity_page_tables`).
4. Fill the zero page (`zero_page`): the kernel's own setup header with `cmd_line_ptr`,
   `ramdisk_image/size` (and their `ext_` high halves), `acpi_rsdp_addr` and the e820 map (`e820`:
   conventional RAM below the video window, the window reserved, the ACPI tables, RAM from 1 MiB, RAM
   above the hole).
5. Set every vCPU's state from `entry_state(load)`: long mode, paging on, `cr3` at the tables,
   `cs` = `__BOOT_CS`, `ds/es/ss/fs/gs` = `__BOOT_DS`, `rip` = load + `0x200`, `rsi` = the zero page.
   The boot CPU runs; the others wait for the local APIC's INIT/SIPI (the platform's APIC emulation
   handles it, and the VMM sees `ApicInitSipi` exits where it is asked to).

The command line is the one the arm64 path builds (`androidboot.*` from `bootconfig`, `instance.rs`),
plus the x86 board's `androidboot.boot_devices` (`layout::x86::BOOT_DEVICES`). Android's x86
`ramdisk` is the generic ramdisk with the first-stage init; `bootconfig` goes in as the trailing
`bootconfig` block of the initrd, as on stock.

## The hypervisor seam

`emu-vmm/src/hv/` is one backend per host, each owning its vCPU run loop and sharing the device
dispatch and stop protocol in `vcpu.rs` (see `hv/mod.rs`). The arm64 contract is GIC-shaped
(`create_gic`, `spi`, `start_vcpus(entry, dtb)`). The x86 contract is the same shape with the
interrupt controller and boot state swapped:

| arm64 | x86 |
| --- | --- |
| `create_gic(dist, redist) -> GicInfo` | `interrupt_controller() -> ApicInfo`: whether the local APIC is the hypervisor's, and the base the VMM's IOAPIC and HPET raise through |
| `spi(intid) -> Arc<dyn IrqLine>` | `gsi(n) -> Arc<dyn IrqLine>`: a line into the VMM's IOAPIC, which injects a message through `inject(vector, dest)` |
| `start_vcpus(cpus, entry, dtb)` | `start_vcpus(cpus, state: &LongModeState)` |
| `map_ram(&GuestRam)` | `map_ram(&GuestRam)`: one `GuestRam::split` over `boot::ram_regions`, a mapping for each region, nothing at the hole |
| MMIO exits as a syndrome | MMIO and port-I/O exits, decoded by the backend; the VMM serves both through `bus.rs` (port I/O is a second bus) |

The cfg names follow the arm64 ones: `hv_whpx` (Windows x86_64), `hv_kvm_x86` (Linux x86_64) and later
`hv_vmx` (Intel macOS) next to `hv_hvf` and `hv_kvm`, all set by `build.rs`. `hv` stays the arm64
machine's cfg, because `machine.rs` is the arm64 machine; `hv_x86` is set for any x86 backend, the
`hv` module is built for it too, and the x86 machine
(`x86/machine.rs`) is its consumer.

What `x86/machine.rs` does today: `load` lays out the kernel, initrd, command line, ACPI tables,
zero page, GDT and page tables and checks they fit RAM without overlapping; `Board` puts the PIC,
PIT, RTC, PM block, COM1, the POST port and the PCI configuration ports on the port bus and the
IOAPIC and HPET on the MMIO bus, with each ISA IRQ wired to the 8259 and to the IOAPIC input of the
same number (IRQ 0 to GSI 2); `Timers` is the thread that polls the PIT, RTC and HPET when they ask;
`start` maps RAM, writes the image and runs the vCPUs: as many as the AVD has on KVM, whose kernel
handles INIT/SIPI, and one on WHPX, which doesn't start application processors yet. The 8259's output
isn't delivered (Linux masks it before enabling interrupts).

### KVM (`crates/emu-kvm`, `hv/kvm_x86.rs`)

On x86_64 Linux the kernel has the local APICs, their timers, IPIs, INIT/SIPI and `hlt`; the IOAPIC,
PIC, PIT, HPET, RTC and PM block are emu's (`KVM_CAP_SPLIT_IRQCHIP`), the same models as on WHPX.

- The IOAPIC and MSIs send with `KVM_SIGNAL_MSI` from the thread that raises them. An eventfd can
  send a message with no thread at all (`Vm::msi_line`), but no device uses that yet; each virtio queue has its own MSI-X vector (#4807).
- KVM reports the end of a level-triggered interrupt only for vectors in its GSI route table, so the
  IOAPIC announces each unmasked level entry (`Inject::route`) before it can deliver. A masked entry
  keeps its route, since an interrupt it sent may still be in service: losing that EOI leaves
  remote IRR set, and the line never interrupts again.
- CPUID is the host's list with the topology rewritten to one package of single-threaded cores whose
  APIC IDs match the MADT (`emu-kvm/src/cpuid.rs`).
- `.github/workflows/linux-x86-boot.yml` boots `kernel-ranchu` on it, with the same checks as Windows,
  then a whole API 36 image to a drawn launcher.

### WHPX (`crates/emu-whpx`)

[Windows Hypervisor Platform](https://learn.microsoft.com/en-us/virtualization/api/hypervisor-platform/hypervisor-platform):
partitions, GPA mappings and vCPUs behind `winhvplatform.dll`.

- The DLL is looked up at runtime (`LoadLibraryW`, `GetProcAddress`): it exists only with the optional
  "Windows Hypervisor Platform" feature, and a static import would stop `emu.exe` from starting
  without it. A missing platform is `Error::Unavailable` with the fix, as `AGENTS.md` requires of every
  private-API boundary.
- Partition properties (processor count, local APIC mode, extended exits, the CPUID exit list) are
  set before `WHvSetupPartition`
  ([WHvSetPartitionProperty](https://learn.microsoft.com/en-us/virtualization/api/hypervisor-platform/funcs/whvsetpartitionproperty)).
- The platform emulates the local APIC only. The IOAPIC, PIC, PIT, HPET, RTC and PM block are emu's,
  as they are in QEMU's WHPX accelerator (`target/i386/whpx`), which is the nearest published design:
  the local APIC in the platform, everything else in the VMM.
- Guest RAM is host memory mapped with `WHvMapGpaRange` (the crate's `Partition::map`, `unsafe`
  because the host range must outlive the mapping). On Windows `emu-hvf`'s `GuestRam` is `VirtualAlloc`.
- Partition setup (`Config`) also turns on the extended exits: CPUID for the leaves in the exit list
  (leaf 1, whose defaults carry each vCPU's APIC ID), MSRs the platform doesn't implement, and the
  exceptions in an optional bitmap.
- Exits (`Exit`): `HLT`, port I/O, unmapped memory, the interrupt window, CPUID, MSR, exceptions,
  level-triggered APIC EOI and triple fault. The platform leaves `rip` on the exiting instruction;
  the `complete_*` calls write the result and move it past (the exit context's instruction length).
  An MMIO exit names the address but not the width or value, so `Vcpu::emulate_mmio` runs the
  platform's instruction emulator (`winhvemulation.dll`, as QEMU's accelerator does), which calls
  the VMM's handler for the access; `emulate_io` does the same for string port instructions.
- CPUID and MSR policy (`cpuid_policy`, `msr_read_policy`): the platform's CPUID answers, with leaf 1
  saying a hypervisor is present and offering only the APIC mode the partition emulates; reads of
  unimplemented MSRs are 0 and writes are dropped, as KVM's `ignore_msrs` and QEMU's WHPX do.
- Registers: `Vcpu::set_registers`/`registers` by name, `gp_registers`, and `set_long_mode`, which
  takes `LongMode`: `x86/boot.rs`'s `LongModeState` field for field (`emu-whpx` doesn't depend on
  `emu-vmm`; its `Segment` has the same fields and attribute layout, and the GDT base and limit
  become a `Table`), plus a busy-TSS TR and an LDT for the long-mode entry checks.
- Interrupt injection is `Partition::request_interrupt` (`WHvRequestInterrupt`: fixed, lowest
  priority, NMI, INIT, SIPI; physical or logical destination; edge or level), the IOAPIC's and
  MSIs' output, delivered by the platform's xAPIC or x2APIC.
- A stop request reaches a vCPU inside the guest through `WHvCancelRunVirtualProcessor`.

Tested on GitHub's hosted Windows runners (`.github/workflows/windows-hypervisor-probe.yml`): a guest
entered in long mode writes to port `0x3f8`, stores to and loads from unmapped memory, takes an
injected interrupt in its IDT handler, and reads the CPUID policy. Not in this crate yet: partition
reset and the XSAVE state a snapshot needs.

### VMX on Hypervisor.framework (Intel Macs, #242)

The x86 half of Hypervisor.framework is the VMX API (`hv_vm_create`, `hv_vm_map`, `hv_vcpu_create`,
`hv_vcpu_run`, `hv_vmx_vcpu_read_vmcs`/`write_vmcs`). It has no interrupt controller, so unlike
WHPX the VMM also emulates the local APIC (an APIC page per vCPU, timer, ICR/IPIs, EOI) and injects
through VMCS event injection. `x86/` keeps the local APIC behind the same interface the IOAPIC uses
(`inject(vector, dest)`), so a VMM APIC can be added without touching the IOAPIC, HPET or tables.
`Segment::attrs` is the layout both VMX access rights and WHPX's segment attributes use for that
reason. This is unverified until #242 runs on hardware: it is the plan the seam is shaped for, not a
claim about that backend.

## Order of work

1. Done here: this document, `x86/layout.rs`, `x86/acpi.rs`, `x86/boot.rs`, `emu-whpx`'s probe,
   partition, memory and vCPU skeleton.
2. Done: the port-I/O bus (`x86/pio.rs`) and the legacy devices on it (`pit.rs`, `pic.rs`,
   `rtc.rs`, `pm.rs` with reset, `uart.rs` the 16550 console), unit-tested on every host, as
   `devices/` are, against the sequences a Linux kernel performs on each.
3. IOAPIC and HPET as pure models over an injection trait (done: `x86/inject.rs`, `x86/ioapic.rs`,
   `x86/hpet.rs`); the PCI host bridge and virtio-pci transport over the existing virtio queues.
   PCI half done (#2247): `devices/pci.rs`'s `PciBus` (type 1 config access, i440FX at 00:00.0,
   PIIX3 at 00:01.0) and `virtio/pci.rs` (modern virtio-pci, QEMU's BAR layout, MSI-X through
   `irq::MsiSink`, INTx as fallback), unit-tested; wiring them to the port bus and the IOAPIC is the
   machine's job.
4. `emu-whpx`: registers, interrupt injection, MSR/CPUID policy (done, #2248); the x86 machine and `hv_whpx`
   (#2249: one vCPU, the board above, `examples/x86_boot.rs`).
5. First boot: a minimal kernel and initrd to a console prompt under WHPX, on a documented Windows
   host or CI runner (the #2235 probe found WHPX available on hosted `windows-latest` and
   `windows-2022` x64 runners, so CI first), boot time measured and recorded in `docs/benchmarks.md` with the stock-emulator
   comparison the benchmark rules ask for. The check (#2249) is `.github/workflows/windows-x86-boot.yml`: API 36
   google_apis x86_64's `kernel-ranchu` with `x86/probe.rs`'s initramfs, whose `/init` prints `simee-x86-boot-ok`
   on the 16550; the job fails without the line. Its summary also lists the boot stages the console reached (`scripts/x86-boot-stage.sh`, through `sys.boot_completed`) and the furthest, so progress toward step 6 shows without reading the console. Its time to the line is a hosted-runner number, not published
   until a run meets the quiet-host rules.
6. Android: an AVD's x86_64 image, `_PRT` in the DSDT, the goldfish pipe natively, GPU. BAR placement is emu's choice: stock's firmware (SeaBIOS or OVMF) assigns BARs at boot, emu has no firmware and the guest keeps what the VMM wrote. Done: `_PRT` (#2347), the shared memory capability (#2348), and the virtio-pci functions on the board (`Board::add_virtio_pci`: each slot's BARs at `layout::pci_slot_bars` in the PCI hole, INTx on the `_PRT` GSI, MSI-X decoded by `x86/msi.rs` into local APIC interrupts), all unit-tested on every host. Done on Linux with KVM, where this board boots Android (#4791). Not done on WHPX, and needing a Windows host to verify: the disks, rng and input devices attached in `start`, `bootconfig` in the initrd, adb, the pipe, gfxstream and the display pipe, per-queue MSI-X vectors (needs a queue-aware `Interrupt::raise`), and the CI job that boots an AVD to `sys.boot_completed`.
7. #242 on the same model, with a VMM local APIC.

## Sources

- Windows Hypervisor Platform API: [overview](https://learn.microsoft.com/en-us/virtualization/api/hypervisor-platform/hypervisor-platform),
  [WHvSetPartitionProperty](https://learn.microsoft.com/en-us/virtualization/api/hypervisor-platform/funcs/whvsetpartitionproperty).
- The Linux x86 boot protocol, 64-bit entry and zero page:
  [kernel.org](https://www.kernel.org/doc/html/latest/arch/x86/boot.html).
- ACPI 6.5 (FADT, MADT, FACS, RSDP/XSDT, AML encoding) and the IA-PC HPET Specification 1.0a.
- QEMU's WHPX accelerator (`target/i386/whpx`): local APIC in the platform, the rest in the VMM.
