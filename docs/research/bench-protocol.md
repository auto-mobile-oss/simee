# The quiet-host benchmark protocol

Research and reference for [#450](https://github.com/auto-mobile-oss/simee/issues/450), part of the
benchmark-rigor epic [#456](https://github.com/auto-mobile-oss/simee/issues/456). Many published numbers were
taken at a 1-minute load of 13 to 146 on a shared Mac while other builds and devices ran: the iOS
idle CPU and settle rows are marked noisy, one renderer arm ran at load 90 to 146, and the
`-gpu metal` latency tail came from one run while the load was falling. This is the protocol that
stops that: a benchmark refuses to run on a busy host, records the host it ran on, and marks a run
whose rounds disagree.

It lives here, not in `benchmarks.md`, because [#385](https://github.com/auto-mobile-oss/simee/pull/385)
holds that file; the protocol belongs in its "Reproducing a number" section once that merges, with
this page as the reference behind it.

## What it does

Every script under `scripts/bench/` (the shell ones through `lib.sh`'s `bench_start`, the two
Python ones through `summarize.quiet_gate`) passes the gate before it measures:

```text
scripts/bench/android-boot.sh: refused: this host is not quiet for android-boot.sh (looked for 300 s, BENCH_QUIET_WAIT=300):
  load: the 1-minute load is 13.40, not below 4.00 (0.5 x 8 CPUs; BENCH_QUIET_LOAD_FACTOR or BENCH_QUIET_MAX_LOAD)
  process: compiler cargo (pid 4121) is running
```

The exit status is 4. `run-all.sh` stops at the first refusal (every later benchmark would wait for
the same host) and exits 4.

| Condition | Default | Read from |
| --- | --- | --- |
| 1-minute load | below 0.5 x CPUs (`BENCH_QUIET_LOAD_FACTOR`, or `BENCH_QUIET_MAX_LOAD` for an absolute limit) | `/proc/loadavg`; `sysctl vm.loadavg` |
| Foreign processes | none: emulators (`emu`, `emulator`, `qemu-*`, `crosvm`), simulators (`Simulator`, `simee`, `launchd_sim`: a booted device) or compilers (`cargo`, `rustc`, `clang`, `gcc`, `cc1`, `ld`, `swiftc`, `xcodebuild`, `ninja`) | `ps -axo pid=,ppid=,comm=` and `ps -axww -o pid=,args=` |
| Thermal pressure | none | macOS: `pmset -g therm` (`CPU_Speed_Limit` or `CPU_Scheduler_Limit` under 100), and `powermetrics --samplers thermal` (a level other than Nominal) when it can run without a prompt; Linux: `/sys/class/thermal` (a zone at or over `BENCH_QUIET_MAX_TEMP_C`, default 85, or a processor cooling device above state 0) |
| Power | not on battery | macOS: `pmset -g batt`; Linux: `/sys/class/power_supply` (a supply with `scope` `Device` is a peripheral's, not the host's) |

- **The bench's own processes are never foreign.** Own is the gate's shell, its ancestors (the
  `cargo run` or the `run-all.sh` that started it), everything below it, and
  `BENCH_QUIET_ALLOW_PIDS` plus their descendants. A sibling of an ancestor is foreign. Processes
  are matched by name to *detect* them; the gate never signals anything, and the exact basename is
  matched (`clangd`, `simeectl`, `cargo-watch` are not foreign).
- **Resident helpers are not foreign.** The gate counts what is busy because a device or a tool is
  running. `com.apple.CoreSimulator.CoreSimulatorService` starts on the first `simctl` call and stays
  up, and every iOS benchmark calls `simctl` before it measures, so only booted devices
  (`launchd_sim`) count. `SimulatorTrampoline`, adb's server and an emulator's crash service are
  helpers too.
- **The device a run measures is its own.** A benchmark that measures a device the user booted
  (`camera.sh --android/--ios`, `encode.sh --udid/--avd`, `bench_target`; `BENCH_QUIET_TARGETS` for
  the gate itself) names it, as a UDID, an AVD name or an `emulator-PORT` serial. The processes
  that are that device (`launchd_sim` with the UDID's directory in its arguments, `emu` or
  `qemu-system-*` with `-avd NAME`, `@NAME` or its `-ports`) and what they started are not foreign.
  Any other busy device still refuses. A process whose arguments can't be read is foreign.
- **Tracked PIDs.** `BENCH_QUIET_ALLOW_PIDS` takes space-separated PIDs or one entry per line, and an
  entry may be lib.sh's `PID|lstart|command`: only the PID is read.
- **A host that cannot report is not refused for it.** A VM or container with no thermal sensors
  records `thermal: unavailable`; a desktop with no battery records `power: unknown`. Without root
  or passwordless `sudo`, `powermetrics` is not read, and the record says so; `pmset` alone decides,
  and when it prints no limit either (Apple silicon) nothing was measured, so the record says
  `thermal: unknown`, not `nominal`
  (reports of `pmset -g therm` on Apple silicon show no `CPU_Speed_Limit`, so a Mac benchmarked
  without root may have only the load, process and power checks to rely on; run the publishing pass
  as root or with passwordless `sudo` for `powermetrics`).
- **A run can have an end.** `BENCH_DEADLINE` (seconds since the epoch) has the Android boot, frame and
  idle scripts start no round that wouldn't be done by then: a round is taken to need a quarter more
  than the longest so far, or `BENCH_ROUND_ESTIMATE` seconds before the first. The run then ends with
  the rounds it has, which are still too few to publish below 3.
- **A renderer that isn't installed** is measured with `BENCH_RENDERER=<lib64>`: every emu arm of the same
  scripts loads it with `-renderer`, and a boot whose log names another ends the run.
- **The wait is bounded.** The gate looks every `BENCH_QUIET_POLL` seconds (5) for up to
  `BENCH_QUIET_WAIT` seconds (300). The 1-minute load decays with a 60 s time constant, so a
  benchmark that follows a build waits about 80 s for the build's own load to fall below 4 on an
  8-CPU host; that wait is part of the protocol, not an error.
- **`--no-quiet-gate`** skips the gate, for CI smoke runs and a developer's check that a script
  works. The record says `quiet_gate: disabled (--no-quiet-gate)` and the run is not publishable.
  `bench-linux.yml` passes it: a hosted runner is a shared VM that
  has just built the workspace and is never quiet. Runner data is published only as [Shared hosted machines](#shared-hosted-machines) says
  ([#453](https://github.com/auto-mobile-oss/simee/issues/453)): `summarize.py check` calls it not
  publishable, so it stays in the workflow's artifact, the history and research notes
  (`docs/research/linux-kvm-bench.md`), never in the other tables of `docs/benchmarks.md`. The history compares a run only with
  earlier runs on the same CPU model and with at least 3 rounds and a settled runner (`scripts/bench/linux-history.py`; `docs/research/linux-kvm-bench.md` "History and regressions").
- **`--load T`** measures on a busy host on purpose
  ([#3086](https://github.com/auto-mobile-oss/simee/issues/3086)): the gate is skipped, T CPU
  burners (one `yes` each) run while the arms are measured, and a script may add its own background
  (`ios-farm.sh --load-clones C`: C settled clones of the golden). The record says
  `quiet_gate: disabled (--load: a busy host on purpose)` and carries the load (`load`) beside the
  memory state at the start (taken once the load is up) and the end. `summarize.py check` refuses
  it whatever else the record says: a busy-host reading goes in `docs/benchmarks-pending.md`,
  labeled, never in `docs/benchmarks.md`.
- **`run-all.sh --quiet`** is the run whose numbers are published. It looks once before starting
  (a refusal costs no build), refuses `--quick`, `--rounds` under 3 and `--no-quiet-gate`, and
  reports a benchmark whose result is not publishable as `NOISY`, exiting 1.

## The host record

Each result `<name>-<time>.json` has a sibling `<name>-<time>.host.json` (the same object is the
`record` key inside the result):

| Field | Meaning |
| --- | --- |
| `bench`, `bench_version` | the benchmark, and `file@sha256[:12]` of its script: a changed method is a changed version |
| `rounds`, `args` | rounds that ran, the command line |
| `commit` | simee's commit, `-dirty` with uncommitted changes |
| `model`, `chip`, `cores`, `cores_physical`, `mem_gb` | the machine (`Mac15,8`, `Apple M3 Max`, 16 logical cores, ...) |
| `os`, `os_version`, `kvm` | the OS and its version; whether `/dev/kvm` exists (Linux) |
| `load1_start`, `load1_end`, `load_source` | the 1-minute load at the start and the end, and where it came from |
| `thermal_start`, `thermal_end`, `thermal_detail` | `nominal`, `pressure`, `unknown` (nothing could be measured) or `unavailable` (no sensors), and what was read |
| `power_start`, `power_end`, `laptop` | `ac`, `battery`, `ups` or `unknown`; whether an internal battery exists |
| `quiet_gate` | `passed`, `passed after 45 s`, `disabled (--no-quiet-gate)` or `disabled (--load: a busy host on purpose)` |
| `load` | `null` on a quiet-host run; with `--load`, `{"burn_threads": T, ...}` plus the script's own background (`"clones": C`) |
| `memory_start`, `memory_end` | macOS: memory pressure (`normal`, `warn`, `critical`), MB stored in and occupied by the compressor, swapouts, swap used MB |
| `renderers` | the Android boot, frame, idle and screenshot scripts: per arm, what each boot's own log says it drew with (`vulkan=lavapipe gles=swangle on llvmpipe ...`, `on Apple M3 Max`), and for emu the library it loaded, its release and SHA-256; an arm that changed renderer between rounds is not publishable ([#5426](https://github.com/auto-mobile-oss/simee/issues/5426)) |
| `publishable`, `not_publishable`, `noisy` | the verdict and its reasons |
| `judged`, `left_out` | how many values (a measure of an arm) were judged, and how many went to the `-causes.json` file; `check` prints both |

The load at the end of a run includes the benchmark's own work, so it is recorded, not judged.

## Spread and noise budgets

For every measure of every arm, `finish` records `n`, p50, p95, IQR, standard deviation and
`rel_iqr` (IQR over p50) under `spread` in the result. Percentiles interpolate linearly between the
closest ranks (the default of NumPy and most spreadsheets), so with three rounds p95 is an
interpolation between the two largest.

A measure is **noisy** when it has three or more samples and `rel_iqr` is over its budget. The
budgets are in `scripts/bench/noise-budgets.tsv`: a glob over the measure's lowercased name, first
match wins, `-` for a count or verdict with no spread to budget. They are first
estimates of what a quiet host shows, not fitted to data (there is none yet: the published runs were
not quiet), and are meant to be tightened with the quiet-host re-runs of
[#451](https://github.com/auto-mobile-oss/simee/issues/451):

| Measures | Budget (IQR / p50) |
| --- | --- |
| times in seconds and milliseconds | 0.10 |
| p90, p95, p99 tails | 0.20, 0.25, 0.30 |
| CPU, `% of a core`, cores | 0.25 |
| RSS and MB | 0.10; MB/s 0.15 |
| frame rate | 0.10 |
| janky frames | 0.50 (a small share) |
| colors, pixels differing, failures, exit status | none |
| anything else | 0.15 |

`BENCH_NOISE_BUDGET=0.2` replaces every budget, for a run where the host cannot be made quieter; the
record still says what the gate did.

### Many calls in one round

`ios-command.sh` and `android-command.sh` time a command of 10 to 500 ms many times in each round
(`BENCH_ROUND_RANGE=1`, `summarize.py finish --round-range 1`). The check above holds for them as it is: the
IQR over all calls. Added to it:

- the medians of the rounds must lie within the same budget, largest minus smallest over the median:
  one slow round of five stays outside the IQR,
- the run needs 5 rounds, and one call that failed makes it not publishable,
- the table shows each round's median and the middle half of the calls; every call is in the result.

**No idle moment before a call.** The scripts keep their core busy for 50 ms before every call, and for the
half second after a change of the picture, the same for every arm. A run on a quiet M3 Max on 2026-12-28
was not publishable: 6 of 11 timings were over the budget. More calls could not have helped, since the IQR of
single calls doesn't shrink with their number. A test of the pause itself (35 calls each, in turn, on one
simulator): for its last five turns a screenshot after half a second of `sleep` took 20 to 36 ms in 8 of 10
calls instead of 12 to 18, and one after half a second of busy waiting stayed as before in all 10. With
the busy wait the IQR of every row was under 10% of its median, on a host that was not checked for quiet.

So these rows say what a call takes on a core that is awake, as in a script that calls one command after
the other. An agent usually calls after a pause, so a second set measures that, for simee and the stock tool alike.

**After an idle moment.** At the end of each round the full-size screenshot runs 12 more times, each after a second
of `sleep`, for every arm; on iOS the tap too (`simctl` has none). These rows are published beside the main
ones and judged by both checks. When one arm's is over the budget, the measure is no benchmark row for any arm:
each arm's middle half and largest value are given instead, marked as a range and not a benchmark row
(`BENCH_OR_RANGE`, `ranges` in the record). So a tool that scatters isn't compared by its median with one that
doesn't, and the measure is never left out. The other rows are judged without it.

**How many calls.** 60 a round, 5 rounds: resampling the 80 calls per row of the last trial gives all rows of
`ios-command.sh` together a 99% chance to pass, against 96% with 40 calls and 88% with 20. That is for a host
that behaves as it did then. `android-command.sh` takes the same number, not yet tested.

**After a boot** the first round was the slowest in most runs, so the scripts wait longer (120 s on iOS, 60 s on
Android). iOS then runs a whole round that isn't recorded, Android 20 uncounted calls of each command.

The calls, the rounds and the waits are the scripts' defaults, set before a run. Don't change them after
seeing a run's numbers to get it published.

## What is publishable

A result is publishable when it passed the gate (not `--no-quiet-gate` or `--load`), ran three or more rounds
(not `--quick`), has no noisy measure, and the host was neither under thermal pressure nor on battery
at the end. `python3 -I scripts/bench/summarize.py check bench/results/*.host.json` prints each
result's verdict and exits 1 if any is not. A noisy or unpublishable run is kept (its JSON says why)
and stays out of `docs/benchmarks.md`'s tables and the README; re-run it on a quieter host.

### A script that names what it publishes

A benchmark that takes a call apart reports hundreds of steps, some of a hundredth of a millisecond, and one noisy step
would keep every run out. Such a script may name the values it publishes (`summarize.finish`'s `published`; so far
only `prototype-frame.py`, its `PUBLISHED`):

- The list is fixed before the run: it is in the script, and a run with uncommitted changes is not publishable.
- Each value on it is judged by the same budgets as everywhere. One that is noisy, or was not measured, blocks the whole
  run. It is not taken off the list for that run's sake.
- Every other value goes to `<result>-causes.json`. It is for finding causes, is not judged, and is never published or
  quoted, in `docs/benchmarks.md`, the README or anywhere else.

Every other script is judged on all it measures.

## Shared hosted machines

Numbers from hosted runners (GitHub's, or any virtual machine on a shared host) may be published, labeled as such, in one place: the
"Shared hosted machines" section of `docs/benchmarks.md`. They never enter that page's summary table or its quiet-host tables, the README's
headline rows or `docs/comparison.md`, and no row mixes them with quiet-host numbers. `summarize.py check` still calls these runs not publishable: it
judges the quiet-host tables. A run is listed only when:

- **Paired:** every arm ran on the same runner, in alternating order. Only the comparison is claimed, not the absolute value.
- **Enough pairs:** at least 3 rounds on each of at least 6 runners, and 18 pairs or more for each row. Intel and AMD are both there, or the text says which is missing.
- **With its spread:** each row has both medians, the mean paired change with its 95% interval, and the number of pairs. A change whose interval
  includes zero is written "no clear change".
- **Complete:** failed boots and dropped pairs are counted in the text, and measures that got worse are listed with those that got better.
- **Traceable:** the text gives the date, the runner image, its vCPUs, the CPU models and how many runners had each, the image and AVD, the commits or
  releases compared, the run's link and the command.

## Choices and sources

- **Load threshold.** The issue's 0.5 x CPUs is strict on purpose. The load average is the number
  of jobs in the run queue or waiting for disk I/O, averaged over the minute
  ([`proc_loadavg(5)`](https://man7.org/linux/man-pages/man5/proc_loadavg.5.html)), so half a task
  per CPU leaves the benchmark's own work most of the machine. It is a smoothed number, so the
  process check, which sees a build that has just started, catches a spike the average has not yet
  registered.
- **Thermal on macOS.** `pmset -g therm` reports `CPU_Speed_Limit` and `CPU_Scheduler_Limit` as
  percentages (100 is unlimited) and "No thermal warning level has been recorded" when there is none;
  `powermetrics --samplers thermal` prints `Current pressure level` (Nominal, Moderate, Heavy,
  Trapping, Sleeping) and is run with `sudo` in its documentation
  ([`pmset`](https://ss64.com/mac/pmset.html), [`powermetrics`](https://ss64.com/mac/powermetrics.html);
  the `pmset -g therm` field names and the pressure levels are from published user reports, not
  Apple's reference, and are the first thing to check on a Mac). The gate uses both and treats
  anything other than Nominal or 100 as pressure.
- **Thermal on Linux.** `/sys/class/thermal/thermal_zone*/temp` is millidegrees Celsius in practice, and a
  cooling device's `cur_state` above 0 means that device is limiting ([kernel thermal sysfs
  API](https://www.kernel.org/doc/html/latest/driver-api/thermal/sysfs-api.html); the page shows
  `37000` for a zone and does not state the unit, so millidegrees is the convention the gate reads,
  and a value under 1000 is read as whole degrees). Only processor-class cooling
  devices count; a fan spinning is cooling, not throttling.
- **Power on Linux.** `power_supply/*/type` is `Mains` or `Battery` (and others), `online` is 0 or
  non-zero, and a battery's `status` is `Discharging`, `Charging`, `Full` or `Not charging`
  ([sysfs-class-power](https://www.kernel.org/doc/Documentation/ABI/testing/sysfs-class-power)). Discharging is battery;
  any online non-battery supply, or a charging or full battery, is AC. `scope` is `System` or
  `Device` (a wireless mouse's or headset's battery is `Device`), and a `Device` supply is skipped;
  a system battery's driver may not set `scope` at all, so only `Device` is skipped.
- **Spread statistic.** IQR over the median, not the standard deviation: three or four rounds is too
  few for a stable standard deviation, and one outlier (a boot that waited on a disk flush) dominates
  it; the IQR ignores a single tail value. The standard deviation is still recorded.
- **Detection by name, never by kill.** Foreign processes are found by name because there is no
  other handle on a process this run did not start; every other part of `scripts/bench/` stops only
  PIDs it started.

## Verification

`scripts/bench/test-quiet.sh` covers the gate and the record against a fake `/proc` and `/sys` and
stubs for `ps`, `sysctl`, `pmset`, `powermetrics`, `sudo`, `id` and `getconf`: a loaded host is
refused, a quiet one passes, foreign and own processes, resident helpers, named target devices, both `BENCH_PIDS` formats, thermal and power on both OSes, the bounded
wait, well-formed records, the spread helpers and the budgets, and `run-all.sh --quiet`. It needs no
device and no particular load. The macOS paths are exercised through the stubs and the output formats
above, not on a Mac: the first run on the owner's Mac is the check that `pmset` and `powermetrics`
print what the parsers expect on Apple silicon.
