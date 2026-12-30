# gfxstream from source: licenses and a pinned build recipe

Research for [#2239](https://github.com/auto-mobile-oss/simee/issues/2239) (arm64 Linux graphics),
the first target of the one recipe [#2102](https://github.com/auto-mobile-oss/simee/issues/2102)
(the renderer simee owns) will extend. The owner decision of 2026-12-08 puts arm64 Linux first.
Per #2102 there is one recipe and one pin: a new target (macOS arm64, a newer revision) edits
`scripts/gfxstream/pins.env` and `build.sh`, it does not add a second.

On arm64 Linux, `emu` has no renderer: Google ships `libgfxstream_backend` in the SDK's `emulator`
package for macOS, Linux x64 and Windows x64 only (`crates/emu-sdk/src/renderer.rs`). This page
answers the two questions that come before any CI job or provisioning code:

1. May simee build and redistribute gfxstream and what it loads, and does anything copyleft come
   with it? (Yes, and no. [Licenses](#licenses).)
2. What exact commands build `libgfxstream_backend.so` from source, and does the result export what
   `crates/emu-gfxstream` loads? (`scripts/gfxstream/build.sh`; [Recipe](#recipe) and
   [What was run](#what-was-run).)

Not in this page's scope, and not done: the arm64 CI job (`.github/workflows`), provisioning the
build through `emu-sdk`, the Vulkan ICDs and ANGLE ([Not yet](#not-yet)).

## Options compared

| Option | What it is | Verdict |
| --- | --- | --- |
| Meson build of the host backend (`meson.build`, `host/meson.build`) | Builds `libgfxstream_backend` from the checkout alone: the Vulkan loader, ANGLE and the ICDs are opened at run time, so nothing else is fetched. Upstream's README names it the build for Linux guests on Linux hosts. | **Chosen.** Built here in 220 s with 2 jobs; bit-identical twice. |
| Bazel (`MODULE.bazel`, `BUILD.bazel`) | The README's "host server for virtual device host tooling". Pulls LLVM 18 (toolchains_llvm), ANGLE, SwiftShader, Mesa and libdrm as pinned git repositories and builds them with the library. | Needed for the ICDs and ANGLE later; too heavy for this VM (3.8 GiB) and for a first pin. Its pins are reused below. |
| CMake (`CMakeLists.txt`) | "Historically used for the Goldfish host backend", from inside an AOSP checkout or standalone. | Not tried: no advantage over Meson for a standalone checkout. |
| Soong (`Android.bp`) | Needs an AOSP tree. | Not usable standalone. |
| The SDK's prebuilt | What simee loads today on x64 and macOS. | No arm64 Linux build exists. |

Sources: upstream's `README.md` "Building" section and build files at the pinned revision; the
repository is [google/gfxstream](https://github.com/google/gfxstream), a mirror of AOSP's
`platform/hardware/google/gfxstream`.

Two findings about the Meson build at this revision, both encoded in `build.sh`:

- `-Ddecoders=vulkan` does not compile: `host/frame_buffer.h` includes `gles_compat.h`, which only
  the GLES decoder's include path provides. `-Ddecoders=auto` (GLES, Vulkan, composer) builds. The
  GLES translator is linked in statically; the GL implementation (ANGLE's `libEGL`/`libGLESv2`) is
  opened at run time, so a Vulkan-only renderer (docs/android.md "Vulkan-only renderer") works with
  the same library.
- Meson 1.12.1 is pinned as a hash-checked wheel, unpacked and run as a module, because the build
  VM's `python3 -m venv` may lack pip (`ensurepip`) and upstream states no minimum version.

## Licenses

Checked by reading each component's license file at the pinned revision (gfxstream's own tree,
upstream repositories for the rest) on 2026-12-09. It is a top-level audit, not a generated
bill of materials; the follow-up that builds the ICDs repeats it for what those pull in, from the
tree actually built.

| Component | Where | License | In `libgfxstream_backend.so`? | Redistribute the built library? |
| --- | --- | --- | --- | --- |
| gfxstream (`host/`, `common/`, `codegen/`) | pinned checkout | Apache-2.0 (`LICENSE`; every SPDX line in `host`, `common`, `codegen` is Apache-2.0, one is `MIT OR Apache-2.0`) | yes | yes, with `LICENSE` |
| Vulkan headers and registry copy (`third_party/vulkan`, `vulkan_docs`) | vendored | Apache-2.0 | headers only | yes |
| OpenGL/EGL headers (`third_party/opengl`) | vendored | MIT (Khronos) | headers only | yes |
| renderdoc API header (`third_party/renderdoc`) | vendored | MIT | headers only | yes |
| glm (`third_party/glm`) | vendored | MIT, or the Happy Bunny License (a modified MIT) | headers only | yes, keep the notice |
| libdrm headers (`third_party/drm`) | vendored | MIT | headers only | yes |
| X11 and xcb headers (`third_party/x11`, `xcb`) | vendored | MIT-style | headers only | yes |
| stb (`third_party/stb`) | vendored | MIT or public domain | if compiled in | yes |
| astc-encoder (`third_party/astc-encoder`) | vendored | Apache-2.0 | if compiled in (compressed textures) | yes |
| Fuchsia headers (`third_party/fuchsia`) | vendored | BSD-3-Clause | no (Fuchsia builds) | yes |
| libstdc++, libgcc_s, libm, libc | host system | GPL-3.0 with the GCC Runtime Library Exception; LGPL-2.1+ for glibc | linked dynamically, **not bundled** | yes: nothing of theirs ships; the verify step refuses any other `NEEDED` entry |
| System Vulkan loader, `libX11`, `libxcb` | host system | Apache-2.0, MIT | not linked; `dlopen`ed or headers only | n/a, not shipped |
| ANGLE (`libEGL`, `libGLESv2`, the GL used when the guest asks for GLES) | [upstream `LICENSE`](https://github.com/google/angle/blob/main/LICENSE); pinned by gfxstream's Bazel build at `8b39631d6ab5a2efa21629c6fa94a80381720950` | BSD-3-Clause; its third-party code is permissive (checked again when built) | no, loaded at run time | yes, with its `LICENSE` and third-party notices |
| SwiftShader (Vulkan on the CPU) | [upstream `LICENSE.txt`](https://github.com/google/swiftshader/blob/master/LICENSE.txt); pinned at `4c3426403b9c89253322265323ca658a2476faca` | Apache-2.0; bundles LLVM (Apache-2.0 with LLVM exception), Subzero (permissive), SPIRV-Tools, marl (Apache-2.0) | no, an ICD loaded at run time | yes |
| Mesa lavapipe (Vulkan on the CPU, `libvulkan_lvp.so`) | [upstream `docs/license.rst`](https://docs.mesa3d.org/license.html); pinned by gfxstream's Bazel build at AOSP `external/mesa3d` `6e4a77089e1db6cb6269ec694de3a1a131f96689` | MIT (Mesa); LLVM (Apache-2.0 with LLVM exception) when linked statically; libdrm MIT | no, an ICD loaded at run time | yes |
| Khronos Vulkan loader (if shipped beside the renderer, as the SDK does) | [upstream `LICENSE.txt`](https://github.com/KhronosGroup/Vulkan-Loader/blob/main/LICENSE.txt) | Apache-2.0; deviations are "more permissive" | no | yes |

Findings:

- **simee can redistribute the library this recipe builds.** It is Apache-2.0 code plus permissive
  headers; it links only the C and C++ runtimes of the host, which stay the host's.
- **Nothing copyleft is built or shipped.** The two runtime libraries above are copyleft licenses
  with an exception (GCC) or a linking allowance (glibc LGPL) and are used as shared libraries from
  the host. Do not link `libstdc++` statically into a shipped build without re-reading the
  exception's terms. The verify step enforces the dynamic case.
- **Every component of the library needs its notice shipped with it.** The build writes gfxstream's
  `LICENSE` beside the library; the vendored MIT headers' notices matter only if their code is
  compiled in, and `build.sh` does not yet collect them. A NOTICE file comes with the provisioning
  follow-up (the SDK's own package carries `NOTICE.txt`, which `emu-sdk` already unpacks).
- Google's prebuilt carries more than the Meson build does (its ANGLE, SwiftShader, the shader
  translator). Their licenses above apply when simee builds them; none is copyleft.

## Pins

Everything is in `scripts/gfxstream/pins.env`, the only place a revision is named.

| What | Pin | Checked by |
| --- | --- | --- |
| gfxstream | `google/gfxstream` `main` at `d5932aa77913e6cfddaf44ca27d6528536e6384a` (2026-12-08), tree `527220344e287d748157f10d7c6be086e511bb29`; library version 0.1.2 | `git rev-parse HEAD` and `HEAD^{tree}` after the fetch |
| Meson | 1.12.1, `meson-1.12.1-py3-none-any.whl`, SHA-256 `930bc754…8d8b02` (full value in `pins.env`) | SHA-256 before unpacking |
| ANGLE (follow-up) | AOSP `external/angle` `8b39631d6ab5a2efa21629c6fa94a80381720950` (2025-03-25) | present on AOSP, confirmed by fetch 2026-12-09 |
| SwiftShader (follow-up) | `4c3426403b9c89253322265323ca658a2476faca` (2025-03-18) | confirmed by fetch |
| Mesa (follow-up) | AOSP `external/mesa3d` `6e4a77089e1db6cb6269ec694de3a1a131f96689` (2026-10-16) | confirmed by fetch |

The last three are the pins gfxstream's own Bazel build uses (`third_party/*/*.MODULE.bazel`): the
combination upstream tests the renderer with. They are recorded, not yet built here.

Upstream tags no releases (`v0.1.2-gfxstream-release` exists only on AOSP and is old), so the pin
is a commit. The GitHub mirror's `main` is what was pinned; the same commit was not cross-checked
on `android.googlesource.com` (its `main` was at a different commit the same day and refused a
fetch by hash). Git object names are content hashes, so the checkout is the pinned content either
way.

## Released targets

The fork's release `simee-2026.12.31.1` (fork commit `6f02292946115e0a24de17cccfde85966ad6dee2`, on
upstream `f2a035a1d2cbc05f77c235b4ea6654f0c2610ae5`) has six archives, each pinned in
`crates/emu-sdk/renderer-pin.txt` by size and SHA-256:

| Host | Archive library | Notes |
|---|---|---|
| linux-x86_64, linux-arm64 | `lib64/libgfxstream_backend.so` | |
| macos-arm64, macos-x86_64 | `lib64/libgfxstream_backend.dylib` | |
| windows-x86_64, windows-arm64 | `lib64/libgfxstream_backend.dll` | MinGW (MSYS2 g++ 16.2); Itanium-mangled exports, no leading underscore |

Google ships no prebuilt for arm64 Linux or arm64 Windows, so there the fork is the default and
the overlay holds the backend alone. It is the default on x86_64 Linux too, for its lavapipe (#4160),
and on Apple silicon Macs (#2102); elsewhere Google's prebuilt stays the default.

## Recipe

Build host: Linux, x86_64 or arm64 (`ubuntu-24.04-arm` for CI), `git`, `curl`, `python3`, a C++17
compiler, `ninja`, `pkg-config`, and development packages for libdrm, libxcb and libx11.

```bash
# Ubuntu / Debian
sudo apt-get install -y --no-install-recommends git curl python3 g++ ninja-build pkg-config \
    libdrm-dev libxcb1-dev libx11-dev binutils

scripts/gfxstream/build.sh --work ~/gfx --jobs 2     # fetch, build, verify
# → ~/gfx/out/lib64/libgfxstream_backend.so, LICENSE, BUILD-INFO, SHA256SUMS
```

What the script runs, in order (`build.sh fetch|build|verify` run one stage):

1. **fetch.** `git init`, `git fetch --depth 1 origin <rev>`, check out, and refuse a commit or tree
   that differs from the pin. Download the Meson wheel, refuse a SHA-256 that differs, unpack it.
2. **build.** `SOURCE_DATE_EPOCH` is the commit time. Then, from the checkout:

   ```bash
   python3 -m mesonbuild.mesonmain setup <work>/build <work>/src \
       -Dbuildtype=release -Db_ndebug=true -Ddefault_library=shared \
       -Dgfxstream-build=host -Ddecoders=auto -Dlog-level=error \
       '-Dcpp_args=-ffile-prefix-map=<src>=. -ffile-prefix-map=<work>=.' \
       '-Dc_args=-ffile-prefix-map=<src>=. -ffile-prefix-map=<work>=.' \
       -Dcpp_link_args=-Wl,--build-id=sha1
   python3 -m mesonbuild.mesonmain compile -C <work>/build -j 2
   ```

   then copies `build/host/libgfxstream_backend.so.0.1.2` to `out/lib64/libgfxstream_backend.so`
   (a regular file under the name `emu-sdk`'s `BACKEND` constant names, which is also the layout
   `<sdk>/simee/renderer/<rev>/lib64` uses; its SONAME stays `libgfxstream_backend.so.0`) and
   writes `LICENSE`, `BUILD-INFO` (revision, compiler, machine) and `SHA256SUMS`.
3. **verify.** The library must export every `stream_renderer_*` name the loader's `sym!` table in
   `crates/emu-gfxstream/src/lib.rs` asks for (read from that file, so the check follows the crate),
   plus the frame-buffer C++ symbols in `scripts/gfxstream/symbols.txt`; its SONAME must be
   `libgfxstream_backend.so.0`; it may need nothing beyond libstdc++, libm, libgcc_s, libc and the
   loader; `SHA256SUMS` must match.

Output library, as emu loads it, and the symbols behind that:

| Need | Symbols | Source |
| --- | --- | --- |
| the virtio-gpu C API | the 24 `stream_renderer_*` functions of the `sym!` table: `init`, `get_cap_set`, `fill_caps`, `context_create/destroy`, `resource_create/unref/attach_iov/detach_iov`, `ctx_attach_resource/ctx_detach_resource`, `submit_cmd`, `transfer_read_iov/transfer_write_iov`, `create_blob`, `resource_map/unmap/map_info`, `export_blob`, `create_fence`, `suspend`, `snapshot`, `restore`, `resume` | `crates/emu-gfxstream/src/lib.rs` |
| frames and post callback | `FrameBuffer::getFB`, `FrameBuffer::setPostCallback`, `readColorBuffer`, `getLastPostedColorBuffer`, `flushColorBufferFromVk`, `onLastColorBufferRef` | `symbols.txt`, `lib.rs` (the `FbApi` symbols) |
| window and DMA hooks | `get_gfxstream_window_operations`, `set_gfxstream_window_operations`, `set_gfxstream_dma_get_host_addr`, `set_gfxstream_dma_unlock` | `symbols.txt` |

On Linux `size_t` mangles as `m`, so the Linux loader's variants are the `…EPvm`, `…EPFPvmE` and
`…EPFvmE` ones; the `y` variants and `VkEmulation::readColorBufferToBytes` in `lib.rs` are macOS's
(`cfg(target_os = "macos")`) and are not expected here.

`crates/emu-gfxstream` also preloads `libshadertranslator.so` and `gles_angle/libGLESv2.so`/`libEGL.so`
from `lib64` when present (`DLOPENED`). The Meson build produces neither: see
[Not yet](#not-yet).

## What was run

Everything below ran in this session's VM (2026-12-09): Ubuntu 22.04, **x86_64**, gcc 11.2, 4 vCPUs,
3.8 GiB RAM, no GPU, no KVM use. It is a Linux x86_64 build, not arm64.

| Check | Result |
| --- | --- |
| `scripts/gfxstream/build.sh --work <dir> --jobs 2`, cold, twice, in two different directories | both exit 0 and verify; 220 s and 217 s wall (225 ninja steps), no OOM at 3.8 GiB |
| SHA-256 of `lib64/libgfxstream_backend.so` | `bba71b2bc642ed2452e3ee6f6d120937e3b9eaaa26497e3ed80a5948981433e1` in **both** runs: the two builds are bit-identical (same compiler, same host) |
| Size | 10 229 632 bytes (the SDK's prebuilt `lib64` is 238 MB with its ICDs, without the Qt UI) |
| `nm -D` | all 24 `stream_renderer_*` and all 10 frame-buffer symbols present |
| `NEEDED` | `libstdc++.so.6`, `libm.so.6`, `libgcc_s.so.1`, `libc.so.6`, the loader |
| `dlopen` from Python (`ctypes`) | loads; `stream_renderer_init` and `stream_renderer_snapshot` resolve |
| Build paths in the binary | none (`-ffile-prefix-map`) |

Not run, so no claim:

- **arm64.** This VM is x86_64. The script is architecture-neutral (it names no x86 flag and
  upstream's Meson file has no x86-only branch for Linux), but no arm64 compile has happened. The CI
  job on `ubuntu-24.04-arm` is the first arm64 run; until it is green, treat arm64 as untested.
- **Rendering.** No guest ran on the built library, and `renderer_caps` (the `emu-gfxstream`
  example that initializes the renderer without a VM) was not run: it needs a `lib64` with a Vulkan
  loader and an ICD, which this change does not build.
- Reproducibility across compilers or hosts: only two runs, same host and toolchain.

## Not yet

In the order the issue's scope needs them. Each is a follow-up, not part of this change.

1. **CI on `ubuntu-24.04-arm`** (`.github/workflows`, not touched here): run `build.sh`, upload
   `out/` with `SHA256SUMS`, and compare the SHA-256 across two runs. Cache keyed on `pins.env`.
2. **The host Vulkan path.** gfxstream opens the Vulkan loader itself and honors
   `ANDROID_EMU_VK_ICD` (`crates/emu-gfxstream/src/lib.rs`); with a host GPU (Turnip, PanVK,
   Honeykrisp, NVIDIA, V3DV) the system loader is enough, as on x86_64 Linux. Verify with
   `renderer_caps` on an arm64 host with a GPU.
3. **No-GPU rendering: an aarch64 lavapipe ICD**, built from the Mesa pin above
   (`-Dvulkan-drivers=swrast -Dgallium-drivers=swrast -Dllvm=enabled`, no GL, no windowing) with
   its `libvulkan_lvp.so` and ICD JSON (`third_party/mesa/vk_lavapipe_icd.json` in gfxstream shows
   the layout), and SwiftShader from its pin for comparison. Needs LLVM development packages and
   much more than 3.8 GiB for a comfortable build, so it belongs to the CI job.
4. **ANGLE and the shader translator** for the GL side: guests that use the GLES encoder
   (#1542) need `gles_angle/` and `libshadertranslator.so`; the Vulkan-only guests (API 36 and
   newer on `GuestAngle`) don't. The Bazel build produces ANGLE; building it is the bulk of #2102.
5. **Provisioning**: `emu-sdk` installs `out/lib64` into `<sdk>/simee/renderer/<rev>/lib64` with a
   pinned size and SHA-256 from the CI artifact and names the renderer it installed; `BOOTS`
   in `apps/emu/src/provision.rs` includes `hv_kvm` since the KVM machine attaches the renderer
   (#2239); a guest booting to the launcher there is still unverified.
6. **Notices**: collect third-party notices for what is compiled in and ship a `NOTICE`.
7. **Patches** (#2102's list: thread QoS at creation, a blocking ring wait): a new revision or a
   patch series applied after the fetch, with its hash in `pins.env`.

## Reproducing and bumping

To bump gfxstream: set `GFXSTREAM_REV` and `GFXSTREAM_TREE` (`git rev-parse <rev>^{tree}`) in
`pins.env`, run `build.sh`, and fix `symbols.txt` if upstream renamed what `emu-gfxstream` loads
(the verify step names the missing export). Update the tables above in the same change, and rebuild
twice to confirm the hash still repeats before the new pin is published.
