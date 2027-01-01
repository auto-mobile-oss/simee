# Native user code: where its time goes, and what did not help (#6502, #6430)

One file for the lane that owns `EMU_ARM_NATIVE=1` (`emu-arm64stub`, `hv/soft_arm/native_el0.rs`) in the arm64 speed
campaign. Every number is from shared hosted `ubuntu-24.04-arm` runners (4 vCPUs, API 36 `default`, `EMU_ARM_CPU=interpreter`,
`EMU_ARM_TRANSLATE=1`, `soft-arm-boot.yml` by hand), so none is publishable (docs/benchmarks.md,
docs/research/bench-protocol.md): compare only the columns of one runner, and read each pair in both orders. Runners
come in two speeds (a boot of 150-170 s and one of 280-320 s), so two runners are never averaged. A run's code is named
by the commit it was dispatched at; the later PRs of the lane add their own sections.

## Where a native vCPU's time goes

Counters `native user code: vcpuN` and `stints under ...` (`native_el0.rs`), vCPU 0, 4 vCPUs.

First boot, slow runner. Run 53106825581 (no app run) ran `0a2934937`: the counters, serving invalidations under a
running thread on, a stub made by `fork` and `exec` of the emulator each time. Run 53108048805 ran `ac10da4cf`, the same
with the time making stubs split:

| | |
|---|---|
| time in `Native::run` | 93.1 s (53106825581), 97.9 s (53108048805), of about 300 s of boot |
| of it, asking stubs to map pages | 27.2 s mapping, 25.5 s of it in 454,908 requests for 236,499 faults mapped (1.9 each, 2.6 pages each): 56 µs a request |
| of it, looking pages up again after invalidations | 8.2 s |
| of it, making stubs | 3.0 s; over the 4 vCPUs 10.5 s in `fork` and `exec`, 0.9 s waiting for the stub's first answer, 0.13 s tracing (53108048805) |
| stints (resume to stop) of a system call | 191,000 of 10-30 µs, 136,000 of 30-100 µs, 27,000 of 100-300 µs, 7,700 longer (53106825581) |

An app run before any change of the lane that helps: run 53099158732 ran `b86c0ee1c`
(the counters, the hybrid off), one boot with native on (`apps-a`, hybrid off) and one with native off:

| | native on | native off |
|---|---|---|
| waiting at `DSB`, vCPU 0, whole boot and app run | 101 s of 1830 s | 34 s of 1530 s |
| binder and UI phases (`binder` to `ui`), busy vCPU seconds over 4 vCPUs | 296 | 177 |
| of it, making stubs | 37 s: 933 stubs, 40 ms each | |

A system call's hand-over is mostly the guest's own kernel, interpreted; the stub's stop and resume are 10 to 30 µs. For
process creation (`service check` 50 times, `settings`, `cmd package`, `adb shell true`) native user code was 1.8 to 2
times as slow as translating in that run, and a stub cost 40 ms on a busy runner against 0.4 ms on a quiet one.

## What helped

**A seed for new stubs.** A stub's `fork` and `exec` of the whole emulator blocked the vCPU for milliseconds, tens on a
busy runner. The first stub of a vCPU is now a seed that has no mappings and never runs guest code, and each address space
gets a `Stub::fork` of it: the fork of a small process, which `emu-arm64stub` already had for a guest's own `fork`.
`EMU_ARM_NATIVE_SEED=0` is the old way. Making stubs: 3.0 s to 0.25 s a vCPU over a boot (run 53109380114, against
53108048805 above). Run 53109308795 ran `5bc1ebcad` (serving under a running thread on in both arms; the seed was the only
difference), an app run, both orders on two runners; slow runner: seed off then on; fast runner: on then off:

| | slow: off | slow: on | fast: on | fast: off |
|---|---|---|---|---|
| `service check` 50 times, s | 23.6 | 18.2 | 8.7 | 11.8 |
| `settings put` and `get` 10 times, s | 20.9 | 14.1 | 6.9 | 10.2 |
| `cmd package list packages`, s | 1.05 | 0.71 | 0.36 | 0.48 |
| 20 swipes, s | 41.8 | 31.4 | 19.7 | 24.2 |
| `screencap`, s | 11.1 | 9.3 | 4.4 | 5.3 |
| `adb shell true`, ms | 677 | 488 | 219 | 239 |
| cold start of an app, median, s | 6.40 | 5.94 | 2.99 | 3.16 |

It is faster on both runners in either order, 7 to 34 % on what creates processes and 2 to 7 % on a cold start. One run
of each arm on each runner.

**Serving invalidations under a running thread** (`EMU_ARM_NATIVE_LIVE`, on by default). A broadcast `TLBI` used to
kick every running stub thread with a signal, stop it, read its registers, serve, and resume it. The poster now wakes
the vCPU's wait and the vCPU looks up again the ranges the running space has, and makes the mapper's requests under the
thread; only what it can't (all pages, code, a failed request) stops it. Of 1.19 million invalidations a vCPU made or
served over an app run, 4,152 concerned the running space and 25 stopped it. Run 53109327725 ran `5bc1ebcad` (the seed
on in every boot, only `EMU_ARM_NATIVE_LIVE` differing), an app run, both orders on two fast runners, one run of each
arm on each. Waiting at `DSB` on vCPU 0, seconds over the whole boot and app run (native off was 20): live off 50.2 and
47.6, live on 37.6 and 34.7: 25 to 27 % less. App phases, live off then on on runner a, on then off on runner b:

| | a: off | a: on | b: on | b: off | native off (a, b) |
|---|---|---|---|---|---|
| `service check` 50 times, s | 9.28 | 8.82 | 9.21 | 9.64 | 7.80, 7.73 |
| `settings put` and `get` 10 times, s | 7.50 | 7.23 | 7.04 | 7.69 | 6.13, 6.58 |
| `cmd package list packages`, s | 0.39 | 0.39 | 0.37 | 0.55 | 0.31, 0.32 |
| 20 swipes in Settings, s | 20.5 | 20.0 | 19.2 | 21.1 | 16.7, 16.4 |
| `screencap`, s | 4.57 | 4.59 | 4.50 | 4.75 | 2.97, 2.81 |
| `sha256sum` 16 MiB, s | 0.46 | 0.41 | 0.43 | 0.79 | 0.40, 0.39 |
| cold start of an app, median, s | 3.15 | 3.17 | 3.17 | 3.27 | 3.63, 3.79 |
| `dex2oat` of Settings, s | 29.1 | 27.8 | 27.5 | 29.0 | 60.3, 62.4 |
| toybox `sh`, 100,000 rounds, s | 0.61 | 0.59 | 0.57 | 0.62 | 12.6, 12.5 |

The same pair again at this PR's code (run 53131972626, `79e492cd3`: the review's fixes in, the default spin of the
following PR not), a fast runner (off then on) and a slow one (on then off), one run of each arm on each: waiting at `DSB`
on vCPU 0 49.3 s off and 38.0 s on, and 54.6 s on and 64.7 s off. App phases:

| | fast: off | fast: on | slow: on | slow: off |
|---|---|---|---|---|
| `service check` 50 times, s | 9.76 | 9.28 | 16.5 | 18.4 |
| `settings put` and `get` 10 times, s | 7.46 | 7.26 | 13.5 | 14.4 |
| 20 swipes in Settings, s | 20.8 | 20.0 | 30.5 | 31.2 |
| `screencap`, s | 4.62 | 4.55 | 8.18 | 9.26 |
| cold start of an app, median, s | 3.28 | 3.18 | 5.17 | 5.62 |
| `dex2oat` of Settings, s | 30.1 | 27.7 | 46.8 | 50.1 |

On in both orders is 0 to 10 % faster on the phases that trap, and within noise elsewhere. With the seed and this, native
user code starts apps 13 to 16 % faster than native off, runs `dex2oat` 2.2 times and the shell 21 times as fast, and is
still 13 to 20 % slower for binder, 18 to 22 % for swipes and 55 % for `screencap`.

**How long each side spins** (`EMU_ARM_NATIVE_SPIN`, loads of a word before sleeping on it; it was 20,000). Each vCPU's
supervisor and each stub thread spins while it waits for the other, so with as many vCPUs as the host has CPUs the
spinning takes what the vCPUs need. App runs, `5bc1ebcad`-based code, 4 vCPUs on a 4 CPU runner:

- Run 53109330287, 0 against 20,000, both orders on two runners (fast one: 0 first; slow one: 20,000 first): 0 started
  apps 19 % sooner and compiled `dex2oat` 19 % sooner on the fast runner (cold start 2.54 against 3.12 s, 22.7 against 28.1 s),
  11 % and 17 % on the slow one (4.90 against 5.49 s, 40.0 against 48.1 s); `service check` within 7 % either way.
- Run 53116400202, 200, 2,000 and 0 in three boots of each of two slow runners, in opposite orders. Medians of the two
  runs of a value:

| | 2,000 | 200 | 0 | 20,000 (the other run, slow runner, one boot) |
|---|---|---|---|---|
| cold start of an app, median, s | 5.52 | 4.98 | 5.20 | 5.49 |
| `service check` 50 times, s | 17.8 | 17.7 | 19.7 | 17.5 |
| `settings put` and `get` 10 times, s | 13.7 | 13.8 | 15.7 | 13.5 |
| 20 swipes, s | 31.1 | 29.5 | 31.2 | 31.5 |
| `dex2oat` of Settings, s | 49.9 | 44.3 | 46.0 | 48.1 |

- With 2 vCPUs on the same 4 CPUs (run 53116400202, 0 against 20,000, both orders, two runners) 20,000 was better than 0
  everywhere: cold start 5.54 and 4.61 s against 5.95 and 5.50 s, `service check` 16.3 and 16.1 s against 19.0 and 17.6 s.

- The default itself, run 53125970968 (the commit of this PR's default before the review fixes of #6541, 4 vCPUs on 4
  CPUs, default against `EMU_ARM_NATIVE_SPIN=20000`, each first on one of two slow runners; a third runner booted native
  off and then the default). Default first / second, against 20,000 second / first:

| | default (200) | 20,000 | native off |
|---|---|---|---|
| cold start of an app, median, s | 4.52 / 4.78 | 7.57 / 5.85 | 5.62 |
| `service check` 50 times, s | 16.6 / 15.9 | 19.0 / 17.6 | 12.9 |
| `settings put` and `get` 10 times, s | 11.9 / 12.2 | 14.8 / 14.9 | 10.9 |
| 20 swipes, s | 27.0 / 27.8 | 33.7 / 34.0 | 23.2 |
| `screencap`, s | 8.2 / 8.3 | 9.6 / 8.9 | 5.15 |
| `dex2oat` of Settings, s | 38.6 / 40.7 | 55.0 / 56.1 | 93.9 |

So the default is 200 when the guest has as many vCPUs as the host has CPUs, and 20,000 otherwise
(`native_options::default_spin`). One or two runs of each value: the threshold rests on 2 and 4 vCPUs on 4 CPUs.

## What did not help

**Running a thread that traps at once in the translator for a while** (a hybrid, per address space, moved at a trap by
the time since the last resume). Tried twice:

- A stint under 150 µs counted as trapping at once, and two in a row sent the thread to the translator for 4096
  instructions, doubling to 262,144. Run 53094611493 (`2e89a810d`), boot to `boot completed`: 520 and 526 s against 175 and
  155 s with it off (native off: 166 and 145 s). 53,931 bursts with 10.8 G translated instructions. What translating
  saves is a hand-over of 10 to 30 µs; what it costs is 10 or more times the guest's own compute, so a stint of 100 µs that
  is mostly compute is a loss when translated, and a stint's time includes the hand-over itself. (That run's `native` job
  did not compile: a test of the native guest still built `Options` with one field.)
- Under 20 µs, with bursts of 2048 to 32,768, so only stints that are nearly all hand-over. Run 53099158732, an app run,
  hybrid on in the first boot of a runner and off in the second, so the order is mixed in: cold start median 7.8 s against
  6.5 s, `service check` 28.0 against 25.6 s, `sha256sum` 1.9 against 1.2 s. Not better. A stint of 10 to 30 µs is
  nearly all hand-over, and the translator's own system call is not much cheaper than that.

**More pages around a fault** (16 by default; 64 and 256 tried through an option that is not kept). Boots at 16, 64 and 256
pages, two runners in opposite orders (run 53109380114, `5bc1ebcad`: serving under a running thread on and stubs forked
from a seed), faults mapped by vCPU 0, slow runner / fast runner:

| pages | faults mapped | mapping requests | time in requests |
|---|---|---|---|
| 16 | 247,939 / 230,889 | 520,733 / 469,740 | 26.5 s / 14.0 s |
| 64 | 207,434 / 220,544 | 497,669 / 546,290 | 22.2 s / 14.3 s |
| 256 | 209,908 / 189,941 | 561,841 / 564,978 | 23.1 s / 13.3 s |

Faults fall by 5 to 20 % and requests rise: pages that are present in the guest's tables are scattered in guest RAM
(2.5 pages to a request), so each extra page is nearly another request, and a fault on a page the guest has not mapped yet
cannot be avoided. Boot time did not move beyond the runner's noise (170, 160 and 165 s; 280, 295 and 306 s). Not shipped.
