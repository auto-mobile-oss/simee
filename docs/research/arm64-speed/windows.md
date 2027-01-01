# Windows: the host's MMU as the translator's TLB (#6227)

Lane result: **step 1 killed the design as asked (threads in one process); a process for each vCPU passes its numbers but
is a different design, not built.** Nothing of the translator changed.

The idea: each guest address space is a 512 GiB window of the host's address space over the guest's RAM file; a guest
load or store becomes `and x, addr, #0x7fffffffff` plus the same instruction on the window's base; a page not mapped
yet raises SIGSEGV in the thread, whose handler maps the page; a TLBI is an `munmap`. Published parts: HSPT (Yang et
al., VEE 2015), Captive (Spink et al., USENIX ATC 2019), LFI (Yedidia, ASPLOS 2024).

## What was measured

`windows-costs.rs` (this directory), run by `.github/workflows/arm64-windows-lab.yml` on four `ubuntu-24.04-arm`
jobs (two drew Neoverse-N2, two Neoverse-V3; 4 vCPUs, 4 KiB pages, `vm.max_map_count` 1,048,576 already on these
images), each with the kernel's limit as it was and once raised. Medians of 5 rounds after one not counted. Shared
hosted runners: these numbers are not publishable and are not in `docs/benchmarks.md`. Run 53095532631, 2027-01-01.
Only on these runners; the x86-64 host of this session ran the mapping rows for the code's sake only (a sandbox, its
numbers are not used).

### Row 1: dependent loads (ns per load; ratio to native)

| pages | N2 native | N2 mask | N2 today's TLB | V3 native | V3 mask | V3 today's TLB |
|---|---|---|---|---|---|---|
| 16 | 1.18 | 1.47 (1.25x) | 3.56 (3.0x) | 1.26 | 1.57 (1.25x) | 3.49 (2.8x) |
| 256 | 2.23 / 2.33 | 2.24 / 2.59 (1.00 / 1.11x) | 3.75 / 3.80 | 1.81 / 2.01 | 2.10 / 2.12 (1.16 / 1.05x) | 3.81 / 3.84 |
| 4,096 | 4.26 / 4.57 | 4.04 / 4.28 (0.95 / 0.94x) | 4.08 / 4.45 (every load misses) | 4.33 / 4.83 | 4.39 / 4.76 | 4.60 / 4.84 (every load misses) |

(Two draws of each CPU where two numbers are given.) An immediate mask costs the same as a register mask. The mask is
one more dependent instruction, so a chain of L1 hits pays one cycle of four; with more pages the chain waits on the
cache and the AND is hidden. Pass (at most 1.15x) at 256 pages on three of four draws and at 4,096; 16 pages is 1.25x,
between pass and kill (1.4x), and it is a latency chain that real code with independent loads hides in part
(inferred, not measured here). Today's check costs 2.8 to 3.0x native on hits; at 4,096 pages its 256 entries miss
every time and the row shows only an in-line refill, far below the real miss (a trip to Rust).

### Row 2: 4 threads, each in its window over one 4 GiB file, 2 faults : 1 unmap, 1,000 pages alive (operations a second, all threads)

| | 1 thread | 2 threads | 4 threads | 4 threads, evict by mapping nothing | **4 processes** |
|---|---|---|---|---|---|
| N2 | 164 k / 173 k | 190 k / 209 k | **177 k / 196 k** | 202 k / 204 k | 541 k / 498 k |
| V3 | 224 k / 257 k | 266 k / 292 k | **245 k / 270 k** | 256 k / 269 k | 713 k / 766 k |

Pass was at least 400 k, kill below 200 k. N2 is under the kill line in both draws, V3 between the lines: **the row
misses pass on all four draws.** Threads don't scale (four threads do 1.05 to 1.2 times one): every map and unmap takes
the process's one address space lock. Runs of 16 pages by one call at a fault: 153 to 224 k operations (each of 16
pages), no better; 16 calls for 16 neighbouring pages: 22 to 28 k, much worse. A process for each vCPU over the same
memory file scales (3x one thread) and passes.

### Row 3: 500,000 single-page mappings alive

| | 4 threads, 1,000 alive | 4 threads, 500 k alive | ratio | 4 processes, 1,000 | 4 processes, 500 k | ratio |
|---|---|---|---|---|---|---|
| N2 | 177 k / 196 k | 73.8 k / 67.4 k | 2.4x / 2.9x | 541 k / 498 k | 376 k / 359 k | 1.4x / 1.4x |
| V3 | 245 k / 270 k | 106 k / 132 k | 2.3x / 2.1x | 713 k / 766 k | 499 k / 608 k | 1.4x / 1.3x |

Pass was at most 1.5x, kill above 3x or mmap refused. mmap was not refused (limit 1,048,576 here; the kernel's default
65,530 refuses at 32,744 mappings of this kind, measured on the x86-64 sandbox, so a deployment must raise it). Threads
sit just under the kill line on N2 and pass neither; processes pass.

## Reading

- What is measured: the host's cost of a fault plus map, and an unmap, in the shape the design needs; the cost of a
  masked load against today's check.
- What is inferred: each fault is a SIGSEGV delivery plus an `mmap` (6 µs a pair at one thread on N2) against a software
  TLB miss that Rust fills in well under a microsecond; a TLBI becomes an `munmap` plus a later fault for each page
  used again, where today's flush is a memset. The campaign's app run empties the TLB 19 M times (#6227's plan), so a
  window design lives or dies on how many of those hold live mappings. That was not measured, and no kernel half was
  built.
- The design as specified (all translated guest code in one process, one thread for each vCPU) is killed by its
  deciding row. The load side is a real win (today's check is 2 to 3 times the cost of the mask at small working sets).
- What would save it is a process for each vCPU sharing the guest's RAM file. It passes rows 2 and 3 by a wide margin
  (3 to 4 times the threads' rate), but it splits the VMM's state (devices, interrupt controller, interpreter
  fallbacks, shootdowns) across processes, which the lane did not cost. Not started; filed as a follow-up.
- Step 2 (kernel half behind an environment variable) was not run: the plan runs it only if step 1 passes.
