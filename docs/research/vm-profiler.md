# A whole-system profiler from the hypervisor (#186)

emu owns the guest's vCPUs, so it can sample them from outside: read each vCPU's PC and
exception level at a set rate, walk its stack through guest memory, and symbolize the result,
with nothing installed or running in the guest. This page records the design of the parts that
need no hypervisor, which landed first, and what is left.

Status (2026-12-02): the pure core is in and tested on every host. The Hypervisor.framework
sampler, the `profile_vm` method and the overhead measurement on a Mac are not done yet (#186
stays open for them).

## Options compared

| Approach | Sees | Needs in the guest | Cost and limits |
|---|---|---|---|
| simpleperf or Perfetto `traced_perf` in the guest | one process or all, user and kernel | root, the profiler running in the guest | emu's guests have no usable PMU at EL1 (docs/android.md "Performance notes"), so only `cpu-clock`; the profiler's own work perturbs a small guest |
| `perf kvm --guest` style: the host samples the guest's PC | every vCPU, kernel and user | nothing | PC only, no call stacks ([perf-kvm(1)](https://man7.org/linux/man-pages/man1/perf-kvm.1.html)); guest kernel symbols come from a copied kallsyms (`--guestkallsyms`) |
| Host sampling with a frame-pointer walk through the guest's page tables (chosen) | every vCPU, kernel and user, idle | nothing; kallsyms and libraries read over adb for names | a stack per sample for code that keeps frame records (the arm64 kernel always does); a library built without them gives a short stack; no DWARF |
| Host sampling with DWARF (`.eh_frame`) unwinding | as above, plus code without frame pointers | the same | a copy of each sampled stack and every library's CFI on the host; much slower per sample. Later, if frame pointers prove too lossy |

The chosen one gives what the issue asks for (the hot native function and the kernel's share)
without the guest's cooperation. Its walk is what the kernel's own unwinder does, which bounds
the risk.

## The pieces

Guest memory (`crates/emu-vmm/src/profile/`, no hypervisor):

- `mmu.rs`: the EL1&0 stage-1 walk from TTBR0_EL1/TTBR1_EL1 and TCR_EL1 ([Arm ARM D8, the
  VMSAv8-64 translation system](https://developer.arm.com/documentation/ddi0487/latest)). VA bit
  55 picks the half; T0SZ/T1SZ size each half and pick the start level; TG0/TG1 give 4K, 16K or
  64K granules (Android ships 16K-page images:
  [Support 16 KB page sizes](https://developer.android.com/guide/practices/page-sizes)); TBI0/TBI1
  make the top byte a tag; EPD0/EPD1 disable a half; blocks are allowed only at the levels the
  granule allows. With SCTLR_EL1.M clear, addresses are IPAs. 52-bit addressing (TCR.DS) is
  refused as unsupported. `strip` clears a pointer authentication code or tag the way `XPACI`
  does, from the half's size.
- `unwind.rs`: AAPCS64 frame records, `{ caller's x29, x30 }` at x29
  ([AAPCS64, "The Frame Pointer"](https://github.com/ARM-software/abi-aa/blob/main/aapcs64/aapcs64.rst)).
  It stops as the kernel's unwinder does
  ([arch/arm64/kernel/stacktrace.c](https://github.com/torvalds/linux/blob/master/arch/arm64/kernel/stacktrace.c)):
  a zero record ends it; a misaligned or unmapped record ends it with what it had; FP must move up
  the stack, except for two switches (an interrupt or overflow stack back to the task's), so a
  cycle ends; at most 128 frames. A one-entry page cache saves the table walk for records on the
  same page. A leaf without a frame record of its own hides its caller, as in perf's and
  simpleperf's frame-pointer mode.
- `sampler.rs`: `VcpuRegs` (a backend's half: the vCPU count, and a vCPU's PC, x29, PSTATE and
  translation registers, or `Idle` when it waits in WFI), `Schedule` (a round of every vCPU per
  period; a late round skips the ones that came due, counted as missed, rather than bunching up),
  `Overhead` (the time each vCPU spent being sampled instead of running the guest) and `Profiler`
  (rounds, a sample cap, and a budget: past 5% of the vCPUs' time since the rate last changed, the
  rate halves, down to 10 Hz).

No guest memory (`crates/sim-core/src/profile/`):

- `kallsyms.rs`: `/proc/kallsyms` or `System.map` text symbols (`t`, `T`, `w`, `W`). A function
  runs to the next symbol of its own image, the core kernel's last to `_etext` and a module's last
  for at most a page. `slid` applies a KASLR slide to a `System.map`. All-zero addresses
  (kallsyms read without root) are an error that says so.
- `elf.rs`: 64-bit little-endian ELF `.symtab` and `.dynsym` functions (`STT_FUNC`,
  `STT_GNU_IFUNC`), and `PT_LOAD` segments to turn a mapping's file offset into a symbol address,
  as perf and simpleperf do. Every offset is bounds-checked; a cut or corrupt file is an error. No
  dependency: the format needs a few dozen lines. Android's MiniDebugInfo (`.gnu_debugdata`, an
  xz-compressed symbol table) isn't read, as that needs an xz decoder: local functions of system
  libraries name only their library until it is.
- `symbolize.rs`: one address space: the kernel's half, plus one process's library and JIT
  mappings. A return address is looked up at `ra - 4`, the call itself, so a call that ends a
  function names the caller. Outside known code an address is `[jit]` (a JIT mapping, ART's
  `/memfd:jit-cache`) or `[unknown]`; in a library with no covering symbol it is `[libname.so]`.
- `folded.rs`: folded stacks for `flamegraph.pl`, inferno or speedscope, with
  `stackcollapse-perf.pl`'s `_[k]` and `_[j]` annotations
  ([FlameGraph](https://github.com/brendangregg/FlameGraph)), an `[idle]` frame for idle samples
  and a `[truncated]` root for walks that stopped early; `Shares` gives the kernel's share of the
  busy samples.
- `trace.rs`: a Perfetto trace of `PerfSample` packets (TracePacket field 66) with interned
  function names, mapping paths, mappings, frames and callstacks, written the way `traced_perf`
  writes them ([profile_packet.proto](https://github.com/google/perfetto/blob/main/protos/perfetto/trace/profiling/profile_packet.proto),
  [profile_common.proto](https://github.com/google/perfetto/blob/main/protos/perfetto/trace/profiling/profile_common.proto),
  [interned_data.proto](https://github.com/google/perfetto/blob/main/protos/perfetto/trace/interned_data/interned_data.proto)).
  Callstacks list their frames root first, and a mapping's path is its components. `sim_core::perfetto`
  reads the samples back. Checked once by hand with `trace_processor_shell` v59.1 (2026-12-02): the
  samples, modes, threads, unwind errors and callsite depths came out as written, with no error
  stats.

## What is left (#186)

- The HVF backend of `VcpuRegs`: on Hypervisor.framework a vCPU's registers are read on its own
  thread, so the sampler thread kicks the vCPUs (`hv_vcpus_exit`) each round and each samples
  itself in its exit path; the time it spends there is the overhead `Overhead` adds up. Sample
  times go onto the guest's boot clock (`sim_core::clock`'s vtimer mapping) so the trace merges
  with an on-device one (#167).
- Whose samples: EL0 samples need the process's mappings (`/proc/<pid>/maps` over adb, keyed by
  TTBR0's ASID) to symbolize; the trace writes pid and tid 0 until the sampler reads `current`
  (SP_EL0 at EL1 on arm64 Linux) or the ASID is mapped to a process.
- At EL1 the walk stops at the exception entry's final frame record; the interrupted user stack
  is not walked.
- The `profile_vm {device, seconds, rate}` method, and the overhead measured on a Mac at 1 kHz
  (the issue's target is a few percent).
