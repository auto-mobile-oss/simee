# What QEMU's TCG costs an Android guest, and what simee's patches change

Research for [#1654](https://github.com/auto-mobile-oss/simee/issues/1654), after
[tcg-context-switch.md](tcg-context-switch.md) (the PCID soft TLB) and [tcg-jump-cache.md](tcg-jump-cache.md) (the lazily
flushed jump cache), which had measured no Android guest since the patches were rebuilt. Runs of 2026-12-24.

**None of these numbers are benchmarks.** They come from GitHub's hosted runners: shared machines, no quiet gate, a
different CPU from run to run. An arm compares only with the other arms of its own run and runner.

## Summary

- **The shipped PCID patch helps Android a little.** Settings scrolls at 42.5 fps against stock's 39.5 on one runner and 36.3
  against 34.3 on another, with less jank on both; two processes hand over three to four times as fast. Boot, app start and memory
  didn't move (section 2).
- **The lazily flushed jump cache (0002) loses.** Boot, system calls and app start were slower on both runners. It stays off.
- **Stock QEMU 11.1.3 runs stale code after a 2 MiB page is remapped**, and 0001 had the same gap. `tcg-coherence` shows it on
  Android; patch 0003 fixes it (section 3).
- **An idle guest costs 0.1 to 0.2 host cores.** What is left to win is in use, where finding the next translated block was
  the largest single cost (section 4).

## 1. Method

`scripts/bench/qemu-arms.sh`, through `.github/workflows/qemu-arms.yml` (dispatched by hand, never on a pull request): one
API 36 `default` x86_64 AVD (4 vCPUs, 2048 MB, 720x1280) boots warm on each arm in turn, the order rotated each round, with
`-accel off`. The renderer is the pinned gfxstream and lavapipe in every arm, and its CPU is counted apart from QEMU's. A boot
is measured as: time and CPU to `sys.boot_completed`; host cores over 60 s after 120 s of settling; launcher swipes; Settings
starts and scrolling (`gfxinfo`); a tap to the first changed frame; single guest operations (`scripts/qemu/tcg-ops.c`,
[tcg-pingpong.c](tcg-pingpong.c)); the correctness tests of section 3; memory, crashes and ANRs.

To repeat section 2, dispatch the workflow with these `builds` and `arms`, 3 rounds, 2 replicas:

```text
builds: stock --no-patches        arms: stock=stock
        pcid --only 0001                pcid=pcid
        pcid-lazy --only 0001 --also 0002    pcid-lazy=pcid-lazy
```

## 2. Stock, PCID, and PCID with the lazy jump cache

Medians of 3 rounds on each runner (run 51505435738).

| | AMD EPYC 9V74: stock | PCID | PCID + lazy | Xeon 6973P-C: stock | PCID | PCID + lazy |
| --- | --- | --- | --- | --- | --- | --- |
| Boot, s | 68.6 | 67.3 | 71.7 | 70.6 | 72.3 | 77.1 |
| Idle, host cores | 0.155 | 0.137 | 0.143 | 0.187 | 0.208 | 0.184 |
| Launcher swipes, fps | 14.9 | 16.1 | 15.0 | 14.2 | 13.2 | 13.1 |
| Launcher swipes, janky % | 70.7 | 64.7 | 67.6 | 75.6 | 75.7 | 76.8 |
| Settings start, ms | 2,566 | 2,545 | 2,790 | 2,929 | 2,966 | 3,094 |
| Settings scroll, fps | 39.5 | 42.5 | 40.1 | 34.3 | 36.3 | 36.1 |
| Settings scroll, frame p50 / p90, ms | 34 / 53 | 32 / 46 | 32 / 48 | 40 / 61 | 36 / 57 | 32 / 53 |
| Settings scroll, janky % | 37.5 | 28.7 | 30.1 | 52.8 | 46.4 | 32.7 |
| Tap to first changed frame p50, ms | 51 | 50 | 51 | 83 | 84 | 83 |
| System call, ns | 674 | 660 | 929 | 585 | 571 | 891 |
| Process switch round trip, µs | 145 | 43 | 48 | 133 | 35 | 48 |
| emu and QEMU, PSS MB | 3,545 | 3,543 | 3,561 | 3,533 | 3,523 | 3,569 |

The launcher's and the idle figures move in opposite directions on the two runners, so they show no effect. Scrolling and the
process switch improve on both.

## 3. A stale translation in a remapped large page

`INVLPG` anywhere in a large page drops the whole page. QEMU's soft TLB does that by flushing the MMU index, but 11.1.3 clears
the jump cache for two 4 KiB pages only, so blocks of the rest of the 2 MiB page can still be found by their old address and
run. Upstream fixed it in 11.2 (GitLab issue 4873). simee's PCID patch keeps a jump cache per PCID and had copied the gap.
`0003-tcg-large-page-jmp-cache.patch` empties the jump cache when a page flush falls in a large page.

`scripts/qemu/tcg-coherence.c` writes code and data, moves the mapping under them in seven ways (another file page, code
rewritten in place or through an alias, `mprotect`, copy-on-write, a dropped 2 MiB page, processes sharing an address), and
counts every wrong answer. In the Android guest (run 51512990810, one boot an arm):

| | stock | 0001 | 0001 and 0003 |
| --- | --- | --- | --- |
| `huge`: wrong answers | 80 | 77 | **0** |
| The other six tests | 0 | 0 | 0 |

QEMU's own tests (`check-tcg` for x86_64 system and x86_64 and i386 user mode, `check-unit`, `check-qtest`, built with
`--enable-debug-tcg`) end the same with and without the patches: one failure, stock's too, a memory plugin test that runs
into its time limit on a hosted runner.

A guest meets this when a process drops transparent huge pages that held code and maps code there again. No crash in an app
has been traced to it.

## 4. Where the time goes

`perf` on QEMU and emu, PCID build, one boot each (EPYC 9V74).

- **Idle** (run 51505448225, 0.144 cores): the vCPUs take 0.113 and QEMU's main loop and other threads 0.027, mostly `poll` and eventfds. emu and the
  renderer take 0.003. The guest handles about 290 interrupts a second.
- **In use** (run 51502906089): Settings scrolling takes 2.66 cores, of which 2.05 are vCPUs and 0.54 emu and the renderer. About 63% of
  the vCPUs' time was QEMU's C code rather than translated code, and about 37% was finding the next block
  (`helper_lookup_tb_ptr`, `qht_lookup_custom` and what they call). The soft MMU was about 16%.
- **The clock is a device.** The images ask for `clocksource=pit`, which their kernels lack, and settle on the HPET: 1.0 to 1.8 µs
  a read on these runners.
