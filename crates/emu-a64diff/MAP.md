# crates/emu-a64diff: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Not published. Runs the same instructions on two executors from the same random state and compares every bit: the
host's CPU against `emu-a64interp` (`tests/host_*.rs`, arm64 hosts only, Linux and macOS; elsewhere those tests are
empty), and the translator against the interpreter and the host's CPU (`tests/translator.rs`, the same hosts). An executor is anything that
implements `exec::Executor`; the cases, the memory and the comparison don't depend on which two are compared. A
form the host lacks is left out and named.

- `corpus/`: the words and states each comparison runs, grouped by operation and shape: `general.rs` (data processing,
  loads, stores, ordered accesses, atomics), `fp.rs` (floating point and SIMD, with values at the edges of their
  formats), `faults.rs` (loads and stores against pages that are not there, read only pages, page crossings,
  misaligned ordered accesses and an SP base), `stack.rs` (SP as an operand), and in `mod.rs` `compare_all`, which runs every group on two executors.
- `exec.rs`: `Executor`, the `State` and `Image` a case runs on, `Outcome` (done, a fault with its address, direction
  and kind, undefined, another exception), `Interpreter` as an executor, `compare` and what two runs may differ on.
- `flow.rs`: random programs of branches of every kind among arithmetic, loads and stores (`Flow` executors run them for a number of steps), compared on two executors, and a failing program shrunk to what still differs.
- `guest.rs`: the interpreter's memory and the translation table it walks, with a page-by-page form for faults.
- `lib.rs` (what is public)
- `rng.rs`: `A64DIFF_SEED`, `A64DIFF_ROUNDS` and the random numbers.
- `system/`: whole machines, not instructions (#6235): `layout.rs` (the memory map, two address spaces and their page table
  entries), `asm.rs` (the kernel's words, encoded by hand), `kernel.rs` (EL1: vectors, a handler that records each exception
  and returns past it, the services `SVC` calls, the second vCPU's steps), `program.rs` (the EL0 programs: branching programs
  with loads and stores across pages, `SVC`, interrupt masks and code that rewrites code), `scenario.rs` (the five groups drawn
  from a seed, and their shrinking) and `run.rs` (a `Machine` runs one or two vCPUs over a memory in an order that doesn't depend
  on who runs it; the interpreter is one; two are compared; planted faults).
- `tests/common/executor.rs`: the host's CPU as an `Executor`: a page of code, a mapping with the image's page
  permissions, the signals a refused instruction or access sends turned into an `Outcome` (the kernel's syndrome
  where it passes one on).
- `tests/common/mod.rs`: the page of host code, `host_has` (which features the host has), the signal handler of the
  refused instructions.
- `tests/executors.rs`: the harness on any host: it finds a wrong register, flag, vector, byte or outcome, and the
  interpreter agrees with itself without what it keeps between instructions (also on faults).
- `tests/host.rs`: integer data processing written as assembly.
- `tests/host_faults.rs`: `corpus::faults` against the host, `BRK` and what EL0 may not run, misaligned exclusives and
  SP, `TPIDR_EL0`.
- `tests/host_flow.rs`: exclusives in their sequences, branches, PC-relative forms, the system instructions EL0 may
  run, and some it may not.
- `tests/host_fp.rs`: floating point and SIMD, vector loads and stores among them, from random V registers, `FPCR`,
  `FPSR`, flags and memory.
- `tests/host_general.rs`: random words of every general data processing, load, store (each address form), ordered,
  `CASP` and atomic group the decoder knows.
- `tests/system.rs`: the whole-machine harness on any host: scenarios run and reach what they are for, and a machine that is
  wrong in one way is found and shrunk by its group.
- `tests/translator.rs`: the translator (`emu-a64run`) as an `Executor`, on all the corpora, against the interpreter and
  against the host's CPU (arm64 Linux and macOS).

`A64DIFF_SEED` and `A64DIFF_ROUNDS` change which cases and how many; each test prints both. What the two CPUs may
differ on is allowed where it arises and says why: `FPCR` and `FPSR` bits that are RES0 on the CPU offered, `FJCVTZS`'s Z flag
for a flushed denormal, which byte of a split access a fault names, and which bytes of a store that faulted midway were
written (the 64 around the fault). `.github/workflows/a64-diff-nightly.yml` runs it on a Linux arm64 runner and
a Mac each night and on a push that touches what is compared (simee#6231).

Not compared: `SVC` (it reaches the host's kernel), `WFI` and `WFE` (the kernel decides), the counters and ID
registers (each CPU's own), the pointer authentication hints, a misaligned ordered or atomic access inside 16 bytes
(FEAT_LSE2), `DC ZVA` and cache maintenance on pages that fault, and what EL1 does.
