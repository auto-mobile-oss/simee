# Cloud agent VMs as simee hosts (no KVM, no GPU)

Research for [#454](https://github.com/auto-mobile-oss/simee/issues/454), part of the benchmark epic
[#456](https://github.com/auto-mobile-oss/simee/issues/456): agents run simee inside cloud VMs (Hive workers,
Claude cloud sessions). Such a VM has no `/dev/kvm` and no GPU, so Android runs in software mode
(QEMU's TCG with emu's devices and a software Vulkan renderer). This page says what one of those
hosts is, what simee measured there, how noisy it was, and what it is good for.

Two scripts produce everything below, and `scripts/bench/encode-linux.sh` the encoder numbers;
`scripts/bench/cloud-host.sh` runs all three as one command. Nothing here was typed from memory.

- `scripts/bench/host-profile.sh` writes the host fingerprint as one JSON object. Its first fields
  are the host record itself, taken from `scripts/bench/summarize.py host` (the record every
  benchmark writes, with `thermal` and `power` from `quiet.sh`: [#468](https://github.com/auto-mobile-oss/simee/pull/468)),
  not a copy of it. It adds the kernel, CPU flags, disk (size, free, filesystem, device, the
  kernel's rotational flag), whether a VM can actually be made on `/dev/kvm`, render nodes and
  Vulkan ICDs (`vulkaninfo --summary` when installed), the cgroup CPU and memory limits (the
  tightest of the process's cgroup and its parents, v2 and v1), steal from `/proc/stat` (since boot
  and over a window), the container backend's prerequisites (#210) and the CI the host is. What a
  host can't report is `null`. It reads only. `scripts/bench/test-soft-host.sh` checks that its JSON
  holds every field of the record with the same values.
- `scripts/bench/soft-host.sh` builds, boots and measures: see its header. It passes the shared
  quiet-host gate once at the start, again before each later build round, before QEMU's build and
  before every round of boots, and exits 4 when the host stays busy (`BENCH_QUIET_WAIT`, 300 s).
  `--no-quiet-gate` runs anyway with a warning, for numbers that are not published. It refuses a
  protected or odd console port (`--port`) before measuring. The full runs below were taken before
  #468 merged, with a load check of its own (1-minute load below 0.5 per CPU) that is gone now; a
  smoke run on the rebased tree passed the shared gate (a host record with `thermal: unavailable`,
  no sensors in a VM), and the old check's refusal was tried by loading all 4 CPUs (load 7.7). The
  shared gate's refusal on this script was not re-run. The host profile is written at the start
  and the end of every run beside the results.

## The host measured: a Hive worker VM

One VM, 2026-11-28, simee at 9f53227. Nothing else ran on it while the benchmark did (the agent
that started the runs waited for them).

| | |
| --- | --- |
| VM | Firecracker guest on KVM (`systemd-detect-virt`: `kvm`), Ubuntu 22.04, kernel 6.1.189 |
| CPU | 4 vCPUs of an Intel Xeon at 2.4 GHz (`hypervisor`, `sse4_2`, `avx2`, `avx512f`; no `vmx`/`svm`: no nesting) |
| Memory | 3.8 GiB, no swap; the cgroup's memory limit is 3.47 GiB (an ancestor's `memory.max`; the session's own is `max`), no CPU quota |
| Disk | 10.5 GB virtio-blk `vda`, ext4, 4.2 GB free at the start; the kernel reports `rotational=1` for it, so don't read the flag as a spinning disk |
| `/dev/kvm` | absent |
| GPU | no render node, no PCI GPU, no Vulkan ICD directory, no `vulkaninfo`: software rendering only (the SDK renderer brings SwiftShader) |
| Container backend (#210) | cgroup v2, overlayfs and user namespaces present; no binderfs and no `/dev/binder*` |
| Steal | 0.01% of CPU time over the whole benchmark; 0.0% in every 2 to 5 s window |
| Network | the system image (1.7 GB on disk) and platform-tools came down in 82 s, with no credentials |

The same fingerprint of a GitHub-hosted `ubuntu-latest` runner is not here (see Not measured); a
Claude Code cloud session's is in the next section.

Compared with the host `docs/research/software-mode-profile.md` profiled the day before (also a
Firecracker VM, 4 vCPUs at 2.2 GHz, but 7.8 GiB and a 9.8 GB disk): half the memory. That
matters below.

## Results

Dependencies were fetched first and are not timed. The commands and the order of the runs are in
"Method". Values are the median of 3 rounds with the rounds in parentheses, unless a row says
"one run".

| Measure | Result | Rounds |
| --- | --- | --- |
| Cold `cargo build --release -p simee-emu`, wall | 46.1 s | 38.4, 48.5, 46.1 |
| The same, CPU time | 167.5 s | 138.7, 177.1, 167.5 |
| Then `-p simee` (the CLI) on top, wall | 122.3 s | 87.4, 122.3, 138.2 |
| Rebuild of `emu` after touching `apps/emu/src/main.rs` | 1.1 s | 1.1, 1.0, 2.1 |
| QEMU 11.1.3 from its tarball (`make -j4`), wall / CPU | 596.8 s / 2090 s | one run |
| System image and platform-tools download | 82.1 s | one run |
| Cold boot (new userdata) to `sys.boot_completed` | 969 s | 907, 1178, 969 |
| Warm boot, launch until adb lists the device | 117.6 s | 100.0, 117.6, 146.3 |
| Warm boot to `sys.boot_completed` | 374.5 s | 289.0, 374.5, 717.9 |
| Peak RSS of emu and QEMU, cold / warm boot | 2310 MB / 2175 MB | 2350, 2310, 2282 / 2175, 2154, 2242 |
| Host CPU 60 to 120 s after the warm boot | 3.79 cores | 3.79, 3.85, 2.05 |
| Host CPU 240 to 300 s after the warm boot | 3.85 cores | 3.87, 3.85, 3.84 |
| RSS 300 s after the warm boot | 2351 MB | 2397, 2351, 2232 |
| `simee` tap (the API's 60 ms hold) | 60.9 ms | 60.9, 60.9, 61.0 |
| `simee` screenshot, base64 in the reply / to a file | 35.4 ms / 21.8 ms | 35.4, 44.2, 22.4 / 21.8, 33.7, 18.3 |
| `simee` tap then screenshot (one automation step) | 89.4 ms | 92.2, 89.4, 86.1 |
| `adb exec-out screencap -p` | 9.9 s | 11.7, 9.9, 9.3 |
| Steal during the warm boots, and over the whole run | 0.01% | |

The guest was a 720x1280 phone, API 36 `default` x86_64, 4 vCPUs and 1536 MB, booted with
`emu -avd -accel off -no-window -no-audio`. The 20-call medians come from
`scripts/ios-step-bench.py` over one `simee serve` connection.

### How noisy it was

- **Steal says nothing.** It was 0.01% throughout, yet the warm boot took 289 to 718 s and the cold
  boot 907 to 1178 s. A Firecracker guest sees none of the contention on the machine below it, so
  steal can show a noisy neighbor and cannot rule one out. The spread is real and its cause is
  not measured.
- **Builds vary by 26% in wall time and 28% in CPU time** (38.4 to 48.5 s wall, 138.7 to 177.1 s
  CPU). CPU time is the figure that load inside the VM doesn't inflate, so the CPU itself ran at
  different speeds from one build to the next. The `simee` CLI on top grew from 87 to 138 s over the
  three rounds, a trend a quiet host shouldn't show.
- **Boots are the noisiest row**: the slowest warm boot is 2.5x the fastest. Three rounds do not
  pin a boot time here. Treat 374 s as "between 5 and 12 minutes".
- **The gate passed with a load of 1.66** at the start of the boot rounds (the limit is 2.0 for 4
  CPUs), because the renderer's unpack had just run. The boots' own load is 4 by construction
  (QEMU's translator threads fill the CPUs), so the gate only judges the host before a round.
- **Memory was tight**: during the second cold boot, `free -m` showed 881 MB available of 3.9 GB
  with 1.5 GB of it the guest's RAM (shared memory), and no swap. The research host with twice the
  memory booted warm in 172.6 s and idled at 0.58 cores
  (`docs/research/software-mode-profile.md`, section 2); here it was 374.5 s and 3.85. The image's
  1.9 GB `system.img` is read through the page cache, so pressure on it is a candidate cause of
  both the slowdown and the spread. It was not tested, for example with a larger VM or a smaller
  guest, so it stays a candidate.
- **Idle never came.** 3.85 cores 4 to 5 minutes after boot means the guest was still busy in
  every round (the first round's 60 to 120 s window sat at 3.79 and the third's at 2.05); the
  published software-mode idle is 0.58 to 0.75 cores. A 300 s window did not reach it, so the
  idle row is "not reached within 5 minutes", not a measured idle.

## The host measured: a Claude Code cloud session

The session that ran `scripts/bench/cloud-host.sh`, 2026-11-30, twice: 3 rounds at simee f9a5f75
(21:26 to 22:11 UTC) and 5 rounds at f79ff0c (22:11 to 23:18; the commit that adds the script, no
other change). The agent started each run as one background command and did nothing else in the
VM until it exited. The quiet gate passed before every phase; the 1-minute load was 0.21 to 0.95 at
the ends of the runs.

| | |
| --- | --- |
| VM | kernel 6.18.44-fc-v880; `systemd-detect-virt` says `docker`: the session is a container on that kernel. Ubuntu 24.04.5 |
| CPU | 4 vCPUs of an Intel Xeon at 2.3 GHz (`hypervisor`, `sse4_2`, `avx2`, `avx512f`; no `vmx`/`svm`) |
| Memory | 15.7 GB, no swap; the cgroup (v1) memory limit is 13.35 GB, no CPU quota |
| Disk | 270.6 GB virtio-blk `vda`, ext4, 64.3 GB free at the start (`rotational=1` again) |
| `/dev/kvm` | absent |
| GPU | no render node, no PCI GPU, no Vulkan ICD: software rendering only |
| Container backend (#210) | overlayfs, user namespaces and memfd present; cgroup v1, no binderfs, no `/dev/binder*`: the backend can't run |
| Steal | 0.24 to 0.39% of CPU time over a run; up to 0.57% during a warm boot |
| Network (single downloads, ungated, **not publishable**) | the pinned QEMU 11.1.3 tarball (141.8 MB, SHA-256 matched): 4.19 s (33.9 MB/s), then 1.51 s (93.6 MB/s); image and platform-tools in 23.0 s. Outbound HTTPS goes through the session's proxy |
| Session | 1 h 51 min of benchmarks, not stopped. The VM's uptime was 181 s when the first run began, though the session had been working for several minutes: uptime is not the session's age here |

Software-mode results, the 5-round run (the 3-round run's medians are in parentheses after the
rounds). Image API 36 `default` x86_64, 720x1280@320, 4 vCPUs and 1536 MB, `emu -avd -accel off`,
a new AVD each round.

| Measure | Median | Rounds |
| --- | --- | --- |
| Cold `cargo build --release -p simee-emu`, wall / CPU | 33.1 s / 122.0 s | 33.1, 33.2, 33.0, 33.2, 32.5 (34.0 / 124.0) |
| Then `-p simee` on top, wall | 68.7 s | 69.9, 68.7, 68.4, 68.4, 71.3 (69.7) |
| Rebuild of `emu` after touching `main.rs` | 0.3 s | 0.3, 0.3, 0.5, 0.3, 0.4 (0.4) |
| QEMU 11.1.3 from its tarball, wall / CPU | 138.7 s / 420.3 s | one run (the first) |
| Cold boot (new userdata) to `sys.boot_completed` | 147.7 s | 147.9, 147.2, 143.7, 147.7, 154.5 (153.3) |
| Peak RSS of emu and QEMU, cold / warm | 2765 / 2567 MB | (2765 / 2570) |
| Warm boot, launch until adb lists the device | 28.7 s | 26.1, 28.7, 30.8, 29.5, 28.4 (29.8) |
| Warm boot to `sys.boot_completed` | 73.4 s | 73.4, 70.5, 77.6, 72.0, 81.5 (79.4) |
| Host CPU 60 to 120 s after the warm boot | 1.37 cores | 0.74, 1.48, 1.10, 1.37, 1.50 (1.77) |
| Host CPU 240 to 300 s after the warm boot | 0.22 cores | 0.25, 0.21, 0.22, 0.29, 0.21 (0.28) |
| RSS 300 s after the warm boot | 2872 MB | (2902) |
| `simee` tap (the API's 60 ms hold) | 60.5 ms | 60.4, 60.8, 60.7, 60.5, 60.4 (60.6) |
| `simee` screenshot, base64 / to a file | 6.5 / 4.5 ms | 12.1, 2.4, 8.1, 6.3, 6.5 / 8.2, 2.3, 3.7, 4.5, 5.4 (9.0 / 8.1) |
| `simee` tap then screenshot | 63.5 ms | 69.0, 63.4, 63.5, 64.4, 63.2 (66.3) |
| `adb exec-out screencap -p` | 1.9 s | 2.6, 1.9, 1.7, 3.5, 1.9 (2.5) |

The encoder `stream_start` uses on Linux (OpenH264 with x86 assembly, `encode-linux.sh`, synthetic
app drawer, 10 s per run), medians of the 5 rounds: a 1080x2400 phone screen capped at 1280 encodes
at 30.0 fps with a p50 latency of 11.4 ms and 38.5% of a core for a 30 fps cap, and at 59.5 fps,
9.1 ms and 56.1% for 60 fps; uncapped at full size, 60 fps is out of reach on one core (41.5 fps
at 97.2% of a core). The full table is in the run's `summary.md`.

### Why none of it is publishable

`summarize.py check` refused both soft-host results and both encode results. Over budget in the
5-round soft-host result: `adb exec-out screencap` (IQR/p50 0.40), `simee screenshot` base64 and
file (0.28, 0.38: a median of 2 to 12 ms moves by milliseconds), the 0.3 s rebuild (0.33: one round
at 0.5 s), steal during the boot (0.29) and the first idle window (0.28); in the 3-round result only
the screencap (0.36). The encode results had 5 and 2 of 72 measures over their 0.10 budgets,
all at full size or the color conversion. The boots, builds, RSS, settled idle and tap were inside
their budgets in both runs.

Read from these unpublishable runs, on different days and builds, the Claude session looks like a
much better software-mode host than the Hive worker: a warm boot in about 75 s instead of 5 to 12
minutes, a cold boot in 2.5 minutes instead of 16, and an idle device at 0.22 cores 4 to 5 minutes
after boot where the Hive worker never went idle. Its 15.7 GB against
3.8 GiB is the obvious candidate cause (the Hive section names memory pressure as one), not tested.

## Building and testing the workspace on a Hive worker VM (2026-12-04)

The edit, build, test loop an agent runs on such a VM, measured by `scripts/bench/cargo-host.sh`
(simee at c8260143, Rust 1.99.1 from `rust-toolchain.toml`, dependencies already fetched). It runs under
the quiet-host gate with the agent idle, 3 rounds, each in an empty target directory:

```bash
scripts/bench/cargo-host.sh --rounds 3      # then: python3 -I scripts/bench/summarize.py check <result.json>
```

| Measure (median of 3, the rounds in brackets) | Wall s | CPU s |
| --- | --- | --- |
| Cold build, `cargo test --no-run` | 178.6 (181.2, 177.6, 178.6) | 630.4 (630.4, 637.7, 616.6) |
| Warm incremental: the same after touching `sim-core`'s `lib.rs` | 95.5 (104.0, 93.5, 95.5) | 134.7 (131.3, 135.1, 134.7) |
| Warm test run, `cargo test` (the unit tests; no device or hypervisor) | 172.8 (171.1, 172.9, 172.8) | 269.1 (269.1, 271.3, 269.1) |

`summarize.py check` calls this result publishable (gate passed, 3 rounds, no measure over its noise
budget). The VM: 4 vCPUs of an Intel Xeon at 2.2 GHz, Ubuntu 22.04, kernel 6.1.189, no `/dev/kvm`, no
render node or Vulkan ICD (software rendering only), no binderfs (the container backend can't run),
steal 0.01% since boot and 0.0% in the window. The workspace's tests need no GPU or hypervisor, so they run here.

- **The VM was resized between two runs on the same day.** The first run of the script started on
  3.8 GiB of memory and a 9.8 GB disk (what the 2026-11-28 section above describes); the run in
  the table started 25 minutes later on 7.8 GiB and a 21 GB disk (`mem_gb` 7.8 in its host record, cgroup
  limit 7.45 GB), with the same 4 vCPUs. That first run's medians were close (cold build 181.9 s wall, 628.8 CPU s;
  incremental 91.1 s; test run 172.2 s), but it also timed a no-change rebuild, which at 0.5 s is
  below the gate's resolution (IQR/p50 0.60 against a 0.15 budget), so `check` refused it, and the
  script no longer records it. The table is the second run only; build time did not depend on the
  memory it was given here.
- **The incremental rebuild is not the 3 to 5 s that [benchmarks.md](../benchmarks.md#build-times-local)
  measured on Apple silicon.** Touching `sim-core`'s `lib.rs` rebuilds its dependents and relinks every test
  binary, 95 s here. That is a different machine, OS and rebuild (the Apple-silicon rows
  are one-line edits), so none of it says which differences matter; no cause was investigated.
- A 4.9 GB-free disk (the 9.8 GB layout) held one target directory of this build; the script deletes it after each round.
- The cold build takes 3 minutes of an agent's session and its test run another 3. A session that
  starts from a clean checkout pays both before its first result.

## What simee on such a host is good for

- **Builds: yes.** A cold release build of `emu` is 46 s, and the rebuild after a source change
  1 s, on 4 vCPUs. The workspace's unit and integration tests, the API, CLI and MCP servers were
  not run on this VM, so their time and whether they pass here are untested; none of them needs a
  device or a guest (AGENTS.md), which is why a no-KVM host should suit them.
- **Provisioning: yes.** Images and platform-tools download without credentials in about a minute
  and a half; QEMU 11.1 has to be built from source on Ubuntu 22.04 (10 minutes here, 4 GB of disk
  while building), because the distribution's 6.2 is too old.
- **A booted device for scripted checks: possible, slowly.** A warm boot is 5 to 12 minutes and a
  cold one 15 to 20. Once up, simee's own calls are fast (screenshot 22 to 35 ms, tap 61 ms), because
  they talk to emu's display socket and not to the slow guest; `adb screencap`, which runs inside
  the guest, takes about 10 s. So a job that boots once and drives the device through simee works;
  one that boots per test does not.
- **Interactive devices: no.** The guest keeps all 4 CPUs busy after boot, leaving nothing for the
  agent's own work on a 4-vCPU VM, and the launcher draws at about 7 frames a second on the
  4-vCPU host `docs/benchmarks.md` measured (not re-measured here). Without KVM this is a CI host, not a desktop.
- **Disk and memory are the limits of this VM.** 10.5 GB is not enough for the workspace's release
  build, QEMU's build and the image together: the run needed two invocations (below). With 3.8 GiB
  the guest competes with the page cache.

## A Hive worker VM with 16 GB: boot, drive, build, iterate (2026-12-18)

This section is newer than the conclusions above it; its verdict below is for the 16 GB host, and the
"What simee on such a host is good for" list after it is for the 3.8 GiB one.

The owner's question: can someone do modern Android development inside a Hive worker with simee
(a Kotlin and Compose app, built with Gradle, run on `emu`, driven and seen, then iterated)? The
2026-11-28 Hive row above had 3.8 GiB; this run asked Hive for 16 GB first
(`grow_own_session_memory`, 4096 MiB plus 12288 MiB hot-plugged) and looks at whether memory
was what made that host slow. The comparison is confounded (below), so it can only suggest an answer. simee at aa983a06 (main), `emu -accel off`, no Hive emulator farm and no
hive-android tools. Everything below ran on the one VM, in this order, with the agent idle during
the two `cloud-host.sh` runs.

| Fingerprint (`scripts/bench/host-profile.sh`) | Hive worker, 16 GB (this run) | Hive worker, 3.8 GiB (2026-11-28) |
| --- | --- | --- |
| CPU | 4 vCPUs, Intel Xeon at 2.20 GHz (`avx512f`; no `vmx`/`svm`) | 4 vCPUs, Xeon at 2.4 GHz |
| VM | `kvm` guest, Ubuntu 22.04, kernel 6.1.189 | Firecracker guest, the same OS and kernel |
| Memory | 15.8 GB, no swap; cgroup limit 15.05 GB (`free` 16227 MiB) | 3.8 GiB; cgroup limit 3.47 GiB |
| Disk | 52.8 GB ext4 on `vda`, 39.1 GB free | 10.5 GB, 4.2 GB free |
| `/dev/kvm`, GPU | absent; software rendering only | the same |
| Steal | 0.025% since boot, 0.01% over the runs | 0.01% |
| Network | QEMU's 141.8 MB tarball in 0.56 s (one ungated download); image and platform-tools 17.7 s | image and platform-tools 82.1 s |

### 1. Boot and the cost of a booted guest

`scripts/bench/cloud-host.sh --kind hive-16gb --rounds 3 --skip-encode` ran first. Its QEMU step
failed (Ninja and the other build dependencies were missing, and the script exited 0: [#4388](https://github.com/auto-mobile-oss/simee/issues/4388)), so it gave
the build rows only. The run's result files and host record were on the worker's VM, which is gone, so
nothing shows that `summarize.py check` passed: its build rows are in docs/benchmarks-pending.md as a
single run, not in docs/benchmarks.md. I installed the dependencies and
ran `cloud-host.sh --kind hive-16gb-boot --rounds 3 --skip-encode -- --skip-build --emu ... --simee ... --build-qemu` on binaries built in the
checkout for the boot rows. Its check **refused** it (one measure, the base64
screenshot, at IQR/p50 0.22 over its 0.15 budget), so the boot rows are not in docs/benchmarks.md; they
are in docs/benchmarks-pending.md with the numbers here. Medians of 3 rounds, the rounds in
parentheses; the guest was an API 36 `default` x86_64 phone, 4 vCPUs and 1536 MB, its AVD created at 720x1280. The display it actually booted was not read from `emu.log`; headless `emu -avd` has defaulted to the software-lite profile (540x960, 30 Hz, #1655) since the 3.8 GiB run, and the run's own frame monitor read `vsync_hz` 30, which fits that profile.

| Measure | 16 GB (this run) | 3.8 GiB, 2026-11-28 |
| --- | --- | --- |
| Cold `cargo build --release -p simee-emu`, wall / CPU | 158.3 s (158.6, 158.3, 157.9) / 600.8 s | 46.1 s / 167.5 s, at simee 9f53227: a different tree, not comparable |
| Then `-p simee` on top, wall | 393 s (393, 389.8, 393.5) | 122.3 s, the same caveat |
| Rebuild of `emu` after touching `main.rs` | 1.5 s (1.5, 1.5, 1.3) | 1.1 s |
| QEMU 11.1.3 from source, wall / CPU | 206.1 s / 652.8 s, one run | 596.8 s / 2090 s, one run |
| Cold boot (new userdata) to `sys.boot_completed` | 348.6 s (348.6, 365.7, 321.4) | 969 s |
| Warm boot, launch until adb lists the device | 60.7 s (62.6, 60.7, 56.1) | 117.6 s |
| Warm boot to `sys.boot_completed` | 146.0 s (147.3, 146.0, 134.8) | 374.5 s (289 to 718) |
| Peak RSS of emu and QEMU, cold / warm boot | 2785 MB / 2561 MB | 2310 MB / 2175 MB |
| Host CPU 60 to 120 s after the warm boot | 3.80 cores (3.80, 3.79, 3.82) | 3.79 cores |
| Host CPU 240 to 300 s after the warm boot | 0.61 cores (0.63, 0.61, 0.54) | 3.85 cores |
| RSS 300 s after the warm boot | 2885 MB (2900, 2885, 2866) | 2351 MB |
| `simee` tap, median | 8.9 ms (9.0, 8.9, 8.9) | 60.9 ms (that date's 60 ms hold) |
| `simee` screenshot to a file / base64 | 12.1 ms (12.1, 12.4, 9.5) / 15.0 ms (20.3, 15.0, 13.7), noisy | 21.8 ms / 35.4 ms |
| `simee` tap then screenshot (file) | 22.0 ms (23.3, 21.3, 22.0) | 89.4 ms |
| `adb exec-out screencap -p` | 2.82 s (2.82, 3.53, 2.79) | 9.9 s |

Consistent with the memory hypothesis, not a confirmation of it: the boot run was refused by `check`,
and more than memory changed between the two runs. The 3.8 GiB run used the 720x1280 display at 60 Hz;
headless mode has defaulted to software-lite (540x960, 30 Hz, #1655) since, and this run read
`vsync_hz` 30. The CPU is 2.2 GHz here against 2.4 GHz, and the tree changed (9f53227 to aa983a06).
A smaller, slower display alone could make the guest cheaper to boot and quieter after it. With
that caveat, the warm boot is 2.6 times faster than on 3.8 GiB, the cold
boot 2.8 times, and **the guest goes quiet**: the 3.8 GiB host's four cores stayed at 3.85 five
minutes after boot, this one settles to 0.6 cores (the first two minutes are still 3.8 cores of
launcher, package scans and dex compilation). It is not idle: `simee settle` on the device I booted for the next sections did not
settle in 600 s (44% of a core in the foreground, [#4389](https://github.com/auto-mobile-oss/simee/issues/4389)). The
build rows say nothing about memory; the tree, not the VM, changed between the two dates. Only a re-run on both hosts at the same tree and display profile would separate memory from the rest. Steal was
0.01% again, so noise here is the guest's own.

### 2. Driving the device

One booted device, `dev36` (API 36 `default` x86_64, AVD at 720x1280, 3072 MB guest, 4 vCPUs; the
`default` image is AOSP's, with Phone, Messaging, Gallery, Camera, Settings, Contacts, Clock, Files
and no Chrome or Play), booted by hand: **311 s to `sys.boot_completed`**, with the SDK packages
being provisioned during the first minute (one cold boot, not a gated number). The screen showed "Phone is starting..." for a while
after that. Every call went through `simee serve` with the CLI as the client, as an agent
would. `observe` is the accessibility read of docs/observe.md; its first call took 7.6 s, because
it starts the UI reader in the guest (an earlier call, while the guest was still starting, failed at
20 s: [#4389](https://github.com/auto-mobile-oss/simee/issues/4389)), then 0.38 s. One run of each step, not medians. (The run kept a screenshot of each step; they are not in the repository.)

| Step | simee call | Screen changed (poll `observe` for a label) | Screenshot call | What the screen showed |
| --- | --- | --- | --- | --- |
| Home screen | `screenshot` | | 69 ms | The launcher with Phone, Messaging, Gallery, Camera |
| App drawer | `swipe` 332 ms | 1.7 s | 31 ms | The app drawer; `observe` names all 12 apps with centers |
| Settings, first launch | `tap` 25 ms | over 10 s (up within about 15 s) | 35 ms | The Settings main page; `observe` read over 30 labels, off-screen rows included |
| Settings, into Network & internet | `tap` 20 ms | 6.0 s | 15 ms | Network & internet page |
| Settings, back | `button back` 25 ms | 4.5 s | 40 ms | Settings main page |
| Home | `button home` 24 ms | 3.5 s | 38 ms | the launcher |
| Contacts, first launch | `tap` 21 ms | a notification-permission dialog first; `observe` found its two buttons | 57 ms | the permission dialog over Contacts |
| Contacts, form | `tap` 22 ms | the create form, after an account prompt | 42 ms | the create-contact form |
| Contacts, type a name | `tap` 24 ms, `type` 81 ms | immediate | 28 ms | Typing the number into the wrong field cost a retry (my tap landed on the type dropdown) |
| Contacts, save | `tap` 22 ms | 6.0 s | 18 ms | Ada Lovelace, (555) 123-4567 |
| Clock | `launch` 7.5 s | 9.6 s | 43 ms | the Clock app |
| Files | `launch` 6.8 s | 8.8 s | 39 ms | the Files app |
| Notification shade | `swipe` 327 ms | up on the next read | 51 ms | The shade; `observe` read its tiles and two notifications |

Four of my polls waited out their 90 s cap because I looked for a label the screen did not have
(for example "Create contact" where the app says "Create new contact"); the screen had changed in
seconds each time, and I read it with one `observe`. Those four are not step times. `observe` found
the labeled elements in every app tried; I did not check unlabeled ones such as icons.
The pattern: **the call returns in 20 to 80 ms and the guest takes 2 to 10 s to show the result**
(launches of an app not yet in memory 7 to 17 s). A person looking at it would find it slow; an agent that
polls `observe` finds it workable, at about 0.4 s a read.

### 3. The dev loop

- **JDK and SDK.** `emu -provision 36` (the boot run) installed platform-tools, the `default` x86_64
  image and the renderer. `emu -provision-package build-tools;36.0.0` and `platforms;android-36`
  installed in 1.6 s and 2.2 s, with no Java and no `sdkmanager`. The JDK is not covered by simee's
  provisioning: `apt-get install openjdk-17-jdk-headless` took 14.7 s. Gradle 8.14.3 came from its
  distribution zip (1 s). So simee covers the SDK; the JDK and Gradle are one apt line and one download.
- **The app.** A scratch Gradle project outside the repo, AGP 8.11.1, Kotlin 2.2.0, Compose BOM
  2025.06.01, Material 3, compileSdk 36: a list of 30 notes and a detail screen with a Back button,
  one activity, and one Compose instrumented test that opens a note and goes back. The Gradle daemon had
  `-Xmx3g`.  is the list and  a detail.
- **Cold `assembleDebug`.** 2 min 15 s (BUILD SUCCESSFUL) with Gradle's user home deleted first (one
  directory raced the stopping daemon, so a few cached files may have been left) and a new daemon,
  the emulator booted and idle beside it. An earlier attempt failed after 2 min 12 s at
  `compileDebugKotlin` on a Java/Kotlin JVM-target mismatch (my build file, fixed with
  `compileOptions` Java 17); it is not counted.
- **Install, launch, look.** APK 9.3 MB. `adb install` 2.7 s; `simee install` 3.8 s the first time (the
  app had been uninstalled), and 6.1 to 7.2 s in the loop below against adb's 2.2 to 2.7 s
  ([#4387](https://github.com/auto-mobile-oss/simee/issues/4387)). The first launch of the app took 16.8 s through `simee launch`, 18.6 s until `observe` showed "Notes".
- **Edit loop, 3 rounds.** A one-line text change ("Notes" to "Notes v1", "v2", "v3"), then the
  incremental `assembleDebug` on the warm daemon, `simee install`, `adb install -r` of the same APK,
  `simee launch`, and polling `observe` for the new text:

| Step | Round 1 | Round 2 | Round 3 | Median |
| --- | --- | --- | --- | --- |
| Incremental `assembleDebug` | 5.2 s | 4.6 s | 4.4 s | 4.6 s |
| `simee install` | 7.2 s | 6.1 s | 6.8 s | 6.8 s |
| `adb install -r` | 2.7 s | 2.2 s | 2.4 s | 2.4 s |
| `simee launch` returns | 14.5 s | 14.8 s | 15.1 s | 14.8 s |
| Launch until the new text is on screen | 16.1 s | 16.9 s | 16.6 s | 16.6 s |
| Edit to seen on screen (build, `simee install`, launch) | 28.5 s | 27.6 s | 27.8 s | 27.8 s |

After round 3 the list's headline read "Notes v3" on screen.
The last row is the sum of three medians per round, not a separate stopwatch; with `adb install` it
is about 4 s shorter.
- **Instrumented test.** `connectedDebugAndroidTest` (one Compose test: open a note, check its body,
  press Back) passed, `BUILD SUCCESSFUL` in 1 min 25 s including the build of the test APK, after
  `simee observe-stop` released UiAutomation. One run. No AutoMobile plan was run.
- **Memory with Gradle and the guest together** (`free -m` every 5 s from the cold build to the test
  run): at most 5594 MiB used and at least 6767 MiB available, 1 min load at most 5.1 on 4 vCPUs. At
  the end, QEMU held 4.4 GB resident (3 GB of it shared guest RAM), the Gradle daemon 2.2 GB, the Kotlin
  daemon 1.0 GB and `emu` 0.46 GB. The 16 GB VM holds all of it with room to spare; 3.8 GiB would not
  (the guest alone is 2.9 GB resident). spectra's `load` tool errored on its schema, so it was not used.

### Frame rate and jank

Asked after the first round: what frame rate does a guest here give? The same device (`dev36`) was
booted again from its own userdata (`emu -avd dev36 -accel off`): the warm boot listed the device in
66 s and reached `sys.boot_completed` in 157 s (the refused run's 146 s median), and 4 minutes after the
first ANR dialog was dismissed (below) the host showed `qemu` at 35% of a core. I scrolled the Notes list with
`simee scroll --dy 600` and read `simee frames --json --window 5` (the emu frame monitor, source
"emu: guest posts") in the middle of each 8-stroke scroll, and `dumpsys gfxinfo` for the app. 3 rounds each,
not quiet-gated, one VM:

| Run | fps | frames in 5 s | long frames | interval p50 / p95 / p99 |
| --- | --- | --- | --- | --- |
| First try, the launcher's ANR dialog over the app | 48, 52, 51 | 149, 246, 260 | 4, 8, 5 | 16.1 / 45 / 68 ms |
| Dialogs hidden, the app really scrolling | 0, 0, 4 | 3, 7, 12 | 0, 1, 1 | 16.1 / 18 to 853 ms / up to 853 ms |

The first row is **not** the app: the scroll gestures made the guest's launcher and System UI stop
responding ("Quickstep isn't responding", then "System UI isn't responding"),
the dialog covered the app, and the 50 fps is that dialog animating (`gfxinfo` for the app: 0 frames). I
read it first and mistook it for the app's scroll; it is kept so nobody else does. After
`settings put global hide_error_dialogs 1` and `simee system-alert --press wait`, the list scrolled
(no dialog over the list): the app's `gfxinfo` counted 22 frames, 20 of them janky (90.9%), with 18 missed vsyncs
and 20 slow-UI-thread frames, and the monitor saw runs of long frames of 0.6 to 0.85 s. So: **a Compose list
scrolls at about 0 to 4 frames a second under TCG here, with the frame spacing up to 0.85 s**; a single
frame is 16 ms apart when the guest draws at all. The monitor's own `vsync_hz` reads 30 (the `software-lite` display
profile's 30 Hz cap). Nothing in this table is gated, so none of it is in docs/benchmarks.md. A static screen costs the guest about 35%
of a core, and the monitor reports it idle.

### Verdict, by use

- **Building: yes.** A cold Compose app build is 2 min 15 s, an edit is 4.6 s, with the guest running.
  The simee workspace's own release build is 2 min 38 s for `emu` and about 9.2 min in total with the CLI (158 s, then 393 s for `-p simee` on top).
- **Booting: yes, in minutes.** 146 s warm, 349 s cold, a guest that settles to 0.6 cores after five
  minutes on this host, against 5 to 12 minutes and four cores forever on 3.8 GiB. Memory is one possible reason; the display profile, CPU and tree also changed (above), and the run was refused by `check`.
- **Driving: yes for an agent, no for a person.** Taps, `type`, screenshots and `observe` answer in 10 to 80 ms
  and 0.4 s, and every stock app could be operated. The guest then takes 2 to 17 s to show the result,
  so a script polls `observe` and does not sleep.
- **The edit-build-install loop: yes, about 28 s a turn** (4.6 s of Gradle, 7 s of `simee install` or 2.4 s of
  `adb install`, 17 s of launch). The launch is the cost: it is the guest's, not the host's.
- **Interactive use: no.** A scrolling Compose list ran at 0 to 4 frames a second with 91% janky frames, and
  gestures in bulk provoked ANR dialogs from the launcher and System UI. There is no window, no GPU and no KVM; a human would wait 2 to 17 s
  after each tap. What this supports is an agent writing, running and looking at an Android app, one turn per half minute.

What was not done: a second 16 GB VM or a quiet-gated run of the dev loop (the dev loop's numbers are
single sessions, not gated), a re-run of the 3.8 GiB host at the same tree and display profile, the AutoMobile harness, a Gradle run with a stock emulator to compare, KVM.

## Method

Everything ran on the one VM above, in this order, with `scripts/bench/soft-host.sh`:

1. `--build-qemu --rounds 3`: the build rounds. `--build-qemu` needed more free disk than the VM
   had after them (the target dir is 854 MB; the Rust toolchain and registry took 1.8 GB), so
   it was skipped and recorded as a note.
2. The toolchain was removed and the run repeated as `--build-qemu --skip-build --emu <the binary
   of step 1> --simee <likewise>`: QEMU built (it first failed for a missing `python3-tomli`, which
   Python 3.10 needs and the script's error now names), the image downloaded, and the boots then
   skipped for lack of the 3 GB the script then asked for.
3. The AVD's disk guard was lowered to 2 GB (the boots fit) and the
   run repeated as `--skip-build --emu ... --simee ... --rounds 3`: the boots, idle windows and
   screenshots above. QEMU and the image came from the cache of step 2.

A host with 20 GB free does all of it in one invocation. The build rounds of step 1 and the boot
rounds of step 3 therefore ran in separate processes, each behind the quiet gate, and the
build and boot numbers are not from one session. The run that produced the boots took 1 h 43 min:
`soft-host-20261128-132909.profile.json` and `-151228.json` hold its profile and samples, the
profile at the end shows the same steal and 2.8 GB of free disk.

## Not measured

- **Claude Code cloud sessions' build and test times.** `cargo-host.sh` ran only on the Hive worker.
  A Claude session's fingerprint (above) is from 2026-11-30; run `scripts/bench/cargo-host.sh --rounds 3`
  there, idle, and add a column.

- **GitHub-hosted runners.** Not reachable from either session. Run `scripts/bench/cloud-host.sh`
  there (it detects `GITHUB_ACTIONS`) and add a column.
- **A publishable Claude-session result.** Both runs were noisy (above); the screenshot and
  screencap rows need more calls per round or budgets fitted to quiet runs (#451).
- **The software-lite profile** ([#385](https://github.com/auto-mobile-oss/simee/pull/385)): not merged.
- **`stream_start` through OpenH264 on this host** (#390, #263) and **the container backend**
  (#210): no binderfs here, so the backend can't run; the encoder was not exercised.
- **A larger VM**, to test whether memory explains the boot times, and **more rounds**: three do not
  pin a boot that varies 2.5x. The warm-boot row should be re-run with 5 or more rounds.
- **How long a session may run.** The runs lasted 1 h 43 min without being stopped; the limit is
  unknown.
- `docs/benchmarks.md` "Cloud agent hosts" carries both fingerprints and links here; no number from this page is in its tables, because none of these results is publishable.
