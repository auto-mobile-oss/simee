# Host ART test run, 2026-12-20 (#4483)

A measurement, not a feature: no product code changed. Everything here was measured on one Hive VM
(x86_64, Intel Xeon @ 2.40GHz, 4 cores, 3.8 GiB RAM, no swap, no `/dev/kvm`, a cloud VM on a shared
host), with **no quiet-host gate**. These are smoke-run numbers, not benchmark rows, and none belongs in
`docs/benchmarks.md`.

## What the probe measures, and what it doesn't

`DrawProbe.java` draws a Settings-like list (a title and 12 rows, each an icon-sized rounded shape, a
title and a subtitle) into a 1080x2400 ARGB_8888 `Bitmap` with the framework's own `Canvas`, `Paint`,
and (views mode) `LinearLayout`/`TextView`/`View`, on CPU Skia, in one process, then scrolls it a few
pixels a frame (7 px, bouncing over the list's 260 px of scroll so every frame is a full screen).
It is **CPU drawing into a bitmap in one process**. It is not a frame rate on a device: no vsync, no
compositor, no GPU, no `SurfaceFlinger`, no pixels shown anywhere, and it is not the Settings app.

## Files

- `DrawProbe.java`: the probe (`canvas` mode: `Canvas` and `Paint` only; `views` mode via `ViewScene`).
- `ViewScene.java`: real views on a minimal `Context`, and each workaround it needed (comments).
- `shim.c`: a scratch JNI library (not product code): no-op `android.os.Trace` natives and a small
  `SystemProperties` table of its own. Build: `clang -shared -fPIC -I$JAVA_HOME/include -I$JAVA_HOME/include/linux shim.c -o libshim.so`.
- `run-probe.sh`: one run through `scripts/host-art/lib.sh` (the same setup as `framework-smoke.sh`).
- `run-all.sh`: the 5 x 2 x 2 runs behind the table.
- `results/`: `summary.json`, one result JSON per run, the logs (bench, build, framework-smoke).
- PNGs (own host ART 16, API 36): `views-own-api36-frame0.png`, `views-own-api36-frame-last.png`
  (real views), `canvas-own-api36-frame0.png`, `canvas-own-api36-frame-last.png` (`Canvas` and `Paint`).
  Frame 0 is the first measured frame (after the 100 warm-up frames). Text is readable in all four.

## Commands

```bash
# 2. prebuilt host ART 15, API 35 image (system image fetched by hand from dl.google.com, no emu build)
scripts/bench/host-art-tests.sh --arms host-art --no-quiet-gate --rounds 3 --out <dir>
# 3. simee's own host ART from source, then the smokes
HOST_ART_CFLAGS="-DELFCOMPRESS_ZSTD=2 -DNT_RISCV_VECTOR=0x901 -isystem <6.8 kernel headers>/usr/include -isystem <...>/usr/include/x86_64-linux-gnu" \
  scripts/host-art/build/build.sh <dir>
scripts/host-art/build/smoke/smoke.sh <dir>
scripts/host-art/extract-framework.sh <api 36 system.img> <fw>
SIMEE_HOST_ART_PLAIN_JNI=<graphics list>,android.os.Parcel scripts/host-art/framework-smoke.sh <dir>/out <fw> <platforms/android-36/android.jar> <run> <layoutlib-runtime 16.0.1 libandroid_runtime.so>
# 4. the probe (see run-all.sh; frames=300, warm-up=100)
docs/research/host-art/test-run-2026-12-20/run-all.sh <results dir>
```
