# What a CPU translator pays for guest memory and block exits

Measurements for [design/x86-translator.md](../design/x86-translator.md) (#4827), taken 2026-12-24. An inline software TLB
or guest pages mapped into the host's address space? The TLB: a mapped load costs nothing extra, but every page that
isn't mapped yet costs 2.9 to 8.6 µs, and the TLB costs 0.2 to 0.3 ns a load when loads don't depend on each other.

[x86-translator/costs.rs](x86-translator/costs.rs) has every arm: the machine code a translator would emit, written by
hand, with no translator behind it. `.github/workflows/x86-translator-lab.yml` runs it on a GitHub-hosted `ubuntu-24.04`
runner. These aren't benchmarks: the runners are shared VMs with no quiet gate, so compare arms only down a column.

## Hosts

| Column | CPU | Runs |
|---|---|---|
| EPYC 9V74 | AMD EPYC 9V74 (Zen 4), kernel 7.0 | [51664017435](https://github.com/auto-mobile-oss/simee/actions/runs/51664017435); 51664252963 repeats it, every median within about 10% |
| EPYC 7763 | AMD EPYC 7763 (Zen 3), kernel 7.0 | [51664837293](https://github.com/auto-mobile-oss/simee/actions/runs/51664837293) |
| Xeon 6975P-C | Intel Xeon 6975P-C, kernel 7.0 | [51664992283](https://github.com/auto-mobile-oss/simee/actions/runs/51664992283) |

Each has 4 vCPUs. All three report `fsgsbase`, `bmi2`, `erms`, `constant_tsc` and `nonstop_tsc`; none reports `la57`, so a
process has 47 bits of address space. Only the Xeon has protection keys. `vm.max_map_count` is 262,144 on these runners;
the kernel's default is 65,530.

Every number is the median of 9 rounds after one that isn't counted, the arms taking turns. "Cycles" are divided by the
time of a dependent add in the same run. The artifact has the least and greatest too.

## A guest load that hits

Cycles for each load of a chain, where every address comes from the load before it, 16 pages in the first-level cache:

| | EPYC 9V74 | EPYC 7763 | Xeon 6975P-C |
|---|---|---|---|
| Native | 3.9 | 3.9 | 5.0 |
| Mapped, base register added | 4.0 | 3.9 | 5.0 |
| Mapped, with a range check | 5.0 | 5.0 | 6.1 |
| One range for the kernel's direct map, bounds in memory | 6.1 | 6.0 | 7.1 |
| One entry kept for the instruction (1 page) | 6.1 | 6.1 | 7.0 |
| TLB of 256 entries through GS | 11.8 | 11.7 | 15.1 |
| TLB of 256 entries through a register | 11.8 | 11.7 | 13.0 |
| TLB of 256 entries, guest flags saved and restored | 12.1 | 11.8 | 15.3 |

Nanoseconds for each load when eight independent loads read one cache line, 16 pages:

| | EPYC 9V74 | EPYC 7763 | Xeon 6975P-C |
|---|---|---|---|
| Native | 0.32 | 0.35 | 0.32 |
| Mapped, base register added | 0.27 | 0.31 | 0.26 |
| TLB, a check for each load | 0.49 | 0.58 | 0.50 |
| TLB, a check for each, flags saved and restored | 2.06 | 1.21 | 1.02 |
| TLB, one check for all eight | 0.28 | 0.31 | 0.27 |

- **Dependent loads pay 8 to 10 cycles, independent ones 0.2 to 0.3 ns.** The CPU works on checks ahead of time.
- **One check for several loads from a page costs nothing measurable.** One entry kept for an instruction, with no table
  index to compute, costs 2 cycles.
- **Saving the flags around a check doubles to quadruples its cost** where loads are independent.
- With 1,500 pages, a 2,048-entry TLB (64 KiB) adds 16 to 21 cycles, not 8 to 10: the table itself falls out of the first cache.

## A guest load that misses, and changing a mapping

Nanoseconds:

| | EPYC 9V74 | EPYC 7763 | Xeon 6975P-C |
|---|---|---|---|
| Software TLB: walk 4 levels, fill the entry | 7.7 | 9.2 | 6.3 |
| Software TLB: call into Rust and back, all registers saved | 8.7 | 10.6 | 7.3 |
| SIGSEGV, resume after the load | 2,328 | 2,900 | 1,356 |
| SIGSEGV, change the page's protection, retry | 4,786 | 5,707 | 2,615 |
| SIGSEGV, map the page, retry | 7,176 | 8,624 | 2,863 |
| Replace a mapped page and touch it | 5,240 | 6,655 | 1,784 |
| The same, 3 more threads running | 7,722 | 10,508 | 6,296 |
| Make a page read-only | 2,349 | 2,757 | 505 |
| The same, 3 more threads running | 4,108 | 5,629 | 4,050 |

The walk's 1,000 pages have their tables in cache, so 6 to 9 ns is the least a walk costs, not the usual.

One mapped page repays its SIGSEGV after this many loads (the fault divided by what the TLB adds to a load):

| | EPYC 9V74 | EPYC 7763 | Xeon 6975P-C |
|---|---|---|---|
| Dependent loads | 3,300 | 3,500 | 1,100 |
| Independent loads | 33,000 | 32,000 | 12,000 |

That is for each page in each guest address space, each time it is mapped, and before the cost of unmapping it.

## A guest process switch

| ns | EPYC 9V74 | EPYC 7763 | Xeon 6975P-C |
|---|---|---|---|
| Point GS at another TLB (`wrgsbase`) | 12 | 14 | 5 |
| Clear a TLB of 256 entries | 71 | 100 | 35 |
| Unmap a window and map 128 pages again | 656,000 | 811,000 | 229,000 |
| The same, 3 more threads running | 811,000 | 1,075,000 | 322,000 |

## From one block to the next

Cycles for each block, in a loop of eight small ones:

| | EPYC 9V74 | EPYC 7763 | Xeon 6975P-C |
|---|---|---|---|
| Fall through | 1.0 | 1.0 | 0.4 |
| Direct jump | 1.1 | 1.1 | 0.6 |
| Jump through a pointer in memory | 1.3 | 1.5 | 1.0 |
| Direct jump, the target's page checked | 1.5 | 1.2 | 0.9 |
| Direct jump, a request polled | 1.5 | 1.3 | 0.9 |
| The page check, keeping the flags (`jrcxz`) | not run | 2.5 | 2.8 |
| The poll, keeping the flags | not run | 2.5 | 2.6 |
| Indirect jump, target and page compared in line | 1.7 | 2.1 | 1.1 |

Nanoseconds for a call and return, from eight callers picked at random:

| | EPYC 9V74 | EPYC 7763 | Xeon 6975P-C |
|---|---|---|---|
| Lookup and indirect jump, 2 branches in the callee | 8.4 | 13.4 | 11.5 |
| Host `call` and `ret`, address checked, 2 branches | 8.0 | 9.2 | 9.6 |
| Lookup and indirect jump, 200 branches in the callee | 68.6 | 144.0 | 76.2 |
| Host `call` and `ret`, address checked, 200 branches | 63.1 | 75.6 | 67.6 |

The random pick mispredicts in every arm, so only the difference between arms means anything: `ret` saves 0.4 to 4 ns behind
a short callee and 6 to 68 ns behind one that has pushed the caller out of the branch history.

## Reaching another vCPU, and the clock

| ns | EPYC 9V74 | EPYC 7763 | Xeon 6975P-C |
|---|---|---|---|
| Running thread that polls a word | 59 | 52 | 158 |
| Running thread, by signal | 4,096 | 4,807 | 2,472 |
| Sleeping thread, by futex | 7,438 | 8,511 | 15,255 |
| `membarrier`, every running thread serializes | 2,580 | 3,260 | 1,771 |
| `rdtsc` and an add | 9.5 | 11.2 | 12.2 |
| `clock_gettime` | 23.5 | 28.3 | 21.7 |

## How often Android misses

[`scripts/qemu/tlb-trace.c`](https://github.com/auto-mobile-oss/simee/blob/v0.6.0/scripts/qemu/tlb-trace.c), a plugin for QEMU, ran every load and store of a guest through the design's TLB in several
shapes: Android 36 on 4 vCPUs, `mitigations=off`, run
[51668874458](https://github.com/auto-mobile-oss/simee/actions/runs/51668874458). One run, and a guest that the counting makes several
times slower, so timers and process switches weigh more than they would. Misses for each access of any kind:

| Entries | Boot, 41.7 G instructions | In use (idle, launcher swipes, Settings), 38.9 G |
|---|---|---|
| 256 | 1.16% | 1.39% |
| **512** | **0.72%** | **0.89%** |
| 1,024 | 0.46% | 0.60% |
| 2,048 | 0.34% | 0.46% |
| 512, index folded with the next page bits | 0.67% | 0.87% |
| 512, and the 4,096-entry second table misses too: a walk | 0.08% | 0.18% |

- An instruction makes 0.40 to 0.43 accesses. **A third of all accesses hit the one entry kept for `rsp`** and never reach the
  table.
- With 512 entries, one access in 110 to 140 misses, against the one in 20 where misses would cost more than hits. Nine
  misses in ten (four in five in use) stop at the second table.
- One walk for every 550 to 1,250 accesses. A mapped page would need at least 1,100 to 33,000 loads to repay its SIGSEGV
  (above), so the counts favor the TLB too. The second table's own capacity misses are in that figure, so pages that stay
  mapped serve more than it says.
- Eight PCID views are enough: Linux used six, and none was ever reused for another.

Left out, each of which adds misses: the first write to a clean page, pages that hold code, and a 2 MiB page's other
entries on `invlpg`. The accesses of string instructions (3 to 5 for every
1,000 instructions) are counted apart, since they run a page at a time.

## What this doesn't show

- **Cold code.** Each arm is a small loop the branch predictor and the instruction cache hold whole. A guest that runs
  a million different blocks pays for code size and mispredicted jumps this can't show.
- **Stores.** The write check is the same instructions against another tag, and wasn't timed.
- **Bare metal.** SIGSEGV, futex and mapping costs include the hosted runner's own hypervisor.
