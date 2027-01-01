# Drawing on the host's GPU on Linux

`emu -gpu host` draws Android on the host's own Vulkan driver (Mesa's RADV, ANV, v3dv, Turnip, PanVK, Honeykrisp; NVIDIA's) instead
of lavapipe, which draws on the CPU ([#4032](https://github.com/auto-mobile-oss/simee/issues/4032) on x86_64,
[#2239](https://github.com/auto-mobile-oss/simee/issues/2239) on arm64). On a host whose CPU already runs the guest (simee's own
arm64 CPU, `EMU_ARM_CPU=interpreter`) the drawing is the part that can move elsewhere.

**No real GPU has run this yet.** What is tested is the selection, the probe, the fallback and the whole path with lavapipe as the
host's driver (below). `auto` and the default stay on lavapipe until someone has measured a GPU with the commands in
[Verify on your hardware](#verify-on-your-hardware) and the result is in
[research/arm64-speed/host-gpu.md](research/arm64-speed/host-gpu.md).

## How it is chosen

| `-gpu` (or `hw.gpu.mode`) | Linux, x86_64 and arm64 |
|---|---|
| unset, `auto`, `lavapipe`, `swangle`, ... | as before: simee's lavapipe (x86_64 without it: SwiftShader) |
| `host` | the host's GPU if its probe passes, else what the default runs, with the reason on stderr |
| `-gpu-driver <manifest>` | that driver, as before; the probe isn't run |

The probe is `emu -probe-host-gpu <lib64>`, run by `emu` itself in a child process, because the renderer starts Vulkan once per
process and a driver that crashes or hangs there must not take the boot with it. The child starts the renderer exactly as a boot does,
with the Vulkan loader's own drivers (no `ANDROID_EMU_VK_ICD`, so `VK_DRIVER_FILES` and `ANDROID_EMU_VK_SELECT_GPU` are honored), and
reports the device that drew and how its memory is shared. The boot then goes on with the GPU only if:

- `/dev/dri/renderD*` can be opened, where there is one (else the reason names `usermod -aG render` and `--device /dev/dri`);
- the renderer brought Vulkan up;
- the device is not one that draws on the CPU (`llvmpipe`, `lavapipe`, `softpipe`, SwiftShader, WARP): **a software driver is never taken
  for a GPU**, so a host with only Mesa's software driver runs lavapipe and says "the only Vulkan device the loader offers is llvmpipe";
- the driver can share its memory with the guest (`VK_KHR_external_memory_fd`, the renderer's `NotSupported` check, #4159);
- the probe finished in 90 s and didn't crash.

Any other outcome is the default driver and one line, for example
`emu: -gpu host: the renderer found no Vulkan driver; install the Vulkan loader (libvulkan1) and the GPU's driver ...; running lavapipe (software Vulkan) instead`.
`emu -avd NAME -gpu host -dry-run` runs the probe and prints it in the `vulkan` line, without booting.

## What stops it (and what doesn't)

| Question | Answer |
|---|---|
| Driver discovery | The Vulkan loader's (`libvulkan.so.1`, the host's `icd.d`). The renderer's overlay has no loader on arm64, so the host needs `libvulkan1` and its GPU's driver. The renderer prefers a discrete GPU over an integrated one over a CPU device, so a host with both a GPU and lavapipe draws on the GPU. |
| Vulkan features and extensions | Vulkan 1.1 or newer with a graphics queue; `VK_KHR_external_memory_fd` for what the guest maps; `VK_KHR_sampler_ycbcr_conversion` and `VK_EXT_image_drm_format_modifier` are used when present. Sources: the [gfxstream host code](https://github.com/google/gfxstream/blob/main/host/vulkan/vk_common_operations.cpp), which is the renderer's. |
| Memory the guest maps | The guest's host-visible Vulkan memory is a blob. The renderer exports the driver's allocation as a file descriptor (`vkGetMemoryFdKHR`, opaque by default; `EMU_RENDERER_FEATURES=VulkanExternalMemoryMode:DmaBuf` asks for dma-bufs) and `emu` maps it (`BlobWindow`, `crates/emu-vmm/src/virtio/blob_window.rs`). Mesa's drivers make an opaque descriptor from a dma-buf, which can be mapped; NVIDIA's proprietary driver's is not known to be. A descriptor that can't be mapped stops that blob with a line naming the driver and the fix (`-gpu lavapipe`). |
| No KVM memory slot | On simee's own CPU there is no slot: the CPU keeps the mapping's owner and reads the guest's graphics memory through it (`hv::map_memory`, docs/design/arm64-translator.md). Nothing in the GPU path needs KVM. Under KVM the same mapping is a memory slot, which follows the host's mapping. |
| Frames to the display socket | Unchanged: a read-back from the posted image into the frame ring. The GPU makes the drawing faster; the copy per frame stays until [#2727](https://github.com/auto-mobile-oss/simee/issues/2727) (dma-buf frames), which needs the renderer's device: not built here. |
| Cache coherence of the mapped memory | Not tested. The driver's host-visible memory types are what the mapping follows; a driver that exports non-coherent memory would need a dma-buf sync around the guest's accesses. Look for garbage in drawn frames when testing on a real board. |

## Tested without a GPU

- Selection, the table above, and `auto` never choosing the GPU: `crates/emu-avd/src/gpu.rs` and `pick.rs` tests.
- The probe's verdicts, that a software device is refused and that a render node nobody can open names the fix: `apps/emu/src/hostgpu.rs` tests,
  with a shell script standing in for the child.
- The fallback to the default driver, with the reason: `instance.rs` (`linux_drawing`).
- A blob whose descriptor can't be mapped: `blob_window.rs`.
- The whole path with lavapipe as the host's driver, `EMU_HOST_GPU_ALLOW_SOFTWARE=1`, on x86_64 and arm64 hosted runners
  (`.github/workflows/host-gpu.yml`, `scripts/ci/host-gpu-standin.sh`): the probe, then a boot to a drawn launcher with the
  memory shared as opaque descriptors and nothing of the renderer's own shared memory. That shows the path works, not that a GPU
  does: lavapipe's descriptors are memory by design.

## Verify on your hardware

Needs a Linux host (Raspberry Pi 5, an Asahi Mac, a Jetson, a PC with an AMD, Intel or NVIDIA GPU), an SDK with the renderer and an API 36
image: `emu -provision 36 -tag default` (and `emu -provision-renderer` on x86_64).

```bash
# 1. What the Vulkan loader offers: a GPU with a graphics queue, and the extensions the renderer needs.
vulkaninfo --summary
vulkaninfo 2>/dev/null | grep -E 'deviceType|VK_KHR_external_memory_fd|VK_EXT_external_memory_dma_buf|VK_KHR_sampler_ycbcr_conversion'
# 2. Permission to the GPU: renderD128 must be readable and writable by you.
ls -l /dev/dri/; id        # sudo usermod -aG render,video $USER, then log in again
# 3. The probe, without booting. Expect: vulkan    host (rendering on <your GPU>, memory shared as OpaqueFd)
emu -avd NAME -gpu host -dry-run | grep vulkan
# 4. A boot. Expect "emu: -gpu host: rendering on <your GPU>" and a drawn launcher; a fallback line says why it isn't.
emu -avd NAME -gpu host -verbose -no-window        # arm64 without KVM: EMU_ARM_CPU=interpreter EMU_ARM_TRANSLATE=1
adb -s emulator-5554 exec-out screencap -p > launcher.png
# 5. The same boot on lavapipe, on the same host and day, for the comparison.
emu -avd NAME -gpu lavapipe -verbose -no-window
# 6. Measure (3 rounds or more, each arm cold): boot time, frames, CPU.
scripts/android-jank.sh emulator-5554         # frame pacing in the launcher
EMU_RENDERER_FEATURES=VulkanExternalMemoryMode:DmaBuf emu -avd NAME -gpu host ...   # dma-bufs instead, if step 4 drew nothing
ANDROID_EMU_VK_SELECT_GPU=<index or name> emu -avd NAME -gpu host ...               # more than one GPU
```

Record the host (`lscpu`, `vulkaninfo --summary`, kernel, Mesa version), the boot time, the jank numbers and the `emu` CPU of each arm in a
file under `docs/research/arm64-speed/`, and what failed with the log line. `docs/research/bench-protocol.md` says when it is
publishable; a shared machine's isn't.

## Which GPUs are likely to work

From published Vulkan support, 2027-01-01, none run here. `fd`: `VK_KHR_external_memory_fd`; `dma-buf`: `VK_EXT_external_memory_dma_buf`;
yes means a published source says so (research notes: [research/arm64-speed/host-gpu.md](research/arm64-speed/host-gpu.md)).

| GPU (driver) | Vulkan | fd, dma-buf | Mapped by `emu`? | Likely |
|---|---|---|---|---|
| AMD (RADV), Intel (ANV) on x86_64 | 1.4 | yes | Mesa: dma-buf backed | likely |
| Raspberry Pi 5 (V3D 7.1, v3dv) | 1.3 | yes | Mesa: dma-buf backed | likely; one graphics queue, modest speed |
| Asahi Mac (Honeykrisp) | 1.4 | yes, needs the kernel's PRIME | Mesa: dma-buf backed | likely |
| Qualcomm Adreno (Turnip) | 1.4 | yes on DRM/msm; no semaphore fd on KGSL | Mesa: dma-buf backed | likely on msm-DRM |
| Arm Mali (PanVK, Panthor) | 1.4 | yes since Mesa 24.3 | Mesa: dma-buf backed | maybe: newer Mali first |
| Raspberry Pi 4 (V3D 4.2) | 1.3 | yes | Mesa: dma-buf backed | maybe: slow GPU |
| NVIDIA Jetson Orin (L4T) | 1.3 on L4T 36 (check the JetPack) | yes (NVIDIA's sample enables them) | not known | maybe |
| NVIDIA proprietary, x86_64 | 1.4 | probably | opaque descriptors are not dma-bufs; gfxstream blocklists NVIDIA for dma-buf | unlikely to map: expect the fallback line |

"Mesa: dma-buf backed" is Mesa's design as understood, not something checked here: the test is step 4 above.
