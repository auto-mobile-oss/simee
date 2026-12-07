# crates/emu-vmm: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

- `acpi.rs` (the SSDT that describes the pipe to x86 guests)
- `board.rs` (DT)
- `boot.rs`
- `bus.rs`
- `clock.rs` (the guest clock's runtime, #187: the `Gate` vCPUs pass before each entry, holds and offsets, a step's sub-steps, the rate driver, `ClockBackend` for each hypervisor; the PL031 reads its lead)
- `devices/` (PL011, PL031, goldfish; `pci.rs`: config space with capabilities, arm64's ECAM host and x86's type 1 `PciBus` with stock's i440FX and PIIX3, whose `config_address_*`/`config_data_*` the port bus calls for `0xcf8`/`0xcfc`)
- `disk.rs`
- `display.rs` (`FrameStore`)
- `hv/` (the hypervisor seam: one backend per host, each owning its vCPU run loop; `hvf.rs` has HVF's PSCI, WFI and wakers)
- `layout.rs`
- `machine.rs` (`run`)
- `modem/`
- `notify.rs` (`Waker`/`Wakeup`: the pollable wakeup a thread asleep in `poll` is woken by; a socket pair on unix, loopback TCP on Windows)
- `pipe/` (adb bridge, qemud services incl. `car.rs`, the vehicle HAL, and `xr.rs`, Android XR's `xr_service`)
- `profile/` (the whole-system profiler's guest-memory half, #186: the stage-1 page-table walk, the frame-pointer unwind, the sampler's schedule, overhead and budget behind the `VcpuRegs` trait a backend implements)
- `soft.rs` (software mode: QEMU's command line for stock's x86 board, the device set it serves, QEMU's supervision); `examples/soft_devices.rs` serves the whole software-mode device set. Everything but `machine.rs`, `hv/` and `virtio/gpu.rs` builds and tests on Linux: put device logic there, not behind the hypervisor.
- `vcpu.rs` (what every backend shares: stop protocol, exit counters, MMIO dispatch, syndrome decoding)
- `vfio_user.rs` (serves a PCI function over vfio-user: the goldfish address space, and the goldfish pipe's carrier)
- `vhost_user.rs` (serves a device to QEMU over vhost-user, for software mode on Linux; `examples/vhost_user_vsock.rs`)
- `virtio/` (mmio transport; `pci.rs` the modern virtio-pci transport with MSI-X through `irq::MsiSink` and INTx as fallback; `transport.rs` the negotiation, status and activation both share; queue, blk, rng, vsock, gpu with `legacy_asg.rs` (API 31–33's address-space graphics on the renderer's protocol), input incl. XR's dual-mode mouse, console, snd)
- `wake.rs`
- `x86/` (the backend-neutral x86_64 machine model, tested on every host: `layout.rs` the board's addresses, `acpi.rs` RSDP/XSDT/FADT/FACS/DSDT/MADT/HPET for a CPU count, `boot.rs` the 64-bit Linux boot protocol: bzImage header, e820, zero page, GDT, identity page tables and `LongModeState`, `inject.rs` the `Inject` seam (MSI-style `Interrupt` messages to a local APIC), `ioapic.rs` the IOAPIC (IOREGSEL/IOWIN, redirection table, remote IRR and EOI, `gsi(n)` lines), `hpet.rs` the HPET (counter on the guest clock, one-shot and periodic comparators, legacy replacement); the seam WHPX and Intel Macs' VMX share)
