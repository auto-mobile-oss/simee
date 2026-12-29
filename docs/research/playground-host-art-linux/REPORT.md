# simee's Playground on host ART, on x86_64 Linux: baseline, optimization, many at once

Experiment for #5573 (2026-12-29). Every number is from one shared cloud VM (see "Machine"), unsandboxed, from `simee host-app` on a
Playground debug APK. They are not benchmark-grade: `scripts/bench/quiet.sh`'s protocol was not run, so none may enter
`docs/benchmarks.md` or the README. CPU steal was recorded for every run (jiffies, in the JSON files); it was 0 to 2 ticks of 10 ms in
all of them, and no run was dropped (the warm-up runs are listed apart in each table, and one invalid flag is shown as such).

## Short version

- The Playground runs on host ART here: **50 screen states reached in 150 runs**, every run `status: done`, every step `ok`.
  Cold start to the first answered `observe`: **2.4 s** (median, CLI wall time) on later runs, **7.4 s** the first time an APK is
  seen and **10.1 s** the first time ever (framework read out of the image, native half compiled).
- **Where a later start goes** (2.4 s): reading and hashing the whole 40 MB APK 0.33 s, ART's start (no boot image of the framework) 0.36 s,
  the runner 0.16 s, `bind_application` 0.19 s, `launch_activity` 0.19 s (Compose), the first frame, then a wait until the app is quiet.
  **JIT threads use 0.87 s of the 2.5 s of CPU of a start** (main thread 1.59 s).
- **"Optimized"** = the copy of the APK simee keeps, run in place (skips the read and SHA-256, −0.22 s) + `-Xusejit:false` in a wrapper
  (−0.35 s, −36% CPU). Together: **2.42 s → 1.77 s wall (−27%), 2.56 s → 1.65 s CPU (−36%), 246 → 224 MiB**. The ready-to-run folder is
  made by `prepare_ready.sh` in 8.5 s, once. **The JIT part is a trade, not a win**: a 17-step tour takes the same wall time and **14% more CPU**
  with the JIT off, and an idle `observe` costs 17.6 ms instead of 7.7 ms. It is for runs of a few steps.
- **Steps are real time.** A tap, back or swipe takes 0.8 to 1.2 s, mostly waiting for the app's animations; the app's CPU in those
  steps is about 0.4 s. host ART draws only inside a step (frames are recorded, not rendered), so there is **no frame rate**:
  frames cost 3 ms of work in a list swipe, and 32 of 2442 over 16.7 ms in screen changes.
- **Many at once:** the limit is the 4 cores, from about 8 at once. Throughput saturates at **49 to 55 runs a minute (baseline) and 74
  (optimized)** for a 3-step run (two taps and a screenshot); 48 at once all finished, at 290 MiB (optimized: 260 MiB) each.
- **The sandbox could not be used:** this kernel (6.1.189) has no Landlock. I used `--no-sandbox`, which `docs/host-app.md` documents for an app
  of your own, and ran only the Playground. The sandbox check (about 45 ms on a Mac) and the sandbox itself are not in any number here.

## Machine

| | |
|---|---|
| CPU | 4 cores, Intel Xeon Processor @ 2.40 GHz (AVX2, no SHA-NI, no AVX-512), 1 thread per core |
| Memory | `free` showed 3.9, 8 and then 16 GiB at different times of the session (the VM's memory changes under it); the figures say which they saw |
| Disk | 50 GB, 39 GB free at the start |
| Kernel | 6.1.189; `cat /sys/kernel/security/lsm`: `capability,selinux` (no `landlock`: the sandbox needs Linux 6.2) |
| Toolchain | Rust 1.99.1 (the repository's); no Bazel, no Java |
| simee | commit 823abc52b (`main` at the start), `cargo build --release --locked -p simee --no-default-features`, 10 m 42 s on 3 jobs, debug info off |
| Runtime | `art-15.0.0-beta2`, layoutlib 15.0.1, API 35 x86_64 system image (SHA-1 matched the pin in `scripts/ci/host-app.sh`) |

`scripts/hive-repair.sh` repaired one thing (a stale checkout path in the shell profile); the Snapshot applied otherwise.

## The APK, and why it is a CI one

`bazel build --config=android //ondevice/android/playground/app` was **not attempted**: the machine has no Bazel and no JDK, and there is no
remote cache key; I did not install them on a VM of this size. I used the `ondevice-android-apks` artifact of the green `ci.yml` run
52536853988 on `main` at 26eab5c58 (an ancestor of 823abc52b; `git diff 26eab5c58 HEAD -- ondevice/android/playground` is empty),
`playground-app-debug.apk`, SHA-256 `3c9ad1ca5db462bdd686e4072304101c8699779b4b6873bc9b699b31884dfa75`. The APK is not in this branch (no APK, image or runtime file is).

## Repeat everything

`$W` is a work folder outside the repository, `$R` is this directory.

```bash
# 1. build, fetch (steps 1 and 2 are scripts/ci/host-app.sh's, by hand)
cargo build --release --locked -p simee --no-default-features          # CARGO_TARGET_DIR=$W/target, CARGO_PROFILE_RELEASE_DEBUG=0, 3 jobs
export ANDROID_HOME=$W/sdk
curl -fsSL -o img.zip https://dl.google.com/android/repository/sys-img/android/x86_64-35_r02.zip   # sha1sum: 2d857d170c0d1b827149565da34b3383e5306f7f
unzip -qjo img.zip x86_64/system.img -d $W/sdk/system-images/android-35/default/x86_64 && rm img.zip
gh run download 52536853988 --repo auto-mobile-oss/simee -n ondevice-android-apks                  # keep playground-app-debug.apk only
$W/target/release/simee host-app playground-app-debug.apk --no-sandbox --install --json            # installs the runtime and layoutlib

# 2. baseline
python3 -I $R/explore.py --simee BIN --apk APK --sdk $W/sdk --out $W/exp1 --max-runs 150           # 50 screens, ~25 min
python3 -I $R/shots.py --simee BIN --apk APK --sdk $W/sdk --explore $W/exp1/explore.json --out $W/shots
python3 -I $R/bench_cold.py --simee BIN --apk APK --sdk $W/sdk --rounds 3 --out cold.json
python3 -I $R/bench_cli.py --simee BIN --apk APK --sdk $W/sdk --rounds 7 --out cli_baseline.json
python3 -I $R/bench_idle.py --simee BIN --apk APK --sdk $W/sdk --rounds 5 --out idle.json
python3 -I $R/profile_threads.py --simee BIN --apk APK --sdk $W/sdk --arm baseline --out threads_baseline.json

# 3. optimized: build the folder, then interleave the arms (arms.json as in bench_start.py's docstring)
$R/prepare_ready.sh BIN APK $W/sdk $W/ready                       # 8.5 s once; $W/ready/run.sh is `simee host-app` on the ready folder
python3 -I $R/bench_start.py --simee BIN --arms arms.json --rounds 9 --warm 1 --out final_start_observe.json
python3 -I $R/bench_start.py --simee BIN --arms arms.json --rounds 7 --warm 1 --steps 'tap Skip' --steps 'tap Continue as Guest' --steps 'screenshot /tmp/f.png' --out final_start_3steps.json
python3 -I $R/bench_steps.py --simee BIN --arms arms.json --rounds 5 --out final_tour.json
python3 -I $R/bench_coldcache.py --simee BIN --apk APK --sdk $W/sdk --rounds 4 --out coldcache.json    # needs root (drop_caches)
# flags: make_flag_sdk.sh SRC DEST 'FLAGS' builds one arm; results/flags*.json, jit_thresholds.json

# 4. many at once
python3 -I $R/bench_parallel.py --simee BIN --arms arms_par.json --levels 1,4,8,16,32,48 --waves 2 --out parallel.json

# tables from any result file
python3 -I $R/summarize.py {start|steps|cold|parallel|idle|coldcache|flags} RESULT.json
```

`bench_start.py`, `bench_steps.py` and `bench_idle.py` use one `simee serve` per arm with `SIMEE_CALL_SPANS` (so every run has simee's own
spans), and call `host_app` over its socket; `bench_cli.py`, `bench_cold.py`'s later runs and `bench_parallel.py` use the CLI.
CPU is, in the server-based scripts, the app process's (`cutime`/`cstime` of the server: its waited children; simee's own work in the server is
separate, in the spans' `host_cpu_ms`), and in the CLI-based ones (`bench_cli.py`, `bench_parallel.py`) the whole tree's (`getrusage` of the CLI's children), memory is `VmHWM`/`VmRSS` of the
`dalvikvm64` process sampled every 20 ms, steal is from `/proc/stat` around each call. Arms run in turn, the order rotating by round.

## What host ART draws, and what that means for frames

`Screen.kt` (`frame`, `draw`): the app's main loop runs in 8 ms turns while a step waits, and after each turn the dirty windows are
**recorded** (a `RenderNode`), not rendered. Pixels exist only for `screenshot` (layoutlib's renderer, then a PNG). So no frames are
produced while no step runs (the process ends with the call: "idle" means the steps that ask nothing), and there is no fps or jank as on a phone.
What I report is the **work to produce each recorded frame** (the `Choreographer#doFrame` span plus the `draw` span after it) and how many
exceed 16.7 ms. **That is not a frame rate**: the turns are 8 to 10 ms apart in real time whatever the cost.

## Part 1: baseline

### Screens reached

`explore.py` (simee's `explore` method wants a device, so this is the fallback the brief describes): each `host_app` run is a new
process, so a screen is reached by replaying the steps that led to it, then trying up to 5 untried elements (`tap`, `observe`, `back`,
`observe`), plus a swipe up on a scrollable one, plus one `hold` and a `text hello` in a field. 150 runs of up to 5 elements.
The search stopped at its run budget with 32 screens still queued, so it is not exhaustive.

- **50 distinct (activity, texts) states**, about 25 different screens (the others differ by a counter, a switch or a typed text):
  onboarding (4 pages: logo, source code, gestures, test generation; Skip, Next, Back), login (Email, Password, Continue as Guest), the
  tabbed Discover screen (Tap, Swipe cards, Media, Text input, IC Trace, Chat), the Experiments/Settings screen (statistics, toggles, the
  "Edit Email" and "Mood treatment" bottom sheets), Demos (UX flow, startup, a 60-row list, contrast, tap targets, deep links), Slides
  (title, "Who am I?", Open Source), the media player screen, and `ShareSinkActivity` (an Android `SEND` intent). `results/explore.json`
  lists each with its path, `screenshots/all-50-screens.jpg` shows all, and `results/shots.json` has the screenshot step times.
- **No run and no step failed** (`status: done` 150 of 150). The 15 "back did not return to the screen" the script recorded are the app's own
  bottom-bar behaviour (Back from a bottom-bar tab goes to the start tab), and 117 notes say Back from a root screen leaves the app (`home`),
  as on a phone.
- **What drew wrong or stood in:**
  - Media: the "AutoMobile Promo" screen draws its thumbnail, and Play ends in the app's own error page "Media file not found" (the player
    page behind it is black with controls). Video decoding is #5702's.
  - The tab labels break inside words ("Swip/e", "Medi/a", "IC Trac/e"): already #5816.
  - `ShareSinkActivity` draws an unthemed plain page (it is one in the app).
  - Everything else drew plausibly in all 50 screenshots (fonts, shadows, ripples, bottom sheets, a slider, chips, a dialog sheet scrim).
- **`stood_in`** over the 150 runs: 81 distinct entries, 51 on the reviewed (harmless) list and **30 not**: 19 `native`
  (`SurfaceControl.nativeCreate/Reparent/SetPosition/SetMatrix/...`, `AudioSystem.native_getMaxSampleRate/...`, `BLASTBufferQueue.nativeSetTransactionHangCallback`,
  `ActivityThread.nPurgePendingResources`), 8 `service` (`IMediaMetricsManager.report*`, `IPowerManager.acquireWakeLock/releaseWakeLock`,
  `IActivityClientController.activityDestroyed`, `ITextServicesManager.getCurrentSpellCheckerSubtype`, `IImeTracker.onFailed`) and 3 `outside` (on-screen
  keyboard, share sheet, hidden system bars). Full list: `results/explore.json` → `stood_in`.

### Start: first run, later runs (`bench_cold.py`, 3 rounds, private SDK per round, OS page cache warm)

| case | runs | wall s | simee `start_ms` | CPU s | `start.stubs` ms | ART start ms |
|---|---|---|---|---|---|---|
| first ever (no framework read, no native half, no APK copy) | 3 | 10.11 (9.53–10.26) | 1749 (1748–1759) | 7.27 (7.18–7.54) | 4038 (4031–4316) | 4747 (4641–4951) |
| first run of an APK (only its copy gone) | 3 | 7.40 (7.07–7.47) | 1755 (1541–1776) | 7.23 (6.99–7.28) | 4351 (4121–4357) | 4655 (4473–4670) |
| later runs | 12 | 2.42 (2.16–2.54) | 1471 (1209–1520) | 2.58 (2.45–2.76) | 3 (3–3) | 356 (273–364) |

The extra ~5 s of a first run of an APK is in `start.stubs` and ART's start (~4.3 s and ~4.7 s, which overlap: I did not separate them), per
APK and not per runtime (the framework and native half were kept in that case). `.dm` notes and the stubs are why a ready-ahead step
matters: `prepare_ready.sh` moves all of it to before the user's first run. With a cold OS page cache (`drop_caches`) a later start takes
**3.02 s** (2.92–3.19, 4 runs) instead of 2.42; reading the runtime, framework and APK first takes 0.78 s and the start is back to
**2.43 s** (2.28–2.46, 4 runs): `results/coldcache.json`.

`bench_cli.py` (the command as typed, `SIMEE_IN_PROCESS=1`, 7 runs + 1 warm-up): wall 2.30 s (2.10–2.46), CPU 2.59 + 0.25 s user + system,
largest process 253 MiB peak RSS. `duration_ms` in the answer is ~0.4 s less than the command's wall time: that is the APK copy step before it.

### Where a later start goes (`bench_start.py --phases`, `final_start_observe.json`, baseline, medians of 9)

| phase | ms | |
|---|---|---|
| `start.mappable_copy` | 333 | the original APK read (46) and **hashed with SHA-256 (280)** on every run |
| ART start, spawn to the runner | 354 | no boot image of the framework (see "No dex2oat") |
| `runner` | 154 | |
| `framework` + `configuration` + `parse_apk` | 28 + ~21 + 60 | |
| `bind_application` | 190 | `Application.onCreate`, startup initializers |
| `launch_activity` | 191 | `performCreate` 111 ms: Compose |
| first frame done (`traversal` ends) | 1852 after the request | `Compose:initializeView` 141, `recompose` 113, measure 59 |
| settled (the app has been quiet 120 ms) | 2318 | |

Per thread (`profile_threads.py`, one start, last sampled CPU of each thread): **main 1.59 s, `Jit thread pool` 0.87 s**, all others under
0.03 s; sum 2.5 s. With the JIT off: main 1.49 s, sum 1.55 s.

### Steps (`bench_steps.py`: a 17-step tour, 7 runs + 1 warm-up in `steps_baseline.json`; 5 + 1 interleaved in `final_tour.json`)

The tour: observe; Skip; Continue as Guest; Text tab; tap a field; `text hello`; hold; Demos; Open List; 3 swipes up/down and a short
fast one; screenshot; back; observe; back. All 17 steps `ok` in all 38 tour runs of every arm (20 of them baseline, warm-ups included).

| step (ms, median (min–max)) | baseline (`steps_baseline.json`, `final_tour.json`) |
|---|---|
| `observe` | 26 (9–44) |
| `screenshot` (PNG to a path, 1080 x 2400) | 947–968 (888–991; one run 2995) |
| `tap` (text or point) | 960–975 (420–1290) |
| `hold` | 1082–1101 (1076–1150) |
| `swipe` (300 ms drag in the list) | 1163 (1126–1584) |
| `text` | 102–140 (84–176) |
| `back` | 798 (790–819) |

(two ranges where `steps_baseline.json` and `final_tour.json` differ; both tables are in `results/` and reproduced with `summarize.py steps`.)
A tap or back step waits for the transition: its wall time is 0.8 to 1.2 s and the app's CPU in it ~0.4 s (the `step` spans of the 3-step runs:
tap 1016 ms wall / 399 ms CPU, tap 991 / 413, screenshot 758 / 652). **An `observe` is 7.7 ms wall and 9.6 ms CPU** (`bench_idle.py`: 101 `observe`
against 1, medians over 5 runs each). 17 steps took 17.1 s wall (16.7–17.4) and 10.6 s CPU (10.1–11.0): 0.62 of a core while exploring.

### Memory (`bench_idle.py`, `bench_steps.py`)

Peak RSS of the app process: 242 MiB after one `observe` (last sample before exit 238), 261 after 101 (254), 309 after the 17-step tour (a
screenshot and layoutlib's renderer add ~60). Peak and settled differ by 2%: the process reaches its size during the start and stays.
Thread count at peak: 13.

### Frames (baseline, from the 5 + 7 tours' `doFrame` and `draw` spans)

| window | frames | over 16.7 ms | max ms | median gap between recorded frames |
|---|---|---|---|---|
| 4 swipes in the list, 5 tours | 2083 | 0 | 9 | 10.0 ms |
| screen changes (tap, back; 8 steps a tour) | 2442 | 32 | 348 | 8.7 ms |

The over-16.7 ones are the first composition of a screen (Compose, interpreted), 6 per tour.

## Part 2: optimization

Each change measured alone against the baseline (interleaved arms, 5 to 9 rounds, a warm-up run kept apart; `results/*.json`).
Not done and why, in the last section.

| change | wall s (median, min–max) | CPU s | verdict |
|---|---|---|---|
| run the kept copy of the APK instead of the original (`opt-copy-only`) | 2.42 → **2.20** (2.00–2.29) | 2.56 → 2.57 | **keep**: `copy` 333 → 113 ms |
| `-Xusejit:false` | 2.41 → **2.02** (1.95–2.16); 2.30 → 1.95; 2.31 → 1.96 | 2.63 → **1.69** | **keep for short runs**; costs CPU in long ones |
| `-Xint` | 2.73 | 2.57 | worse |
| `-Xgc:CMC` | 2.68 | 3.25 | worse |
| `-Xgc:CC`, `-XX:ParallelGCThreads=1 -XX:ConcGCThreads=1`, `-Xms64m/128m/256m`, `MALLOC_ARENA_MAX=1`, any mix of them with the JIT off | 1.93 to 2.05 | 1.58 to 1.69 | no effect beyond the JIT off (one triple measured 1.80 once and 1.97 when repeated: noise) |
| `-XX:BackgroundGC=nothing -Xgc:nonconcurrent` | the VM did not start | | invalid |
| higher JIT thresholds (`-Xjitthreshold`, `-Xjitwarmupthreshold`, `-Xjitosrthreshold`, three settings) | 2.37, 2.46, 2.62 vs 2.32 | 2.68, 2.94, 3.32 vs 2.54 | worse |
| pre-read the runtime, framework and APK into the page cache | cold cache 3.02 → **2.43** | | **keep** (0.78 s, off the critical path) |

Not tried: `-Xverify:none` and the like (they weaken the check of the app's code), a different sandbox (not in use here).

### The ready-to-run folder (`prepare_ready.sh`)

Hard-linked copy of the installed SDK whose `dalvikvm64` is a one-line wrapper adding `-Xusejit:false`, one warm-up run that makes the copy of
the APK, the `.dm` note, the compiled native half and the stubs (the first-run costs above), a second one for the copy's own path, and a
page-cache pre-read. `run.sh` then runs `simee host-app` on the copy. 8.5 s once. Nothing in it skips a check: the runtime still verifies each class, the
copy is simee's own rewrite of the APK, and a changed APK is a different file and is made again.

### Baseline against optimized

`final_start_observe.json`: 9 rounds + 1 warm-up, arms interleaved, all runs `done`. `optimized` = the ready folder run on its copy.

| metric: median (min–max) | baseline | optimized | `opt-copy-only` (the copy alone) |
|---|---|---|---|
| **command to answer, wall s** (one `observe`) | 2.42 (2.18–2.52) | **1.77 (1.71–1.79)** | 2.20 (2.00–2.29) |
| first frame done, ms after the request | 1852 (1769–1925) | 1611 (1561–1647) | 1610 (1588–1776) |
| settled, ms after the request | 2318 (2096–2414) | 1688 (1643–1727) | 2115 (1915–2199) |
| simee `start_ms` | 1462 (1240–1536) | 1056 (1024–1102) | 1472 (1291–1569) |
| CPU s of the app process (children of the server) | 2.56 (2.45–2.89) | **1.65 (1.61–1.68)** | 2.57 (2.50–2.73) |
| CPU ms of simee's own work in the request (spans) | 356 | 131 | 135 |
| peak RSS MiB | 246 (244–248) | **224 (224–225)** | 246 (243–247) |
| `copy` ms | 333 (262–350) | 109 (103–121) | 113 (102–126) |
| steal (10 ms ticks, sum of 9 runs) | 0 | 0 | 2 |

The JIT-off part does **not** draw the first frame sooner (1810 vs 1764 ms in `jit_thresholds.json`); it ends the wait for the app to be
quiet ~350 ms sooner, and runs on less CPU. A 3-step run (`tap Skip`, `tap Continue as Guest`, `screenshot`, 7 rounds,
`final_start_3steps.json`): wall **5.18 → 4.44 s** (4.97–7.04 → 4.33–4.51), CPU 5.27 → 3.87 s, peak RSS 294 → 268 MiB.
Steps over a full 17-step tour (`final_tour.json`, 5 rounds + a warm-up each):

| | baseline | optimized |
|---|---|---|
| whole tour wall s | 17.08 (16.72–17.36) | 17.31 (17.20–17.54) |
| whole tour CPU s | 10.62 (10.11–10.96) | **12.10 (11.95–12.56)** (+14%) |
| peak RSS MiB | 309 (306–315) | 276 (275–277) |
| step ms: observe / screenshot / tap / hold / swipe / text / back | 26 / 947 / 960 / 1082 / 1163 / 110 / 798 | 24 / 997 / 893 / 1227 / 1206 / 74 / 834 |
| frames over 16.7 ms: swipes (of 2083 / 1729) | 0 | 14 (max 24 ms) |
| frames over 16.7 ms: screen changes (of 2442 / 1861) | 32 (max 348 ms) | 88 (max 734 ms) |
| one idle `observe`, wall / CPU (`bench_idle.py`) | 7.7 / 9.6 ms | 17.6 / 18.1 ms |

So the JIT-off arm is faster to start and slower once the interpreter runs hot code: in steady state it costs time (17.6 vs 7.7 ms per
`observe`), steps are no quicker, and the over-budget frames rise. **Use it for runs of up to a handful of steps; not as the default.**
The copy alone has no such cost (its tour is the baseline's: 16.97 s, 10.50 s CPU).

## Part 3: many at once (`bench_parallel.py`, 3-step runs, CLI processes started together, 2 measured waves + a warm-up wave)

| arm | at once | runs | failed | runs/min | one run's wall s (median / max) | sum of app RSS MiB | RSS per run MiB | lowest MemAvailable MiB | CPU busy % | steal % |
|---|---|---|---|---|---|---|---|---|---|---|
| baseline | 1 | 2 | 0 | 12.05 | 5.0 / 5.1 | 290 | 290 | 6951 | 30.9 | 0.0 |
| optimized | 1 | 2 | 0 | 13.26 | 4.5 / 4.6 | 266 | 266 | 6969 | 25.6 | 0.0 |
| baseline | 4 | 8 | 0 | 45.93 | 5.1 / 5.3 | 1158 | 289 | 6662 | 87.1 | 0.0 |
| optimized | 4 | 8 | 0 | 55.13 | 4.3 / 4.4 | 1059 | 265 | 6721 | 85.4 | 0.03 |
| baseline | 8 | 16 | 0 | 54.71 | 8.7 / 8.8 | 2332 | 292 | 6249 | 99.3 | 0.0 |
| optimized | 8 | 16 | 0 | 56.21 | 8.5 / 8.6 | 2046 | 256 | 6340 | 79.6 | 0.0 |
| baseline | 16 | 32 | 0 | 49.85 | 19.1 / 19.2 | 4669 | 292 | 5483 | 97.1 | 0.01 |
| optimized | 16 | 32 | 0 | 73.95 | 12.8 / 13.1 | 4244 | 265 | 5740 | 99.7 | 0.0 |
| baseline | 32 | 64 | 0 | 48.95 | 39.0 / 39.4 | 9427 | 295 | 3838 | 99.9 | 0.0 |
| optimized | 32 | 64 | 0 | 74.55 | 25.4 / 25.8 | 8407 | 263 | 4471 | 99.7 | 0.0 |
| baseline | 48 | 96 | 0 | 49.58 | 57.7 / 58.4 | 14515 | 302 | 1880 | 99.9 | 0.01 |
| optimized | 48 | 96 | 0 | 73.58 | 38.7 / 39.4 | 12254 | 255 | 11149 | 99.8 | 0.01 |

**The limit was the CPU, not memory**: with 4 cores a run of this kind needs 5.3 CPU s (baseline) or 3.9 (optimized) in the app process, plus simee's own 0.36 or 0.13 s, and the machine is full
from about 8 at once; above that each run only takes longer (one run's wall time grows in step with N). The runs per minute stay flat (49
to 55, and 74 for the optimized). Memory per run is 255 to 300 MiB, so ~14.5 GiB at 48 at once; no run failed or was killed at any level, but
`free` showed 8 GiB at level 1 and 16 GiB at level 48 (the VM's memory changed during the run; the lowest MemAvailable in the table is of that moment), so the
memory limit of a fixed 8 GiB machine would be near 25 runs at once and I did not reach it. A first attempt (`results/parallel_attempt1.json`,
levels to 32, 3 waves) reported memory wrongly (its sampler matched the wrong thread name; fixed: it looks at the executable) but its throughput agrees:
48 to 49 (baseline) and 70 (optimized) runs a minute at levels 16 to 32. The sandbox adds work per run that is not in these numbers.

## No dex2oat, so no boot image or compiled app

The hint was to check first. `art-15.0.0-beta2` has `bin/dalvikvm64` only: no `dex2oat`, no compiler library (`ls lib64`: no `libart-compiler`),
and `libart.so` carries the message "Cannot compile bootclasspath because dex2oat for image compilation is disabled". The only boot image is of the
core libraries (`apex/art_boot_images`, 24 MB); the framework and layoutlib classes load from dex, unverified-at-image-time, at each start. So **a boot image of
the framework and an ahead-of-time compiled app are not possible on this path** with this archive; I made none. The system image's own `dex2oat64`
is a bionic binary and does not run on glibc. (The JIT is in `libart.so` and does run: 0.87 s of CPU a start.)

## Not done

- A build of the APK from this repository (no Bazel, no JDK): the CI one was used, and labelled.
- Class preloading, doing it from the app's code, a virtual-time pump or an animation scale: those are in `HostApp.dex` (`app/src/*.kt`), which another
  session is changing, and I have no JDK/D8 to rebuild it. Argued, not measured, below.
- Fonts and layoutlib loading as a separate item: `start.framework`/`native`/`stubs` are 0.5, 7 and 3 ms on later runs, `framework` in the app 28 ms: nothing to win.
- PNG encoding on its own: a `screenshot` step is 0.9 s wall with 0.65 s of CPU (layoutlib draw + sim-png), not separable from the settle wait with these spans.
- The sandbox, anything unsandboxed beyond the Playground, and cold-disk starts (only a dropped page cache).

## The three changes to simee that would help most

1. **Do not read and SHA-256 the whole APK on every run** (`crates/emu-hostart/src/mapped.rs::one`, `sim-api/src/host_app.rs::check`). When the APK is not
   mappable, each run reads it (46 ms) and hashes it (280 ms on a CPU without SHA-NI; the `sha2` crate has no `asm` feature set) to find the copy
   it kept. Key the copy by path, size, inode and times as the `.dm` note already is, and fall back to the hash only when they differ. **Measured: −220 ms
   wall per start (2.42 → 2.20 s, 9%) and 0.22 s less of simee's own CPU (356 → 135 ms per request, from the spans; the app's CPU is unchanged), at no cost anywhere else**: it is the `kept copy` arm; the hint's "once per copy" holds for the
   structure check (`check` is 0.8 ms) but not for this.
2. **A per-run runtime setting, `jit: off | auto`** (a `host_app` parameter, passed to `dalvikvm64` as `-Xusejit:false`), off by default for runs of up to a few steps.
   **Measured: −0.35 s wall and −0.9 s CPU (−36%) per start, 246 → 224 MiB, and +50% runs a minute when the machine is full (49 → 74)**; and the
   limit, also measured: +14% CPU over a 17-step tour and 2.3x the cost of an `observe`, so it must not be the default. The runtime's flags can't be set today
   (`sim_core::host_art::launch` fixes them), which is why this experiment used a wrapper script.
3. **Make a step's waiting cheap: a virtual clock or an animation scale for the app's main loop.** Steps take 0.8 to 1.2 s because the app's animations and the
   120 ms quiet check run in real time, and the app's CPU in them is ~0.4 s (tap: 1016 ms wall / 399 ms CPU; the 8 ms `pump` turns in `Screen.kt` are mostly idle).
   `Services.kt` answers `getCurrentAnimatorScale` with 1; an `animations` parameter (scale 0, or advancing `SystemClock` and the choreographer's frame time by
   the turn instead of sleeping) would cut a tap/back/swipe toward its CPU time, **argued at about 2x per step, not measured** (I could not rebuild `HostApp.dex`).
   For an agent that takes 10 to 50 steps a run this is the largest share of the time, larger than anything at the start.

Next: a **framework boot image and an AOT-compiled app** would need `dex2oat` and its compiler library in the runtime pin (`crates/emu-sdk/src/hostart.rs`):
the Mac numbers in the brief (545 ms without a boot image against 392 ms with one) suggest ~150 ms of this machine's ~355 ms ART start and a share of the 0.19 + 0.19 s of
`bind_application` and `launch_activity`, which I cannot confirm here.

## Bugs and notes for the coordinator (not filed)

- The tab labels wrap inside words on Linux: already #5816. Media playback ends in "Media file not found": #5702's scope.
- `host_app` on Linux, no sandbox: no problem found; every one of the 150 + 450 runs ended `done`.
- **The reading and hashing of the APK on each run** (above) contradicts `docs/host-app.md`'s "Later starts" only if read as "once per APK": the note makes
  the structure check once; the hash is per run. Not a defect, a missed saving.
- The VM's memory (3.9, 8, 16 GiB) changed while the session ran: results that depend on RAM say what was there.
- `-XX:BackgroundGC=nothing -Xgc:nonconcurrent` is rejected by this runtime (exit before `status`); nothing in simee passes it.
- Looks like a security issue: nothing to report.
