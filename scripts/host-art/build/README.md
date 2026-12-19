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

Soong flags that matter at run time: `-ftrivial-auto-var-init=zero` (ART 16's `InlinedVector`
leaves its size to it; without it reflection asks for gigabytes) and `-DUSE_D8_DESUGAR=1`
(String's layout).

Status (2026-12-19): on Linux x86_64 (clang 19, libc++) the runtime, `core-all.jar`, libcore's
natives and `libicu_jni` build from the tag, and `smoke/smoke.sh` passes with the JIT on: no
system image involved. `scripts/host-art/framework-smoke.sh <dir>/out ...` takes this build too:
with the API 36 image's framework and layoutlib-runtime 16.0.1's `libandroid_runtime` (16.2.x
expects newer framework fields) and fonts, 51,049 of 51,466 framework classes initialize and 19
of its 20 API calls work (Log, Parcel, Matrix, Path, Bitmap, Canvas, Paint text; SQLite
doesn't yet), which R8's host ART 15 couldn't run. macOS arm64 is in progress (#4514).
