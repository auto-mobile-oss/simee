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
- `java.py`: builds the boot jar, `core-all.jar` (core-oj, core-libart, okhttp and ICU4J in one
  dex jar), the way Soong compiles core-all: javac with `--patch-module java.base`, then D8 (R8
  9.6.3, sha256-checked: the tag's own D8 can't read Java 21 class files). aconfig flags compile
  as `Flags` classes that read false, like the C headers. Lays out the runtime root
  (`out/root`, ICU's data).
- `shims/`: headers for what this build leaves out (Rust demangling, `<stdatomic.h>` for C++) and
  `shims/java`, compile-only stand-ins for other APEXes' classes, left out of the jar.
- `build.sh <dir>`: fetch, generate, ninja, the boot jar. `run.sh <dir>/out [args]` runs
  dalvikvm with it; `smoke/smoke.sh <dir>` compiles `smoke/Hello.java` and checks its output.
  The other `smoke/` scripts are in the heap window section below.

The heap window (`patches/art.heap-window.patch`, `-DART_HEAP_WINDOW=1`, on for darwin): ART
keeps heap references as 32 bits and maps the heap below 4 GB, which macOS arm64 reserves
(`__PAGEZERO`; a smaller one gets the binary killed). With the window, MemMap picks a free 4
GB-aligned 4 GB range at start, "low 4 GB" maps land in it, and a reference is the offset into
it (truncate to compress, OR the base back to decompress; `reinterpret_cast32` and
`PtrCompression` in `casts.h`). On Linux, `HOST_ART_CFLAGS=-DART_HEAP_WINDOW=1` builds the same;
with darwin's read barrier flags too, `HOST_ART_CFLAGS="-DART_HEAP_WINDOW=1
-DART_USE_READ_BARRIER=1 -DART_READ_BARRIER_TYPE_IS_BAKER=1 -DART_FORCE_USE_READ_BARRIER"`, it runs
the Baker read barrier and `-Xgc:CC` as macOS does.

nterp, ART's assembly interpreter, runs under the window (`patches/art.nterp-heap-window.patch`),
for x86_64 and arm64; the JIT stays off (`parsed_options.cc` forces `-Xusejit:false`, #4576).
Its assembly adds the window's base, read from the `Thread` (`THREAD_HEAP_WINDOW_BASE_OFFSET`),
to a reference before it dereferences it, and a store of a reference truncates it back; runtime
functions that take a pointer (the quick entrypoints nterp calls) get addresses. Null stays 0, and
a null receiver's implicit check faults at the window's base. Every place is listed in
docs/research/host-art-nterp.md. Without the flag every macro is empty:
`smoke/asm-unchanged.sh <dir>` shows nterp's and the quick entrypoints' code, x86_64 and arm64,
identical with and without the patch. Tests: `smoke/nterp-smoke.sh <dir> [flags]` runs
`smoke/NterpSmoke.java` (every kind of reference access, null receivers, references across
collections, exceptions through nterp frames) under `-Xint` and under nterp and compares the two;
`smoke/nterp-bench.sh <dir> [runs]` times start, the smoke programs and the framework class pass
under both.

layoutlib-runtime 16.0.1 registers Parcel's natives as plain JNI: framework-smoke.sh needs
`SIMEE_HOST_ART_PLAIN_JNI=<the graphics list>,android.os.Parcel` for Parcel to read back what it
wrote (15.0.1's are real @CriticalNative).

Soong flags that matter at run time: `-ftrivial-auto-var-init=zero` (ART 16's `InlinedVector`
leaves its size to it; without it reflection asks for gigabytes) and `-DUSE_D8_DESUGAR=1`
(String's layout).

Status (2026-12-19): on Linux x86_64 (clang 19, libc++) the runtime, `core-all.jar`, libcore's
natives and `libicu_jni` build from the tag, and `smoke/smoke.sh` passes with the JIT on: no
system image involved. `scripts/host-art/framework-smoke.sh <dir>/out ...` takes this build too:
with the API 36 image's framework and layoutlib-runtime 16.0.1's `libandroid_runtime` (16.2.x
expects newer framework fields) and fonts, 51,049 of 51,466 framework classes initialize and 19
of its 20 API calls work (Log, Parcel with the setting below, Matrix, Path, Bitmap, Canvas, Paint text; SQLite
doesn't yet), which R8's host ART 15 couldn't run. macOS arm64 is in progress (#4514).
