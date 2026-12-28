# Linux with KVM on GitHub's Ubuntu runners: the benchmark

Method and reading guide for [#453](https://github.com/auto-mobile-oss/simee/issues/453), part of the
benchmark epic [#456](https://github.com/auto-mobile-oss/simee/issues/456). `docs/benchmarks.md` has numbers
for Linux without KVM and for a Mac; none for Linux with KVM. This workflow measures them on the
runner every contributor can reach. Its results are research notes and the history, not published
rows: `summarize.py check` calls a hosted runner's run not publishable (no quiet gate), and
`docs/benchmarks.md` takes only results that pass it. A row goes there only from a run that does.

## What runs

`.github/workflows/bench-linux.yml` ("Bench Linux KVM"), on `workflow_dispatch` (inputs: rounds,
default 5, and the suite, below) and nightly (04:17 UTC). Never on a push or a pull request; a run takes about 75
minutes. On `ubuntu-latest` it:

1. opens `/dev/kvm` to the runner user (`.github/actions/enable-kvm`, the same step `ci.yml` and
   `software-mode.yml` use);
2. builds `emu` and `simee` in release, builds or restores QEMU 11.1 and the API 36 x86_64 image
   (the same pinned versions and cache keys as `software-mode.yml`), and fetches the renderer, so the
   first cold boot doesn't include a download;
3. waits up to two minutes for the 1-minute load to fall under half the CPUs (the build just loaded
   the runner), then runs
   `scripts/bench/linux-kvm.sh --arms "native emu stock" --rounds 5 --port 5700 --no-quiet-gate`: emu on its own
   x86 board (column `emu-native`, no QEMU, what emu runs on KVM by default; #4812, #4826), emu with QEMU
   (`emu-kvm`, `EMU_X86_BOARD=qemu`) and the SDK's stock emulator (`SDK emulator`, the release and SHA-256
   `software-mode.yml` pins, from an SDK of its own that links the same image), one after the other in every round, each
   round starting one arm later;
4. appends the table, `summarize.py check`'s verdict and the runner's profile to
   the job summary, and uploads `bench/results/` as the `bench-linux-kvm` artifact;
5. on `main` only, for the nightly suite, the `history` job records the run (see "History and regressions").

A manual run picks a suite. `nightly` is the scheduled run. The others answer #4812's remaining rows and never
enter the history:

```bash
gh workflow run bench-linux.yml -f suite=one-device     # adds --scroll-apk, --taps 60 and --io
gh workflow run bench-linux.yml -f suite=one-device-lavapipe   # the board, `stock` and `stock-lavapipe` (-gpu lavapipe); frames only
gh workflow run bench-linux.yml -f suite=two-devices    # --devices 2
gh workflow run bench-linux.yml -f suite=four-devices   # --devices 4: boots, memory and idle CPU of four at once
```

GitHub picks the runner's CPU. `-f runners=6 -f rounds=3` repeats a suite on six runners at once, which is what
[the protocol](bench-protocol.md#shared-hosted-machines) asks of a published row from a shared machine; each has its own artifact.
Values of different runners are never averaged with each other. `scripts/bench/paired.py` compares the arms inside each
round of each runner and prints the table's rows from those changes:

```bash
gh run download <run> -D results
python3 -I scripts/bench/paired.py --base emu-native $(find results -name 'linux-kvm-*.json' ! -name '*.host.json')
```

## What the script measures

One new AVD per round (`emu -create-avd -no-golden`: 4 vCPUs, 2 GB, 720x1280@320, console port 5700
and up), every boot with `-accel on`, so a run that couldn't get KVM fails instead of reporting a
TCG number. Each round:

| Measure | How |
| --- | --- |
| cold boot, s | the AVD's first boot: launch until adb lists the device, and until `sys.boot_completed` (`lib.sh`'s `android_boot`, polled every 0.25 s) |
| warm boot, s | a second boot of the same AVD, the same two times |
| peak RSS, MB | the highest RSS of emu and its children seen while booting, for the cold and the warm boot |
| memory, MB | after `--settle` (60 s) on the warm boot: RSS (`ps`) and PSS (`/proc/<pid>/smaps_rollup`) of emu and everything below it. PSS splits shared pages between the processes sharing them, so it is the one to compare across tools; RSS counts the guest RAM mapping and the renderer's libraries in full |
| idle host CPU, % of one core | user + system CPU of the same tree over the next `--window` (60 s), divided by the wall time from `/proc/uptime` |
| KVM exits, per second | over the idle window and over the Compose scroll: how often the guest's CPUs left the guest, all exits and by kind (port I/O, MMIO, halt, a host interrupt). They are the kernel's own counters, `/sys/kernel/debug/kvm`, so they mean the same for every arm; they cover every VM on the host, and need `sudo` without a password (the rows are left out without it). Kinds not listed, such as MSR writes, are only in the total |
| screenshot, ms | `--shots` (30) calls of `simee screenshot` (one process per call, through the display socket), p50 and p95, after one uncounted call; and the same for `adb exec-out screencap -p` |
| frame pacing | `scripts/android-jank.sh`: 10 launcher app-drawer swipes up and down, then the launcher's `dumpsys gfxinfo`: janky frames %, frame time p50/p90/p99, frames rendered |
| Compose scroll | with `--scroll-apk`, in the same rounds: the same swipes over a Compose `LazyColumn` of 500 rows and the same frame stats. The app is `docs/research/compose-trace/sample`, built with `gradle assemblePlainRelease`; only the `one-device` suite builds it |
| tap to the first changed frame, ms | with `--taps N`: N taps on the launcher's empty workspace through `simee serve`, median and p90, as `input-latency.sh` times them (docs/research/input-latency.md). emu's arms only: the frames come from emu's display socket |
| disk, MiB/s and ms | with `--io`, by the guest's clock: 256 MiB read back after the guest dropped its page cache, the same copied with an fsync (medians of 3), and 20 writes of 4 KiB with an fsync each. The host's page cache stays warm, so the read is the virtual disk's path, not the host's disk |
| network, MiB/s | with `--io`: 200 MiB each way between the guest's `nc` and a server on the host's loopback, through the emulator's own network (medians of 3 after an uncounted one) |

With `--devices N` a round boots N devices together, each on its own new AVD, twice (a first and a second boot),
and records the time until the last and the median one booted, how many didn't, and the memory, idle CPU and
KVM exits of all N together. Nothing else is measured then.

`--quick` is a smoke run (one round, 10 s settle and window, 5 shots). `--dry-run` prints the plan
and exits before building or booting anything.

Frame pacing is there because emu exposes it on Linux the way it does on a Mac: `android-jank.sh`
only needs adb and the guest's `gfxinfo`. The frames are the guest's (software-rendered unless the
renderer finds a GPU, which a hosted runner doesn't have), so read it as the guest's own pacing on
the runner's CPU, not as the host's display path.

## The runner is a shared VM

A hosted runner is a Hyper-V guest on shared hardware, and KVM inside it is nested virtualization.
So:

- **Before measuring**, the script records the runner's profile: `lscpu`'s model, architecture,
  threads per core and hypervisor vendor, the CPU count, memory total and available, whether
  `/dev/kvm` is present, the kernel, the runner image version, the load averages and the five
  busiest processes. It is merged into the result JSON under `runner`, with the link to the run.
- **The quiet-host gate is off** (`--no-quiet-gate`): a runner is never idle, and the gate (from
  [#450](https://github.com/auto-mobile-oss/simee/pull/450), `docs/research/bench-protocol.md`) would refuse
  every run. The load is recorded instead: each sample carries the 1-minute load at its time, and
  `host_start` and `host_end` carry the load before and after. A run is published as "GitHub
  runner", never mixed into a quiet-host row, and never compared with the Mac's.
- **Five rounds, spread recorded.** Every measure has its five samples in the JSON and the table
  shows the median with the samples. `summarize.py` records p50, p95 and IQR per measure where
  #450's version is merged. Publish a median only when its spread is within the noise budget there
  (IQR over p50 of 0.10 for times, 0.25 for CPU), and say which runner CPU model it came from:
  GitHub's pool mixes CPU generations from run to run, so two runs differ for that reason alone.
- **Nested KVM costs exits.** Boot times on a runner are slower than on bare metal with the same
  CPU; compare runs of this workflow with each other, and the stock emulator only when it ran on the
  same runner in the same job (`software-mode.yml`'s KVM leg does that for boot).

## Reading the output

- **`bench-linux-kvm` artifact**: `linux-kvm-<time>.json` is the result: `medians` per measure,
  `samples` (round, measure, value, load), `host_start`/`host_end`, and `runner`. `linux-kvm-summary.md`
  is the table the job summary shows. With #450 merged, a `.host.json` sits beside the JSON.
- **A `failed` sample** is a boot that never reached `sys.boot_completed` (600 s) or a screenshot
  loop where every call failed. It stays in the table as a word and out of the median, so a median
  of fewer than five values says how many rounds survived: check the samples before quoting it.
- **The log lines**: the script prints `no 'guest CPU on KVM' line in the log` when a boot ran
  without it (the `-accel on` boot would have failed, so this means emu's log format changed).
- **Idle CPU** counts the whole tree, QEMU included. The runner's own agent isn't in it.
- **PSS** is the memory number to publish; RSS is there to compare with the rows `docs/benchmarks.md`
  already has, which are RSS.

## History and regressions

On `main`, after the benchmark succeeds, the `history` job:

1. checks out the `bench-data` branch (an orphan branch it creates on the first run) and appends one
   line to `history/linux-kvm.jsonl` (`scripts/bench/linux-history.py record`: date, run link, commit,
   runner CPU model, rounds, the median of every measure per arm, and the measures over their noise
   budget, and `summarize.py check`'s verdict as `publishable` and `not_publishable`), and copies
   the full result to `history/linux-kvm-<date>-<run id>.json`. The arms are `emu-native`, `emu-kvm` and
   `SDK emulator`. Lines from before 2026-12-26 also hold `stock arm: emu` and `stock arm: SDK emulator`: a
   separate step then booted the stock emulator against emu's QEMU board with `android-boot.sh`, 3 rounds. Those
   two series end there and nothing continues them under their names, because the numbers now come from another script.
   **Admission is `summarize.py check`'s verdict with two exemptions.** A hosted runner always gets
   two reasons: the quiet gate didn't run, and some measures are noisy. Noisy measures are left out
   of the comparison one by one. Any other reason keeps the run out: fewer than 3 rounds, `--quick`,
   thermal pressure, battery power. In the gate's place, the 1-minute load before measuring (after
   the settle step) must be below one per CPU: the hosted runner can't pass the real gate, so its
   load is held to a limit of its own. quiet.sh's 0.5 per CPU would reject many nights, since the
   reference run read 1.9 to 2.2 on 4 CPUs after settling; one per CPU is a saturated runner. Otherwise the job says why in its summary
   and leaves the history, the baseline and the issue alone (the result stays in the artifact);
2. compares the run with the median of the last 5 earlier runs **on the same CPU model that did not
   themselves regress** (the baseline is frozen while a regression lasts: otherwise three bad
   nights would make the median agree with them and the issue would close with the regression still
   there) (GitHub's
   pool mixes CPU generations, so another model is no baseline; with fewer than 3 such runs there
   is nothing to compare and the report says so). A measure regresses when it is worse than that
   median by more than max(20%, twice its noise budget from `noise-budgets.tsv`) and by at least
   0.5 of its unit. A measure that was over its noise budget in the new run, or in a baseline run,
   is skipped (the stock emulator's noisy measures are listed apart, `control_noisy`, and hide nothing of emu's);
   `frames rendered` is a count, not a cost, and a rate in MiB/s isn't compared. The pinned SDK emulator is a control: it
   never regresses, and the report gives its boot time against its own baseline. When every arm
   slowed on the same night, suspect the runner before simee;
3. opens an issue titled "bench: Linux KVM benchmark regression", labeled `bench-regression`, with
   the table. While the regression lasts it comments only when the regressed measures change or a
   value moves by 10% or more since the previous run (`compare` exits 5 for "same as last night",
   3 for "report it"). A run that compares clean closes the issue with a comment saying so; a night
   with no open issue writes nothing, and a run with no baseline leaves an open issue as it is.
   A measure skipped as noisy for 5 runs in a row (`NOISE_ALERT_RUNS` in `linux-history.py`; the
   history line keeps `noisy_streak`) is never compared, so the report adds "measure X has been
   too noisy to compare for N runs" at every multiple of 5, and the workflow opens or comments on
   an issue titled "bench: Linux KVM measure too noisy to compare" (the same label). A run where
   the measure is quiet resets its count.
   Each run's result is kept as `history/linux-kvm-<date>-<run id>.json`.

A manual run from another branch never writes to the history. The history job runs
`scripts/bench/test-linux-history.sh` before it touches the branch. The tolerance is a default: raise it
with `--tolerance` in the workflow if the first weeks of nightly data show more spread.
`scripts/bench/test-linux-history.sh` tests the record and the comparison on fixtures.

## Runs so far (research notes, not publishable)

emu's QEMU board on KVM (`-accel on`, QEMU 11.1; the default then, not since
#4826) on a GitHub-hosted `ubuntu-latest` runner: a VM
with 4 vCPUs of an AMD EPYC 7763 and 15.6 GB, Ubuntu 26.04.1 (kernel 7.0.0-1020-azure), 2026-11-30,
simee 20818e3, `Bench Linux KVM` workflow, scheduled run
[46449233445](https://github.com/auto-mobile-oss/simee/actions/runs/46449233445). API 36 `default` x86_64
image, 720x1280@320, 4 vCPUs and 2 GB, a new AVD each round (`-no-golden`), medians of 5 rounds
(the samples in parentheses), 1-minute load 1.9 to 2.2. A hosted runner is never quiet, so the run
used `--no-quiet-gate`, and `summarize.py check` calls it **not publishable** under the quiet-host
protocol ([bench-protocol.md](bench-protocol.md)). These are research notes: they are not in
`docs/benchmarks.md`, the README or `docs/comparison.md`, and are compared only with other runs of
this workflow on the same CPU model. They are not comparable with the Mac's or with a quiet-host
row. The CPU model varies between runs of GitHub's pool.

```bash
scripts/bench/linux-kvm.sh --rounds 5 --port 5700 --no-quiet-gate
```

| Measure | emu (QEMU board) |
| --- | --- |
| cold boot: launch until sys.boot_completed, s | 34.6 (35.7, 35.2, 34.0, 34.5, 34.6) |
| cold boot: launch until adb lists the device, s | 22.2 (22.2, 22.2, 22.3, 21.6, 22.0) |
| cold boot: peak RSS of the process tree, MB | 2274 |
| warm boot: launch until sys.boot_completed, s | 18.1 (18.8, 18.4, 18.1, 18.0, 17.9) |
| warm boot: launch until adb lists the device, s | 8.5 (8.5, 8.5, 8.0, 8.2, 8.5) |
| warm boot: peak RSS of the process tree, MB | 1858 |
| memory: RSS of the process tree, MB | 2271 |
| memory: PSS of the process tree, MB | 2204 |
| idle host CPU over 60 s, % of one core | 5.8 (6.0, 5.6, 6.0, 5.8, 5.7) |
| screenshot via simee: p50, ms | 20 |
| screenshot via simee: p95, ms | 22 |
| screenshot via adb: p50, ms | 811 |
| screenshot via adb: p95, ms | 854 |
| janky frames during launcher swipes, % | 81.5 |
| frame time p50 / p90 / p99, ms | 93 / 150 / 250 |

An earlier run of the same workflow
([46188558669](https://github.com/auto-mobile-oss/simee/actions/runs/46188558669), 2026-11-28, same CPU
model) gave 33.9 s cold and 17.9 s warm to `sys.boot_completed`, 2207 MB PSS, 20 ms and 810 ms
screenshots: within 2% of this one. Frame pacing is the guest's own, software-rendered on a runner
with no GPU (above), so the high janky share is not a display-path number.

### The stock arm (research notes, not publishable)

emu's QEMU board against the stock emulator 37.3.10 (the release `software-mode.yml` pins), both with KVM,
on the same `ubuntu-latest` runner in the same job, one after the other: 4 vCPUs of an AMD EPYC 9V45
and 15.6 GB, Ubuntu 26.04.1 (kernel 7.0.0-1020-azure), 2026-12-05, simee ec4ae93, scheduled run
[47478189910](https://github.com/auto-mobile-oss/simee/actions/runs/47478189910). API 36 `default` x86_64,
720x1280@320, a new AVD each round, medians of 3 rounds (samples in parentheses), 1-minute load 1.73
to 4.24. `summarize.py check`: not publishable (the quiet gate didn't run; the adb echo and guest
shell loop measures were noisy, so they're left out here). Boot and memory only.

```bash
EMU_X86_BOARD=qemu scripts/bench/android-boot.sh --image system-images/android-36/default/x86_64 --lcd 720x1280@320 \
  --port 5720 --rounds 3 --no-quiet-gate   # with ANDROID_HOME at the stock emulator's SDK
```

| Measure | emu (QEMU board) | stock emulator |
| --- | --- | --- |
| cold boot: launch until sys.boot_completed, s | 25.1 (25.2, 25.1, 23.8) | 27.7 (29.6, 27.7, 27.7) |
| cold boot: launch until adb lists the device, s | 15.8 (15.8, 15.8, 15.2) | 18.7 (19.3, 18.7, 18.6) |
| cold boot: peak RSS of the process tree, MB | 2266 (2266, 2286, 2263) | 2999 (2948, 2999, 3000) |
| warm boot: launch until sys.boot_completed, s | 13.8 (13.8, 13.9, 13.4) | 18.9 (19.9, 18.9, 18.4) |
| warm boot: launch until adb lists the device, s | 6.3 (6.3, 6.3, 6.6) | 11.3 (11.9, 11.3, 11.3) |
| warm boot: peak RSS of the process tree, MB | 1832 (1823, 1832, 1867) | 2029 (2035, 1943, 2029) |
| guest 4x md5 of 64 MiB, s | 0.39 (0.42, 0.35, 0.39) | 0.50 (0.51, 0.43, 0.50) |

### simee's own x86 board (research notes, not publishable)

emu on its own x86_64 board (no QEMU, the default since #4826), emu with the pinned QEMU (11.1.3, simee-2026.12.24.1) on the same KVM, and
the stock emulator 37.3.10, taking turns on the same runner: two `ubuntu-24.04` runners at simee 0ccc6f4,
2026-12-25 ([run 51689727635](https://github.com/auto-mobile-oss/simee/actions/runs/51689727635)). API 36
`default` x86_64, 720x1280@320, 4 vCPUs and 2 GB, a new AVD each round, medians of 5 rounds. The quiet
gate was off, as in every hosted run, so none of this is publishable.

```bash
scripts/bench/linux-kvm.sh --arms "native emu stock" --rounds 5 --settle 30 --window 30 --shots 20 --jank 5 --port 5700 --no-quiet-gate
```

| Measure | EPYC 7763: native | QEMU | stock | EPYC 9V45: native | QEMU | stock |
| --- | --- | --- | --- | --- | --- | --- |
| cold boot: launch until sys.boot_completed, s | 21.18 | 32.57 | 33.93 | 11.26 | 18.31 | 23.78 |
| cold boot: launch until adb lists the device, s | 13.51 | 21.77 | 21.76 | 7.35 | 13.11 | 16.33 |
| cold boot: peak RSS of the process tree, MB | 2298 | 2394 | 3001 | 2258 | 2388 | 2998 |
| warm boot: launch until sys.boot_completed, s | 10.61 | 16.29 | 21.2 | 6.18 | 10.21 | 16.42 |
| warm boot: launch until adb lists the device, s | 5.66 | 8.17 | 11.5 | 3.93 | 5.61 | 10.25 |
| warm boot: peak RSS of the process tree, MB | 1839 | 1967 | 2004 | 1601 | 1950 | 2070 |
| memory: RSS of the process tree, MB | 2313 | 2399 | 2643 | 2320 | 2412 | 2649 |
| memory: PSS of the process tree, MB | 2295 | 2335 | 2637 | 2302 | 2349 | 2643 |
| idle host CPU over 30 s, % of one core | 6.2 | 8.7 | 8.9 | 3.4 | 4.4 | 5.4 |
| screenshot via simee: p50, ms | 20 | 20.5 |  | 13 | 14 |  |
| screenshot via simee: p95, ms | 22.1 | 22.1 |  | 15.2 | 16 |  |
| screenshot via adb: p50, ms | 521 | 785.5 | 510.5 | 336.5 | 528.5 | 360.5 |
| screenshot via adb: p95, ms | 527 | 824.5 | 517.1 | 354.7 | 564.1 | 370.6 |
| janky frames, % | 27.4 | 29.19 | 95.13 | 8.99 | 11.52 | 77.41 |
| frame time p50, ms | 15 | 15 | 109 | 6 | 7 | 61 |
| frame time p90, ms | 57 | 57 | 200 | 22 | 25 | 129 |
| frame time p99, ms | 97 | 101 | 300 | 44 | 53 | 150 |
| frames rendered | 444 | 442 | 261 | 521 | 512 | 325 |

On both runners the board is ahead of QEMU on boot, memory and idle CPU, and level with it or a little ahead on frame
pacing, which the guest's software rendering decides. Frame time p50 with QEMU was over its noise
budget on the 7763. The stock emulator reaches `adb exec-out screencap` 2% sooner than the board on the
7763 and 7% later on the 9V45. Not measured yet (#4812): 4 devices at once, an Intel runner, disk and
network throughput, and tap to first changed frame.

### The history so far

As of 2026-12-05, `history/linux-kvm.jsonl` on `bench-data` has 4 runs, all with 5 rounds and
admitted: 2026-12-01 (EPYC 9V74, [46669841212](https://github.com/auto-mobile-oss/simee/actions/runs/46669841212)),
2026-12-01 (EPYC 7763, [46761609963](https://github.com/auto-mobile-oss/simee/actions/runs/46761609963)), and
2026-12-03 and 2026-12-05 (EPYC 9V45, [47030410979](https://github.com/auto-mobile-oss/simee/actions/runs/47030410979),
[47478189910](https://github.com/auto-mobile-oss/simee/actions/runs/47478189910)). No CPU model has the 3
earlier runs a baseline needs yet, so no run has been compared. GitHub's pool assigns a model per
job, so the first comparison waits for the third night on one model. The 2026-12-04 run was
cancelled at the job's 120-minute limit during the benchmark step, and recorded nothing. The stock
arm enters the history from the first run after this change.

## The matrix: emu against the stock emulator across configurations

`.github/workflows/bench-linux-matrix.yml` ("Bench Linux matrix") runs emu and the stock emulator
(37.3.10, the release `software-mode.yml` pins) over a matrix of configurations, many rounds each.
It runs on `workflow_dispatch` and on a push to `bench/linux-matrix`, never nightly and never on a
pull request. It writes no history and opens no issues: the nightly workflow above keeps the
history. Every number it prints is labeled "GitHub runner, nested KVM, x86_64, not publishable".

**One job per cell, both arms in it.** Each cell is one configuration. Its job runs
`scripts/bench/linux-kvm.sh --arms "emu stock"` with `--api`, `--tag`, `--cores`, `--ram` and,
in the renderer cells, `--gpu`. Every round gives each arm a new AVD of its own: cold boot, warm
boot (the stock emulator with `-no-snapshot-load`), then the settled measures above. The order of
the arms alternates from round to round (emu then stock, then stock then emu), so drift on the
runner falls on both arms alike. Both arms read one image through the stock emulator's SDK, which
links the provisioned image, platform-tools and renderer. Each arm's result columns are `emu-kvm`
(emu's QEMU board) and `SDK emulator`; no cell runs simee's own board. `simee screenshot` reads emu's display socket, so it is measured on emu only.
`adb exec-out screencap -p` is measured on both. The cell table also sets simee's screenshot
beside stock's adb screencap, since each is that tool's own way to take one.

**Default cells (15).** These come from `python3 -I scripts/bench/linux-matrix.py plan`:

| Axis | Values |
| --- | --- |
| API | 34, 35, 36 |
| image tag | `default`, `google_apis` |
| vCPUs x RAM | 2 x 2048 MB, 4 x 4096 MB |
| renderer | each tool's default; also `-gpu swiftshader_indirect` on both arms, `default` tag at 4 x 4096 only |

That is 3 x 2 x 2 = 12 cells, plus 3 renderer cells. The workflow input `filter` narrows them, for
example `api=35,36 tag=default shape=4x4096 gpu=auto`. More than 20 cells are refused.

**Left out, and why:**

- **API 30 and 33.** Google publishes x86_64 `default` and `google_apis` images for both. But emu's
  QEMU board, the arm this matrix runs, gives the guest graphics over virtio-gpu only (so does
  simee's own board). The goldfish pipe in `crates/emu-vmm/src/soft.rs` serves no `opengles` channel. API 29 to
  33 draw over that channel (`docs/android.md`), so no boot to `sys.boot_completed` is expected.
  Only API 36 was documented as booting there when the matrix was planned. `filter` with `api=30` or `api=33` runs
  them anyway as probes.
- **`-gpu swiftshader_indirect` beyond one tag and shape.** emu renders on SwiftShader in software
  mode whatever `-gpu` says. An explicit-renderer cell only tests the stock emulator's own choice
  against `swiftshader_indirect`, so one tag and shape per API is enough.
- **No image cache.** Ten images are 10 to 15 GB. That is past the repository's cache budget
  ([#1977](https://github.com/auto-mobile-oss/simee/issues/1977); CI's `cache-usage` warns past 8 GB), so
  each job provisions its one image with `emu -provision <api> -tag <tag> -abi x86_64`. The
  workflow only restores QEMU's entry (`actions/cache/restore`); the build job hands QEMU to the
  cells as an artifact.

**Cost.** A `build` job builds emu and simee once and uploads them. It builds or restores QEMU
under `bench-linux.yml`'s cache key. Each cell job then:

- downloads that QEMU;
- downloads the binaries;
- provisions its image and the renderer;
- installs the stock emulator;
- waits for the runner to settle;
- runs the benchmark.

The default is 15 rounds per arm, with a 30 s settle and idle window, 20 screenshots, and frame
pacing in the first 3 rounds only (`--jank 3`). Those are shorter than the nightly's 60 s, 60 s
and every round. The first full run (run
[47713627778](https://github.com/auto-mobile-oss/simee/actions/runs/47713627778), 2026-12-06, 15 rounds
requested) measured a round of both arms: 6.3 minutes in `api36-google_apis-2x2048` (15 rounds in
95 minutes), and in the five other 2x2048 cells the 4-hour job limit came first: `api35-default` hung
in `simee screenshot` of round 5 (no timeout on the call) and `api34-default` and the others spent
their time in rounds of about 21 minutes, two 10-minute boot timeouts of emu's boots that never
completed at API 34. Nothing was written for a cancelled cell. Three changes answer that
(#2267):

- **Partial results.** `linux-kvm.sh` writes the result file (JSON, host record and
  `linux-kvm-summary.md`) after every finished round and again at the end, one file overwritten, so
  a cell that is canceled or times out keeps its rounds, and the cell summary and `summarize.py
  check` judge them (a result with fewer than 3 rounds is not publishable, as ever). A partial
  result's note says `PARTIAL: n of N rounds finished`.
- **A time budget instead of a guessed round time.** The workflow passes `--budget 200` (minutes). A
  round starts only when the time used plus the longest round so far fits in the budget, so each
  cell ends at the rounds its own measured round time allows, at most `rounds`, and well inside the
  job's 240 minutes (the budget leaves the last round's overrun, setup and the summaries). A cell
  at 9 minutes a round runs all 15; at 21 minutes, 9. The first round always runs. The rounds
  that ran are in the result (`rounds`) and the note says why the run stopped early.
- **No hung call.** `simee screenshot`, `adb screencap` and the frame-pacing run are killed after
  `BENCH_CALL_TIMEOUT` seconds (60; the jank run 300), and a series of calls stops after three
  failures in a row.

A cell where emu never boots (API 34 above) is a finding, not a timing problem: its rounds are
`failed` samples and the cell still ends in time.

With `max-parallel: 10`, the 15 cells run in two waves: about 3.5 hours of wall
time and about 25 runner hours. A push run is canceled by a newer push to the branch. A manual
run is never canceled.

**Output.** Each cell's job summary has its table: per measure and arm, the median, p95 and number
of rounds, and simee's median over stock's. It also has `summarize.py check`'s verdict and the
runner's profile (CPU model, CPUs, memory, hypervisor, kernel, image, load). Each cell's artifact
is `bench-linux-matrix-cell-<id>`: the `linux-kvm.sh` result and the cell's JSON. The `aggregate`
job reads every cell that finished and writes one table, cells by measures. Each entry is
`simee / stock (ratio)`, and a ratio below 1 means simee is lower: faster, smaller or cheaper. The
table goes in its job summary and in the `bench-linux-matrix` artifact (Markdown and JSON). The
runner CPU model can differ between cells of one run. Compare a cell's two arms, which shared a
runner, before comparing cells.

The first run is described above; the run that shows the changes of #2267 working is not made yet
(`gh workflow run bench-linux-matrix.yml --ref <branch> -f filter="shape=2x2048"`: all six 2x2048
cells, each with at least 3 finished rounds in `summarize.py check`'s reasons).

## A section for docs/benchmarks.md

The issue's "done when" asks for a "Linux with KVM (GitHub runner)" section in
`docs/benchmarks.md`. That file takes only what `summarize.py check` calls publishable. A hosted
runner never passes that, because its quiet gate is off. So the section is a pointer to research
notes, not a table of published rows. Make it a `##` section right after "Android: software mode (Linux without KVM)", once the history has a baseline on one CPU model (3 admitted runs). Fill in every `<...>`
from a run's artifact and its history line, never from memory:

```markdown
## Android: Linux with KVM (GitHub runner)

Not quiet-host numbers: a GitHub-hosted runner is a shared VM with nested KVM, so
`summarize.py check` calls every run not publishable, and nothing here is compared with the Mac's
rows or a quiet-host row. The nightly `Bench Linux KVM` workflow
(`.github/workflows/bench-linux.yml`) measures boot to `sys.boot_completed`, RSS and PSS per device,
idle host CPU, screenshot latency and frame pacing, plus emu against the stock emulator on the same
runner. Its history is `history/linux-kvm.jsonl` on the `bench-data` branch. A regression opens a
`bench-regression` issue.

Latest run: [<run id>](https://github.com/auto-mobile-oss/simee/actions/runs/<run id>), <date>, runner CPU
<cpu model>, <rounds> rounds. Method, the latest numbers and how to read them:
[docs/research/linux-kvm-bench.md](research/linux-kvm-bench.md).
```

If the owner decides that runner numbers may be quoted in that file with their label, add a table
to the section. Use the same rows as "Runs so far", and take only measures that weren't noisy in
that run. That change is to the protocol (`docs/research/bench-protocol.md`), not to this workflow.

## Choices and sources

- **Why `ubuntu-latest` x86_64.** GitHub's hosted Linux runners expose `/dev/kvm` as `root:kvm 0660`;
  a udev rule makes it usable by the runner user, which is what the Android emulator action
  documents ([android-emulator-runner](https://github.com/ReactiveCircus/android-emulator-runner),
  and GitHub's 2 April 2024 changelog extending KVM to the standard runners, which this page
  knows second-hand: check it before citing it). The arm64 runners (`ubuntu-24.04-arm`) have no
  `/dev/kvm` (probed in [#56](https://github.com/auto-mobile-oss/simee/issues/56), `docs/android.md`), so this
  is x86_64 only.
- **Why reuse `lib.sh`.** Boots, PID tracking (SIGINT first, only PIDs the script started), AVD
  creation and deletion, port checks (`bench_refuse_protected_port`) and the JSON and table are
  already there and already used by `android-boot.sh` and `android-frames.sh`.
- **The stock arm.** The stock emulator (the release and SHA-256 `software-mode.yml` pins) is the third arm of
  `linux-kvm.sh` itself since 2026-12-26: its boots, memory, idle CPU, exits, `adb` screenshots and frame pacing alternate with
  both of emu's boards, 5 rounds each. A download that fails leaves the run without this arm and says so. An arm that
  boots in no round fails the run. Before that a separate step ran `android-boot.sh`, 3 rounds, boots only.
- **Cold means a new AVD.** `-no-golden` keeps `emu -create-avd` from starting the AVD with a settled
  userdata, so the cold boot formats and encrypts `/data` as a user's first boot does.

## Verification

On a host without `/dev/kvm`: `shellcheck` and `shfmt` over `scripts/bench/linux-kvm.sh`,
`scripts/bench/linux-kvm.sh --dry-run` (the plan, the port refusals; with `--arms "emu stock" --api 35 --tag google_apis` for a matrix cell),
`python3 -I scripts/bench/linux-matrix.py test` (the plan, the filter and the cell and aggregate tables on fixtures), the runner-profile and summary
steps run on their own, the percentile helper against `seq`, `scripts/bench/test-linux-history.sh`, and `scripts/bench/test-checkpoint.sh` (the partial result of
a run killed between rounds, the round budget and the call timeout).
The boots, memory, CPU, screenshot and frame-pacing steps run only in the workflow: runs
[46188558669](https://github.com/auto-mobile-oss/simee/actions/runs/46188558669) (2026-11-28, manual) and
[46449233445](https://github.com/auto-mobile-oss/simee/actions/runs/46449233445) (2026-11-30, scheduled)
completed with five rounds each. The history job has run nightly on `main` since 2026-12-01 (above).
