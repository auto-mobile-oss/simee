# Host GPU on Linux (`-gpu host`): research, and results

Lane: draw on the host's GPU where a Linux host has one (#4032 x86_64, #2239 arm64, #2727 frames without copies). How it works and how
to verify it: [docs/host-gpu.md](../../host-gpu.md). **No real GPU was tested when this was written; the numbers below are shared-runner
runs with lavapipe as the driver and prove the path, not a speed.**

## Options compared

| Option | For | Against | Chosen |
|---|---|---|---|
| The loader's own driver, renderer unchanged (`ANDROID_EMU_VK_ICD` unset) | gfxstream already takes what the loader offers and prefers a GPU to a CPU device; no renderer release; the same code for Mesa and NVIDIA | the renderer must be built with a loader-compatible driver path; a software device is possible, so it is checked in a probe | **yes** |
| Name a Mesa ICD manifest per GPU (`-gpu-driver`) | exact | the user must know the file; exists already as `-gpu-driver`, stays | kept as is |
| Import the guest's memory into the driver (`VK_EXT_external_memory_host`) instead of exporting the driver's | no mapping of a driver fd | drivers rarely have the extension (v3dv likely not); needs the renderer's `SystemBlob` path and a fork change | only lavapipe, as now |
| `auto` goes to the GPU | best for users | nobody has measured a GPU: a GPU driver that fails late breaks a boot lavapipe would finish | no: `auto` stays on lavapipe until a measurement says otherwise |

## What gfxstream needs from the driver, and the GPUs

Read from gfxstream's host Vulkan code (Apache-2.0) and published driver support on 2027-01-01 by a research pass; cells marked `?` have no
published source found. Source files: `host/vulkan/vk_common_operations.cpp` and `host/vulkan/external_memory.cpp` of
https://github.com/google/gfxstream.

- Vulkan 1.1 or newer expected; one graphics queue family (one queue is created).
- Device choice: `ANDROID_EMU_VK_SELECT_GPU` (an index or a case-insensitive name part), else a score: discrete 2000, integrated 1000, CPU 600,
  plus a version term. So a host with a GPU and lavapipe draws on the GPU.
- External memory on Linux: the default candidate is opaque descriptors (`VK_KHR_external_memory_fd`); dma-buf (`VK_EXT_external_memory_dma_buf`)
  and host allocation (`VK_EXT_external_memory_host`, one memory type only) only by name. NVIDIA is blocklisted for dma-buf.
- Optional and used when present: `VK_KHR_sampler_ycbcr_conversion`, `VK_EXT_image_drm_format_modifier`, `VK_KHR_swapchain`.
- The fork (https://github.com/auto-mobile-oss/gfxstream/pull/12) asks `vkGetPhysicalDeviceExternalBufferProperties` first, and without
  dma-buf export gives host-visible blobs shared memory. An open upstream change (https://github.com/google/gfxstream/pull/267) falls back to
  `/dev/udmabuf` for drivers that reject `OPAQUE_FD_BIT` for images.

| GPU (driver) | API | fd | dma-buf | semaphore fd | host ptr | Verdict | Source |
|---|---|---|---|---|---|---|---|
| Raspberry Pi 5, V3D 7.1 (v3dv) | 1.3 | yes | yes | yes | ? (likely no) | likely | https://docs.mesa3d.org/relnotes/24.3.0, https://forums.raspberrypi.com/viewtopic.php?t=387576 |
| Raspberry Pi 4, V3D 4.2 (v3dv) | 1.3 | yes | yes | yes | ? | maybe (slow) | same |
| Asahi M1/M2 (Honeykrisp) | 1.4 | yes with PRIME | yes with PRIME | yes with PRIME | ? | likely | https://alyssarosenzweig.ca/blog/vulkan-14-sur-asahi-linux.html |
| Jetson Orin (L4T) | 1.3 on L4T 36.3 | yes | yes | ? | ? | maybe | https://developer.nvidia.com/embedded/jetson-linux-r363 |
| AMD (RADV) | 1.4 | yes | yes | yes | yes | likely | https://mesamatrix.net/ |
| Intel (ANV) | 1.4 | yes | yes | yes | yes | likely | https://mesamatrix.net/ |
| NVIDIA proprietary, x86_64 | 1.4 | probably | probably | probably | yes | renders; its opaque fd isn't known to be mappable | https://docs.vulkan.org/refpages/latest/refpages/source/VK_KHR_external_memory_fd.html |
| Adreno (Turnip) | 1.4 | yes | yes | yes on msm, no on KGSL | ? | likely on msm | https://github.com/lfdevs/mesa-for-android-container/pull/121 |
| Mali (PanVK, Panthor) | 1.4 | yes since 24.3 | yes since 24.3 | yes since 24.3 | ? | maybe | https://docs.mesa3d.org/relnotes/24.3.0 |

The claim that Mesa's opaque descriptors are dma-bufs `emu` can map is Mesa's design as remembered and was not verified against Mesa's source
here. To check it on a machine: run a boot with `-gpu host`; a descriptor that can't be mapped prints `emu: gpu: <driver> gave the guest memory
that emu can't map`.

## Results

Shared GitHub runners, lavapipe as "the host's driver" (`EMU_HOST_GPU_ALLOW_SOFTWARE=1`), one AVD and one first boot per arm, API 36 google_apis,
`.github/workflows/host-gpu.yml` ([run 53104309768](https://github.com/auto-mobile-oss/simee/actions/runs/53104309768), 2027-01-01, one round).
Not publishable (docs/research/bench-protocol.md): one round on a shared machine.

| Runner | Arm | Probe | `emu: boot completed` | Launcher drawn (from launch) |
|---|---|---|---|---|
| ubuntu-24.04 (x86_64, KVM) | `-gpu host`, lavapipe through the loader, opaque descriptors only | passed, `OpaqueFd` | 15 s | 38 s, a swipe changed the screen |
| ubuntu-24.04 (x86_64, KVM) | `-gpu lavapipe` (simee's, shared memory) | n/a | 16 s | 39 s |
| ubuntu-24.04-arm (simee's own CPU, `EMU_ARM_CPU=interpreter EMU_ARM_TRANSLATE=1`) | `-gpu host`, same | passed, `OpaqueFd` | 280 s | 301 s (console screenshot; no arm64 adb) |
| ubuntu-24.04-arm | `-gpu lavapipe` | n/a | 265 s | 285 s |

What it shows: the probe, the fallback, the loader's driver with no driver named, opaque descriptors exported by the driver and mapped by `emu`
(no shared memory of the renderer's), and a drawn launcher, on both architectures. The two arms are within the noise of one shared runner each; a
software driver can't show what a GPU does. Without `EMU_HOST_GPU_ALLOW_SOFTWARE=1` the same host refuses llvmpipe as a GPU and the plan says
`vulkan    lavapipe (-gpu host: the only Vulkan device the loader offers is llvmpipe ..., which draws on the CPU; ...)`.

Not tested: any real GPU; a GPU with cache-incoherent exported memory ([#6524](https://github.com/auto-mobile-oss/simee/issues/6524)); a
driver whose opaque descriptors can't be mapped, found by the probe and not only at a blob ([#6523](https://github.com/auto-mobile-oss/simee/issues/6523));
the display read-back without a copy (#2727, needs the renderer's device); the numbers on real hardware ([#6522](https://github.com/auto-mobile-oss/simee/issues/6522)).
