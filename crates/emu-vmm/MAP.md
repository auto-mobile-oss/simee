# crates/emu-vmm: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Everything but `machine.rs`, `hv/` and `virtio/gpu.rs` builds and tests on Linux: put device logic there, not behind the hypervisor.

- `acpi.rs` (the SSDTs that describe the goldfish pipe and battery to x86 guests, and the AML they need)
- `audio/` (host audio for the virtio-snd card: PCM to and from stereo `f32` and rate conversion in `mod.rs`; `host.rs` the one thread owning the host's streams, `inject.rs` gRPC `injectAudio` into capture, `mic.rs` a tone, WAV file or silence into capture as the guest records it (`audio mic`, #2520), `tap.rs` a copy of playback to a file or stream, `tee.rs` the ring-file tee for recorders (#1058))
- `board.rs` (DT)
- `boot.rs`
- `bt/` (the `bluetooth` port's radios: `controller.rs` the built-in HCI controller, `netsim.rs` the bridge to netsimd, `uwb.rs`; `peripheral.rs` a simulated BLE peripheral as an HCI host on netsimd's packet stream: advertising, one connection, ATT over L2CAP into `sim_core::ble_peripheral`, #3580; `ble.rs` the console's `ble` command over it: the one peripheral a device can have in its guest's netsim group, #2524)
- `bus.rs`
- `clock.rs` (the guest clock's runtime, #187: the `Gate` vCPUs pass before each entry, holds and offsets, a step's sub-steps, the rate driver, `ClockBackend` for each hypervisor; the PL031 reads its lead)
- `config.rs` (`MachineConfig` and `GpuSpec`: what a machine boots and gets, whichever board it is)
- `devices/` (PL011, PL031, goldfish; `intel_hda.rs`: Intel HDA (ICH6) for API 29 to 31, CORB/RIRB, stream DMA, INTx, and `hda_codec.rs` QEMU's duplex codec; `pci.rs`: config space with capabilities, arm64's ECAM host and x86's type 1 `PciBus` with stock's i440FX and PIIX3, whose `config_address_*`/`config_data_*` the port bus calls for `0xcf8`/`0xcfc`)
- `disk.rs`
- `display.rs` (`FrameStore`)
- `gdb/` (the GDB stub's backend-free half, #2569: `gdbstub`'s `Target` over the `Debuggee` trait a hypervisor backend implements, the VM-wide software breakpoint table, ESR decoding of debug exits, hardware breakpoint and watchpoint encodings (DBGBCR/DBGWCR) with the slot table (#3497), and a fake backend for tests; `docs/research/gdb-stub.md`)
- `graphics.rs` (the gfxstream renderer in this process, for both boards: its init off the boot path, the virtio-gpu device on it (`attach_gpu`, `LateGpu`), its DMA into guest memory, the notices of its posts, the `opengles` pipes on a Mac)
- `guest_devices.rs` (the devices a guest gets from a `MachineConfig`, for either board: virtio devices by slot number, input devices, the pipe services with vsock; each board places them)
- `guest_kernel.rs` (the guest kernel's release, read from its image before the boot, and the vsock window it gets: 32,000 bytes where a larger packet needs a free block of 128 KB in the guest, #5894)
- `guest_ram.rs` (the running guest's main RAM registered for the console's `memory`: how much of it the host holds resident, from `mincore` (#1004))
- `hv/` (the hypervisor seam: one backend per host, each owning its vCPU run loop; `kvm_raw.rs` maps the renderer's blobs and `kvm_notify.rs` serves virtio doorbells in the kernel for both KVM backends; `hvf.rs` has HVF's PSCI, WFI and wakers; `kvm_x86.rs` the x86 machine's backend on x86_64 Linux KVM: the kernel's local APICs, `KVM_SIGNAL_MSI` for the IOAPIC's messages and routes for its EOIs; `whpx.rs` the same machine's on the Windows Hypervisor Platform: one vCPU in long mode, port I/O and MMIO through `vcpu.rs`, the IOAPIC's messages as `WHvRequestInterrupt`, EOIs back to it; `arm.rs` the enum the arm64 machine calls: the host's hypervisor, or with `EMU_ARM_CPU=interpreter` simee's own arm64 CPU, `soft_arm.rs` (`emu-a64interp` with `emu-gicv3`'s GIC and timers, one vCPU), with `psci.rs` the PSCI that it and `hvf.rs` answer; `soft_x86.rs` the same machine's on simee's own x86-64 CPU (`emu-x86soft`), which needs no hypervisor: doorbells looked up on the vCPU's thread, the board's timers on the counter behind the guest's TSC; `x86.rs` the enum of those that the x86 machine calls, chosen when it is built: KVM, unless the caller of `run_on` or `start_with` names another CPU; `stub.rs` a CPU of a few instructions for the machine's tests)
- `irq.rs` (interrupt lines from devices to the interrupt controller: level and edge wires, and message-signaled interrupts (address and data))
- `launch.rs` (`-verbose`'s launch timeline: `emu: launch +N ms: <stage>` from the process's start; `scripts/bench/android-boot-timeline.py` reads it) (#2724)
- `layout.rs`
- `lifecycle.rs` (a machine's life, whichever board it is: `Outcome`, `request_stop`, the exit counters, the teardown step under way and each step's limit)
- `machine.rs` (`run`)
- `modem/`
- `net/` (the user-mode NAT behind virtio-net on 10.0.2.0/24: `dhcp.rs` the DHCP server of each network, `engine.rs` the net thread, `host.rs` host sockets and resolver, `packet.rs` Ethernet/ARP/IPv4/UDP/ICMP framing, `redirect.rs` inbound port forwarding (#3149), `segment.rs` the second NIC between linked emu processes (#539), `shape.rs` rate and delay shaping, `wifi/` the mac80211_hwsim AP)
- `notify.rs` (`Waker`/`Wakeup`: the pollable wakeup a thread asleep in `poll` is woken by; a socket pair on unix, loopback TCP on Windows)
- `pipe/` (adb bridge, qemud services incl. `car.rs`, the vehicle HAL, and `xr.rs`, Android XR's `xr_service`)
- `profile/` (the whole-system profiler's guest-memory half, #186: the arm64 and x86-64 page-table walks, the frame-pointer unwind, the sampler's schedule, overhead and budget behind the `VcpuRegs` trait a backend implements)
- `ram_reports.rs` (tests only: that a device reports what it writes to guest RAM, `GuestRam::on_write`, before the guest can see that it is done)
- `telephony.rs` (the modem behind the guest's `modem` virtio-console port or `qemud:gsm` pipe, shared with the console's `sms` and `gsm` commands)
- `vcpu.rs` (what every backend shares: stop protocol, exit counters, MMIO dispatch, x86 port I/O dispatch onto `x86::pio::PioBus`, syndrome decoding)
- `virtio/` (mmio transport; `blob_window.rs` the GPU's blobs on emu's own boards: `HvWindow`, which blob the VM has where, from the renderer's pages on macOS, and `BlobWindow`, each through its own descriptor on Linux; `doorbell.rs` what a device's worker sleeps on, an eventfd KVM can ring on Linux; `pci.rs` the modern virtio-pci transport with MSI-X through `irq::MsiSink` and INTx as fallback; `transport.rs` the negotiation, status and activation both share; queue, blk, rng, vsock, gpu with `legacy_asg.rs` (API 31–33's address-space graphics on the renderer's protocol), input incl. XR's dual-mode mouse, console, snd; `deferred.rs` a device whose identity the guest finds before the device is built, the GPU while its renderer initializes, #2724)
- `vmi/` (virtual machine introspection over `PhysMem`; `kva.rs` kernel virtual addresses with no vCPU: TTBR1 from `swapper_pg_dir`, TCR from `va_bits` and the page size, `read_kernel` across pages, the `kimage_voffset` cross-check, #3496)
- `wake.rs`
- `x86/` (the backend-neutral x86_64 machine model, tested on every host: `layout.rs` the board's addresses, `acpi.rs` RSDP/XSDT/FADT/FACS/DSDT/MADT/HPET for a CPU count, `boot.rs` the 64-bit Linux boot protocol: bzImage header, e820, zero page, GDT, identity page tables and `LongModeState`, `inject.rs` the `Inject` seam (MSI-style `Interrupt` messages to a local APIC), `ioapic.rs` the IOAPIC (IOREGSEL/IOWIN, redirection table, remote IRR and EOI, `gsi(n)` lines), `hpet.rs` the HPET (counter on the guest clock, one-shot and periodic comparators, legacy replacement); the seam WHPX and Intel Macs' VMX share)
- `x86/android.rs` (`run`: an Android guest from a `MachineConfig` on the x86 board, `guest_devices` placed by `layout::x86::virtio_slot`; with graphics, the goldfish address space on PCI, the goldfish pipe in an ACPI table, and the GPU's memory in the PCI window above RAM)
- `x86/machine.rs` (the x86 machine: `load` lays a bzImage, initrd, command line, ACPI tables, zero page, GDT and page tables out in RAM; `Board` wires the legacy devices, the IOAPIC, the HPET and the PCI host bridge onto the port and MMIO buses (`add_virtio_pci` puts a virtio device at a slot: BARs from `layout::pci_slot_bars`, INTx on the `_PRT` GSI, MSI-X to the APICs), ISA IRQ n to the 8259 and GSI n (IRQ 0 to GSI 2); `Timers` polls the PIT, RTC and HPET; `start` runs it on the host's hypervisor (`hv::x86`), and its tests on every host with the stub and the interpreter; `examples/x86_boot.rs` boots a kernel to a console line)
- `x86/msi.rs` (PCI MSI-X messages to x86 interrupts: the message address and data decoded, `MsiInject` as the `MsiSink` a PCI function raises into)
- `x86/pic.rs` (the 8259 pair at `0x20`/`0xa0` and the ELCR at `0x4d0`: ICWs, masks, EOI, the INTA cycle)
- `x86/pio.rs` (the port-I/O bus: ranges by port and access width; `GuestNanos`, the guest time the legacy timers count)
- `x86/pit.rs` (the 8254 PIT at `0x40`-`0x43` and port B at `0x61`: modes 0, 2, 3, channel 2's gate, IRQ 0 by `poll`)
- `x86/pm.rs` (PM1a event and control, the 24-bit PM timer, reset on `0xcf9`; power-off and reset as a `StopReason`; suspend to RAM, S3, for a guest that may sleep)
- `x86/probe.rs` (the first-boot check's initramfs: a `newc` cpio with `/dev/console` and a hand-assembled static `/init` that prints `simee-x86-boot-ok` and waits)
- `x86/rtc.rs` (the CMOS RTC at `0x70`/`0x71`: BCD/binary, 12/24-hour, UIP, update/alarm/periodic flags on IRQ 8, how far the alarm is, up to a year ahead)
- `x86/uart.rs` (the 16550A on COM1 `0x3f8`, IRQ 4: THR/LSR/IER/IIR, FIFO, loopback, to the console log)
