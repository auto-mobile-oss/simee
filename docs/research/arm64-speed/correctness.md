# Translator correctness before it becomes the default

What was run against the arm64 translator (`EMU_ARM_TRANSLATE=1`), for how long, and what it found, newest first.
Shared-runner timings never go in `docs/benchmarks.md`; none are here.

## Branching programs, translator against interpreter

`crates/emu-a64diff/src/flow.rs` makes random programs of 24 to 600 words: branches of every kind (`B`, `BL`, `B.cond`,
`CBZ`/`CBNZ`, `TBZ`/`TBNZ`, and `BR`/`BLR`/`RET` through an `ADR`), forward and back, among flag-setting arithmetic and
doubleword loads and stores, each word leaving a trace of where it ran. A run is a random number of steps, so the budget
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

Not yet covered by this test: branches across pages, faults in the middle of a program, rights that change, exceptions
taken and returned, system register changes, self-modifying code with `IC`, several vCPUs, single step. Each is a next
step of the lane.
