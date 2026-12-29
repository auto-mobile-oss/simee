# What QEMU's TCG costs an Android guest, and what simee's patches change

Research for [#1654](https://github.com/auto-mobile-oss/simee/issues/1654), after
[tcg-context-switch.md](tcg-context-switch.md) (the PCID soft TLB) and [tcg-jump-cache.md](tcg-jump-cache.md) (the lazily
flushed jump cache), which had measured no Android guest since the patches were rebuilt. Runs of 2026-12-24.

**None of these numbers are benchmarks.** They come from GitHub's hosted runners: shared machines, no quiet gate, a
different CPU from run to run. An arm compares only with the other arms of its own run and runner.

**History.** v0.6.0 was the last release whose emu could run a guest in QEMU (#5252). The patches, `scripts/bench/qemu-arms.sh` and `qemu-arms.yml` are in [that tag](https://github.com/auto-mobile-oss/simee/tree/v0.6.0/scripts/qemu).

## Summary

- **Eight more patches, `-O3` and LTO make software mode faster in use and at idle**, on every runner measured, against the release
  before (`simee-2026.12.24`): boot takes 10 to 13% less time, an idle guest 8 to 16% less CPU, Settings starts in 14 to 19% less
  time and scrolls at 9 to 27% more frames a second, with 24 to 53% less of its frames janky. Memory grows by up to 1.5% (section 7).
- **No patch does that alone.** Each removes a part of the same cost, and most showed nothing measurable by themselves.
- **Each patch has a test that fails when the patch is broken on purpose**, and the set gives no wrong answer in any of them (section 8).
- **Stock QEMU 11.1.3 runs stale code after a 2 MiB page is remapped**; patch 0003 fixes it (section 3).
- **What is left in QEMU's own code is about 37% of the vCPUs' time while scrolling.** Removing all of it would make them 1.6 times as fast at
  most (1 / 0.63). Going past that needs better translated code, not a better QEMU around it (section 9).

## 1. Method

`scripts/bench/qemu-arms.sh`, through `.github/workflows/qemu-arms.yml` (dispatched by hand, never on a pull request): one
API 36 `default` x86_64 AVD (4 vCPUs, 2048 MB, 720x1280) boots warm on each arm in turn, the order rotated each round, with
`-accel off`. The renderer is the pinned gfxstream and lavapipe in every arm, and its CPU is counted apart from QEMU's. A boot
is measured as: time and CPU to `sys.boot_completed`; host cores over 60 s after 120 s of settling; launcher swipes; Settings
starts and scrolling (`gfxinfo`); a tap to the first changed frame; single guest operations (`scripts/qemu/tcg-ops.c`,
[tcg-pingpong.c](tcg-pingpong.c)); the correctness tests of section 3; memory, crashes and ANRs.

To repeat the runs, dispatch the workflow at a branch from tag v0.6.0 with these `builds` and `arms`. Section 2, 3 rounds and 2 replicas (its builds
were `-O2` without LTO, QEMU's defaults, which the two extra flags bring back):

```text
builds: stock --no-patches --configure --extra-cflags=-O2 --configure --disable-lto
        pcid --only 0001 --configure --extra-cflags=-O2 --configure --disable-lto
        pcid-lazy --only 0001 --also 0002 --configure --extra-cflags=-O2 --configure --disable-lto
arms:   stock=stock
        pcid=pcid
        pcid-lazy=pcid-lazy
```

Section 7, 3 rounds and 4 replicas:

```text
builds: shipped --only 0001 --also 0003 --configure --extra-cflags=-O2 --configure --disable-lto
        flags --only 0001 --also 0003
        full
arms:   shipped=shipped
        flags=flags
        full=full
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
- **Patched** (run 51516026228, Xeon Platinum 8573C, patches 0005 to 0011): while scrolling, QEMU's C code is about 37% of the vCPUs'
  time and translated code about 63%. lavapipe is about 15% of the host time.

## 5. The guest's clock

Reading the HPET leaves translated code for a device model behind a lock. emu now gives a TCG guest `+invtsc` and the
arguments `tsc=reliable clocksource=tsc` instead of `clocksource=pit` (#4862), and a clock read falls from 1,841 to 157 ns (EPYC
7763). Run 51516110686, before and after:

| | EPYC 9V45 | Xeon 8370C |
| --- | --- | --- |
| Settings scroll, fps | 48.1 → 50.2 | 27.2 → 31.0 |
| Settings scroll, janky % | 17.9 → 12.6 | 68.1 → 62.8 |
| Settings start, ms | 2,360 → 2,205 | 3,678 → 3,450 |
| Idle, host cores | 0.133 → 0.091 | 0.201 → 0.203 |
| Guest clock against the host's, parts per million | −143 → −211 | −365 → −332 |

## 6. Ideas, ranked by what the profile allows

What an idea can save at most is the share of the vCPUs' time it touches, in use, before the patches.

| Idea | Share it touches | Outcome |
| --- | --- | --- |
| Find the next block faster: probe the jump cache in generated code (0010), without the block's descriptor (0011), in a larger cache (0012), then by physical address (0005) | 37% | Kept as a set |
| Cheaper soft TLB misses: cached upper levels of the page walk (0006), physical addresses kept over CR3 writes (0007), a list of large pages (0008) | 16% | Kept as a set |
| The guest's clock on the TSC (section 5), read without a lock (0009) | Every clock read | Kept |
| Compiler: `-O3` and LTO | All of QEMU's C, 63% | Kept |
| Compiler: `x86-64-v3` | The same | No consistent gain in one round |
| Compiler: profile-guided optimization | The same | Not tried. Others report 5.5 to 6.7% on other guests |
| Jump caches kept when a block is invalidated (0004) | Part of the 37% | Nothing consistent alone; 0011 replaces it |
| Jump caches flushed lazily (0002) | Part of the 37% | Slower (section 2) |
| CPUID vendor `GenuineIntel` | System calls | Rejected: system calls cost nearly twice as much |
| Translations kept across boots | Translating, 6 to 8% of a boot in published work | Not tried |
| Hot traces or a second, optimizing tier | The translated 63% after the patches | Not tried. Published gains are 1.16 to 1.4 times, on other guests |
| Fewer wakeups when idle | 0.027 cores in QEMU's other threads | Not tried: the vCPUs' 0.113 cores are the guest's own work |

## 7. Results of the patch set

`full` is 0001 and 0003 with 0005 to 0012, built with `-O3` and LTO: what v0.6.0's `scripts/qemu-build.sh` builds. `shipped` is 0001 and
0003 (release `simee-2026.12.24`). `flags` is
`shipped` with `-O3` and LTO only. Run 51617172215: medians of 3 rounds on each of four runners, shipped / flags / full.

| | EPYC 9V74 | EPYC 9V74 | Xeon 8573C | EPYC 9V74 | Rounds where full beat shipped |
| --- | --- | --- | --- | --- | --- |
| Boot, s | 88.1 / 82.8 / 76.7 | 67.4 / 64.8 / 60.4 | 73.3 / 70.4 / 63.9 | 84.7 / 80.6 / 73.3 | 12 of 12 |
| Idle, host cores | 0.169 / 0.165 / 0.155 | 0.141 / 0.139 / 0.121 | 0.153 / 0.142 / 0.129 | 0.164 / 0.161 / 0.137 | 11 of 12 |
| Settings start, ms | 3,278 / 3,196 / 2,707 | 2,613 / 2,492 / 2,238 | 2,723 / 2,751 / 2,320 | 3,253 / 3,012 / 2,636 | 12 of 12 |
| Settings scroll, fps | 30.3 / 34.2 / 38.4 | 41.7 / 43.9 / 45.3 | 40.6 / 43.9 / 48.1 | 31.3 / 35.4 / 38.3 | 12 of 12 |
| Settings scroll, janky % | 56.3 / 50.2 / 38.7 | 31.0 / 26.0 / 17.2 | 30.1 / 21.2 / 14.1 | 53.8 / 47.9 / 40.6 | 12 of 12 |
| Launcher swipes, fps | 12.3 / 12.5 / 13.6 | 15.6 / 16.7 / 16.9 | 14.6 / 15.7 / 18.1 | 12.9 / 12.8 / 14.3 | 12 of 12 |
| Launcher swipes, janky % | 79.8 / 75.6 / 71.8 | 67.6 / 64.2 / 60.5 | 63.5 / 63.3 / 54.4 | 76.6 / 77.7 / 72.1 | 12 of 12 |
| Tap to first changed frame p50, ms | 67 / 67 / 53 | 50 / 50 / 46 | 69 / 67 / 68 | 68 / 52 / 53 | 8 of 12 |
| emu and QEMU, PSS MB | 3,517 / 3,526 / 3,540 | 3,506 / 3,507 / 3,558 | 3,520 / 3,524 / 3,544 | 3,522 / 3,501 / 3,536 | 1 of 12 |

An earlier run (51585642808, three runners) had chosen the set from many measures, so this run repeated it with the measures named
beforehand. In both, no arm gave a wrong answer, a crash or an ANR. In the earlier one system calls took 0.50 to 0.55 of the
time, page faults 0.71 to 0.77 and a shell loop 0.73 to 0.76.

**One patch alone shows little.** 0010 alone (run 51607691072, four runners, 12 rounds) made system calls take 0.60 to 0.73 of the
time, yet launcher frame rates stayed within 3% and scrolling was no better. 0004, 0006, 0007 and 0008 alone moved nothing
consistently; 0005 alone made far calls about 30% faster (run 51504155807).

## 8. Is it still correct?

A fast path that keeps something needs a test that notices when it keeps it too long. Each patch was therefore also built with
its invalidation broken on purpose, and the tests had to fail:

| Patch | Broken so that | Caught by |
| --- | --- | --- |
| 0001 | A dropped set of PCID tables is still used | Android never boots |
| 0001 | Write protection set while a PCID is away is forgotten | `tcg-coherence` `huge`: 46 wrong answers |
| 0001 | `INVLPG` misses global pages cached for other PCIDs | `tcg-bare` `global`: 500 wrong answers |
| 0001 | Its jump caches survive a full code buffer | Android never boots (64 MB buffer) |
| 0005 | An invalidated block is still found | Android never boots |
| 0005 | The table survives a full code buffer | Android never boots (64 MB buffer) |
| 0006 | The walk cache survives a flush | Android never boots |
| 0007 | User addresses are kept over a CR3 write as well | Android never boots |
| 0007 | The kept table isn't marked as in use, so a later flush skips it | `tcg-bare` `walk`: 50 wrong answers |
| 0008 | A large page is left off the list | `tcg-coherence` hangs |
| 0009 | A vCPU's counter runs behind the others' | `tcg-coherence` `tsc`: 339,075 wrong answers |
| 0010 | The probe doesn't check whether a block was invalidated | Android never boots |
| 0011 | An invalidated block's entry isn't disabled | Android never boots |
| 0012 | A flush clears the first 4,096 entries only | Android never boots, or QEMU crashes after 22 wrong answers in `tcg-coherence` |

The unbroken set gives 0 wrong answers in all of them, with the usual code buffer and with one of 64 MB, which fills and is emptied
over and over (runs 51506268409, 51607695233, 51630658904 and 51654586482). Two cases are out of reach for
user space, so nothing on Android caught them: `scripts/qemu/bare-test.sh` boots a small kernel of its own for those, in about a second, and
`qemu-arms.yml` runs it on every build.

QEMU's own tests end as they do without the patches, for the build that ships and for one with `--enable-debug-tcg` (run 51630652159):
`check-unit` and `check-qtest` pass, and `check-tcg` has only the plugin test of section 3 that runs into its time limit.

**What these tests don't cover:** 0009 lets the counter step back by less than the last 2^20 ticks if the host's own counters
disagree between CPUs. emu gives a guest that counter as its clock only on hosts whose CPU flags promise a steady one
(`emu_vmm::soft::steady_tsc`).

## 9. How far TCG can go

- **A better QEMU around the same translated code: at most 1.6 times today's vCPU speed**, from the profile in section 4. It is a bound,
  not a forecast: some of that 37% is work any emulator does (page walks, interrupts, system registers).
- **Better translated code** is the rest. Another emulator, uemulator, reached zygote 1.76 times
  as fast as `simee-2026.12.24`, without a GPU ([uemulator.md](uemulator.md)). That release is this note's `shipped`, not `full`.
- **Published work**, none of it on an x86_64 Android guest: probing the jump cache in generated code took 26% off a user mode Alpha
  test ([Turner and Henderson's series](https://patchew.org/QEMU/20261030185551.193092-1-richard.henderson@linaro.org/)); optimized hot
  traces were worth 1.16 to about 1.4 times (Academia Sinica, TR-IIS-15-002); profile-guided builds 5.5 to 6.7% (Canonical, RISC-V guests).
