# Generated code, links and exits of the arm64 translator

Lane notes for simee#6235 (campaign: the fastest Android on simee's own arm64 CPU without KVM, `EMU_ARM_CPU=interpreter
EMU_ARM_TRANSLATE=1`). Everything here is from shared `ubuntu-24.04-arm` runners (Neoverse-V3, 4 vCPUs), so **none of it is
publishable**: no row of `docs/benchmarks.md` or the README quotes it. Compare within a table only; runners differ from each
other by 40% and more. Dated 2027-01-01.

## How it was measured

- `EMU_ARM_TRANSLATE_PROFILE=1` (`soft-arm-boot.yml`'s `profile` input) makes each vCPU count every way out of translated
  code (`crates/emu-a64run/src/profile.rs`): how often, and the host time from coming out until translated code was entered
  again or `run` returned (the gate, the runtime's lookup, a TLB fill, the interpreter's step), by reason, exception level
  and, for the interpreter's instructions, by class and system register; plus the busiest guest addresses. It costs a
  counter read and a table update per exit, which is a lot at these rates (`Profile::closed` was 12% of the host's samples),
  so the times below are larger than an unprofiled run's, and their order is what to read.
- Before and after: `soft-arm-boot.yml` with `base`, each runner booting both `emu`s one after the other, and both orders on
  two runners (one dispatch for each order, on different refs: one ref cancels its own earlier dispatch).
- `cargo test --release -p simee-emu-a64run -- --ignored --nocapture cost_of_exits` (a hot loop, everything cached) gives
  the floor of each way out.

## Where the time went (vCPU 0, a boot of 4 vCPUs, native user code off, run 53094616935, 385 s with the profile on)

In translated code 75.7 s over 485 million entries; out of it 124.9 s; the interpreter's steps (inside the exit times)
35 s over 224 million instructions.

| Way out | Count | Host time | Each |
|---|---|---|---|
| TLB miss, read or write, EL0 and EL1 | 172 M | 71.5 s | 340 to 560 ns |
| `Next`: the jump cache missed | 258 M | 25 s | 90 to 110 ns |
| `Link`: first use of a branch in the page | 14 M | 13.6 s | 0.8 to 1.2 µs |
| `Budget`: the run's last block is longer than what is left | 14 M | 6.2 s | 440 ns |
| `ERET` | 0.66 M | 1.5 s | 2.3 µs |
| `LDXR`/`STXR` | 4.2 M | 1 s | 240 ns |
| Every system register together | 15 M | 3.5 s | 70 to 850 ns |
| Maintenance (`DC`, `IC`) at EL0 | 12 M | 1.25 s | 105 ns |

The same over the boot and the app run of `soft-arm-apps.sh` (run 53098706497, vCPU 0, profile on):

| Way out | Count | Host time |
|---|---|---|
| TLB misses | 836 M | 131 s (of exits 350 s; translated code 271 s) |
| `Next` by branch: return, direct, call, indirect | 531 M, 398 M, 74 M, 97 M | 125 s |
| `Link` | 33 M | 49 s (mostly making the block it leads to) |
| Maintenance at EL0 | 89 M | 9.4 s |
| Exclusives | 21 M | 6 s |
| System registers | 40 M | 19 s |

What the counts say:

- TLB misses are over a third of the time spent outside translated code, and the interpreter's one-instruction step was a
  quarter of each.
- `Next` is a quarter to a third. Its count is the flushes' count: a vCPU emptied its TLB and jump caches 8.6 million times
  in that run (6.7 M `TTBR` writes, 1.3 M of its own `TLBI`, 0.6 M asked by others: KPTI's two `TTBR` writes at each kernel
  entry), and a flush makes about 126 jump-cache misses, for the hot targets of the next 200 µs. Only not flushing
  (ASID-tagged entries, which are the TLB lane's) cuts them; a bigger jump cache would cost more to empty than it saves.
- The code cache was emptied 689 times (whole cache, `IC IALLU`) in that run and 44 million blocks were made, so 83 s of a
  vCPU went to making blocks. That is the code cache lane's.
- `Translator::find` is 12.6% of all host samples, more than the code it finds (9.7%), and is called for each `Next`, each
  `Link` and, until this change, each TLB miss.
- What the translator's own ways out cost on a hot loop (`cost_of_exits`, run 53096224619, which failed: its `svc_and_eret_are_what_the_interpreter_does` missed a translated-count assertion on an intermediate commit, since fixed, and `cost_of_exits` printed its figures in the same run): an interpreted instruction
  88 ns, a jump cache miss 19 ns, a TLB miss filled and run again 57 ns. The boot's 5 to 9 times larger figures are the
  host's caches: the runtime's tables, the guest's page tables and the code cache's 64 MiB don't stay in them.

## What changed

All of it is in `emu-a64gen` and the entry and exit code of `emu-a64run`, each with a test of translated code against the
interpreter (`crates/emu-a64run/src/tests.rs`; the corpora of `emu-a64diff` run unchanged).

1. **A TLB miss is filled and the instruction run again** without leaving `execute`: the stub leaves the host address of
   the instruction's code, and the runtime goes in there (`RESUME`) instead of interpreting it and finding a block again.
   Where the instruction counts on V0 to V31 that an earlier instruction of the block loaded, the block at the PC is found
   instead. The same miss twice running (an access across two pages) is the interpreter's. The budget of the rest of the
   block stays charged and is given back only when the interpreter takes the instruction.
2. **`SVC` from EL0 and `ERET` from EL1** are taken in the runtime on the registers in the area, as the interpreter takes
   them, and the code at the new level goes on at once unless an interrupt waits or the caller runs EL0. Others (`ERET` to
   EL1t, an illegal return) stay the interpreter's.
3. **Blocks go on past a conditional branch forward** (`b.cond`, `cbz`, `tbz` and the like over a positive offset), the
   taken side being a stub that gives the budget back and links to its target. The boot made 4.0 million blocks where it
   had made 11.0 million (with the rest of this list; not counted apart).
4. **The stubs of a block share their way out**: each says how many instructions ran and branches to one tail for its
   reason, which gives back the budget, sets the PC and leaves. A memory access used to add about eleven words of stub.
5. **A run may end after the block that spends its budget** (`Translator::run_past_budget`, which the board sets), up to
   31 instructions late, where it used to interpret the rest one instruction at a time, each through a way out.
6. **Patching a link skips the cache maintenance the CPU says it doesn't need** (`CTR_EL0.IDC` and `DIC`).
7. **Data cache maintenance by address and `DC ZVA` at EL0** are translated (a TLB check for the fault, a fence) where
   `SCTLR_EL1.UCI` and `DZE` allow them; the mode of a block carries both bits.
8. `Next` says which branch missed (return, indirect, call, direct) in the profile.

## Before and after

The first pair of boots (runs 53103943798 and 53103951464) ran with `EMU_ARM_TRANSLATE_PROFILE` set to an empty string by
`soft-arm-boot.yml`, which the code took for "on": the profile counted every exit in those boots, before and after alike, and
their times are not the ones to quote. An empty value is off now, and one pair was run again with nothing counted.

Run 53130711920 (`soft-arm-boot.yml`, API 36 `default`, a first boot with empty data, 4 vCPUs, translated, native user
code off, profile off), seconds to `boot completed`, the base and the head built in the same job and booted one after the
other on one runner, a runner for each order:

| Runner | first boot | second boot | after vs before |
|---|---|---|---|
| 1, before first | before (`b4f7f0c90`) 275 | after (`93ffeed6e`) 155 | −44% |
| 2, after first | after 90 | before 150 | −40% |

Each runner is one pair, and the two runners differ by a factor of two in the same build (before: 275 and 150), so the
size of the gain is known no better than "a third to a half"; both pairs show the after build faster.

Blocks made by vCPU 0 (runner 1): 11.5 M before, 3.9 M after. Instructions the interpreter ran: 193 M before, 25 M after.

The same with the app run of `scripts/soft-arm-apps.sh` after each boot (runs 53106084279, runner A, before first, and
53106092166, runner B, after first; native user code off; cold starts are `am start -W` totals, milliseconds, median of the
four rounds; every checked result was right in all four boots). Boots to `boot completed`: A 275 s before, 225 s after;
B 240 s before, 185 s after.

| | A before | A after | B before | B after |
|---|---|---|---|---|
| shell loop of 100,000 steps | 17,749 | 12,894 | 19,290 | 10,806 |
| 50 `service check` | 14,478 | 16,053 | 14,494 | 12,785 |
| 10 `settings put/get` | 11,461 | 12,337 | 11,332 | 8,815 |
| 20 swipes | 25,389 | 25,534 | 24,273 | 22,407 |
| `dex2oat` of Settings | 99,247 | 104,188 | 110,763 | 77,881 |
| 16 MiB gzip round trip | 5,389 | 5,999 | 3,592 | 2,643 |
| Settings cold start | 8,302 | 8,388 | 7,098 | 6,302 |
| Calendar cold start | 5,111 | 5,304 | 4,497 | 3,564 |
| Camera cold start | 7,442 | 7,050 | 6,490 | 5,078 |
| WebView shell cold start | 8,242 | 10,912 | 8,111 | 6,760 |

On runner B everything is 8% to 44% shorter; on runner A, whose second boot ran on a slower host than its first, the
shell loop and the boot are shorter and the rest is within the spread between two boots of one build (up to 30% here).
What this says is that the change helps what is kernel and system call work most, and that an app's start is
not decided by the ways out this lane changed alone: its jump cache misses, TLB misses and block making
([#6531](https://github.com/auto-mobile-oss/simee/issues/6531)) are the other lanes'. Two runners are not enough to put
a figure on it.

## Where the time goes now

vCPU 0 of a boot and an app run with the profile on, after the changes (run 53113027129, 120 s to `boot completed`
on a faster runner than the earlier profiles, so compare the shares, not the seconds): in translated code 177.7 s, out
of it 207.6 s (350 s before), of which:

| Way out | Count | Host time | Before |
|---|---|---|---|
| `Next`, all branches (return 506 M, direct 370 M, call 71 M, indirect 92 M) | 1,040 M | 104 s | 125 s |
| TLB misses | 817 M | 56 s | 131 s |
| `Link` (with the block it leads to) | 26 M | 31 s | 49 s |
| System registers, exclusives, maintenance, `ERET`, hints | 60 M | 13 s | about 40 s |

The interpreter ran 189 M instructions (1.1 M of them `TLBI`), the code cache was emptied 462 times, 26 M blocks were
made (44 M before).

## What is left, by expected gain

Gains are shares of a vCPU's host time in this profile (translated code plus exits: 385 s), the first three being other
lanes':

1. **Jump cache misses: up to 27%.** They follow the 8.6 million flushes; keeping entries across `TTBR` writes removes most.
2. **The TLB miss's fill, 15%** (the walk, then the entry): a second level or more entries. What remains of the miss here
   is the gate and the fill.
3. **Making blocks and `IC IALLU`, 8%**: 462 whole-cache flushes in the run.
4. **`Translator::find`**: in the host profile 12.6% of all samples; the lookup's own cost, not a count.
5. `LDXR`/`STXR` inline, 1%; system registers in the area, 1%; the gate's register pairs, under 1%; a shared check for
   accesses off one base register, under 1%; `IC IVAU` at EL0 (1.2 M of the 89 M `DC`/`IC` exits remain `IC`), under 1%.

Nothing in the generated code is left that is worth as much as 2% of a boot by itself.

## Measured and left alone

- Inline `LDXR`/`STXR` with a monitor in the area: 1 s of 125 in the profiled boot, and the monitor would have to travel
  through the interpreter's. Not worth it at that size.
- System registers in the area (`SPSR_EL1`, `ELR_EL1`, `FAR_EL1`, `VBAR_EL1`): 3.5 s of 125 together, about 1%.
- A second look at the TLB check's instructions, and one check for several accesses off the same base register: the check is
  nine words and the share it could save is under 1% of a boot.
- Gate: storing and loading the guest's registers in pairs saves about 2 ns a way out against 19 to 100 ns a way out.
