# Translator correctness before it becomes the default

What was run against the arm64 translator (`EMU_ARM_TRANSLATE=1`), for how long, and what it found, newest first.
Shared-runner timings never go in `docs/benchmarks.md`; none are here.

## Branching programs, translator against interpreter

`crates/emu-a64diff/src/flow.rs` makes random programs of 24 to 600 words: branches of every kind (`B`, `BL`, `B.cond`,
`CBZ`/`CBNZ`, `TBZ`/`TBNZ`, and `BR`/`BLR`/`RET` through an `ADR`), forward and back, among flag-setting arithmetic and
doubleword loads and stores, some words adding their own slot number to a register, which leaves a trace of where it ran. A run is a random number of steps, so the budget
ends it in the middle of a loop or a block. Both executors start from the same registers, flags and memory and are compared
on every register, flag and byte of the window; a difference is shrunk (words to `NOP`, steps halved) and printed with
`A64DIFF_SEED`, which replays it:

    A64DIFF_SEED=<seed> A64DIFF_ROUNDS=<rounds> cargo test --release -p simee-emu-a64diff --test translator branching

Runs on arm64 in `a64-diff-nightly.yml`: 500 programs on a push or a pull request touching `crates/emu-a64*` (a few
minutes), 10,000 a night and on demand (`workflow_dispatch`, input `rounds`).

| Date | What | Result |
|---|---|---|
| 2027-01-01 | Generator and shrinker on x86-64 (interpreter against itself cold, 300 programs; every word decodes, no program leaves its page; a planted fault is shrunk to one word) | pass |
| | Translator on arm64 | see the pull request's checks |

The test compares the first run of each program (from an empty code cache and TLB: the run that makes and links the
blocks, and misses in the TLB) and a second run on what the first left. It compares every register and flag, the PC and
X30, and every byte of the window, and it requires that a program ended by its budget and not in a fault that both
executors made alike. The filler is arithmetic of every operand form, conditional selects, shifts, small constants and
zeroes (so that `CBZ` and `CBNZ` go both ways), loads and stores of each size and address form, pairs, exclusives and
atomics, the system instructions EL0 may run and barriers. The program's last words branch back to its first. A run that
reached something it didn't have to (a number of TLB misses, exits to the interpreter for an instruction it leaves there, and
blocks made) fails otherwise, so a generator that stopped varying would not pass quietly.

| Date | What | Result |
|---|---|---|
| 2027-01-01 | Linux arm64 and Apple silicon, 500 programs, seed 25136, first and second run | pass |

## Whole machines, translator against interpreter

`crates/emu-a64diff/src/system/` runs a small kernel and a program over page tables, exceptions, interrupts, cache
maintenance and a second vCPU, on the interpreter and on the translator, in an order that doesn't depend on which, and
compares both vCPUs' registers (by name), the exclusive monitor, and every byte of physical memory, including the
record the EL1 handler makes of each exception (`ESR_EL1`, `FAR_EL1`, `ELR_EL1`, `SPSR_EL1`, and for an interrupt its
return address and state). The memory is 1 MiB: two address spaces, with code at one address that is different code in
each, the same code through `TTBR1`, the same frames at a second address that is writable, data pages whose rights
and frames change, and a kernel whose services `SVC` calls. Five groups, each a generator of scenarios from a seed:

| Group | What it does | What the comparison can catch |
|---|---|---|
| `faults` | Branches, loads, stores, pairs and vector loads and stores across page ends, through bases that put a doubleword half in each page; pages that are read only or not there, in a third of the scenarios; programs of up to three pages, branching across them. The handler records the fault and returns past the instruction. | A fault with a wrong address, syndrome or return address; a store that reaches a read only page; an access that crosses a page end wrong; a block that links across a page. |
| `tables` | Services that change a page's rights or frame and maintain the TLB (`TLBI` of every form, by address, by ASID, for all ASIDs, the last level only, with and without broadcast), switch `TTBR0` with and without a change of `TCR_EL1` (another `T0SZ`) between two spaces that map the code's address to different frames, with one ASID or two, or switch `TTBR1` when the program runs in the upper half, and map a page of the code to another frame. | A translation kept after its table, its `TLBI` or its `TTBR` changed. |
| `rewrites` | Sequences of ten words that write a word of the program (through the code's own name or a second, writable one), `DC CVAU`, `DSB`, `IC IVAU` (by either name) or `IC IALLU`/`IALLUIS` through the kernel, `DSB`, `ISB`; and kernel services that write code and invalidate it in each of the three ways. | A block kept after the code it was made of was written and invalidated. |
| `privilege` | `SVC` services that return with a random `SPSR_EL1` (EL0, EL1 on either stack, an illegal state, the flags, the interrupt masks, PAN), `MSR DAIFSet/DAIFClr` in the program, and interrupts asserted at random instruction counts. | An exception taken or returned wrong; an interrupt taken at another instruction; PSTATE that differs after a return. |
| `cores` | A second vCPU, run between the first's instructions at random counts, whose steps change a page's rights or frame followed by a broadcast `TLBI`, or write code and invalidate it by address or for all. | A broadcast that doesn't reach a translator's TLB or code. |

What keeps a difference from being allowed by the architecture (each of these was a false alarm at first, and is now
guarded by a test):

- A sequence that rewrites a word is ten words at the first slot of a group of 16, and no branch, `ADR` or rewrite goes to
  the inside of one, and the shrinker removes one whole or not at all; a program that skipped the cache maintenance may run
  the old word.
- A service is removed whole when a scenario is shrunk: its write of a table entry and its `TLBI` go together.
- The second vCPU's step runs as one piece, ending in `WFI`, so that the first never runs between a change of an entry
  and the `TLBI` that completes it.
- An exclusive monitor the translator cleared and the interpreter holds is not a difference by itself (the math branch's
  translated `SVC` clears it at entry, as the interpreter does at `ERET`; a store-exclusive that then fails differently
  shows in a register).

Replays: `A64DIFF_SEED=<seed> A64DIFF_ROUNDS=<rounds> cargo test --release -p simee-emu-a64diff --test translator machines_<group>`
runs them again; `A64DIFF_ONLY=<round>` runs that round alone, `A64DIFF_SHRINK=0` leaves it as it was drawn,
`A64DIFF_CHUNK=<n>` stops every n instructions and names the first checkpoint that differs, and `A64DIFF_TRACE=1` prints
each call of the machine.

### Every check can fail

Each group's check finds a fault planted in it and shrinks the scenario (`scripts/a64-plant.sh`, and the `plants` input of
`a64-diff-nightly.yml`): `faults`, a store filled into the TLB by a read walk (a read only page becomes writable); `tables`,
`TTBR0` left out of what makes the translator drop its TLB; `rewrites`, `IC IVAU` that invalidates nothing; `privilege`, an
interrupt never taken; `cores`, a broadcast that doesn't reach the first vCPU. The patches are in
`crates/emu-a64diff/plants/`. The interpreter-only versions of four of these (`tests/system.rs`) run on any host.

| Date | What | Result |
|---|---|---|
| 2027-01-01 | The five planted faults, hosted Linux arm64 (`a64-diff-nightly.yml`, `plants`) | each found within the 20 scenarios run and shrunk, to 1 to 8 words of the program |

### Findings

- **An interrupt that a block's `MSR DAIFClr` or `MSR DAIF` unmasked was taken late** (`privilege`, seed 25136, rounds
  67, 123 and 154; main at `c87702ff3`). The block leaves after the instruction, as the design says, but the loop in
  `Translator::execute` that runs the next block never looked: the interrupt was taken when some other exit came, up to
  the end of the run's budget (in these runs one to eight instructions later, the next exit being an `SVC` or a fault). The
  smallest program found is a few words: `LDXR`, `SVC` services that return with the interrupt masked, and a
  `MSR DAIFClr, #3` in the program with an interrupt asserted at an instruction count inside the handler; the
  interpreter takes it after the `MSR`. Fixed here (`IRQ_MASKED` in `execute`); `work/a64-math` carries the same fix.

### What ran

| Date | Branch | What | Result |
|---|---|---|---|
| 2027-01-01 | main + this test | 500 scenarios of each group, seed 25136, hosted Linux arm64 | privilege differed (the finding above); the other four passed |
| 2027-01-01 | this branch (with the fix) | 500 scenarios of each group, seed 25136, Linux arm64 and Apple silicon | pass |
| 2027-01-01 | `work/arm64-jump-tags` (#6520, #6537, #6547) plus this branch | 4,000 scenarios of each group, seeds 8800 and 8801, Linux arm64 and Apple silicon; about 12 seconds of test time for each seed | pass |
| 2027-01-01 | `work/a64-math` (#6532, #6533) plus this branch, its own fix of the interrupt kept | the same, seeds 8900 and 8901 | pass (the exclusive monitor its translated `SVC` clears is the allowed difference above; before that was allowed, 6 groups of seeds 8300 and 8301 differed in it alone) |
| 2027-01-01 | `work/6475-tlb-size` (E0PD, `TLBI` by address) plus this branch | the same, seeds 9000 and 9001 | pass (an earlier run found 1 scenario in 1,500: a branch into the middle of a sequence that rewrites a word, which the architecture allows to run stale; the generator no longer makes one) |

Not covered yet: single step and breakpoints, exclusives and atomics over several vCPUs (`cores` changes tables and code),
a timer interrupt that the program acknowledges at a device, hypervisor-level features, 16 KB pages.
