# VM snapshots in `emu`

Save a running Android device, load it later, and running apps continue
([#173](https://github.com/auto-mobile-oss/simee/issues/173)). Only the state file's format is built: `avd snapshot` answers `KO`
(`apps/emu/src/console.rs`), and no part of the machine can be serialized. `device_snapshot`, which saves apps, their data
and settings, is a different feature and stays.

## What has to be saved

| Part | State today | What a snapshot does |
| --- | --- | --- |
| Guest RAM | Anonymous private memory (`emu-hvf` `GuestRam`) | Writes a sparse file, zero pages by content (not residency); loads it mapped private, so pages are read as used |
| vCPUs | Only boot registers are set and a few read | Every register, including SIMD, system registers, power state (PSCI or MP state) and pending events, read on the vCPU's own thread |
| Interrupt controller | In the hypervisor (HVF, KVM arm64) or in `emu` (x86 board) | HVF: `hv_gic_state_*` and the ICC registers; KVM: device attributes; x86: the IOAPIC, PIC, LAPIC |
| Guest counter and clock | `clock.rs` | The counter continues from the saved value; the guest's wall time is set from the host after the load |
| virtio transport and queues | Dropped by every stop path | Registers, features, ring positions and in-flight chains |
| virtio devices | In worker threads | blk (drain first), vsock connections, console ports, input, snd streams, balloon; net and Wi-Fi drop queued frames |
| Other devices | | UARTs, RTC, battery, PCI config, goldfish pipe and address space, Intel HDA (API 29 to 31), x86's PIT, HPET, CMOS and PM |
| Pipe services | Handlers behind `Box<dyn PipeHandler>` | Small state (sensors, GPS, clipboard, ...) is saved; connections whose client reconnects (adb) are closed |
| Disks | Files in the AVD | Cloned at the same moment as RAM; RAM and disks are only valid together |
| Network | The user-mode NAT | Host sockets are not saved: guest TCP connections get a reset |
| GPU | In the host renderer | See "Graphics" |

## Order of a save

1. Stop host input (console, gRPC, display socket, adb listener).
2. Hold the vCPUs (the clock's `Gate`), including powered-off and idle ones; each saves its own registers.
3. Drain the threads that write guest memory (disk, net, vsock, console, input, sound, GPU, pipes).
4. Write the interrupt controller, devices, RAM and disk clones into a temporary directory; rename it into place.
5. Resume.

A load builds the machine from the manifest, checks it, restores RAM, devices, the interrupt controller and vCPUs, sets
the counter offset, and only then runs. It is a new process: the console's `load` on a running device restarts the machine
inside `emu` on the same ports.

## Files and compatibility

A snapshot is `<avd>/simee/snapshots/<name>/`: `state.bin` (versioned sections, one per device, with the one a load
checks first; `crates/emu-vmm/src/snapshot.rs`), `ram.bin` (sparse) and disk clones. The stock emulator's `<avd>/snapshots/` is never touched.

A load refuses, before it creates the machine, a snapshot whose `emu` build, host CPU (ID registers or CPUID), host OS
version (HVF's interrupt controller blob), vCPU count, RAM size, page granule, device list, features or image differ.
A `state.bin` is data from a file: every length and index in it is checked. Moving a snapshot between hosts (a bundle,
`sim-bundle`) is later work.

## Stock behaviour to match

- Console: `avd snapshot list | save <name> | load <name> | del <name>`, ending `OK` or `KO: <reason>`.
- AutoMobile's `deviceSnapshot` (`utils/android-cmdline-tools/vmSnapshot.ts`) sends `save`, `load` and `del`, waits 30 s,
  and rejects names with spaces or control characters. It treats "snapshot ... not found" or "does not exist" in a `del`
  reply as done.
- Flags: `-snapshot <name>`, `-snapshot-list`, `-no-snapshot`, `-no-snapshot-load`, `-no-snapshot-save`,
  `-force-snapshot-load`, `-check-snapshot-loadable <name>` (help text of stock 37.2.13). Stock also loads and saves
  `default_boot` by itself (quick boot).

Not yet captured from a stock emulator: the exact `list` table and the `KO` texts of a failed load. Capture them before the
console piece.

## Graphics

The guest's GPU state is the hard part. A restore into an empty renderer leaves a guest that crashes its graphics
processes and never draws again ([software-mode-profile.md](../research/software-mode-profile.md) section 7). Restarting
SurfaceFlinger or the framework ends the apps, and Android treats a lost Vulkan device as fatal. So running apps continue
only if the GPU state comes back whole. Two routes:

- **Save the host renderer.** simee's gfxstream fork holds upstream's snapshot code, but its release build (Meson) does not
  compile the front end, so `stream_renderer_snapshot` returns an error. It needs the front-end flag and protobuf in the
  build, the `VulkanSnapshots` feature on from boot, and `emu` re-attaching guest memory and blob mappings after a load.
  Unknown: whether it works on MoltenVK and KosmicKrisp. Apps that ask for Vulkan 1.4 make a save fail.
- **Draw inside the guest** with simee's Android lavapipe, so the host holds no GPU state (Cuttlefish snapshots only this
  way). The SDK images' gralloc and composer use the host renderer, so whether this can work on them at all is being
  tested on a KVM runner. It draws on the guest's CPU: a mode, not the default.

The first check of the renderer route needs no release: build the fork with the front end, then save and restore the
renderer inside one `emu` process with the vCPUs held.

## Backends

x86-64 KVM first: CI's hosted runners have real KVM, and `emu-kvm` already reads most of a vCPU. Then the Mac
(Hypervisor.framework, macOS 15 or newer) and arm64 KVM. WHPX and simee's software CPUs later. The container backend has
no VM and is separate work.

simee's software arm64 CPU (`EMU_ARM_CPU=interpreter`) gains the most from a load, since its boot is the slowest. All
of its state is data in `emu`'s process: registers (`emu-a64cpu`), GIC and timers (`emu-gicv3`) and RAM, with the timer
counter's offset set on a load. Translated code and TLBs start empty, and `EMU_ARM_NATIVE`'s stub processes end before a
save and start again after a load.

## Pieces

Each is one pull request with tests. Pieces 1 to 5 do not depend on the graphics choice.

1. The file format: manifest, versioned sections, compatibility check. Pure; round trips and hostile input on every host.
2. Queue and transport state for virtio (MMIO and PCI), with rings restored at saved positions.
3. RAM: write the sparse file, load it private. On HVF first a probe that `hv_vm_map` stays coherent over a private file
   mapping (host and guest writes, file unchanged).
4. vCPU threads run a save or restore job while held by the `Gate`.
5. x86-64 KVM vCPU state (XSAVE, XCR, MSRs, LAPIC, events, MP state) and the x86 board devices.
6. Device state: blk with disk clones, vsock, console, input, the rest.
7. Save and load on x86-64 KVM end to end, in CI: a process started before the save still runs after the load.
8. Console commands, flags, `sim-android`'s `vm_snapshot`, the AutoMobile harness's `deviceSnapshot`.
9. Graphics, by the route chosen.
10. HVF vCPU and GIC state, then arm64 KVM.
11. Measure: save time, load time and how much of RAM is still shared after 1 and 10 minutes, against stock.

## Not in the first version

- **Quick boot** (stock saves on exit and loads on start by itself). The first version saves and loads only when asked:
  the snapshot flags are accepted, and saving or loading by itself is not done. Matching stock is the goal, so this
  comes back once restore is proven.
- **Snapshots moved between hosts.** A load takes only a snapshot of the same host, `emu` build and OS version, and says
  why it refuses another. Portable bundles come later.
- Live saves while the guest runs.
- API 29 to 32 guests with GLES over the goldfish pipe, whose renderer channels have no snapshot call.
