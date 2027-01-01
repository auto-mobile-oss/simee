# What an arm64 guest without KVM pays

Measurements for [design/arm64-translator.md](../design/arm64-translator.md), taken 2026-12-30. They aren't benchmarks:
one hosted runner and one loaded Mac, no quiet gate, one run each.

## The host's side

[arm64-translator/costs.rs](arm64-translator/costs.rs) on a GitHub-hosted `ubuntu-24.04-arm` runner (Neoverse-V3, 4
vCPUs, kernel 7.0, 4 KiB pages, no `/dev/kvm`), run
[52771222610](https://github.com/auto-mobile-oss/simee/actions/runs/52771222610). Medians of 9 rounds. A second run of
the same program inside a container with Docker's default seccomp profile gave the same figures within 10%.

| Operation | ns |
|---|---|
| System call, not trapped | 126 |
| System call trapped by seccomp, answered in the SIGSYS handler | 931 |
| Hand a turn to a spinning thread and back | 266 |
| Hand a turn to a sleeping thread and back | 12,292 |
| Page fault: SIGSEGV, `mmap` one page, retry | 3,061 |
| First touch of a page of a mapped file, no signal | 104 |
| Replace one mapped page and touch it | 2,486 |
| Make a page read-only and writable again | 3,539 |
| Map 1,024 separate pages again | 869,000 |
| `fork`, exit and wait: 16 areas / 3,000 areas | 181,000 / 5,024,000 |
| Dependent load: native / through a software TLB, 16 pages | 1.25 / 3.14 |
| The same, 256 pages | 2.01 / 3.45 |

## The guest's side

API 36 `google_apis` arm64, 4 vCPUs, on HVF (an Apple silicon Mac with a load average above 20). Time in user and kernel
mode from the guest's `/proc/stat`; system calls, page faults and binder transactions from `simpleperf stat -a`.
"Busy" is CPU time that wasn't idle; rates are for each busy CPU second.

| Phase | Busy CPU s | In user mode | System calls/s | Page faults/s | Binder/s |
|---|---|---|---|---|---|
| Boot to `sys.boot_completed` | 77.9 | 62% | not counted | 71,000 | not counted |
| Settings, 6 cold starts | 5.3 | 63% | 84,000 | 49,000 | 3,500 |
| Settings, 20 swipes | 1.5 | 75% | 84,000 | 19,000 | 2,000 |
| `package compile -m speed` | 22.7 | 93% | 8,800 | 16,000 | 30 |
| Idle | 0.5 | 23% | 213,000 | 11,000 | 4,000 |

The scroll phase is short, and the idle phase is mostly the measurement itself.

## What follows

Running guest user code natively adds, for each CPU second of guest work, about the system calls times 0.93 µs and the
faults times 3 µs: 23% for a cold start and 6% for compiling, before the guest kernel's own slowdown. These are
estimates from the two tables, not a measurement of any guest run that way. They leave out mappings the guest changes,
and guest process switches, which cost 0.3 to 12 µs depending on whether the other vCPU thread is spinning.

The guest kernel is translated in either design. So a cold start, a third of it kernel time, depends on the translator as
much as on the entry costs, and compute-bound app code, 93% in user mode, hardly at all.

## The stub

`crates/emu-arm64stub` ([design](../design/arm64-translator.md#the-stub)) on `ubuntu-24.04-arm` (4 vCPUs, kernel 7.0,
no `/dev/kvm`), two runs that got different CPUs:
[52782925028](https://github.com/auto-mobile-oss/simee/actions/runs/52782925028) (Neoverse-V3, as above) and
[52781919206](https://github.com/auto-mobile-oss/simee/actions/runs/52781919206) (Neoverse-N2). Medians of 9 rounds.
`examples/stub_costs.rs`; the in-process figures are `costs.rs` in the same job.

| Stopped thread, answered by another process, ns | V3 | N2 |
|---|---|---|
| Trapped call, both sides spinning | 1,382 | 1,887 |
| Trapped call, spinning 20,000 loads, then asleep | 1,393 | 1,860 |
| Trapped call, asleep | 13,985 | 16,153 |
| Trapped call, asleep, everything on one CPU | 3,408 | 10,726 |
| Page fault (supervisor, then mapper), spinning | 5,046 | 6,871 |
| Page fault, spinning, then asleep | 8,455 (4,894 to 11,072) | 6,916 |
| Page fault, asleep | 29,598 | 36,284 |
| Page fault, asleep, one CPU | 10,861 | 33,114 |
| Trapped call with `PTRACE_SYSEMU` instead | 13,001 | 14,773 |
| The same, one CPU | 3,081 | 7,421 |
| In one process, same job: trapped call | 984 | 1,323 |
| In one process, same job: fault | 2,966 | 4,522 |

On both, every test passed, also in a container with Docker's default seccomp profile: it permits `seccomp` filters,
`memfd_create`, executing a memory file, `eventfd`, `futex` and, on this kernel, `ptrace`. The container's figures
were within 12% of the host's, except the noisy V3 fault arm (5,296 in the container).

With the V3 figures for a call and a fault, the estimate above becomes about 36% more CPU time for a cold start and 9%
for compiling, where the in-process figures gave 23% and 6% (the same arithmetic, still an estimate). Spinning costs a
host CPU for each side that waits; with more stubs than CPUs, the asleep figures apply.

### A forked stub

Run [52796467694](https://github.com/auto-mobile-oss/simee/actions/runs/52796467694) on the same runner image
(Neoverse-V3, 128-bit SVE, 4 KiB pages), medians of 9 rounds; `fork` is the mean of 20 in each. The same job ran
`main`'s costs beside them.

| | µs |
|---|---|
| A new stub, no guest mappings | 398 |
| Fork of a stub with 1 guest mapping | 147 |
| Fork of a stub with 500 one-page mappings | 305 |
| Fork of a stub with 4,000 one-page mappings | 1,269 |
| Trapped call in a new stub, spinning, then asleep | 1.82 |
| The same in a forked stub | 1.71 |
| The same on `main`, before forks and carried vector registers | 1.86 |

A fork costs about 0.28 µs for each mapping (the host copies the mapping list; the pages of a shared mapping fault in
again in the child, in the host's kernel, not to the supervisor). Neither the second filter in every thread nor carrying
`V0` to `V31` shows in a call. In a container with Docker's default seccomp profile every test passed and the call and fork figures
were within 10%. The SVE test failed with the frame's truncation removed (run
[52797008557](https://github.com/auto-mobile-oss/simee/actions/runs/52797008557)).

### A trapped call before and after tracing

`scripts/bench/arm64-trap.sh` measures the cost of a trapped call and a fault for the stub before tracing (5c2caede04), the
traced one, and the traced one a second time, and for interpreted guest code. The hosted figures, from six runners, are in
[benchmarks.md](../benchmarks.md#linux-arm64-without-kvm-what-a-trapped-system-call-and-a-page-fault-cost-in-native-guest-code-6234).
The figures above this heading are of the signal handler design.

How precisely it measures, in run [52955224487](https://github.com/auto-mobile-oss/simee/actions/runs/52955224487):

- **The same binaries twice**, over 30 pairs, differed by at most 0.5% for the guest's system call and first touch, so a
  change of 1% there is a real one. The stub alone is within 1% too, except its one-processor call (-9 to +4%) and
  two-processor fault (-3 to +5%).
- **A second run** of all six jobs ([52976676386](https://github.com/auto-mobile-oss/simee/actions/runs/52976676386),
  other runners) put the change from before to traced within 1 point of the first on every guest row, and within 10 points
  on the stub rows.
- **The one-processor call** of the stub is its least steady value: in both runs a runner or two had it over the 0.10
  budget (up to 0.27).
- **Between kinds of runner** the absolute figures differ widely: a guest system call, traced, is 33.2 µs on
  Neoverse-N2 and 25.6 µs on Neoverse-V3, and a fault of the stub alone on one processor 58 µs and 26 µs. Only arms of
  one job are compared.
- **Placement** matters more than anything else: a trapped call through the stub before tracing is 2.4 µs across two
  processors and 28 µs on one. The script measures both, and as the host places them.
- **What it can't say:** what a whole Android boot costs either way, or anything about a host with 16 KiB pages.

```bash
scripts/bench/arm64-trap.sh --image <sdk>/system-images/android-36/default/arm64-v8a
```

On a Mac, `--container <id>` runs it in an arm64 Linux container under the Mac's own quiet gate; `--build-only` and
`--no-build` build ahead of a quiet time.

## The interpreter's speed

The first kernel boot on the board (#6233) ran 21 million guest instructions a second. A `sample` of it showed the
decoder first (`emu_a64dec::decode`, its groups' decoders and `feature::of`), then translation: the walk's
`Translation` was built again from the registers for every fetch and every access. Two caches answer both
(`emu-a64interp`'s `Mmu`):

- **Decoded words.** What an instruction word decodes to, kept by the word (4096 entries). Decoding depends on the word
  alone and the word is still read from memory at every fetch, so a guest's or a device's write to code and `IC` need no
  invalidation.
- **Recent translations.** The page an access of one kind (fetch, read, write or atomic; EL0's permissions or EL1's;
  PSTATE.PAN) reached. Every `TLBI` empties them, and so does a change of `TCR_EL1`, `TTBR0_EL1`, `TTBR1_EL1`,
  `SCTLR_EL1` or `MAIR_EL1`, which are compared at each access. The `Translation` is built only after such a change.

Measured on 2026-12-30 on an M3 Max Mac (16 cores, shared and busy: load average 8 to 24, so not a publishable
benchmark), `boot_kernel` with API 36 `google_apis`'s arm64 kernel and ramdisk to the reboot for want of disks, about
425 million guest instructions, three alternating rounds. Host cycles and instructions are `/usr/bin/time -l`'s over
the whole process, divided by the guest's instructions; the rate is the CPU's own line.

| build | guest instructions a second, millions | host cycles per guest instruction | host instructions per guest instruction |
|---|---|---|---|
| before, `--release` | 21.0, 21.3, 21.4 | 168 | 811 |
| after, `--release` | 31.6, 32.3, 26.0 | 111, 111, 117 | 502 |
| after, `--profile dist` (thin LTO, what ships) | 33.0, 37.1, 45.0 | 85, 83, 79 | 424 |

The rate moves with the host's load; cycles per instruction much less. What is left is spread over `step`, the recent
translations' lookup, the memory `Env` and the integer unit, about 80 cycles together: an interpreter's ceiling is close,
and a translator is the next large step.

**Which extensions the guest is offered (2026-12-31).** `emu-a64cpu`'s `ID_AA64ISAR0_EL1` already offers AES with PMULL,
SHA-1, SHA-2 with SHA-512, CRC32, LSE, RDM, SHA-3, SM3, SM4, DotProd and FHM, and `ISAR1` LRCPC2, SB, BF16 and I8MM, each
decoded and run by `emu-a64interp` and compared with the host's CPU by `emu-a64diff` on arm64. A guest that reads these
registers (the kernel derives `/proc/cpuinfo`'s `Features` and the hwcaps from them) takes its hardware paths: one
instruction for a SHA-256 block step, an AES round or a CRC32 of eight bytes, not a table or bit loop in guest code. What
the guest doesn't get is FEAT_MOPS (its memory copy and set instructions), which the decoder refuses on purpose (above); no guest boot
log was read for this note, so which of those paths the image takes is not measured here.

What each of those instructions costs the host is the remaining lever. Host time per instruction in `--release`, on a
shared x86-64 Linux VM (not a publishable benchmark), from the `--ignored` tests `crc_speed` and `aesmc_speed`:

| instruction | before | after |
|---|---|---|
| `CRC32CX` | 89 ns (eight shifts a byte) | 20 ns (a table lookup a byte) |
| `AESMC` | 182 ns (GF(2^8) multiply loops) | 25 ns (product tables) |

To reproduce:

```bash
cargo build --profile dist -p simee-emu-vmm --example boot_kernel
EMU_ARM_CPU=interpreter /usr/bin/time -l target/dist/examples/boot_kernel \
  <image>/kernel-ranchu <image>/ramdisk.img 1 console=ttyAMA0 earlycon=pl011,0x9000000 panic=-1
```

### Kernel-like programs, and what the next round changed

A boot is 94% the guest's EL1 kernel, so the interpreter is measured on kernel-like code:
`crates/emu-a64interp/tests/ips.rs` runs hand-written programs (`tests/ips/*.S`) with stage 1 on, 4 KiB pages in
the kernel's half of the address space, over an `Env` that copies like a board's. They are straight-line integer
code, 64 KiB copies by pairs of general and 128-bit registers, a pointer chain over 4,096 pages (more than the
TLB's 1,024 slots) and over 2 MiB blocks, calls with frames, exclusives and LSE atomics, system registers and
interrupt masking, a TLB invalidation by address with its barriers and a run of accesses, system calls from EL0 with
a full register save and restore around them, and a blend of a list walk, a lock and counters. Each run also checks
the registers and all of RAM at the end against what the interpreter before the change computed, so a faster
interpreter that computes something else fails.

`scripts/a64-ips-compare.sh <base>` builds the base and the head, runs them alternately and prints the median of
each program. Measured on 2026-12-31 on a 4 vCPU Xeon VM at 2.4 GHz (a shared VM, load average under 1: not a
publishable benchmark), 9 alternating rounds, `--release`, base `d6c403881`, millions of guest instructions a second:

| program | before | after | ratio |
|---|---|---|---|
| straight-line integer code | 12.3 | 28.6 | 2.33 |
| copy by pairs of general registers | 7.9 | 20.8 | 2.63 |
| copy by 128-bit registers | 9.1 | 20.8 | 2.29 |
| pointer chain, 4 KiB pages | 8.6 | 15.7 | 1.83 |
| pointer chain, 2 MiB blocks | 9.0 | 21.2 | 2.36 |
| calls with frames | 11.9 | 35.2 | 2.96 |
| exclusives and atomics | 12.0 | 30.3 | 2.52 |
| system registers | 19.2 | 42.9 | 2.23 |
| TLBI by address, then accesses | 5.3 | 26.9 | 5.08 |
| system calls from EL0 | 9.1 | 31.3 | 3.44 |
| kernel blend | 12.8 | 35.3 | 2.76 |
| harmonic mean | 9.6 | 25.8 | 2.69 |

The same on a hosted `ubuntu-24.04-arm` runner (a shared VM, Neoverse-V3; `a64-ips.yml`, 7 alternating rounds, pull
request 6393, so not a publishable benchmark), millions of guest instructions a second:

| program | before | after | ratio |
|---|---|---|---|
| straight-line integer code | 51.5 | 98.7 | 1.92 |
| copy by pairs of general registers | 21.7 | 53.8 | 2.48 |
| copy by 128-bit registers | 23.6 | 43.7 | 1.85 |
| pointer chain, 4 KiB pages | 22.9 | 37.2 | 1.62 |
| pointer chain, 2 MiB blocks | 23.8 | 46.9 | 1.97 |
| calls with frames | 33.6 | 86.9 | 2.59 |
| exclusives and atomics | 34.3 | 70.5 | 2.06 |
| system registers | 53.4 | 99.9 | 1.87 |
| TLBI by address, then accesses | 10.5 | 58.3 | 5.55 |
| system calls from EL0 | 27.3 | 58.8 | 2.15 |
| kernel blend | 35.4 | 80.5 | 2.27 |
| harmonic mean | 25.5 | 60.3 | 2.36 |

What `perf` (a host profile of the programs) and `callgrind` (host instructions per guest instruction) showed, and
what changed:

- **Nothing was decided twice.** The decoded word now also holds which unit runs it, so the dispatch no longer matches
  its feature and operands again; the cache is indexed by the instruction's address, where it had been by a hash of
  the word, which put two of a 16-instruction loop's words in one slot and decoded them again on every pass. The
  cached instruction is run in place, not copied out of the cache.
- **The translation registers were compared with a call of `bcmp`**, 5 words at each access; they are compared once
  per instruction, at its fetch, by value.
- **The recent translations** (`Recent`) went from 90 bytes to 32 and from 256 to 64 entries for each kind of access,
  so the table fits the host's L1 cache, and an access aligned to its size with a recent translation takes no other
  step (no alignment or permission code). The page of the last fetch has its own entry.
- **Loads and stores of 4 and 8 bytes** are one `Env` call of a constant size, which a board's memory turns into one
  move; other sizes take the old path.
- **TLBI by address** flushed all 1,024 slots; a page's entries can only be in the slot its number names, so one
  slot is checked. Pages larger than 4 KiB (blocks, 16 KiB pages) are in a list of 8 that any address in them
  finds, where each 4 KiB of a block had walked the tables on its own.

Tried and left: a 4,096-slot TLB (the pointer chain, which is exactly that many pages, went from 14.5 to 21
million a second, and nothing else moved: a number for this program alone, and 4 times the table to flush) and a
smaller result type for an instruction (no change).

Still ahead of a translator: after these changes straight-line integer code costs about 225 host instructions for each
guest instruction, about 90 of them to fetching and dispatching, and the interpreter reads the word from memory at every fetch. Skipping the fetch needs `IC` to be
trusted to invalidate, which is the translator's design, not this one's.

To reproduce:

```bash
cargo test --release -p simee-emu-a64interp --test ips -- --ignored --nocapture   # one build
scripts/a64-ips-compare.sh origin/main 9                                          # before and after
```

### Build settings: PGO and fat LTO

What a profile and fat LTO add to `--profile dist` (thin LTO) with no change to the code. `arm-interpreter-build.yml`
builds the four variants and alternates them on one hosted `ubuntu-24.04-arm` runner, 3 rounds. These are shared
VMs, so none of this is a publishable benchmark. The profile is `scripts/release/pgo-arm.sh`'s: one boot of API 36
`default`'s arm64 kernel and ramdisk, 1 vCPU, interpreted, to the reboot for want of disks. Two measures, medians:

- **User code:** host CPU time for a unit (2 million rounds of arithmetic over 1 MiB) of
  [guest-bench.c](arm64-translator/guest-bench.c) as the kernel's `/init`. The training did not run this program.
- **Kernel boot:** wall time of the same boot the profile was trained on, so it flatters the profile.

Measured on 2026-12-31. The first build is `a5bca4b88` (main at `d6c403881`, before the faster interpreter of #6393),
run 52966396430, compared on a Neoverse-N2. The second, the one to go by, is `13ec44e4d` (main at `d00f60063` merged
in), run 53039177238, compared on a Neoverse-V3. The runners differ, so the two builds' times don't compare with each
other; the ratios within a run do.

| build | `a5bca4b88` user code, ms a unit | `a5bca4b88` boot, s | `13ec44e4d` user code, ms a unit | `13ec44e4d` boot, s | `13ec44e4d` `emu`, bytes |
|---|---|---|---|---|---|
| thin LTO (what ships) | 681 | 28.2 | 373 | 18.9 | 8,592,176 |
| fat LTO | 780 | 30.4 | 375 | 18.9 | 8,002,296 |
| thin LTO with a profile | 569 | 24.3 | 273 | 16.8 | 8,133,424 |
| fat LTO with a profile | 566 | 24.1 | 274 | 16.8 | 7,674,616 |

- **A profile** took 27% off the user code's CPU time and 11% off the boot on the current build (17% and 14% on the
  older one). The compiler used all of it: no counts lost among the 613 functions that ran. A repeat of the current
  build (run 53041869009, `ea76d407a`, the same code) gave 29% and 16%.
- **Fat LTO** bought nothing. On the current build it is within 1% of thin, with a profile or without (in the repeat,
  2% slower without one and within 1% with one); on the older build, without a profile, it was 15% slower in user code
  and 8% in the boot.
- **Not wired into the release.** The gain is only for `EMU_ARM_CPU=interpreter`, which is asked for by name; the
  arm64 Linux `emu` that ships runs KVM by default. The compiler optimizes what a training run never ran as cold, and
  this training runs no disk, network, graphics or adb, and not KVM. What that costs the KVM path was not measured. A
  training boot of all of Android, as `pgo.sh` does for x86-64, is not a small addition while an interpreted first boot
  takes many minutes. Worth doing when the interpreter runs without being asked for, with that training and a
  measurement of the KVM path beside it.
- **Cost.** On the current build's run the thin job with a profile took 488 s, the one without 220 s.
- **BOLT** was not tried: the hosted runner has no `llvm-bolt`.

To reproduce one variant and compare it, on an arm64 Linux host with the image (`arm-interpreter-build.yml` does all four):

```bash
scripts/release/pgo-arm.sh plain                # PGO_LTO=fat for the fat variants
scripts/release/pgo-arm.sh counters
scripts/release/pgo-arm.sh train <image-dir>
scripts/release/pgo-arm.sh build
out=target/pgo-arm-thin
scripts/soft-arm-build-bench.sh <image-dir> 3 plain=$out/plain/aarch64-unknown-linux-gnu/dist/examples/boot_kernel \
  profile=$out/use/aarch64-unknown-linux-gnu/dist/examples/boot_kernel
```

## Native user code on the board

`EMU_ARM_NATIVE=1` ([design](../design/arm64-translator.md#native-user-code)): the guest's EL0 runs in stubs, its
kernel is interpreted. `scripts/soft-arm-bench.sh <image>` runs [a static program](arm64-translator/guest-bench.c) as
the image kernel's `/init` both ways and on the host, and `soft-arm-boot.yml`'s `native` job is that on a hosted
`ubuntu-24.04-arm` runner. Measured on 2026-12-30 on one such runner (a shared VM: Neoverse-N2, 4 vCPUs, Linux 7.0,
API 36's `default` arm64 kernel), so not a publishable benchmark. Three alternating rounds, medians; guest times are
the guest's clock.

| what the guest does | on the host | interpreted | native | native against interpreted |
|---|---|---|---|---|
| user code: 2 million rounds of arithmetic over 1 MiB | 21.6 ms | 644 ms | 23.1 ms | 28 times as fast |
| a system call (`getpid`) | 0.21 µs | 19.5 µs | 30.3 µs | 1.55 times slower |
| a first touch of a page | 1.39 µs | 249 µs | 298 µs | 1.20 times slower |
| `mprotect` twice and a write | 3.5 µs | 317 µs | 378 µs | 1.19 times slower |
| `fork`, `exit`, `wait` | 0.13 ms | 11.4 ms | 14.3 ms | 1.26 times slower |
| a pipe's round trip between two processes | 14 µs | 908 µs | 980 µs | 1.08 times slower |

- **User code** takes 1.00 to 1.15 times its time on the host, inside the [target](../design/arm64-translator.md#targets)
  of 1.3.
- **Every entry to the guest's kernel costs more than interpreting everything.** The kernel is interpreted either way,
  and native adds the hand-over between two processes: about 11 µs for a system call here, 49 µs for a page. A guest
  whose time is mostly in its kernel gains nothing and can lose. A translator for the kernel (piece 9) would shrink the
  kernel's time and leave the hand-over, so its share would grow.
- A run of the benchmark makes 32,139 system calls and 17,200 faults in 22 stubs, with 18,100 invalidations, 8 of them
  of everything. No stub was ended for failing.

A second run on another runner of the same kind gave the one-guest system call, first touch and pipe figures within 3%
of these, and user code at 1.10 to 1.16 times the host's time. Below, two things moved: without end of spinning a pipe
took 1.3 ms, not 5.5, and with four guests a system call took about 40 µs (spin 20,000) and 39 µs (spin 0), so twice an
interpreted one, not 2.4 times.

**Spinning** (`EMU_ARM_NATIVE_SPIN`: how many loads each side makes before it sleeps on a futex), one round each:

| spin | user code | system call | first touch | pipe | host CPU while the guest idles 10 s |
|---|---|---|---|---|---|
| 0 | 22.5 ms | 39.3 µs | 326 µs | 1027 µs | 0.05 s |
| 20,000 (default) | 23.1 ms | 30.3 µs | 298 µs | 980 µs | 0.04 s |
| 200,000 | 25.0 ms | 22.7 µs | 291 µs | 964 µs | 0.04 s |
| without end | 22.0 ms | 22.4 µs | 272 µs | 5533 µs | 20.4 s |

Spinning without end burns two host CPUs for an idle guest, makes a pipe's round trip 5.6 times as long and `fork` 8
times: it is not usable. A longer spin than the default buys back most of a system call's hand-over, and cost 8.2 CPU
seconds where the default took 4.6 to 5.3 over 5 seconds of user code. The default stays.

**Crowded.** The software CPU has one vCPU, so "four vCPUs" is four guests at once on the runner's four CPUs, each with a
supervisor thread and a stub thread:

| four guests at once | user code | system call | first touch | pipe |
|---|---|---|---|---|
| interpreted | 650 ms | 19.5 µs | 252 µs | 903 µs |
| native, spin 20,000 | 28.4 ms | 48 µs | 473 µs | 1186 µs |
| native, spin 0 | 24.3 ms | 47 µs | 377 µs | 1026 µs |

Crowded, native user code is still more than 22 times as fast, a system call takes about 2.4 times as long as interpreted
and a first touch 1.5 to 1.9 times. Sleeping at once is then better than spinning. On one host CPU it is too: with spin 0 against 20,000,
a system call took 33 µs against 49, a first touch 326 µs against 407.

**The gate.** For guest code that computes, the overhead is nowhere near that of translating everything: it runs at the
host's speed. For guest code that keeps entering its kernel, native user code is a loss until the hand-over is cheaper.
What a translator of everything would cost instead is not measured: there is none.

**An Android boot** (`soft-arm-boot.yml` by hand, run 52883392964: API 36, `emu -avd` with `-no-window`, a first boot
with empty data, 11,000 s each, one run of each on two such runners). Neither finished. Guest seconds until `init`
started:

| | zygote | surfaceflinger | bootanim |
|---|---|---|---|
| interpreted | 1101 s | 1218 s | 1332 s |
| native | 741 s | 841 s | 919 s |

- Native got to each about 1.45 times as soon. One run each: an interpreted boot of another branch the same day reached
  them at 1033, 1143 and 1251 s.
- After that neither gets on. The guest kernel reports stalled workqueues and RCU from about 1720 s interpreted and
  1130 s native, to the end. That other boot did the same at about 1736 s and had not finished after 20,000 s, so the
  stall happens without native user code. Its cause is not known, nor whether native user code brings it on sooner.
- The native boot made 8.0 million entries into stubs, with 1.2 million system calls, 198,000 pages mapped on a fault,
  586,000 invalidations and 270 stubs, none ended for failing. 6.6 million entries ended on memory no stub can have,
  each followed by 20,000 interpreted instructions, almost all of them during the stall: from about 20 minutes in, no
  page was mapped and nothing was invalidated, while these went on at about 700 a second. That the memory is the GPU's
  blobs is a guess. A process that keeps touching such memory runs nearly all of its time interpreted.
- So how long a whole boot takes either way is still not known.

## Where an Android first boot's time goes (#6233)

`soft-arm-boot.yml`'s `android` job, API 36 `default`, `EMU_ARM_NATIVE=1`, a first boot with empty data, on shared
`ubuntu-24.04-arm` runners (so not publishable numbers: the same boot took 3238 s on one runner and 3529 s on another, and the
fastest of the runs below ran the interpreter at 20.7 million instructions a second against 15.7 on the others). The guest's
instruction count to `boot completed` is the steadier measure: the phases before `system_server` repeat to within 0.1 G
instructions from run to run, the last phase (System UI, the home screen) moves by several G. Runs 52955718370 (no logcat),
52966485153, 52968940129, 52976576431 and 52984738589; `scripts/soft-arm-phases.py` reads the logcat that `soft-arm-android.sh`
now keeps.

| phase (guest clock) | seconds | G instructions |
|---|---|---|
| kernel and first stage | 27 | 0.6 |
| init to `vold`'s first keystore call | 96 | 1.7 |
| `vold` sets up `/data` (first boot: metadata and file encryption, `e2fsck`) | 165 | 2.5 |
| `apexd` decompresses 47 compressed APEX files to `/data/apex` and mounts them | 286 | 4.4 |
| init to zygote; zygote to `surfaceflinger`; HAL services (about 70, a service every 2 to 3 s) | 250 | 4.2 |
| zygote's preload, until `system_server` starts | 140 | 3.4 |
| package manager's scan of 228 system packages (nothing cached) | 281 | 1.5 + 0.9 |
| first-boot dexopt: `dex2oat` for 20 packages in updatable modules, 91 others skipped after a check | 505 to 664 | 8.0 to 10.4 |
| the rest of `system_server`, System UI, home screen, `boot completed` | 800 to 1000 | 3.7 to 12 |

With the boot animation the run to `boot completed` took 51.0 and 55.0 G instructions (3238 and 3529 s) in two runs; without it,
35.4 to 44.3 G (1772 to 2799 s) in seven, a median of 38.9 G. `bootanim` ran from 897 s to 3093 s: its frames reach the graphics stack, and
a native boot's interpreted work on memory no stub can have (the renderer's blobs) was 262,000 faults of 20,000 instructions
each, a tenth of the boot, during that time.

**Four vCPUs** (`-cores 4`, what `soft-arm-boot.yml` boots with since the several-vCPU CPU landed; run 53005662580, six boots each, one
runner each, same code): without the trim `boot completed` came at 838 to 1176 s, median 1135 s, and vCPU 0 ran 9.3 G
instructions (median); with it, at 1015 to 1052 s, median 1030 s, and 7.8 G. About 9 % of the time and 16 % of vCPU 0's
instructions, with a much narrower spread. The single-vCPU phases above were measured before that CPU and are an hour-long boot;
four vCPUs took the boot to a quarter of an hour (runs 52998913946 and 53005662580 are the first to record it).

Tried and found to change nothing:

- **`pm.dexopt.first-boot` (and `boot-after-ota`, `boot-after-mainline-update`) set to `extract`.** The ART service did use it
  (`actualCompilerFilter=extract`), and the dexopt phase still took 8.0 G instructions in all three runs. What costs is the
  start of 20 `dex2oat` processes and a binder round trip for each of the 111 packages, not the verification.
- **`ro.zygote.disable_gl_preload=true`.** `system_server` started 0.9 G instructions sooner, and the last phase took about as
  much more: each app loads the driver itself.
- `qemu-props` (the boot properties pipe) can't carry either: the guest's SELinux lets it set only `vendor.` names (`Unable
  to set property 'vendor.pm.dexopt.first-boot' ... SELinux permission check failed`). A property of another name goes in the
  ramdisk's `build.prop`, as `emu_avd::slow_guest`'s does.

Where the instructions that no trim reaches go: `/data`'s encryption and `apexd`'s decompression (7 G, a third of what runs before
`system_server`) are the image's `fstab` and `apexd`, which emu doesn't change. `-create-avd`'s golden user data
([farm-android.md](../farm-android.md#golden-user-data-per-system-image)) skips both, and the package scan and the dexopt, for
every AVD after the first of an image. Turning encryption or `dm-verity` off would save more, and are security features: not
done here (#6233's follow-up).

## A boot with the translator (#6235)

`soft-arm-boot.yml`'s `android` job, API 36 `default`, a first boot with empty data to `boot completed`, on shared
`ubuntu-24.04-arm` runners (2026-12-31, so not publishable numbers). The boots of one job ran one after another on one
runner, each on a new AVD; compare within a job, since runners differ by 40 % from round to round. Both orders were run
where two figures are given. No boot crashed or hung.

As merged (#6391), with the boot animation still on (runs 53001068937, 53001072798):

| vCPUs | native user code | interpreted, s | translated, s |
|---|---|---|---|
| 4 | off | 1036, 1426 | 530, 801 |
| 4 | on | 1166, 1166 | 916, 950 |
| 1 | off | 7030 | 2751 |
| 1 | on | 1466 | 635 |

Two changes came from those boots. Both rounds below have the boot animation off (#6417).

**`IC IVAU` dropped the whole code cache.** Each vCPU emptied it 4,100 to 6,100 times a boot, for one page each time,
made 38 to 64 million blocks and spent 52 to 73 s making them (run 53003281695). It now drops that page's blocks
(run 53039738914):

| vCPUs | native user code | interpreted, s | translated, whole cache, s | translated, one page, s |
|---|---|---|---|---|
| 4 | off | 915, 911 | 620, 600 | 596, 560 |
| 4 | on | 1036, 1016 | 966, 920 | 851, 856 |
| 1 | off (run 53039747165) | 4983 | 2147 | 1866 |
| 1 | on (run 53039747165) | 1711 | 1141 | 1025 |

**Looking a block up cost more than running it.** A host profile (`perf`, `cpu-clock`, system wide) had
`Translator::find`, the guest page walk under it and the hash of its block map at about 29 % of all host samples, over half
of what wasn't idle, and translated code at about 4 %. The walk is made again after every interpreted instruction.
What a lookup found is now remembered until the jump caches are emptied (run 53046605360):

| vCPUs | native user code | interpreted, s | translated without it, s | translated with it, s |
|---|---|---|---|---|
| 4 | off | 1306, 1291 | 891, 901 | 450, 490 |
| 4 | on | 996, 1011 | 865, 921 | 571, 621 |
| 1 | off (run 53052580333) | | 1185 | 640 |
| 1 | on (run 53052580333) | | 671 | 331 |

On the kernel's boot alone (`scripts/soft-arm-boot.sh`, no Android) the translator runs 408 to 420 million instructions
a busy second, against 45 interpreted; it ran 251 to 277 before the second change.

**Native user code makes a translated boot of 4 vCPUs slower**, in all three rounds. With it on, vCPU 0 spends about 88 s
reading its stubs' mappings again after invalidations and 73 s waiting at `DSB` for other vCPUs (10 s with it off). On 1
vCPU, which has neither cost between vCPUs, it is much faster (635 against 2751 s).

### What is left to the interpreter

vCPU 0 of a 4 vCPU boot with both changes (run 53046605360, the first order):

| | native user code off | on |
|---|---|---|
| Instructions translated / interpreted | 16.1 G / 0.97 G | 7.5 G / 0.76 G |
| Interpreted that are floating point or SIMD | 764 M | 626 M |
| Loads (mostly after a TLB miss) | 131 M | 70 M |
| TLB misses | 159 M | 84 M |
| Other exits to the interpreter | 93 M | 14 M |
| TLB emptied: `TTBR` and like writes, own `TLBI`, another's | 1.35 M, 0.41 M, 0.17 M | 1.33 M, 0.38 M, 0.19 M |
| Making blocks | 14 s of 258 busy | 5 s of 410 busy |

Next, by size:

1. **Translate floating point and SIMD.** Four of five interpreted instructions, each an exit, a step and a lookup.
   Done: [below](#floating-point-and-simd-translated-6235).
2. **Keep the TLB and jump caches across a change of address space**, tagged by ASID. 1.3 million of the 2 million
   flushes are register writes, and each makes the next accesses miss.
3. **Native user code on several vCPUs**: invalidate by ASID instead of looking through every stub
   (the boot profile's item 3, #6388). Done: [below](#invalidations-with-native-user-code-on-several-vcpus-6429).

A boot in seconds is out of the translator's reach: a 4 vCPU first boot is some 70 G guest instructions, and each vCPU is
idle for a quarter to a half of it.

### Floating point and SIMD translated (#6235)

`soft-arm-boot.yml`'s `android` job with `base`, so that each runner boots both `emu`s in turn: before is `a839d3ed1`,
after is `a8f4fa51a` (run [53062844037](https://github.com/auto-mobile-oss/simee/actions/runs/53062844037),
2026-12-31, shared `ubuntu-24.04-arm` runners, so not publishable numbers). API 36 `default`, a first boot with empty
data, both translated. Two boots of each on 4 vCPUs (before, after, before, after), one of each on 1. Seconds are from
`emu`'s start until it says `boot completed`, looked for every 5 s.

| vCPUs | native user code | before, s | after, s |
|---|---|---|---|
| 4 | off | 510, 470 | 300, 280 |
| 4 | on | 605, 571 | 461, 461 |
| 1 | off | 1045 | 780 |

Instructions left to the interpreter, millions, all vCPUs together:

| vCPUs | native user code | before: all | of them FP or SIMD | after: all | of them FP or SIMD |
|---|---|---|---|---|---|
| 4 | off | 4458, 4418 | 3541, 3578 | 911, 844 | 28, 28 |
| 4 | on | 2700, 2525 | 2038, 2007 | 552, 521 | 15, 14 |
| 1 | off | 4266 | 3368 | 932 | 32 |

vCPU 0 alone, 4 vCPUs with native user code off: 1016 and 1199 M before, 246 and 206 M after. With it off, loads are now
the largest class left (147 M of vCPU 0's in the first boot after), and a load that misses the TLB is the
interpreter's. That the FP and SIMD instructions left are mostly vector loads and stores that missed is a guess: they
aren't counted apart.

### Invalidations with native user code on several vCPUs (#6429)

Why native user code made a translated boot of 4 vCPUs slower, counted (run
[53070711098](https://github.com/auto-mobile-oss/simee/actions/runs/53070711098), the counters alone, 2026-12-31). Every
`TLBI` looked the mappings of every stub of a vCPU up again at once, and a guest's page by page range flush overflowed
the 32 operation shootdown batch into "everything". Per vCPU, over a boot of about 275 s:

| | native on | native off |
|---|---|---|
| Pages looked up again | 700 to 745 million, to change about 0.65 million | none |
| Looking them up | 67 to 72 s | none |
| Waiting at `DSB` | 57 to 59 s | 6 to 9 s |
| Making other vCPUs' invalidations | 51 to 54 s | 0.4 s |

Now an invalidation records an (ASID, address range) on the stubs it concerns (`emu-a64walk`'s `stale`), and a stub
looks those pages up before it next runs. `soft-arm-boot.yml`'s `android` job with `base`, so that each runner boots
before, after and native off in turn: before is `e8c77977d`, after is `1b15a1cd2` (which also has `main` up to
`bcd7c996f`), run [53085143332](https://github.com/auto-mobile-oss/simee/actions/runs/53085143332), API 36 `default`, a
first boot with empty data, translated, shared `ubuntu-24.04-arm` runners (not publishable numbers). Seconds to `boot
completed`, two boots each:

| vCPUs | native before, s | native after, s | native off, s |
|---|---|---|---|
| 4 | 451, 451 | 326, 320 | 275, 276 |
| 1, one runner | 515, 480 | 470, 495 | |
| 1, another | 210, 225 | 210, 205 | |

Run [53074245464](https://github.com/auto-mobile-oss/simee/actions/runs/53074245464) (after is `ef5087bdd`, without the
sweep below) had 415 and 446 s before, 301 and 316 after and 260 and 276 off on one runner, and 290 and 286, 165 and
165, 155 and 150 on a faster one.

The counts of the 4 vCPU boots of the first table, each vCPU:

| | before | after |
|---|---|---|
| Pages looked up again | 696 to 752 million | 12 to 14 million |
| Looking them up | 86 to 91 s | 8 to 10 s |
| Waiting at `DSB` | 69 to 76 s | 22 to 25 s (native off: 7 to 8 s) |
| Making other vCPUs' invalidations | 64 to 65 s | 0.5 to 0.6 s |

- **Native user code is still slower than native off on 4 vCPUs**, by about 17% here and 7% to 10% on the faster
  runner. Part of it is the `DSB` wait: a vCPU that runs native code has its stub's thread stopped before it can answer.
  A vCPU also makes 0.6 to 1 million entries into its stubs, with about 250,000 pages mapped on a fault in 27 to 30 s.
  How the rest divides is not measured.
- **On 1 vCPU** the change is within the spread of the boots.
- An exited process's stub is never entered again, so lazily it was never emptied: a 1 vCPU boot had 256 stubs alive
  instead of about 90. Stubs whose whole ASID was invalidated are now looked up when a stub is made (`ef5087bdd` to
  `1b15a1cd2`), and 96 to 101 stay alive.

## Apps after the boot (#6235)

`soft-arm-boot.yml`'s `android` job with `apps` set runs `scripts/soft-arm-apps.sh` after `boot completed`: built-in apps
started four times each with `am start -W`, [a static program](arm64-translator/app-work.c) whose every result is compared
with its run on the host, shell and binder loops, a 16 MiB file pushed, hashed, compressed and pulled, 20 swipes,
`dex2oat` of Settings, and a search of logcat, dmesg, dropbox and the tombstones. API 36 `default`, 4 vCPUs, shared
`ubuntu-24.04-arm` runners, 2026-12-31, so not publishable numbers.

**Which build.** Unless a part says otherwise, these are from `emu` before #6449 (floating point and SIMD translated) and
before #6478 (native invalidations): `main` at `aedbe25b2` with #6441's two translator changes, and for the KPTI and code
cache runs `main` at `cda2df28b`. Both changes move numbers here.

Run [53067792625](https://github.com/auto-mobile-oss/simee/actions/runs/53067792625), four runners: two with native user
code off and two with it on, each booting interpreted and translated, one runner of each pair in the opposite order.
A cell is `first runner / second runner`; interpreted against translated is the same runner, native off against on is not.
Each cold start is the median of rounds 2 to 4, each work row the median of 3. The guest was still busy when the app tests
began, 60 s after the boot's broadcasts, as a user's first minutes are: its one-minute load average was 11 to 23 in 17 of
the 18 boots that ran them (this run's eight, the KPTI and cache runs' eight and two trial boots) and 3.5 in one.

| | interpreted | translated | interpreted, native | translated, native |
|---|---|---|---|---|
| boot to `boot completed`, s | 1356 / 1318 | 499 / 419 | 1016 / 1013 | 536 / 652 |
| first start of an app ever (median of 9 apps), s | 28.9 / 21.8 | 10.3 / 7.78 | 18.8 / 29.6 | 22.5 / 30.0 |
| cold start, Settings, s | 22.3 / 22.4 | 9.65 / 9.48 | 18.5 / 19.7 | 14.3 / 15.6 |
| cold start, Clock, s | 20.4 / 19.2 | 9.70 / 8.50 | 17.5 / 17.7 | 15.1 / 16.6 |
| cold start, Calendar, s | 11.8 / 10.6 | 6.18 / 5.44 | 15.0 / 15.4 | 12.0 / 15.2 |
| cold start, Phone, s | 13.1 / 14.9 | 7.87 / 6.64 | 17.8 / 16.7 | 13.2 / 15.0 |
| cold start, Messaging, s | 13.2 / 12.9 | 6.76 / 5.98 | 18.0 / 17.8 | 14.0 / 16.0 |
| cold start, Files, s | 18.2 / 16.4 | 7.63 / 7.02 | 18.0 / 17.8 | 13.4 / 12.9 |
| cold start, Gallery, s | 18.5 / 18.7 | 6.73 / 6.17 | 19.5 / 20.1 | 15.3 / 17.4 |
| cold start, Camera, s | 17.2 / 17.4 | 8.56 / 7.62 | 27.3 / 24.5 | 18.7 / 22.8 |
| cold start, WebView shell, s | 23.8 / 25.4 | 10.0 / 9.48 | 39.8 / 40.9 | 31.7 / 34.0 |
| integer work, s | 38.7 / 38.7 | 0.95 / 0.95 | 0.70 / 0.71 | 0.59 / 0.64 |
| floating point work, s | 12.6 / 12.5 | 15.1 / 15.0 | 0.05 / 0.06 | 0.05 / 0.05 |
| SIMD, CRC32, AES, SHA-256 work, s | 36.9 / 36.7 | 37.9 / 37.7 | 0.07 / 0.07 | 0.07 / 0.07 |
| copies (`memcpy`, `memmove`), s | 4.73 / 4.71 | 4.34 / 4.34 | 0.17 / 0.18 | 0.09 / 0.10 |
| 4 threads of atomics and locks, s | 9.52 / 9.33 | 0.31 / 0.30 | 0.11 / 0.11 | 0.10 / 0.13 |
| code rewritten while it runs, s | 0.99 / 0.99 | 0.51 / 0.47 | 13.3 / 13.0 | 11.0 / 13.1 |
| page faults, s | 3.30 / 3.12 | 0.88 / 0.81 | 5.09 / 4.50 | 1.88 / 2.08 |
| system calls, pipe, `fork`, s | 7.71 / 7.60 | 4.03 / 3.88 | 13.7 / 13.6 | 9.33 / 13.2 |
| toybox `sh`, 100,000 rounds, s | 186 / 187 | 24.2 / 23.5 | 2.38 / 2.56 | 2.07 / 2.21 |
| `gzip` and back, 16 MiB, s | 70.2 / 73.5 | 6.93 / 4.41 | 7.50 / 7.32 | 5.20 / 5.54 |
| `sha256sum`, 16 MiB, s | 3.91 / 3.89 | 3.06 / 3.00 | 4.57 / 4.53 | 3.33 / 3.09 |
| 50 `service check` (binder), s | 47.4 / 47.5 | 18.3 / 17.2 | 107 / 107 | 71.9 / 77.4 |
| 10 `settings put` and `get`, s | 36.3 / 36.6 | 14.7 / 13.5 | 73.7 / 74.3 | 47.7 / 54.0 |
| `cmd package list packages`, s | 1.93 / 1.98 | 0.77 / 0.72 | 4.09 / 4.05 | 2.77 / 3.11 |
| `dumpsys activity activities`, s | 2.11 / 2.15 | 0.89 / 0.81 | 3.79 / 3.94 | 2.64 / 3.22 |
| 20 swipes in Settings, s | 59.4 / 60.9 | 29.9 / 28.5 | 95.1 / 95.4 | 76.6 / 77.6 |
| `screencap`, s | 30.5 / 30.5 | 8.74 / 8.62 | 31.6 / 33.3 | 25.1 / 23.7 |
| `uiautomator dump`, s | 35.4 / 35.5 | 14.5 / 13.2 | 73.1 / 78.8 | 52.1 / 53.8 |
| `dex2oat` of Settings, s | 579 / 579 | 154 / 140 | 133 / 141 | 86.0 / 84.9 |
| Settings frame latency, 50th percentile, ms (bucket) | 200 / 200 | 150 / 150 | 101 / 93 | 85 / 93 |
| Settings frame latency, 90th percentile, ms (bucket) | 250 / 250 | 200 / 200 | 150 / 150 | 150 / 150 |
| Settings frame latency, 99th percentile, ms (bucket) | 700 / 950 | 500 / 450 | 400 / 500 | 450 / 500 |

The frame rows are `dumpsys gfxinfo`'s percentiles of how long one frame took, which is latency and not a frame rate.
They come from a histogram, so a value names a bucket: 150 means 150 to under 200 ms.

**The Settings start after `dex2oat`** (`am start -W` once `cmd package compile -m speed -f` was done) was slower than the
same boot's median cold start of Settings in all 18 boots: by 1 % and 8 % in this run's two interpreted boots with native
off, and by 28 % to 144 % in the other 16. It is one start in each boot, and why was not looked into.

`native` is `EMU_ARM_NATIVE=1`. Swipes and frames are drawn by the host's CPU (lavapipe); `adb`'s round trip, 0.4 to
2.3 s, is in every row timed from the host.

### What went wrong

- **Results.** All 40 checks that have one right value were right in each of the eight boots: integer, floating point
  (four rounding modes, subnormals, NaN), SIMD with CRC32, AES and SHA-256 instructions, copies, atomics and locks across
  4 threads, code rewritten in place, behind `mprotect` and by another thread, faults, system calls, files and binder.
- **Crashes.** No Java crash, ANR, watchdog or kernel complaint. One Bluetooth abort on its own 5 s HCI timeout, with
  translation and native user code on, just after the boot ([#6494](https://github.com/auto-mobile-oss/simee/issues/6494)):
  probably the guest's slowness, not established.
- **Contacts** starts into its own permission dialog, so later starts bring that back; it is left out.

### Where runtime goes

vCPU counts over the app run (`scripts/soft-arm-delta.py`, summed over 4 vCPUs) and the host profile, translated, first
runner of each kind:

| | native off | native on |
|---|---|---|
| instructions translated / interpreted | 192.9 G / 9.4 G | 73.4 G / 3.5 G |
| interpreted: floating point and SIMD | 6.2 G | 0.6 G |
| interpreted: loads | 1.8 G | 1.2 G |
| TLB misses | 2.4 G | 1.1 G |
| TLB emptied: register writes, own `TLBI`, another's | 19.0 M, 3.2 M, 1.7 M | 21.6 M, 3.4 M, 2.1 M |
| code cache emptied because full; blocks made | 952; 215 M | 38; 13 M |
| making blocks | 287 s | 49 s |
| waiting at `DSB` for other vCPUs | 106 s | 2159 s |
| stubs: reading mappings again after invalidations | | 2654 s |
| host samples in `Translator::find` | 17 % | 4 % |
| host samples in the stubs' address translation, walk and invalidation | | 24 % |

Translated code itself is about 13 % of host samples with native off. The levers these counts order:

1. **Translate floating point and SIMD.** Two of three interpreted instructions, and the one kind of work the translator
   did slower than the interpreter: each left translated code and looked a block up again. Done since, by #6449
   ([above](#floating-point-and-simd-translated-6235)); apps with it are
   [below](#apps-with-floating-point-and-simd-translated-6449).
2. **Turn KPTI off for the guest** ([#6475](https://github.com/auto-mobile-oss/simee/issues/6475)), measured below.
3. **Keep TLB entries and recent blocks across a change of address space**, tagged by ASID. Loads after a miss are the
   second kind left to the interpreter, and `find` is the largest symbol of the host's profile.
4. **Code cache**, below.
5. **Native user code**: cheaper invalidations. It was slower than translating for app starts, binder, system calls,
   faults, code rewriting and scrolling, and far faster for code that computes (floating point 300 times, shell 11 times,
   `dex2oat` 1.7 times). #6478 ([above](#invalidations-with-native-user-code-on-several-vcpus-6429)) came after these
   runs; apps have not been run with it.

#### Without KPTI

The guest kernel says `kernel page table isolation forced ON by KASLR`, so every entry to it switches the page table
registers. Run [53067926910](https://github.com/auto-mobile-oss/simee/actions/runs/53067926910) (translated, native off)
booted with `kpti=0` added to the kernel's command line, on an experiment branch, against the same without, both orders
on two runners. Register writes emptying the TLB went from 18 M to 2.1 M over the app run. Boot 285 to 255 s and 265 to
235 s; system calls 1.69 to 0.66 s; page faults 0.51 to 0.21 s and 0.55 to 0.12 s; 50 `service check` 10.5 to 8.1 s and 9.6
to 7.5 s; app cold starts, swipes and `dex2oat` about 10 % faster.

#### Code cache

Each vCPU's 64 MiB cache filled about every other second of the app run with native off. Run
[53084638364](https://github.com/auto-mobile-oss/simee/actions/runs/53084638364) (translated, native off, an experiment
branch) booted with 64 and with 127 MiB, both orders on two runners. Full flushes went from 1,036 to 303 and from 897 to
246, blocks made from 234 M to 146 M and from 209 M to 120 M, and the time making them from 294 to 195 s and from 193 to
114 s. What a user sees moved little: median cold start 3 % faster on one runner and 9 % on the other, boot 455 to 435 s
and 276 to 270 s, `dex2oat` slower on both (136 to 148 s, 84 to 90 s). Not changed: it could take up to 63 MiB more
host memory for each vCPU. Reusing the space of a dropped page's blocks may buy the same without it.

### Apps with floating point and SIMD translated (#6449)

Run [53092271628](https://github.com/auto-mobile-oss/simee/actions/runs/53092271628) (2026-12-31 and 2027-01-01, shared
runners, so not publishable): the same app tests with `base`, so that each of two runners boots the `emu` from before
#6449 and the one after, in opposite orders. Translated, native off, 4 vCPUs. Before is `a839d3ed1`; after is
`bc106be71` (`main` at `46e8e447d`), which differs on arm64 by #6449, #6388 (the interpreter's sampling profile) and
#6442 (Vulkan extension lists) and has not got #6478. A cell is `first runner / second runner`.

| | before | after |
|---|---|---|
| boot to `boot completed`, s | 447 / 431 | 253 / 282 |
| first start of an app ever (median of 9 apps), s | 10.9 / 9.47 | 6.14 / 6.19 |
| cold start, Settings, s | 8.87 / 8.86 | 7.06 / 7.85 |
| cold start, Clock, s | 9.48 / 9.20 | 6.62 / 6.99 |
| cold start, Calendar, s | 6.10 / 5.78 | 4.52 / 4.80 |
| cold start, Phone, s | 7.23 / 6.79 | 5.55 / 5.91 |
| cold start, Messaging, s | 6.78 / 6.69 | 5.27 / 5.53 |
| cold start, Files, s | 7.40 / 7.08 | 5.50 / 5.61 |
| cold start, Gallery, s | 6.65 / 5.98 | 4.54 / 4.82 |
| cold start, Camera, s | 8.50 / 8.17 | 6.53 / 6.81 |
| cold start, WebView shell, s | 9.84 / 9.45 | 7.49 / 7.68 |
| floating point work, s | 15.0 / 15.0 | 0.19 / 0.19 |
| SIMD, CRC32, AES, SHA-256 work, s | 37.8 / 37.8 | 0.29 / 0.28 |
| copies (`memcpy`, `memmove`), s | 4.36 / 4.35 | 0.51 / 0.52 |
| integer work, s | 0.94 / 0.95 | 0.95 / 0.97 |
| code rewritten while it runs, s | 0.48 / 0.45 | 0.47 / 0.46 |
| page faults, s | 0.78 / 0.79 | 0.76 / 0.76 |
| system calls, pipe, `fork`, s | 3.89 / 3.83 | 3.71 / 3.76 |
| toybox `sh`, 100,000 rounds, s | 25.4 / 24.9 | 18.2 / 18.9 |
| `gzip` and back, 16 MiB, s | 4.35 / 4.78 | 4.17 / 3.63 |
| 50 `service check` (binder), s | 17.8 / 17.2 | 13.5 / 13.5 |
| 10 `settings put` and `get`, s | 14.1 / 13.6 | 10.6 / 10.8 |
| 20 swipes in Settings, s | 29.7 / 29.0 | 22.8 / 24.2 |
| `screencap`, s | 8.66 / 8.89 | 5.04 / 5.12 |
| `uiautomator dump`, s | 13.7 / 13.4 | 10.2 / 10.7 |
| `dex2oat` of Settings, s | 141 / 140 | 93.3 / 101 |
| the one Settings start after it, s | 16.5 / 15.0 | 11.1 / 12.0 |
| Settings frame latency, 50th percentile, ms (bucket) | 150 / 150 | 85 / 93 |
| Settings frame latency, 90th percentile, ms (bucket) | 200 / 200 | 117 / 150 |
| Settings frame latency, 99th percentile, ms (bucket) | 450 / 300 | 300 / 400 |

- **Results.** All 40 checks were right in each of the four boots, with no Java crash, fatal signal, ANR, watchdog or
  kernel complaint.
- **What a user sees.** Cold starts take 11 % to 32 % less time, 50 `service check` 22 % to 24 % less, `dex2oat` 28 % to
  34 % less, swipes 17 % to 23 % less, and the boot 35 % to 43 % less.
- **As above.** The guest's one-minute load average was 12 to 21 when the tests began, and the one Settings start after
  `dex2oat` was slower than the boot's median cold start in all four.
- **Left to the interpreter.** 10.2 to 10.3 G instructions before, 3.0 to 3.1 G after, of which floating point and SIMD
  are 7.0 to 7.1 G before and 65 M after. Loads, mostly after a TLB miss, are 1.7 G of what is left, more than half.
  `Translator::find` is still 14 % of host samples, and the code cache still fills about a thousand times a run.

So after #6449 the levers are, in order: KPTI (#6475, measured on the older build), TLB entries and recent blocks kept
across a change of address space (loads after a miss, and `find`), and the code cache.

### Translation as the default

The measurements support it, for native user code off. Before #6449, every same-runner comparison of app starts, binder,
system calls, faults, UI latency, compiling and boot was faster translated than interpreted, integer code 40 times, and
the one thing against was floating point and SIMD code, up to 20 % slower. #6449 removed that: the same work takes 0.19 s
and 0.29 s where the interpreter took 12.5 to 12.6 s and 36.7 to 36.9 s (different runs, so not the same runner). No
checked result was wrong in any boot. The one crash, before #6449 and with native user code on, is a timeout that nothing
ties to translation, though nothing clears it either.

Against it: one image, one page size, about half an hour of use for each boot and no soak, and only four boots with the
floating point and SIMD translation. The software CPU itself is still asked for by name (`EMU_ARM_CPU=interpreter`), so
the default would reach only those who chose it. Recommendation: make it the default and keep `EMU_ARM_TRANSLATE=0`;
keep native user code opt-in.

## Not measured

- Apps after the boot on a host that isn't shared, on a `google_apis` image, with third party apps, or for hours.
- How often the guest changes mappings (`mmap`, `munmap`, `mprotect` and the kernel's own).
- A software TLB's cost for stores and independent loads on arm64.
- Any host with 16 KiB or 64 KiB pages, or 39-bit addresses.
- A fault filled with more than one page, or handed from the faulting thread to the mapper without the supervisor.

## Existing work

- [gVisor's systrap platform](https://gvisor.dev/docs/architecture_guide/platforms/) (Apache-2.0) runs application code
  in stub processes and traps system calls with seccomp. It is the same method for the user half; it has no guest kernel.
- User-Mode Linux has no arm64 port upstream (an RFC of August 2026).
- Arm64 has no Syscall User Dispatch upstream (a series is open).
- Permissively licensed A64 decoders in Rust: `yaxpeax-arm` (0BSD);
  `disarm64` says Unlicense or MIT but its tables come from GPL code ([arm64-coverage.md](arm64-coverage.md)). `dynarmic` (0BSD,
  C++) translates user mode only.
- `a64box` (GPL-3.0) and `Vetro` (AGPL-3.0) emulate whole arm64 systems. Nobody working on this reads their source.
