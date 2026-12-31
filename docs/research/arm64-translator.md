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

To reproduce:

```bash
cargo build --profile dist -p simee-emu-vmm --example boot_kernel
EMU_ARM_CPU=interpreter /usr/bin/time -l target/dist/examples/boot_kernel \
  <image>/kernel-ranchu <image>/ramdisk.img 1 console=ttyAMA0 earlycon=pl011,0x9000000 panic=-1
```

## Native user code on the board

`EMU_ARM_NATIVE=1` ([design](../design/arm64-translator.md#native-user-code)): the guest's EL0 runs in stubs, its
kernel is interpreted. `scripts/soft-arm-bench.sh <image>` runs [a static program](arm64-translator/guest-bench.c) as
the image kernel's `/init` both ways and on the host, and `soft-arm-boot.yml`'s `native` job is that on a hosted
`ubuntu-24.04-arm` runner, a shared VM. No numbers yet.

## Not measured

- The translated kernel's slowdown (there is no translator yet).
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
