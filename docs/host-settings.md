# Android settings per host class

What simee runs Android devices with on each kind of host, and how it knows. `simee doctor --recommend` (the
`doctor` method with `recommend: true`, over MCP too) answers for the host it runs on, from the same code a boot
uses (`crates/emu-avd/src/pick.rs`), so it can't recommend something other than what `emu` does.

```bash
simee doctor --recommend            # after doctor's own report: each setting, why, and a fix
simee doctor --recommend --json     # `recommended` in the report
```

It reads and changes nothing, and needs no network. A setting that a boot uses by itself has
`applied_by_default: true`; any other has to be asked for. `value` is what a boot does now, and `after_fix` what it
would do once `fix` is done. A value that couldn't be read is null and says so. An environment variable that decides
a setting is named in `overridden_by`.

## Where a reason comes from

- `measured`: a table in this repository's documents, which the row links. The numbers stay there.
- `probe`: this host was asked (a device node, `ldd`, `emu -accel-check`, the SDK's folders).
- `estimate`: neither, and the row says what it rests on. `devices_that_fit`, `memory_mb`, `cores` and `huge_pages`
  are always estimates: sizes other than the defaults, and huge pages' effect, haven't been measured.

## The classes

A Linux class is the OS and CPU, whether KVM runs the guest, and the place: a `container` (Docker's or Podman's
marks), a host with a `gpu` (a render node in `/dev/dri`), or `headless`. The place changes the reasons and fixes, not
the values: simee has no GPU backend on Linux yet, so the CPU draws there with a GPU or without. The table is for a
host where everything needed is installed; a test compares it with the code.

| Host class | Runs the guest | `gpu` | Renderer | External memory | Huge pages | Asked of the SDK's emulator |
|---|---|---|---|---|---|---|
| `linux-x86_64-kvm-{gpu,headless,container}` | `kvm` ([measured](benchmarks.md#linux-with-kvm-simees-x86-board-qemu-and-the-sdk-emulator-one-device)) | `lavapipe` ([measured](benchmarks.md#both-on-swiftshader)) | `fork` (probe) | `OpaqueFd` (probe) | `on` (estimate) | `-accel on -gpu lavapipe -no-window -memory 2048 -cores 4` |
| `linux-x86_64-no-kvm-{gpu,headless,container}` | `own_cpu` ([measured](benchmarks.md#linux-without-kvm-simees-own-x86-64-cpu-and-patched-qemu-4841)) | `lavapipe` (estimate) | `fork` (probe) | `OpaqueFd` (probe) | `on` (estimate) | `-accel off -gpu lavapipe -no-window -memory 2048 -cores 4` |
| `linux-arm64-kvm-{gpu,headless,container}` | `kvm` (probe) | `lavapipe` (estimate) | `fork` (probe) | `OpaqueFd` (probe) | `on` (estimate) | `-accel on -gpu lavapipe -no-window -memory 2048 -cores 4` |
| `linux-arm64-no-kvm-{gpu,headless,container}` | nothing: see below | | | | | |
| `macos-arm64` | `hvf` (probe) | `host` ([measured](research/renderers.md#recommendation-defaults-per-api)) | `fork` (probe) | does not apply | does not apply | `-accel on -gpu host -memory 2048 -cores 4` |
| `macos-x86_64` | nothing: see below | | | | | |
| `windows-x86_64` | nothing: see below | | | | | |
| `windows-arm64` | nothing: see below | | | | | |

The last column is the nearest command line for Google's emulator (`emulator -avd NAME ...`), `stock_equivalent` in
the report. `-no-window` is there where no display was found.

### Classes that boot no guest

`supported` is false, and `why` and `instead` say what to do:

- arm64 Linux without KVM: simee's own CPU is x86-64, so an arm64 host has KVM or nothing. With KVM, no Android image
  has been booted on arm64 hardware yet, and the row says so.
- Intel Macs: simee has no backend for their hypervisor (#242).
- x86_64 Windows: guests don't boot yet (#2250). `why` adds the state of the Windows Hypervisor Platform.
- arm64 Windows: simee ships no build of `emu` for it.

Boot the devices on an Apple silicon Mac or an x86_64 Linux host. Unit tests that need Android's runtime and no
device run on those two without an emulator ([host-test.md](host-test.md)).

## What falls back

- **A library of simee's lavapipe is missing** (`libxshmfence.so.1` in a slim container): on x86_64 a boot runs
  SwiftShader, which is slower. `x11_libs` names the library and gives the `apt-get` line. On arm64 the renderer
  doesn't start.
- **Google's renderer loads** where simee's isn't installed: SwiftShader draws. `emu -provision-renderer` installs
  simee's.
- **No `/dev/udmabuf`**: nothing changes, since memory is shared as opaque file descriptors. Only
  `EMU_RENDERER_FEATURES=VulkanExternalMemoryMode:DmaBuf` needs it, and `external_memory` fails where that is set and
  the device can't be opened ([android.md](android.md#rendering-modes)).
- **`/dev/kvm` can't be opened**: on x86_64 simee's own CPU runs the guest, several times slower. In a container the
  device has to be passed in ([install.md](install.md#linux-a-container-image)).

`guest_egl` has one entry per installed image of the host's ABI: the GLES driver its guest gets
([which images](android.md#which-images-get-the-vulkan-only-renderer)) and whether it boots here.

## Pinning settings in a project

`simee.toml` (or `.simee/android.toml`), the file that names a project's images, can pin the settings, with one table
per OS and CPU:

```toml
[android.host.linux-x86_64]
accel = "on"                  # auto, on (KVM or an error) or off (simee's own CPU)
gpu = "lavapipe"              # a -gpu mode
renderer_source = "fork"      # fork (simee's) or prebuilt (Google's)
external_memory = "OpaqueFd"  # OpaqueFd or DmaBuf; Linux only
huge_pages = true             # Linux only
memory_mb = 3072
cores = 4

[android.host.macos-arm64]
gpu = "host"
```

`linux-arm64` is the third class; those that boot no guest have no table. A container and a host of the
same OS and CPU share a table.

- **What wins**: a flag or parameter (`-gpu`, `memory_mb`), then an environment variable, then the pin, then the AVD's
  `config.ini`, then simee's pick. `-accel auto` and `-thp auto` are flags like any other. `emu` prints which pins it
  used.
- **`memory_mb` and `cores` are for phones, tablets and foldables.** A watch, a TV, a car or a headset keeps what its AVD
  asks for. The other keys are about the host and apply to every device.
- **What reads it**: `simee boot` and `simee boot-many` find the file from your directory up, and `emu` started by hand
  from its own. The API's `boot` and `boot_many` take it as `project_file`, an absolute path, and their result names it
  as `project_file` where it pinned something. A server never looks for a file itself, nor does an emulator it starts,
  so one project's pins don't reach another's devices. A device that runs already keeps its settings, and one that `link`
  restarts to set up a watch comes back with the pins it had.
- **`huge_pages = true` gives way to a balloon.** Huge pages work against it, so with `-balloon` (`balloon`) guest memory
  asks for none, pinned or not. Only `-thp on` has both.
- **`accel = "off"`** is a host without KVM in every way: a boot waits 900 s and not 300, and `lower_memory` applies.
- **Mistakes are errors**: an unknown key or class, or a value the class can't use, stops the boot and names the file
  and key, whichever class this host is. In `doctor --recommend` it is a finding (`project_file`), and the rest of the
  report stands.
- **`doctor --recommend`** shows each pin on its row (`pinned`). One that `differs` from simee's pick says whether the
  pick is known to be better, and a pin this host can't have (KVM that doesn't open, a renderer that isn't installed)
  fails its row.
