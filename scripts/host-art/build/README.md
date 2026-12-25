# Host ART from source, without Soong

Builds Android's runtime (`dalvikvm`, `libart`, libcore's natives) for the host from a pinned
AOSP release, for platforms AOSP no longer builds it for (macOS) or simee wants its own build of
(Linux, so API 36 frameworks run). Plan: docs/research/host-art.md section 10, issues #4513 to
#4515.

- `sources.txt`: the tag and each repo's commit. `fetch.sh <dir>` clones them shallowly into
  AOSP's layout and applies `patches/`.
- `bp.py`: reads Android.bp (assignments, `+`, `select()` with bound patterns, `build = [...]`)
  and resolves a module for a host: defaults, `target`, `arch`, `multilib` and ART's `codegen`.
- `gen.py`: walks the targets' dependency closure and writes `build.ninja`, running genrules
  itself (operator_out sources, mterp, `asm_defines.h`, aconfig flag headers, which read false).
- `overrides.json`: what Soong decides in Go (global flags, ART's `art.go` flags, codegen arches),
  modules taken from the system (libcap on Linux), dropped, or extended.
- `java.py`: builds the boot jar, `core-all.jar` (core-oj, core-libart, okhttp, ICU4J, conscrypt,
  Bouncy Castle and Apache XML in one dex jar), the way Soong compiles core-all: javac with
  `--patch-module java.base`, then D8 (R8 9.6.3, sha256-checked: the tag's own D8 can't read
  Java 21 class files). aconfig flags compile as `Flags` classes that read false, like the C
  headers. On macOS, `OsConstants` gets that system's numbers instead of Linux's. Lays out the
  runtime root (`out/root`: ICU's data and the time zone files).
- `shims/`: headers for what this build leaves out (Rust demangling, `<stdatomic.h>` for C++).
- `build.sh <dir>`: fetch, generate, ninja, the boot jar. `run.sh <dir>/out [args]` runs
  dalvikvm with it; `smoke/smoke.sh <dir>` compiles `smoke/Hello.java` and
  `smoke/Hot.java` and checks what they print, the second one interpreted and compiled.
- `package.sh <dir> <release> <out dir>`: packs what a run loads as the archive `host_test` installs,
  the same archive for the same files, with the licenses and none of the build machine's paths.
  `.github/workflows/host-art-release.yml` builds, checks and publishes it, by hand.

The heap window (`patches/art.heap-window.patch`, `-DART_HEAP_WINDOW=1`, on for darwin): ART
keeps heap references as 32 bits and maps the heap below 4 GB, which macOS arm64 reserves
(`__PAGEZERO`; a smaller one gets the binary killed). With the window, MemMap picks a free 4
GB-aligned 4 GB range at start, "low 4 GB" maps land in it, and a reference is the offset into
it (truncate to compress, OR the base back to decompress; `reinterpret_cast32` and
`PtrCompression` in `casts.h`). On Linux, `HOST_ART_CFLAGS=-DART_HEAP_WINDOW=1` builds the same:
Hello and framework-smoke.sh give the same results as without it (19 of 20 calls), the heap above
4 GB.

The interpreter there is nterp, ART's assembly one (`patches/art.nterp-window.patch`, arm64 only).
MemMap first tries one fixed address for the window (`kHeapWindowFixedBase`, 2 TB), so `WINDOW_REF`,
one `movk`, turns a 32-bit reference into an address before each load that needs it, with no
register set aside. Registers and frames keep references as 32 bits, as everywhere in ART, and the
C++ entry points add the base to the ones they are given (`QuickRefArg`). A null reference reads
at the base plus the offset, which the fault handler takes for a null check. When something else has
that address, and with `-Xint`, the slower switch interpreter runs and there is no JIT.

The JIT's code does the same (`patches/art.window-jit.patch`, `patches/external_vixl.patch`, arm64
only). A reference is 32 bits wherever compiled code keeps one. `HeapOperand` marks its operand
(`MemOperand::WithBaseHigh`, an addition to VIXL), and VIXL puts a `movk` before the load or store;
`EmitHeapWindowBase` is the same for the other uses of a reference as an address (card marking,
atomics, the read barrier's thunks). An intrinsic gets the base on all its reference inputs first,
since their bodies use them as addresses freely. A value that goes to C++ or into `Thread` can have
the base or not: C++ adds it (`QuickRefArg`), and a 64-bit field such as `Thread`'s pending
exception is cleared as 64 bits. Two things stay uncompiled with the window: stubs for native
methods, which run through the generic JNI trampoline, and direct `@CriticalNative` calls.

macOS arm64 differs from what ART assumes in three more places a wrong answer hides in:

- Native stack arguments (`patches/art.darwin-stack-args.patch`): Apple packs them by their own
  size, AAPCS64 gives each eight bytes. The generic JNI frame followed AAPCS64, so a native with
  two or more small arguments past the eighth read garbage: `Bitmap.getPixels` got `height` 0 and
  left the array as it was, `Deflater.deflate` returned 2 bytes that didn't inflate. The patch
  covers the generic JNI trampoline, the one path natives take on macOS (the JIT makes no stubs for
  them there).
- Futex timeouts (`shims/darwin/linux/futex.h`): `os_sync_wait_on_address_with_timeout` takes
  nanoseconds whatever its clock. In ticks, every timed wait ended 42 times too early.

- Zeroed memory (`patches/art.large-object-zero.patch`): ART gives a freed large object (12 KB and
  up) back with `madvise(MADV_DONTNEED)` and takes the next one there to be zero. Only Linux zeroes
  it. On macOS a new array started with the old one's elements, and a new object with the old one's
  mark bit, so the collector took it for marked and freed it while it was in use (#5012: a
  `BufferedWriter`'s `char[]` became another thread's `byte[]`).

`smoke/Hello.java` checks all three.

What ART reads from Linux's /proc and libunwindstack has a macOS form in
`patches/art.darwin-diagnostics.patch` (#4579): thread and process CPU time, the registers and
native frames of a crash and of a `SIGQUIT` stack dump (the chain of frame pointers, named by
`dladdr`), a crashed thread's name. It also ends a hang: macOS drops an ignored signal that a thread
waits for, so a run started with `SIGQUIT` ignored, as a script's background job is, never got the
signal its signal catcher ends on.

These stay without a macOS form:

- `membarrier`: macOS has none. `ClassLinker` runs a checkpoint instead, as on an old Linux kernel;
  the other users are the JIT and unloaded oat files, which this build doesn't have.
- Niceness per thread: `setpriority` takes a process there, and the kernel's own scale (QoS classes)
  can't be raised again once lowered. Java's priorities are kept and change nothing.
- Netlink and packet sockets, `prctl`, capabilities, `splice` and `memfd_create`: macOS has no such
  calls. They fail with `EAFNOSUPPORT` or `ENOSYS`, as a kernel without them answers.

layoutlib-runtime 16.0.1 registers Parcel's natives as plain JNI, 15.0.1 as real @CriticalNative.
`lib.sh` tries both and keeps the one that reads back what it wrote. The macOS library has none
for Parcel, Binder and MessageQueue, and 16.0.1 has none for Trace and Process on either host:
`lib.sh` builds simee's own (`scripts/host-art/natives`) for those that are missing.

Soong flags that matter at run time: `-ftrivial-auto-var-init=zero` (ART 16's `InlinedVector`
leaves its size to it; without it reflection asks for gigabytes) and `-DUSE_D8_DESUGAR=1`
(String's layout).

Status (2026-12-19): on Linux x86_64 (clang 19, libc++) the runtime, `core-all.jar`, libcore's
natives and `libicu_jni` build from the tag, and `smoke/smoke.sh` passes with the JIT on: no
system image involved. `scripts/host-art/framework-smoke.sh <dir>/out ...` takes this build too:
with the API 36 image's framework and layoutlib-runtime 16.0.1's `libandroid_runtime` (16.2.x
expects newer framework fields) and fonts, 51,049 of 51,466 framework classes initialize and 19
of its 20 API calls work (Log, Parcel with the setting below, Matrix, Path, Bitmap, Canvas, Paint text; SQLite
doesn't yet), which R8's host ART 15 couldn't run.

On macOS arm64 (2026-12-24, layoutlib-runtime 16.0.1's mac-arm library, the API 36 image):
`smoke/smoke.sh` passes, 51,188 of 51,467 framework classes initialize and all 26 of
framework-smoke.sh's calls work, `Bitmap.getPixels`, SQLite, text, a Bundle through a Parcel and a
HandlerThread among them. A clean build takes about 2.5 minutes with 8 jobs on Apple silicon.
