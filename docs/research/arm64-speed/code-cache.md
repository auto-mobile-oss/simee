# arm64 translator: the code cache and finding blocks

One lane of the arm64 speed campaign (simee#6235): `crates/emu-a64run`'s cache and lookup of blocks. Other lanes have their
own files here. Numbers are from shared hosted runners (`ubuntu-24.04-arm`, 4 vCPUs, no `/dev/kvm`), so they are
not publishable and are not in `docs/benchmarks.md`. Each comparison is two builds on one runner, both orders, with
`soft-arm-boot.yml` (`base` input), translator on, `native` 0, API 36 `default` image, 4 vCPUs.

## What the host time was (before this lane's changes)

From run [53095049600](https://github.com/auto-mobile-oss/simee/actions/runs/53095049600), the base build
(`3fc2097c6`): of the host's samples `Translator::find` held 14.1% (the largest symbol), `std`'s `DefaultHasher` 1.7% more,
`emu_a64walk::walk` 2.8%, `Translator::execute` 3.4%. Per vCPU in a boot of 4 vCPUs: 11 million blocks made (15 s), 190 flushes of
the whole cache by `IC IALLU` against 34 because the cache was full, 1,935 drops of a page's blocks. The cache is a
private 64 MiB for each vCPU, so each of the 4 vCPUs makes what the others did.

## 1. Lookups that survive an address-space switch (`work/arm64-lookup-tags`)

**Cause.** The table in front of the block table (`recent`) and the table of fetches' pages were valid for a
*generation*, which every write of `TTBR`/`TCR`/`SCTLR`/`MAIR` raised. With KPTI the guest writes `TTBR1_EL1` at every kernel
entry and return (1.2 to 1.9 million writes a vCPU in a boot), so nearly every lookup after a system call walked the guest's
tables again and hashed the key with SipHash.

**Change.** `recent` and `fetches` are tagged with the *set of translation registers* (256 sets told apart), so a guest coming
back to a space finds what it learned there; only a `TLBI` or a change of code raises the generation. The area's TLB and
jump caches aren't tagged and are still emptied at each write. The block table's hash is a multiply and a fold.

**Result** (run 53095049600, boot to `boot completed`, seconds, base then this change): order A: 285, 240; order B: 275 (base second), 235 (this first).
Lookups in one vCPU: 300 million answered by `recent`, 170 million by the block table, about 1,000 sets of registers.
`Translator::find`'s share of the host's samples: 14.1% then 12.6% of a shorter run.

## 2. What is in this branch, and what each part did

All boots: API 36 `default`, 4 vCPUs, translator on, native 0, `dist` build, seconds to `boot completed`, the base build (main at
`3fc2097c6`, later `61bd5d510`, whose `emu` is unchanged by others' merges) and this branch booted one after the other on a runner, both orders.
Shared runners vary between 150 and 380 s from one to the next, so only the two boots of a runner compare.

| Run | Build | Order A (base, new) | Order B (new, base) |
|---|---|---|---|
| 53095049600 | lookups tagged by regime, cheap hash | 285, 240 | 235, 275 |
| 53100514159 | + one shared cache | 150, 225 (shared) | 346, 280 (shared) |
| 53100514159 | + private caches, regions | 150, 146 | 280, 285 |
| 53103011876 | + IC IALLU keeps a page's blocks, compact lookups | 275, 325 (shared); 285, 255 (private) | 380, 310 (shared); 236, 255 (private) |
| 53110695995 | shared, lock-free index | 280, 280 | 161, 155 |
| 53113016707 | private (default), IC IALLU, lock-free index | 286, 255 | 250, 280 |

Private caches with everything else: **11% faster boots in both orders** on the same runner (255 against 286 s, 250 against 280 s).
Shared: no better than the base.

### Apps after boot (run 53115063289, `apps=1`, private caches, this branch before the jump-cache change)

`scripts/soft-arm-apps.sh`, 9 built-in apps cold-started 4 times each, medians of the 36 starts, base against branch, one runner each order. No step failed
and every checked result was right in all four boots.

| | order A (base, branch) | order B (branch, base) |
|---|---|---|
| cold start, median | 4,051 ms, 3,465 (-14%) | 5,258, 5,894 (branch 11% faster) |
| `dex2oat` of Settings | 59.5 s, 57.3 (-4%) | 84.8, 99.8 (-15%) |
| 50 `service check` | 7.7 s, 7.5 | 12.8, 13.8 |
| 20 swipes | 16.5 s, 16.5 | 21.9, 23.6 |

### Jump caches and `TLBI` of one address (runs 53115281421, 53117763067)

A view's jump cache is kept across a `TTBR` write: boots 265 to 230 s and 256 (branch first) against 285; exits for the next block 266 to 218 million a vCPU.
A `TLBI` of one address drops that page's or block's lookups, not all: 265 to 240 s and 230 against 260; lookups that reach the index 143 to 66 million a vCPU.
Against the branch before, the boots differ by less than the few percent two boots of one build differ on a runner.

### The base moved: what is left against main

#6520 (lookups tagged by regime, the cheap hash) was merged, so the later runs compare against a main that has it. Against it, at
the default size below (runs 53134752847 and 53127961493), boots to `boot completed` are equal to it within the few percent
between two boots of one build: 64 MiB 135 to 125 s and 241 against 235; 120 MiB 256 to 250 and 240 against 225. The runs of the table above
against the old main (about 11% in both orders) are #6520's and these changes' together; #6520 alone was 2 to 3% at the time and 5 to 10% in its own run,
by the runner. What this branch changes that the counters show (per vCPU in a boot): blocks made 11 million to 5.4 to 7.7 million, `IC IALLU` flushes
of the whole cache 190 to 0 (102,000 pages kept, about 1,000 dropped), lookups that reach the index 143 million to 60 million, exits for the next
block 266 to 210 million. They are not seconds a boot shows on these runners.

### Size, memory and what a hash costs

The resident memory of `emu` at `boot completed`, 4 vCPUs, guest RAM included (same runs, VmRSS, VmHWM the peak):

| `EMU_ARM_CACHE_MB` | resident | peak | boot, base then branch (s) | blocks made a vCPU | pages hashed, s a vCPU |
|---|---|---|---|---|---|
| main (64 MiB each, as it was) | 2,870 MiB | 2,897 | | 11.0 million | |
| 32 | 2,578 | 2,601 | 225, 245 (an older build that timed each exit) | 20 million | 4.5 |
| **64 (default)** | 2,894 | 2,907 | 135, 125; 241 against 235 | 6.8 to 7.7 million | 1.5 |
| 120 | 3,438 | 3,463 | 256, 250; 240 against 225 | 5.4 to 5.8 million | 1.7 |

120 MiB is 550 MiB more for the device and boots no faster than 64 (its ring fills: a vCPU writes about 2 GB of blocks in a boot, so a cache of any
size in reach is cycled through 20 to 60 times), and 32 MiB makes blocks two to three times as often: so 64 is the default, the size the base had,
with the memory of the base (+10 MiB at the peak). The index is given memory as it is touched (40 bytes a slot, sized for the cache at 256 bytes a block)
and a page's hash (NH, 256 multiplications a page, 0.2 µs) is taken when a block is made for a page with no blocks or one that `IC` has been run for since: 1.5 s of a 125 s boot in a vCPU before blocks of a page known to be as it was were made from their own bytes again (as in the apps run that found cold starts 10% slower with a hash for each block).

### Why a shared cache does not pay here (measured)

- **The same work is not made four times.** Blocks made in a boot (millions, a vCPU's and all vCPUs'): base, each vCPU 11.0 and 4 vCPUs together 44;
  private with this branch 5.8 and 23; shared 5.0 and 20. Sharing saved 13% of the blocks over private, not 75%. The cache is evicted as a ring of
  regions 64 times over in a boot, and each rotation makes the working set again (about 320,000 blocks, the size of a 120 MiB cache at 375 bytes a
  block). A shared cache of that size is the same size to each vCPU as a private one, so it is rotated four times as often. A branch reaches only
  128 MiB, so the cache can't grow to hold it: see "What is left".
- **Contention costs more than it saves.** With the index behind a `RwLock`: a table lookup 290 ns against 32 ns private (46 s of a 366 s boot in one vCPU,
  against 4.5 s), entering code 22 s against 6.7 s, linking 7.4 s against 2.6 s. A seqlocked index read without a lock brought a lookup to 35 ns.
  What is left of shared's extra cost is the write lock that publishing and linking take, and 2 million branches put back at each boot's evictions.
- **What a shared cache needs before it is the default**, besides a boot faster than private: a Tear model of the pins, links and page drops (#6549), and
  a measured cost of its `ISB`s. The rules that a review found wanting are done (the count of published blocks is raised before a block is in the index;
  a vCPU synchronizes when the eviction count changes; a block carries the `IC IALLU` count read before its page was; a page's number has a generation
  that an entry is checked against; a block found again while publishing is checked as a lookup would). A translator alone in its cache skips the
  protocols between vCPUs (two ordered store-then-load pairs at each way into translated code were 18% of `execute` in a profile).

### Block making is not where a boot's time goes

`making blocks` is 11 to 15 s of a 255 to 340 s boot in each vCPU. Of the host samples, `Translator::find` held 14.1% (base), and
`Cache::lookup` with `find` hold 8 to 10% with this branch. The rest of the Rust side is the way in and out of translated code, counted by reason for one
vCPU of a private boot (run 53113016707): next block 266 million, link 14, budget 17, interpreter 32, TLB miss on a read 164, on a write 29.
"Next" is not linked: the end of a 32-instruction block, and a jump cache that was emptied. The misses are the software TLB's. Both are other lanes'.

### IC IALLU

190 in a boot per vCPU emptied the cache (32 million blocks made, 3,200 evictions with one shared cache). Now a page is kept when its hash
is the one from its first block's making (`verified` 102,000 a vCPU, `changed` 350), and the same for `IC IVAU`.

### Not done, and why

- **Interpret first, translate when hot** (tiers): blocks made are 5.8 million a vCPU and `making` is 4% of a boot; the most it could give is
  that 4% less what interpreting costs. Not built.
- **Translations on disk for the kernel and boot image**: the most it could save is `making blocks`, 11 s of 255 s a vCPU (4%) with private caches,
  less once the file is read and every page's hash checked. Not built.
- **Superblocks and traces**: they lengthen blocks, which are already 375 bytes on average; the cache is too small for the working set. No.

### What is left, ranked

1. Exits for the next block (266 million a vCPU): link blocks that end at the limit, keep the jump cache across a `TTBR` write (codegen and TLB lanes): up to 5 to 8%.
2. Selective invalidation of the lookups by `TLBI` kind (the table was 143 million lookups a vCPU, now 4.7 s): 1 to 2%.
3. A cache larger than a branch reaches (veneers or indirect exits), which would let a shared cache hold the working set: unknown, 3 to 5%.
4. Smaller blocks (the TLB check in line is most of 375 bytes): codegen lane, and it helps every item above.
