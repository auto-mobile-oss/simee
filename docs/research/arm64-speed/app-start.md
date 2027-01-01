# App start and install on simee's own arm64 CPU (#6235)

One lane of the arm64 speed campaign: what an app start and an app install make the guest do. Shared `ubuntu-24.04-arm`
runners, so none of these numbers are publishable; compare only within one job (runners differ by up to 2 times).

## How it is measured

`soft-arm-boot.yml` with `starts=1` runs `scripts/soft-arm-starts.sh` after `boot completed`, in one guest session:

| Part | What it does |
|---|---|
| `early` | cold starts of Messaging and Settings at once after adb answers, with the boot's own work still running |
| `census` | guest properties, dexopt state, disks (read-ahead, page size), CPU time by process over 30 s, pressure, load |
| `trace` | Perfetto (scheduling, binder, page cache, block I/O, atrace `am wm view res dalvik pm`) of Settings' first start, a second cold start, and Messaging's first start; traces are artifacts |
| `filters` | Settings and Messaging under `reset`, `extract`, `verify`, `speed-profile`, `speed`: compile time, the compiled files the process maps, three settled cold starts each |
| `knobs` | framework restarts with zygote settings (USAP pool, JIT thresholds, heap, JIT off, GC), three settled cold starts each; the first and last set are the image's own, to show drift |
| `install` | `adb install -r` and `pm install -r` of Settings' own APK, and the cold starts after |

Starts are labeled `early` (load average still high) or measured after the one-minute load average is under 2.
`boots` entries take `parts` and `knobs` (`a|b|c`, see the script) to choose what runs.

## Results

Measured 2027-01-01, [run 53094439845](https://github.com/auto-mobile-oss/simee/actions/runs/53094439845) of commit
`ddfcf0cbb` (`main` at `3fc2097c6` plus #6499's and this lane's scripts): API 36 `default` arm64 image, 4 vCPUs, 2 GiB,
translator on, native user code off, two jobs on two runners. **Hosted runners are shared, so no number here is publishable,
and only numbers of one job compare**: job B's runner was about twice as slow as job A's. Times are `am start -W`'s
`WaitTime` in ms unless a table says otherwise. Every table is from that run.

- **Job A** (`t-a`) ran every part. **Job B** (`t-b`) ran `census`, `trace` and `install`.
- Both jobs first ran `scripts/soft-arm-apps.sh`, whose last step compiles Settings with `speed`. So Settings was already
  compiled when the `trace` part began, and `filters` left it compiled for `knobs`.
- [Run 53096369893](https://github.com/auto-mobile-oss/simee/actions/runs/53096369893), the pull request's own run, has no app
  start in it: it ran the `boot` and `native` jobs and skipped `android`.

### Short answer

- **A settled cold start of Settings takes about 4.1 s on job A and 8.2 s on job B**, and half of it comes after the
  activity has resumed: the main thread measures and lays out the first frame.
- **Compiling an app with `speed` makes its cold starts slower, not faster.** Settings: about 0.45 s (11 %) slower in every
  settled start on job A, and the first start after compiling 1.2 to 1.7 times as long as an uncompiled one. Why the first one
  is slow is partly known; why the later ones are is not.
- **No zygote or JIT setting beat the drift** between the first and last baseline by the median of its three starts.
- **Half to two thirds of an install is `dex2oat` verifying the app.**

### What the run did not measure

| Missing | Why |
|---|---|
| early starts, while the boot's work still runs | the run's script had no `early` part yet; it was added in `614f87318` |
| every Perfetto trace | SELinux does not let `perfetto` read its config from `/data/local/tmp` (`avc: denied { search }`); it asks for `/data/misc/perfetto-configs` |
| CPU time by process after the boot | `cpu-by-process` failed: `/system/bin/sh: no closing quote` |
| which compiled files a start maps | added to the script after this run |
| `gctype=CC` | this image's runtime aborts with it, below |
| `speed-profile` | no app had a profile, so ART compiled with `verify` instead, below |

### Early against settled

Not measured directly. The nearest thing is the first start after each framework restart in `knobs`, 60 s after the
broadcasts went idle: the guest's vCPUs were still 76 % to 100 % busy in the 30 s windows those starts ran in. Settings, job A:

| Set | first start | second | third | first / third |
|---|---|---|---|---|
| first baseline | 6249 | 5355 | 4649 | 1.34 |
| last baseline | 6874 | 4777 | 4727 | 1.45 |

Over all six sets that started, the first start took 6.2 to 10.4 s and the third 4.2 to 4.7 s. A start right after the
first boot is not in these numbers.

### Compile filters

Job A, three starts for each filter in this order, at `reset` first. "Uncompiled" is `verify`: the code is checked ahead of
time and then interpreted or compiled by the JIT.

| Filter asked for | What ART used | Settings: command, s | Settings: starts | Messaging: command, s | Messaging: starts |
|---|---|---|---|---|---|
| `reset` | the image's own `verify` | 1.1 | 4285, 4049, 4139 | 0.4 | 3655, 3168, 3074 |
| `extract` | `extract`, reported as `verify` (ART calls the name obsolete) | 4.4 | 4433, 4135, 4191 | 3.0 | 3548, 2897, 2967 |
| `verify` | `verify` | 4.5 | 4445, 4150, 4349 | 2.3 | 3392, 3268, 3143 |
| `speed-profile` | `verify`: "there is no valid profile" | 3.8 | 4522, 4028, 4162 | 3.2 | 3211, 3168, 3446 |
| `speed` | `speed` | 53.1 | **5793, 4634, 4586** | 12.1 | 3484, 3342, 3464 |

So this is one comparison, `verify` against `speed`; the first four rows differ only by noise, which is up to 0.3 s between two
settled starts. What `speed` makes is large: 50.0 MB for Settings against 0.8 MB, 10.1 MB for Messaging against 0.1 MB.

### Are apps slower after ahead-of-time compilation?

Yes for Settings, on both runners and with the order reversed. For Messaging the second and third starts are 3342 and 3464
after `speed` against a median of 3155 (2897 to 3446) for the eight before: probably slower, but the ranges overlap.

Settings, in the order it was measured (second and later starts; the first start after compiling is apart):

| Job A | State | starts | first start after compiling |
|---|---|---|---|
| apps part, rounds 2 to 4 | uncompiled | 4112, 4204, 4022 | |
| after `compile -m speed`, `trace` part | `speed` | 4572, 4507 | 5037 |
| `filters`, first four | uncompiled | 4028 to 4349, median 4145 | |
| `filters`, last | `speed` | 4634, 4586 | 5793 |
| after an install | uncompiled | 4353, 4159 | |

| Job B | State | starts | first start after compiling |
|---|---|---|---|
| apps part, rounds 2 to 4 | uncompiled | 8413, 8034, 8185 | |
| after `compile -m speed`, `trace` part | `speed` | 8371, 8526 | 14092 |
| after an install | uncompiled | 7977, 8162 | |

Job A's four compiled starts are each slower than all of its settled uncompiled ones. Job B shows 0.2 to 0.4 s, and one
uncompiled start is as slow as the compiled ones.

**The first start after compiling.** The guest empties the whole instruction cache (`IC IALLU`) again and again around it, and
this build answers each with an empty code cache, so the hot blocks are made again. Whole-cache empties summed over the four
vCPUs, in the 30 s window holding that start: 361 and 92 on job A, 105 on job B. In the windows with Settings' starts under the
other four filters there were none. Job B's 14 s start also waited for TLB shootdowns: 17.4 s summed over its vCPUs in that
window, where the later windows with starts have 0.3 to 1.7 s. Which guest code sends the `IC IALLU` was not looked into.

**The later starts.** Not explained. One possible cause is that a translator pays by the distinct guest code it
meets: the interpreter's handlers are translated once and stay hot, while each compiled method is new code that runs a few
times. But the counters do not show it. By the 30 s windows with starts and no compiling, a compiled start took about 2.2 to 3.0 G
instructions and 3.6 to 4.4 M blocks made, and an uncompiled one 2.6 to 2.9 G and 3.9 to 4.3 M. They could not show it either: 0.45 s of one vCPU is
some 2 % of such a window. A working Perfetto trace of one start of each kind would answer it.

### What a cold start waits on

There is no trace, so this is from the guest's event log and the frame statistics of its first frame (`Davey!`). Settings,
uncompiled, median of rounds 2 to 4 of the apps part, ms after the start was asked for:

| Stage ends at | Job A | Job B |
|---|---|---|
| process started (`am_proc_start`) | 190 | 310 |
| process attached and bound (`am_proc_bound`) | 510 | 980 |
| `Settings.onCreate` done | 1640 | 3030 |
| activity resumed | 2100 | 4110 |
| first frame displayed (`TotalTime`) | 4080 | 8100 |

| Within the first frame, ms | Job A | Job B |
|---|---|---|
| waiting for the main thread | 236 | 406 |
| measure and layout | 967 | 2354 |
| recording the drawing | 78 | 158 |
| issuing the draw commands (RenderThread, then lavapipe) | 243 | 435 |

- **It is the app's main thread that is waited for**, not the disk, the process or the GPU as far as the log shows: after
  those starts the app logs that it skipped 81 to 91 frames because its main thread was busy. The log cannot tell running
  from waiting for the disk or a lock.
- **Starting the process is about an eighth of the start**, which is the most USAP could save.
- **Messaging** (job A) spends it earlier: bound at 760 ms, `onCreate` done at 2180, resumed at 2390, displayed at 3230.
- **On the host**, over the whole apps part (not the starts alone), translated guest code was 19 % of the vCPU threads'
  samples on job A and 24 % on job B. The rest is `emu` around it: `Translator::find` alone is 23 % and 26 %.
  lavapipe's threads were 1.3 % and 0.75 % of all samples, idle time included.

### Zygote and JIT settings

Job A: each set applied, the framework restarted, Settings (still compiled with `speed`) started three times.

| Set | first | second | third | median | third, against both baselines |
|---|---|---|---|---|---|
| first baseline | 6249 | 5355 | 4649 | 5355 | |
| `usap` | 8495 | 5125 | 4244 | 5125 | 0.41 and 0.48 s faster |
| `jit_lo` | 6862 | 4867 | 4480 | 4867 | 0.17 and 0.25 s faster |
| `heap` | 9389 | 4925 | 4604 | 4925 | 0.05 and 0.12 s faster |
| `jit_off` | 10363 | 4865 | 4743 | 4865 | 0.02 to 0.09 s slower |
| `gc_cc` | no start | | | | |
| last baseline | 6874 | 4777 | 4727 | 4777 | |

- **Drift.** The two baselines' medians are 0.58 s apart and every set's median lies between them, so by that measure no
  setting did anything.
- **`usap` is the one worth a second look.** Its third start is faster than both baselines' by more than two settled starts
  differ otherwise (0.3 s), and the time is missing where a pool would save it: the process was bound at 0.53 s, against 0.88
  to 0.99 s in the third start of the later sets. Against it: that is one start, its second start shows nothing, and the apps
  part bound Settings in 0.49 to 0.57 s with no pool. The zygote's log confirms the pool was on.
- **`jit_lo`** only lowered the JIT threshold to 200. The warm-up threshold never reached the runtime's options, so that
  property name does nothing on this image.
- **`jit_lo` and `jit_off` had little to act on**: Settings' own code was compiled ahead of time.
- **`gc_cc` breaks the guest**: every zygote aborts with `Check failed: foreground_collector_type_ == kCollectorTypeCMC`. It
  cost the run 18 minutes.

### Installs

Settings' own APK (80.2 MB) installed over itself, seconds, one install each:

| | Job A | of which `dex2oat` | Job B | of which `dex2oat` |
|---|---|---|---|---|
| `adb install -r` | 10.9 | 5.6 | 19.9 | 11.4 |
| `pm install -r`, file in the guest | 11.4 | 6.5 | 19.7 | 11.5 |
| the same, `--skip-verification` | 10.9 | 6.7 | 19.8 | 11.9 |
| the same, `-d --install-reason 0` | 10.7 | 6.9 | 17.6 | 11.6 |

- `dex2oat` verifies the app (`speed-profile` was asked for, and without a profile becomes `verify`): 51 % to 65 % of the install
  on job A and 57 % to 66 % on job B. Sending the APK over `adb` costs nothing that shows.
- Starts after the install: 4733, 4353, 4159 on job A and 7996, 7977, 8162 on job B, the same as the image's own copy once
  the first is past.

## What to change next

Ranked by what a user would gain. "Measured" names where; the rest are bounds from the tables above.

1. **Keep translated blocks across `IC IALLU`, and make finding a block cheap** (#6537, open). Measured in its own run
   53115063289: median cold start of nine apps 14 % and 11 % shorter on two runners. It should also remove what is known of the
   slow first start after compiling; measure that again with it.
2. **Stop emptying the TLB and jump caches at each address-space switch** (#6547 for the jump caches, #6475 for KPTI). Booting with
   `kpti=0` took about 10 % off cold starts, on an older build ([measured](../arm64-translator.md#without-kpti)).
3. **Install without `dex2oat`** (`pm.dexopt.install=skip`, or what `install-fast` already uses): at most 5.6 to 6.9 s of an 11 s
   install, for an 80 MB app. Not measured: the setting itself, and what the first starts of an unverified app then cost.
4. **Do not compile apps with `speed` on this CPU.** Nothing to gain for a default guest, which does not; a tool or a
   script that compiles "to warm up" loses 53 s here, 0.45 s on each start of Settings and more on the first.
5. **USAP pool**: at most 0.4 s of a 4.1 s start (10 %), and maybe nothing. Needs at least ten starts with and without, alternating.
6. **The first frame's draw commands**: 0.24 of 4.1 s on job A. The lavapipe lane's gains reach a cold start only through this.

JIT thresholds, heap sizes and turning the JIT off showed no gain here and are not worth a default.

The next run needs these fixes to `scripts/soft-arm-starts.sh` first, none of which is made here: put the Perfetto config in
`/data/misc/perfetto-configs`; repair the quoting of `cpu-by-process`; drop `gc_cc` from the default sets; reset Settings to
`verify` before `trace` and `knobs`; give the app a profile before `speed-profile`, or leave that filter out; and
alternate the filters and the sets in place of running each once.
