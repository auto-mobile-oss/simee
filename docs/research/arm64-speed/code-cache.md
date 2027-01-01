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

## 2. One cache for all vCPUs, evicted by region (`work/arm64-cache-lookup`)

Design: `docs/design/arm64-translator.md` "vCPUs"; rules in `crates/emu-a64run/src/cache.rs`. Results: below, as runs finish.
