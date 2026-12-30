# Third-party notices: components simee carries, downloads and installs

simee's own code is Apache-2.0 ([LICENSE](LICENSE)). Every release package has a
`THIRD_PARTY_LICENSES.txt` with the notices of the Rust crates its programs link
(`scripts/release/licenses.py`), Rust's standard library, and this file. The desktop's bundled assets have their own
notices in [desktop/assets/THIRD_PARTY_NOTICES.md](desktop/assets/THIRD_PARTY_NOTICES.md). This file
covers what `emu -provision-renderer` downloads at the user's request and installs under
`<sdk>/simee/renderer-fork/<tag>/`, and what `simee host-test --install` does on a Mac under
`<sdk>/simee/host-art/<release>/`, on a Mac and on Linux x86_64.

## Kotlin's standard library

`HostApp.dex`, which `simee` carries for `host_app`, holds the parts of Kotlin's standard library it
uses ([JetBrains/kotlin](https://github.com/JetBrains/kotlin)), Copyright 2010-2026 JetBrains s.r.o.
and Kotlin Programming Language contributors, under the Apache License 2.0, whose text is simee's
own [LICENSE](LICENSE). R8 removed the rest and renamed what is left.

## lavapipe (Mesa and LLVM)

`lib64/vulkan/libvulkan_lvp.so` is Mesa's lavapipe, the software Vulkan driver, built by simee's
Mesa fork ([auto-mobile-oss/mesa](https://github.com/auto-mobile-oss/mesa), release
`lavapipe-26.2.8-12`, pinned in `crates/emu-sdk/lavapipe-pin.txt`). Each release archive carries
the license files below in `licenses/`, and the install keeps them beside `lib64`.

| Component | Version | Source | License |
|---|---|---|---|
| Mesa | 26.2.8 | https://archive.mesa3d.org/mesa-26.2.8.tar.xz | MIT (individual files may carry their own; the Mesa license file is `licenses/mesa.rst`) |
| LLVM (linked statically) | 22.1.8 | https://github.com/llvm/llvm-project/releases/download/llvmorg-22.1.8/llvm-project-22.1.8.src.tar.xz | Apache License v2.0 with LLVM Exceptions |
| libdrm (`xf86drm`, in Mesa's build) | as Mesa 26.2.8 | with Mesa | MIT (`licenses/libdrm.txt`) |
| zlib | as Mesa 26.2.8 | with Mesa | zlib License |

The exact source URLs and SHA-256 digests of the Mesa and LLVM tarballs are in each archive's
`BUILD-INFO.json`.

### Mesa (MIT)

```text
MIT License

Copyright (c) <year> <copyright holders>

Permission is hereby granted, free of charge, to any person obtaining a
copy of this software and associated documentation files (the "Software"),
to deal in the Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, sublicense,
and/or sell copies of the Software, and to permit persons to whom the
Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE.
```

### zlib

```text
Copyright notice:

 (C) 1995-2022 Jean-loup Gailly and Mark Adler

  This software is provided 'as-is', without any express or implied
  warranty.  In no event will the authors be held liable for any damages
  arising from the use of this software.

  Permission is granted to anyone to use this software for any purpose,
  including commercial applications, and to alter it and redistribute it
  freely, subject to the following restrictions:

  1. The origin of this software must not be misrepresented; you must not
     claim that you wrote the original software. If you use this software
     in a product, an acknowledgment in the product documentation would be
     appreciated but is not required.
  2. Altered source versions must be plainly marked as such, and must not be
     misrepresented as being the original software.
  3. This notice may not be removed or altered from any source distribution.

  Jean-loup Gailly        Mark Adler
  jloup@gzip.org          madler@alumni.caltech.edu
```

### LLVM: Apache License v2.0 with LLVM Exceptions

The Apache License, Version 2.0 is at http://www.apache.org/licenses/LICENSE-2.0 and in full in
the archive's `licenses/llvm.txt`. The LLVM Project adds this exception:

```text
---- LLVM Exceptions to the Apache 2.0 License ----

As an exception, if, as a result of your compiling your source code, portions
of this Software are embedded into an Object form of such source code, you
may redistribute such embedded portions in such Object form without complying
with the conditions of Sections 4(a), 4(b) and 4(d) of the License.

In addition, if you combine or link compiled forms of this Software with
software that is licensed under the GPLv2 ("Combined Software") and if a
court of competent jurisdiction determines that the patent provision (Section
3), the indemnity provision (Section 9) or other Section of the License
conflicts with the conditions of the GPLv2, you may retroactively and
prospectively choose to deem waived or otherwise exclude such Section(s) of
the License, but only in their entirety and only with respect to the Combined
Software.
```

## Host ART (Android's runtime and core libraries)

On an Apple silicon Mac and on Linux x86_64 `host_test` and `host_app` run on simee's own build of Android 16's runtime, from
[auto-mobile-oss/host-art](https://github.com/auto-mobile-oss/host-art) (releases
`art-16.0.0_r4-3` for the Mac and `art-16.0.0_r4-5` for Linux, pinned in `crates/emu-sdk/src/hostart.rs`). It is not an official Android build.
The release's tag is its complete source: 31 Android Open Source Project repositories at
`android-16.0.0_r4`, simee's changes to them and the build scripts. The archive holds every
repository's license files in `LICENSES/`, and the install keeps them beside the runtime.

| Component | License |
|---|---|
| ART, libcore's own code, libnativehelper, `libbase`, `liblog`, `libutils`, BoringSSL, Conscrypt, OkHttp, Apache XML, cpu_features | Apache License 2.0 |
| libcore's OpenJDK code (`java.*`, `libopenjdk`) | GPL 2.0 with the Classpath Exception |
| ICU | Unicode License |
| Bouncy Castle, Expat, fmt | MIT |
| VIXL, lz4's library, zstd | BSD |
| zlib, tinyxml2 | zlib License |
| fdlibm | Sun Microsystems' permission notice |
| dlmalloc, LZMA SDK, the time zone data | public domain |

The Linux archive also links four libraries of the machine that built it, each license in `LICENSES/`:

| Component | License |
|---|---|
| libc++, libc++abi, libunwind (LLVM 19.1.7) | Apache License 2.0 with LLVM exceptions (`LLVM.*.copyright`, `LLVM.Apache-2.0.txt`) |
| libcap 2.44 | BSD-3-Clause or GPL 2.0 (`libcap.copyright`) |

The archive's `LICENSES/README.txt` names the package and the source of each.
