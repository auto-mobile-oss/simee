# Native user code: where its time goes, and what helped (#6502, #6430)

One file for the lane that owns `EMU_ARM_NATIVE=1` (`emu-arm64stub`, `hv/soft_arm/native_el0.rs`) in the arm64 speed
campaign. Every number is from shared hosted `ubuntu-24.04-arm` runners (4 vCPUs, API 36 `default`, `EMU_ARM_CPU=interpreter`,
`EMU_ARM_TRANSLATE=1`, 4 guest vCPUs, `soft-arm-boot.yml` by hand), so none is publishable (docs/benchmarks.md,
docs/research/bench-protocol.md): compare only the columns of one runner, and read each pair in both orders. Runners
come in two speeds (a boot of 150-170 s and one of 280-320 s), so two runners are never averaged.

## Where a native vCPU's time goes

Counters `native user code: vcpuN` and `stints under ...` (`native_el0.rs`), first boot, 4 vCPUs, vCPU 0, slow runner
(runs 53108048805 and 53109380114, main before any change here):

| | |
|---|---|
| time in `Native::run` | 93-98 s of about 300 s of boot |
| of it, asking stubs to map pages | 27-29 s: 0.49 M requests for 0.23 M faults (2.1 each, 2.5 pages each), 55 µs a request |
| of it, looking pages up again after invalidations | 8 s |
| of it, making stubs | 3.2 s: 10.5 s of fork and exec over the 4 vCPUs, 0.9 s waiting for the stub's first answer, 0.13 s tracing |
| stints (resume to stop) of a system call | 0.46 M of 10-30 µs, 0.13 M of 30-100 µs, 0.03 M of 100-300 µs, 7,000 longer |
| waiting at `DSB` for the other vCPUs | 101 s of 1830 s (vCPU 0, app run) against 34 s with native off |

A system call's hand-over is mostly the guest's own kernel, interpreted; the stub's stop and resume are 10 to 30 µs.
Over the app run, for process creation (`service check` 50 times, `settings`, `cmd package`, `adb shell true`) native
user code was 1.8 to 2 times as slow as translating, and `making stubs` alone was 37 s of the 119 s the binder phase had
over native off: 40 ms for each of 933 stubs on a busy runner, against 0.4 ms on a quiet one.

## What helped

**A seed for new stubs.** A stub's `fork` and `exec` of the whole emulator blocked the vCPU for milliseconds, tens on a
busy runner. The first stub of a vCPU is now a seed that has no mappings and never runs guest code, and each address space
gets a `Stub::fork` of it: the fork of a small process, which `emu-arm64stub` already had for a guest's own `fork`. The
stub protocol is unchanged (`NativeStub.tla` models a stub and its fork). `EMU_ARM_NATIVE_SEED=0` is the old way.
Making stubs: 3.2 s to 0.25 s a vCPU over a boot. Run 53109308795 (app run, both orders on two runners; native, live
serving on in every boot; seed off / seed on, slow runner first order off-on, fast runner on-off):

| | slow: off | slow: on | fast: on | fast: off |
|---|---|---|---|---|
| `service check` 50 times, s | 23.6 | 18.2 | 8.7 | 11.8 |
| `settings put` and `get` 10 times, s | 20.9 | 14.1 | 6.9 | 10.2 |
| `cmd package list packages`, s | 1.05 | 0.71 | 0.36 | 0.48 |
| 20 swipes, s | 41.8 | 31.4 | 19.7 | 24.2 |
| `screencap`, s | 11.1 | 9.3 | 4.4 | 5.3 |
| `adb shell true`, ms | 677 | 488 | 219 | 239 |
| cold start of an app, median, s | 6.40 | 5.94 | 2.99 | 3.16 |

It is faster on both runners in either order, 7 to 34 % on what creates processes and 2 to 7 % on a cold start.

**Serving invalidations under a running thread** (`EMU_ARM_NATIVE_LIVE`, on by default). A broadcast `TLBI` used to
kick every running stub thread with a signal, stop it, read its registers, serve, and resume it. The poster now wakes
the vCPU's wait and the vCPU looks up again the ranges the running space has, and makes the mapper's requests under the
thread; only what it can't (all pages, code, a failed request) stops it. Of 1.19 million invalidations a vCPU made or
served over an app run, 4,152 concerned the running space and 25 stopped it. Waiting at `DSB` on vCPU 0 (run
53109327725, fast runners, seconds over the whole boot and app run; native off was 20): live off 50.2 and 47.6, live on
37.6 and 34.7: 25 to 27 % less. App run, live off / on, runner a (off first), then on / off, runner b:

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

On in both orders is 0 to 10 % faster on the phases that trap, and within noise elsewhere. Both of these boots had the
seed of the previous section on. With both changes, native user code starts apps 13 to 16 % faster than native off, runs
`dex2oat` 2.2 times and the shell 21 times as fast, and is still 13 to 20 % slower for binder, 18 to 22 % for swipes
and 55 % for `screencap`.

**How long each side spins** (`EMU_ARM_NATIVE_SPIN`, loads of a word before sleeping on it; it was 20,000). Each vCPU's
supervisor and each stub thread spins while it waits for the other, so with as many vCPUs as the host has CPUs the
spinning takes what the vCPUs need. App runs, 4 vCPUs on a 4 CPU runner (runs 53109330287 and 53116400202), two runners,
both orders (medians of the two runs of a value on slow runners: 200 and 2,000 and 0 were each run once on each):

| | 20,000 | 2,000 | 200 | 0 |
|---|---|---|---|---|
| cold start of an app, median, s | 5.49 (1 run) | 5.52 | 4.98 | 5.20 |
| `service check` 50 times, s | 17.5 (1 run) | 17.8 | 17.7 | 19.7 |
| `settings put` and `get` 10 times, s | 13.5 (1 run) | 13.7 | 13.8 | 15.7 |
| 20 swipes, s | 31.5 (1 run) | 31.1 | 29.5 | 31.2 |
| `dex2oat` of Settings, s | 48.1 (1 run) | 49.9 | 44.3 | 46.0 |

On fast runners (run 53109330287, 0 against 20,000, each once in each order not available: 0 first, 20,000 second on one
runner) 0 started apps 19 % sooner and compiled 19 % sooner. With 2 vCPUs on the same 4 CPUs (run 53116400202, both orders
on two runners) 20,000 was better than 0 everywhere: cold start 5.54 and 4.61 s against 5.95 and 5.50 s, `service check`
16.3 and 16.1 s against 19.0 and 17.6 s. So the default is 200 when the guest has as many vCPUs as the host has
CPUs, and 20,000 otherwise (`native_options::default_spin`). A run with it against 20,000 on 4 vCPUs is below.

## What did not help

**Running a thread that traps at once in the translator for a while** (a hybrid, per address space, moved at a trap by
the time since the last resume). Tried twice:

- A stint under 150 µs counted as trapping at once, and two in a row sent the thread to the translator for 4096
  instructions, doubling to 262,144. Run 53094611493, boot to `boot completed`: 520 and 526 s against 175 and 155 s
  with it off (native off: 166 and 145 s). 53,931 bursts with 10.8 G translated instructions. What translating saves is
  a hand-over of 10 to 30 µs; what it costs is 10 or more times the guest's own compute, so a stint of 100 µs that
  is mostly compute is a loss when translated, and a stint's time includes the hand-over itself.
- Under 20 µs, with bursts of 2048 to 32,768 (so only the stints that are nearly all hand-over): run 53099158732, app
  run against the same boot with it off, one runner each order not available, so read loosely: the cold start median was
  7.8 s against 6.5 s, and `service check` 28.0 against 25.6 s, `sha256sum` 1.9 against 1.2 s. Not better, and
  every stint of 10 to 30 µs was a hand-over with no compute in it, for which the translator's system call (19.5 µs
  interpreted, less translated) is the comparison, and it is not much cheaper than 30 µs.

**More pages around a fault** (`EMU_ARM_NATIVE_AROUND`, 16 pages by default). Boots at 16, 64 and 256 pages, two runners in
opposite orders (run 53109380114), faults mapped by vCPU 0, slow runner / fast runner:

| pages | faults mapped | mapping requests | time in requests |
|---|---|---|---|
| 16 | 247,939 / 230,889 | 520,733 / 469,740 | 26.5 s / 14.0 s |
| 64 | 207,434 / 220,544 | 497,669 / 546,290 | 22.2 s / 14.3 s |
| 256 | 209,908 / 189,941 | 561,841 / 564,978 | 23.1 s / 13.3 s |

Faults fall by 5 to 20 % and requests rise: pages that are present in the guest's tables are scattered in guest RAM
(2.5 pages to a request), so each extra page is nearly another request, and a fault on a page the guest has not mapped yet
cannot be avoided. Boot time did not move beyond the runner's noise (170, 160 and 165 s; 280, 295 and 306 s). Not shipped.
