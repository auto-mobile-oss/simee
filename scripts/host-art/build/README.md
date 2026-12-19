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
- `shims/`: headers for what this build leaves out (Rust demangling).
- `build.sh <dir>`: fetch, generate, ninja.

Status (2026-12-19): the Linux x86_64 build links (1,663 steps with clang 19 and libc++) and
starts. It needs boot jars built from the same libcore: an image's ART module jars come from a
different ART and fail its class checks. Next: build libcore's Java (core-oj, core-libart) from
the pinned tag, then macOS arm64.
