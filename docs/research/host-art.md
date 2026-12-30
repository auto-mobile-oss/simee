# Host ART: an Android test tier with no emulator and no KVM

Research for [#4483](https://github.com/auto-mobile-oss/simee/issues/4483): run an app's own dex, and the tests that drive it, on
Android's runtime (ART) built for a plain Linux host, with no kernel, no boot and no hypervisor. The
goal is a test tier that sits between JVM unit tests (Robolectric) and a booted device (`emu` on
KVM or Hypervisor.framework), runs on CI machines with no `/dev/kvm` (mek's Fly machines), and
starts in well under a second. This is a research and design pass: no product code. Every claim
carries one tag, as in [container-backend.md](container-backend.md):

- **[verified]**: run or read in a cloud container on 2026-12-19, command given.
- **[cited]**: from the linked source, not re-run here.
- **[inferred]**: reasoned from the above, not run. The proof of concept (section 7) answers these.

## 1. Summary

- Google already runs ART on Linux hosts every day: ART's own test suites run there
  (`art/test.py --host`), and R8 runs the dex it produces on host ART builds of Android 5 to 15.
  A prebuilt Android 15 host ART is downloadable today, sha1-pinned, from a public bucket
  **[verified]** (section 2).
- Host ART gives you the runtime and libcore only: `java.*`, `javax.*`, `dalvik.*`, ICU,
  Conscrypt, OkHttp. It has no `framework.jar` (no `android.*`), no `libandroid_runtime`, no
  graphics, no system services and no zygote **[verified]** (inventory below). Everything that
  makes an "Android app" is missing, and that is the work.
- What it uniquely tests is **the dex you ship, on the runtime you ship to**: R8-minified and
  desugared code, keep rules, reflection after obfuscation, ART's verifier, class init order, JNI
  under CheckJNI. Robolectric and Ravenwood run javac's class files on HotSpot and see none of
  that **[inferred]**.
- The `android.*` half can come from two places simee already touches: the framework jars inside
  the exact system image an AVD uses (`emu-ext4` reads ext4 and EROFS images), and the host build
  of `libandroid_runtime` with null-GPU hwui that layoutlib and Robolectric's native runtime ship
  for Linux, macOS and Windows **[cited]**.
- First numbers (smoke runs, section 2): host ART starts and exits an empty program in 41 ms
  (HotSpot 52 ms), and 19,114 of the 21,053 classes of API 30's framework Java initialize on it in
  1.35 s. Nearly every failure traces to missing `libandroid_runtime` natives **[verified]**.
- M1 (section 9): every boot jar of an API 36 image carries its dex, and 98.9% of its 51,466
  framework classes initialize on host ART with no natives. layoutlib's host
  `libandroid_runtime` loads under ART's JNI and, on the matched Android 15 set, runs `Parcel`,
  `Looper`, `Log`, `Bitmap` and `Canvas`; API 36 needs an Android 16 host ART nobody publishes
  **[verified]**.
- macOS (section 10): the owner chose a native macOS arm64 build of host ART, staged from
  interpreter-only to JIT, built from the same pinned AOSP tree as a Linux build of simee's own.
- Recommendation: a four-milestone proof of concept (section 7). M0 and M1 are cheap and decide
  whether the rest is worth it: M0 measures host ART startup and a real app's release dex on it,
  M1 boots `android.*` classes from a real system image on host ART and lists every native that
  fails. Activities with real layout and rendering (M3) are the expensive part; the doc proposes
  in-process fake services rather than a host `system_server`, which would be the container
  backend over again.

## 2. Host ART today

**How Google builds it** **[cited]**: from an AOSP checkout,
`./art/tools/buildbot-build.sh --host`, then `./art/test.py --host --gtest` and
`./art/test.py --host --run-test` ([ART's build notes](https://android.googlesource.com/platform/art/+/94de59d3a0/GEMINI.md),
[ART testing](https://android.googlesource.com/platform/art/+/94de59d3a0/test/README.md)). The host
build targets `linux_glibc` x86_64 (and 32-bit x86). R8 keeps one host ART per Android release,
built from AOSP branches with `scripts/update-host-art.sh` and uploaded to the `r8-deps` Google
Cloud Storage bucket, addressed by the sha1 in `tools/linux/host/art-*.tar.gz.sha1`
([README.art-versions](https://r8.googlesource.com/r8/+/refs/heads/8.9/tools/linux/README.art-versions)).

**What the Android 15 build holds** **[verified]**:

```bash
curl -o art.tgz https://storage.googleapis.com/r8-deps/b793914b82da4e1b94ec14750788981063b8c57f
sha1sum art.tgz        # b793914b82da4e1b94ec14750788981063b8c57f (art-15.0.0-beta2.tar.gz.sha1)
tar xzf art.tgz        # 11.3 s; 979,241,909 bytes packed, 1.5 GB unpacked
```

- `bin/dalvikvm64`, `bin/dex2oat64`, `bin/art` (the wrapper that sets `ANDROID_ROOT`,
  `ANDROID_ART_ROOT`, `ANDROID_I18N_ROOT`, `ANDROID_DATA` and the boot image). `dalvikvm64` is a
  glibc x86-64 PIE (`interpreter /lib64/ld-linux-x86-64.so.2`).
- A boot image for x86 and x86_64 (`apex/art_boot_images/javalib/x86_64/boot*.{art,oat,vdex}`)
  over the ART module's jars (`core-oj`, `core-libart`, `okhttp`, `bouncycastle`, `apache-xml`)
  and `conscrypt`, `core-icu4j` as `*-hostdex.jar`.
- `lib64/`: `libart.so`, `libopenjdk.so`, `libjavacore.so`, `libnativeloader.so`,
  `libnativebridge.so`, `libsigchain.so`, ICU, BoringSSL, and also host builds of `libbinder.so`,
  `libbinder_ndk.so`, `libsqlite.so`, `libutils.so`, `libcutils.so`.
- No `framework.jar`, `framework-res.apk`, `libandroid_runtime.so`, `libhwui.so` or Skia.
- The tarball also carries Cuttlefish's host tools and build jars (d8, r8, tradefed). The runtime
  itself is about 140 MB: `apex/` 36 MB, the hostdex jars 12 MB, the ART and libcore `.so` files
  61 MB, `com.android.i18n/` 27 MB **[verified]** (`du`). simee would pin and ship only that.

**Running dex on it** **[verified]**, a smoke run in a 4-vCPU cloud container (Xeon @ 2.10GHz),
no quiet-host gate, 11 runs each, so these are not benchmark rows:

| Run | Median | Min–max |
|---|---|---|
| host ART, empty `main`, with the boot image | 41 ms | 37–49 ms |
| host ART, empty `main`, no boot image | 110 ms | 100–127 ms |
| host ART, 200k `HashMap` puts, with the boot image | 101 ms | 89–246 ms |
| HotSpot 21, empty `main` (same class) | 52 ms | 50–57 ms |
| HotSpot 21, 200k `HashMap` puts | 161 ms | 141–184 ms |

Process start to exit on host ART is faster than HotSpot's once the boot image loads. The boot
image only loads when `-Xbootclasspath-locations` names the jars as the build recorded them
(`out/host/linux-x86/apex/<apex>/javalib/<jar>.jar`) while `-Xbootclasspath` points at the real
files; otherwise ART falls back to running without the image (the second row). `bin/art` also
refuses to run unless its directory path contains `/host/`. `-Xmx` above the default aborted the
runtime (`No region space mem map`), still to understand. The command, with `A` the unpacked
directory and `$BCP`/`$LOC` the seven boot jars as real paths and as recorded locations:

```bash
ANDROID_DATA=/tmp/hart ANDROID_ROOT=$A ANDROID_ART_ROOT=$A/com.android.art \
ANDROID_I18N_ROOT=$A/com.android.i18n ANDROID_TZDATA_ROOT=$A/com.android.tzdata \
LD_LIBRARY_PATH=$A/lib64 $A/bin/dalvikvm64 -XXlib:libart.so -Xnorelocate \
  -Ximage:$A/apex/art_boot_images/javalib/boot.art \
  -Xbootclasspath:$BCP -Xbootclasspath-locations:$LOC -XjdwpProvider:none -cp hello.dex Hello
```

**The framework on it** **[verified]**: a first look at M1. Robolectric's `android-all`
11-robolectric-6757853 (API 30's framework Java from Maven Central, not instrumented) has 21,053
classes under `android/` and `com/android/internal/`. Dexed with `dx` (33 s) and put on the
classpath beside [Probe.java](host-art/Probe.java), which initializes every class
(`Class.forName(name, true, ...)`) and calls a few APIs: **19,114 initialized (91%) in 1.35 s**,
1.52 s for the whole process. The 1,939 failures:

- 1,655 `VerifyError`, nearly all a cascade: `android.os.Binder` fails to initialize (its
  natives are missing), and every `Stub` that extends it is then rejected.
- 166 `UnsatisfiedLinkError`: `SystemProperties.native_get*`, `Log.println_native`,
  `SystemClock.uptimeMillis` and the rest of `libandroid_runtime`.
- 43 `ClassCastException` (`Bootstrap method returned null`): `dx` doesn't desugar lambdas; d8
  does. 65 `ClassNotFoundException`: packages this probe didn't copy out of the jar, such as
  `com.android.framework.protobuf`.
- 9 from `android.icu` classes, which `android-all` duplicates from the boot classpath's ICU.
- 1 `NullPointerException`: `NullVibrator` asks `ActivityThread` for a system context.

`Uri.parse`, `TextUtils.join`, `ArrayMap`, `Bundle`, `SparseArray`, `Rect` and `Color.parseColor`
worked. `Log.d` and `SystemClock.uptimeMillis` failed on missing natives, and `Handler` on a
missing main `Looper`. So the framework's Java runs on host ART almost as it is, and the gap is
almost entirely `libandroid_runtime`'s natives: M1's second step.

**Hosts** **[inferred]**: Linux x86-64 only. AOSP doesn't build ART for macOS hosts, so on the
owner's Apple silicon Mac it needs a Linux environment (a Linux VM, or an arm64 `linux_glibc`
host build that AOSP would have to produce). Windows is out. Linux CI is where it pays: every Fly
machine mek starts can run it, and none has KVM.

## 3. What a device has that host ART lacks

| Piece | On a device | Host ART | Where it could come from |
|---|---|---|---|
| Runtime, libcore, ICU, TLS | ART APEX | present **[verified]** | the pinned host ART |
| `android.*` classes | `framework.jar`, `framework-*.jar`, APEX jars | absent | the AVD's own system image, read with `emu-ext4` **[inferred]**; or Robolectric's `android-all` |
| Framework natives (`Bitmap`, `Canvas`, `Paint`, text, `SQLiteConnection`, `Parcel`, `Binder`) | `libandroid_runtime.so` + hwui, Skia, minikin | absent | the host `libandroid_runtime` that layoutlib and Robolectric's native runtime build (null-GPU hwui, CPU Skia; Linux x86-64, macOS, Windows) **[cited]** |
| Resources | `framework-res.apk`, `ResourcesManager`, `libandroidfw` | absent | `framework-res.apk` from the image; `libandroidfw` is in the same host runtime build **[inferred]** |
| Binder IPC to system services | kernel binder, `servicemanager`, `system_server` | `libbinder` built, no driver | in-process fakes (section 6) |
| Zygote, app process start, `ActivityThread` | zygote forks, AMS drives lifecycle | absent | a host launcher that does what `ActivityThread.main` needs |
| App native libraries (`lib/x86_64/*.so`) | bionic | glibc host: NDK libraries won't load **[inferred]** | a `linux_bionic` host build of ART, or skip JNI-heavy apps |
| Rendering, input, SurfaceFlinger, HALs, sensors | device | absent | out of scope: that is `emu` |

The biggest single risk is the app's NDK libraries: they link against bionic, and host ART
links against glibc. AOSP also has a `linux_bionic` host target (bionic on a Linux host kernel);
whether ART's host build can target it today is a question for M0.

## 4. Neighbors: Robolectric, Ravenwood, layoutlib

| | Runtime | Framework | Natives | Who it's for | What it can't see |
|---|---|---|---|---|---|
| Robolectric | HotSpot JVM | `android-all` (real AOSP Java, instrumented) plus shadows | its native runtime (`libandroid_runtime` host build) for SQLite, graphics, text **[cited]** | app developers | the shipped dex, R8 output, ART behavior, real binder |
| Ravenwood | HotSpot JVM | `framework-minus-apex` rewritten by HostStubGen, APIs opt in and the rest throw **[cited]** | per-API | platform engineers, inside AOSP ([README](https://android.googlesource.com/platform/frameworks/base/+/468fecb73fa3/ravenwood/README.md)) | apps; un-opted APIs |
| layoutlib | HotSpot JVM | framework classes with layoutlib's delegates | host `libandroid_runtime`, hwui with null GPU | Android Studio previews | app logic, lifecycle |
| Host ART (this doc) | ART | the image's own framework jars **[inferred]** | the same host `libandroid_runtime` | apps, through simee | rendering on a GPU, HALs, real system services |

Host ART doesn't replace Robolectric: Robolectric's shadows are 15 years of answers to "what does
the system say back", and host ART would need its own. What host ART adds is the runtime that
ships, running the dex that ships. A test can pass in Robolectric and crash on a device because R8
removed a class reached only by reflection, or because ART's verifier rejects a method; host ART
catches that class of bug without a device **[inferred]**.

## 5. Which tests it serves

1. **Release dex smoke tests** (M0 to M1): load every class of a release APK's `classes*.dex` on
   host ART, run static initializers, call app-defined entry points by reflection. Catches R8 and
   keep-rule regressions, desugaring gaps, verifier failures. Needs only host ART and the image's
   framework jars on the boot classpath.
2. **JUnit tests against the shipped dex** (M2): an instrumentation-free runner that runs the
   app's own unit tests (pure Kotlin/Java logic, ViewModels with fakes, parsers, Room DAOs with
   host SQLite) compiled to dex alongside release code.
3. **Framework-backed tests** (M2 to M3): `Context`, `SharedPreferences`, `Bitmap`/`Canvas`
   drawing on CPU Skia, text measurement, SQLite, resources from the APK.
4. **Activity tests without a device** (M3): an Activity created, laid out and drawn to a bitmap,
   driven by simee's existing gestures and observe model. This is where cost rises sharply.
5. Not served: anything that needs a real system (permissions UI, notifications, other apps,
   WebView, camera, Play services, GPU rendering, timing on device hardware). Those stay on `emu`.

Speed is the reason to do it. The smoke runs in section 2 put host ART's process start at about
40 ms and loading and initializing 19,000 framework classes at about 1.4 s, with no boot and no
kernel, and the dex already compiled (R8) so there is no javac or instrumentation pass. Those
are not benchmark rows (no quiet-host gate, one cloud container). M0 measures them properly,
with a real release APK, and [benchmarks-pending.md](../benchmarks-pending.md) carries the claim
until then.

## 6. How it fits simee

- **Where the code goes.** A new crate, `crates/emu-hostart` (name to settle), next to
  `emu-container`: provision a pinned host ART (`emu-sdk`'s verified downloads and staging), build
  the boot classpath, run `dalvikvm64` as a child with a recorded PID, collect results. Pure
  logic (classpath composition, the jar list per API level, the result protocol) goes in
  `sim-core` with unit tests, as AGENTS.md asks.
- **Framework jars from the AVD's image.** `emu` already provisions SDK system images, and
  `emu-ext4` reads ext4 and EROFS. Extracting `/system/framework/*.jar` and the APEX jars from the
  same image an AVD boots gives host ART the exact `android.*` bytecode of that API level. Whether
  image builds keep `classes.dex` inside boot jars or only in `.vdex` files is an M1 question
  **[inferred]**; ART can read dex from `.vdex`.
- **System services.** Two options, decision in M3:
  1. **In-process fakes (recommended)**: implement the handful of `IActivityManager`,
     `IPackageManager`, `IWindowManager` and `IDisplayManager` calls an app process makes at
     start as local Binder objects, registered in `ServiceManager`'s cache before
     `ActivityThread` runs. Real framework Java, fake answers. Close to Robolectric in spirit but
     running real framework code; no binder driver needed.
  2. **Host `system_server`** over `libbinder` with binderfs: needs a host kernel with binder,
     which is exactly the container backend (#210) and its Redroid image. Not worth a second path.
- **API.** One method, `host_test` (platform android, form factor none): run a test APK's or
  dex's tests on host ART and report results in the same shape as an instrumentation run. The
  two-backend rule fits: native is host ART; stock is the project's Gradle unit test task
  (Robolectric). `auto` prefers native and falls back to stock where host ART can't run (macOS
  without a Linux VM, NDK-heavy apps). The CLI and MCP get it from the method table.
- **CI and mek.** Host ART needs no KVM and no GPU, so it runs on every Fly machine mek starts.
  As a mek function it would be `test()`'s Android sibling: fetch phase pulls the pinned runtime
  (about 140 MB, cached on the slot volume like Bazel's), then the job runs offline with no network
  as mek's jobs do. KVM stays for the `emu` jobs.
- **Tier list.** JVM unit tests and Robolectric (the project's own) → host ART (no device, real
  runtime, release dex) → `emu` in a container on hosts with binder (#210) → `emu` on KVM or
  Hypervisor.framework, booted from a golden clone → software mode under TCG (#55) as the last
  resort.

## 7. Proof of concept, milestones

Each milestone ends with a number in `docs/benchmarks.md` or a decision, and stops the work if
the answer is bad.

- **M0, measure (size S, #4484).** Pin R8's Android 15 host ART. Measure on a Fly-class Linux machine:
  `dalvikvm64` start to `main`, hello world end to end, and loading every class of a real release
  APK (the `playground` fixture in `ondevice/android`) with no framework on the boot classpath (count
  `NoClassDefFoundError` by package). Check whether ART builds for `linux_bionic` today. Decide:
  continue if start is well under a second.
- **M1, framework on the boot classpath (size M, #4485).** Extract the framework jars from an API 36
  x86_64 system image with `emu-ext4`, put them on host ART's boot classpath, initialize
  `android.*` classes and list each missing JNI method. Then load the host `libandroid_runtime`
  (Robolectric's native runtime or layoutlib's build) under ART's JNI and recount. Output: a table
  of what works by package, and the release-dex smoke test (section 5, item 1) as a script.
- **M2, `host_test` (size M, #4486).** The API method and CLI subcommand, a JUnit runner in dex, results
  in instrumentation's shape, pinned runtime provisioning, Linux only. Run the
  `playground` fixture's unit tests through it and compare wall time with Gradle's Robolectric run on the same
  machine, median of 3, under the quiet-host protocol.
- **M3, Activities (size L, needs a decision, #4487).** In-process fake services, `ActivityThread` bring-up
  without zygote, an Activity laid out and drawn to a bitmap with CPU Skia, observe and gestures
  over it. Proved on 2026-12-26 (section 12); whether to build the tier is still to be decided.
- **M4, mek (size S, #4488).** A mek function that runs `host_test` on Fly machines, the runtime cached in
  the fetch phase.

## 8. Not done in this pass

- The runs in section 2 are smoke runs: no quiet-host gate, one machine, `dx` rather than d8,
  Robolectric's framework jar rather than a system image's, on the classpath rather than the boot
  classpath. M0 and M1 redo them properly.
- Robolectric's baseline was not measured: its `androidx.test` dependencies resolve only from
  Google's Maven (`dl.google.com`), which this container's network doesn't allow.
- AOSP source was not read for sections 1 to 9 (`android.googlesource.com` was blocked then);
  the cited facts there come from the linked pages. Section 10 reads ART at `android-16.0.0_r4`.

## 9. M1 results: a system image's framework on host ART

Run on 2026-12-19 in a 4-vCPU cloud container (Intel Xeon), no quiet-host gate: smoke numbers,
not benchmark rows. Everything here is **[verified]** unless tagged. The scripts are in
`scripts/host-art/` ([#4485](https://github.com/auto-mobile-oss/simee/issues/4485)):

```bash
# Copy the boot classpath out of a system image (ext4 or EROFS, GPT with super), 4.7 s.
scripts/host-art/extract-framework.sh x86_64/system.img fw
# Initialize every framework class on host ART, then 20 API calls one process each.
scripts/host-art/framework-smoke.sh art-15.0.0-beta2 fw android.jar out [libandroid_runtime.so]
# The same with a release APK's own classes, in their own class loader.
SIMEE_HOST_ART_APK=EasterEgg.apk scripts/host-art/framework-smoke.sh ...
```

**The image.** `x86_64-36_r02` (API 36, `BE2A.250530.026.D1`, sha1 `829c076e…`) has 45 jars on its
`BOOTCLASSPATH` (from every `etc/classpaths/bootclasspath.pb`, ART's fragment first), and **every
one carries `classes.dex`**: nothing is vdex-only, so no vdex reader is needed. Compressed APEXes
(`.capex`) hold `original_apex`, which holds `apex_payload.img`; `emu-avd`'s new
`system_files` example reads that the same way as `system.img`. The smoke keeps host ART's own
libcore, ICU and Conscrypt (its boot image covers them) and appends the image's other 42 jars.

**Without any framework natives**, API 36:

| | Classes | Initialized | Failed | Class pass |
|---|---|---|---|---|
| API 36 image, host ART 15 | 51,466 | 50,902 (98.9%) | 564: 401 `UnsatisfiedLinkError`, 158 `VerifyError`, 1 hang | 6.3 s (4.3 s plus one 2 s hang deadline) |
| API 35 image, host ART 15 | 46,196 | 45,673 (98.9%) | 523: 365 `UnsatisfiedLinkError`, 155 `VerifyError` | 3.8 s |

The framework jars declare 4,796 native methods (API 36) in 308 classes; 95 distinct ones are
reached by static initializers. One initializer blocks (a chromium `JankReportingScheduler`
waiting on a looper); the probe runs each initializer on a worker with a 2 s deadline.
`Uri`, `TextUtils`, `ArrayMap`, `Bundle`, `SparseArray`, `Rect`, `Color.parseColor`, `JSONObject`
and `SpannableString` work; `Log`, `SystemClock`, `SystemProperties`, `Looper`, `Parcel`, and all
of graphics and SQLite stop at a missing native.

**Which host `libandroid_runtime`.**

- Robolectric's `nativeruntime-dist-compat` 1.0.20 (`librobolectric-nativeruntime.so`) is
  **not usable as is**: its `JNI_OnLoad` registers onto Robolectric's own
  `org.robolectric.nativeruntime.*Natives` classes (its shadows call those), not onto `android.*`,
  and aborts when they are missing.
- **layoutlib's** (`com.android.tools.layoutlib:layoutlib-runtime:<v>:linux`,
  `data/linux/lib64/libandroid_runtime.so`, on Google's Maven) registers onto the framework's own
  classes and works under ART's JNI: it loads in 20 to 30 ms. Pin it per Android release, matched
  to the image: 15.0.1 (sha1 `d0c4f568…`, `ALR1.240830.016`) for API 35, 16.0.1 (sha1 `35f5438a…`,
  `BLR2.250402.053`) for API 36. A newer one (16.2.4, API 36.1) aborts on API 36.0's framework
  (`ApkAssets.getFlagValuesForNative`, `TypedValue.setFields` missing): the lib's `FindClass` and
  `GetMethodID` must match the image's framework exactly.

Four things it takes, each handled by `framework-smoke.sh`:

1. `JNI_OnLoad` registers only the classes named in `-Dcore_native_classes` and
   `-Dgraphics_native_classes`, in that order, and aborts on a name it doesn't know. The script
   finds the accepted names by trying each one alone (about 40 s, cached): 72 of 75 for 15.0.1.
2. `android.graphics.Graphics` must come last: its registration initializes `ColorSpace`, which
   needs `ColorSpace`'s natives already registered. Without it, `RectF` field ids stay null and
   `Path.computeBounds` aborts in CheckJNI.
3. layoutlib's graphics natives are built for HotSpot, which ignores `@CriticalNative`, so they
   take `(JNIEnv*, jclass, …)`. ART calls a `@CriticalNative` method without those two, and the
   first `Matrix.setScale` segfaults. `uncritical.py` repoints those methods (261 in API 35's
   `framework.jar`) at the dex's existing `{@FastNative}` annotation set, which keeps the JNI
   arguments. Of its core natives, `ApkAssets`, `XmlBlock`, `SystemProperties` and `MotionEvent`
   (but for `nativeGetSurfaceRotation`) are plain JNI too **[verified 2026-12-24]**, in the method
   tables of 15.0.1 (`ApkAssets` excepted, not looked at) and 16.0.1. `Parcel`'s are real
   `@CriticalNative` in 15.0.1 and plain in 16.0.1; `lib.sh` tries which.
4. `SystemProperties` lives in the lib's memory, and `JNI_OnLoad` derives
   `ro.product.cpu.abilist` from it once, for good. It asks Java for `graphics_native_classes`
   after registering `SystemProperties` and before deriving the list, so the probe answers that
   question with a `Properties` that first sets the image's `build.prop`. (Until 2026-12-24 it was
   set after loading, the list stayed empty and `Build.<clinit>` threw.)

**With layoutlib 15.0.1, API 35 image, host ART 15** (all three from the Android 15 era):

| | Result |
|---|---|
| Framework classes | 45,830 of 46,196 initialize (99.2%), class pass 3.9 s |
| Works | `Log`, `SystemClock`, `SystemProperties`, `Looper.prepare`, `Parcel` round trip, `Matrix`, `Path.computeBounds`, `Bitmap.createBitmap`/`setPixel`/`getPixel`, `Canvas.drawColor` into a bitmap (CPU Skia) |
| Failed until 2026-12-24 (#4519) | `Paint.measureText` crashed and `SQLiteDatabase` and 104 framework classes failed in `Build.<clinit>`. `lib.sh` now gives `Typeface` layoutlib's own fonts and the lib the image's `build.prop` while it loads (above), so text measures and wraps and SQLite opens an in-memory database |
| Still missing natives (44 reached) | `Binder`, `BinderProxy`, `BinderInternal`, `SurfaceControl`, `InputChannel`, `DisplayEventReceiver`, `HwBinder`, GLES/EGL, `AudioSystem`, and the per-module JNI libraries (`libmedia_jni`, `libframework-connectivity-jni`, …) |
| A release APK | EasterEgg (Compose, R8-minified) from the same image: 2,639 of 2,648 classes initialize in 199 ms; the 9 failures are a missing main looper (2 coroutine dispatchers), `Build`, an AndroidX native library and 3 optional window-extension classes |

**API 36 needs an Android 16 host ART.** With layoutlib 16.0.1 on API 36 (51,001 initialize),
`Looper`, `SystemProperties`, `Matrix` and `Path` work, but `Bitmap` and `Canvas` fail:
API 36's framework calls `NativeAllocationRegistry.createMalloced(Class, long, long)`, which
Android 15's libcore lacks. Putting the image's own ART module jars on the boot classpath
instead (`SIMEE_HOST_ART_LIBCORE=image`) crashes host ART 15 at its first exception: libart and
libcore ship as a pair. R8's bucket has no newer host ART: `tools/linux/host` lists
`art-12` to `art-15.0.0-beta2` plus `art-master`, whose tarball is from April 2024, older than
the Android 15 one ([R8's listing](https://r8.googlesource.com/r8/+/9682114687593b09d4903d7d130c38d9324d2cd6/tools/linux/host)).
layoutlib 16.0.1 also has no `Parcel`, `Log` or `SystemClock` natives. **[inferred]** So API 36
on host ART means building ART for the host from an Android 16 branch
(`art/tools/buildbot-build.sh --host`), the one large build in this plan.

**What it decides for M2.** The matched Android 15 set (R8's host ART 15, the API 35 image,
layoutlib 15.0.1) is the runnable tier today. Before `host_test`, three small pieces: a property
seed that lands before `JNI_OnLoad` (or a small JNI `SystemProperties` of simee's own), fonts for
text, and a main `Looper` prepared by the runner. Binder and the window system are M3's fakes.

## 10. Native host ART on macOS: the plan

The owner chose (2026-12-19) a native macOS build of host ART, with simee carrying its upkeep,
over running the Linux build in a VM on the Mac: simee's tools are meant to be fast on the
platforms engineers develop on and run CI on. Windows follows macOS.

**Where things stand.** AOSP stopped supporting platform builds on macOS in June 2021
([android-building](https://groups.google.com/g/android-building/c/OjmWbdSfKFA)) **[cited]**,
and the only public port of the runtime to Darwin is an old community fork
([art-darwin](https://github.com/tiann/art-darwin/wiki)) **[cited]**. R8 pins Linux x86_64 host
ART builds only (section 2) **[verified]**. layoutlib already publishes a macOS arm64
`libandroid_runtime` (`layoutlib-runtime:<v>:mac-arm`), the same native half section 9 loads on
Linux **[verified]**. Section 9 also found that API 36 needs a host ART simee builds itself from an
Android 16 branch. So both platforms come from one build: simee's own host ART, from a pinned
AOSP release tag, for Linux x86_64 and macOS arm64, published as release assets the way simee's
QEMU fork is.

Since 2026-12-25 the sources, simee's changes to them, the build scripts and the releases are in their
own repository, [auto-mobile-oss/host-art](https://github.com/auto-mobile-oss/host-art) (owner decision), so that
each release has its complete source beside it, as the GPL 2.0 of libcore's OpenJDK code asks. The
build's notes are in its [build/README.md](https://github.com/auto-mobile-oss/host-art/blob/main/build/README.md).
Paths named `patches/` or `scripts/host-art/build` below and in older issues are from before the move.

**What the source says** (ART at `android-16.0.0_r4`, read 2026-12-19) **[verified]**:

- Soong disables every ART module on Darwin (`build/Android.bp`: `darwin: { enabled: false }`).
  So simee needs a build description of its own (CMake, or Bazel on grotz).
- Remnants of ART's old Darwin x86 host support are still in 31 source files: a non-futex mutex
  path (`ART_USE_FUTEXES` is 0 off Linux, `runtime/base/mutex.h`), Darwin thread and stack
  queries (`runtime/thread.cc`), and oat loading that skips `dlopen` on Apple and uses ART's own
  ELF reader (`runtime/oat/oat_file.cc`), so oat files can stay ELF on a Mach-O host.
- ART's arm64 assembly already leaves `x18`, Apple's platform register, alone (Android reserves it
  too, `runtime/arch/arm64/quick_entrypoints_arm64.S`).
- Even with no JIT and no compiled code, a native call goes through assembly: the generic JNI
  trampoline and `BuildNativeCallFrameStateMachine`
  (`runtime/entrypoints/quick/quick_trampoline_entrypoints.cc`) lay out the native frame with
  AAPCS64's rules. Apple packs stack arguments by natural size and passes variadic arguments on
  the stack, so this state machine needs an Apple variant in stage 1, not later
  (done; until it, `Bitmap.getPixels` left its array untouched).

**Still to do on Darwin** **[inferred]**: the libraries around the runtime (`libartbase`,
`libdexfile`, `libartpalette` as a host stub, `libnativehelper`, `libnativeloader` and
`libnativebridge` as stubs, `libbase`, `liblog`, `libziparchive`, `libcutils` pieces, libcore's
`libjavacore` and `libopenjdk`, ICU4C and its data, zlib, lz4, later BoringSSL for Conscrypt);
shims for `/proc/self/maps`, `memfd_create`, `mremap`, `prctl` and `gettid`; backtraces stubbed
(`libunwindstack` is Linux-only); the arm64 `.S` files assembled as Mach-O (symbol prefixes,
section directives, CFI); `sigchain` and the fault handler on Darwin, with implicit checks off in
stage 1; and for the JIT, `MAP_JIT` pages with `pthread_jit_write_protect_np`.

**Stages, each one usable on its own:**

1. **Interpreter only.** The switch interpreter, no nterp, no JIT, no boot image (imageless boot),
   the quick entrypoints and generic JNI trampoline in Mach-O with Apple's native frame layout.
   Runs the same `Suite` as `scripts/bench/host-art-tests.sh` with layoutlib's mac-arm natives.
   Slower than Linux host ART, but it answers whether the port holds together.
2. **nterp.** ART's assembly interpreter for arm64, with its `.S` macros made Mach-O-friendly.
   Expected to close most of the gap to Linux for short test runs.
3. **Boot image and JIT.** `dex2oat` for the boot image on macOS, then the JIT with `MAP_JIT`
   and Apple's frame layout in compiled JNI stubs.
4. **The Linux build from the same tree**, replacing R8's pin and opening API 36.
5. **Windows x86_64**, after macOS proves the build outside Soong. On top of the Darwin shims it
   needs PE/COFF libraries built with clang-cl, vectored exception handling in place of signals
   for the fault handler, Win32 replacements for `mmap`/`pthread`/file APIs (as simee's own
   `sim_core::hostfs` does for its code), and the Windows x64 calling convention in the JNI
   stubs once compiled code runs. layoutlib publishes a Windows `libandroid_runtime` too
   **[cited]**.

**Upkeep.** A patch series on a pinned AOSP release tag, rebased once per Android release
(yearly, plus QPRs when the framework needs them), built on the owner's Mac runner and on Linux,
with `host-art-tests.sh` as the gate on both. Fetching the source needs `android.googlesource.com`
in the cloud environment's allowed hosts; building and testing the macOS stages needs a Mac.

## 11. M2 results: `host_test` (#4486)

`host_test` ([host-test.md](../host-test.md)) is the method this plan's M2 describes: the runner in
dex, results in instrumentation's shape, the pinned runtime fetched through `emu-sdk`, Linux x86_64
only. Before it was built, the plan's own question was measured by hand on 2026-12-20 (a 4-vCPU Xeon
2.2 GHz cloud VM, 16 GB, no quiet-host gate: smoke numbers, not benchmark rows; the claim waits in
[benchmarks-pending.md](../benchmarks-pending.md)). Everything here is **[verified]**.

Two modules of `ondevice/android`, their test classes compiled by Gradle as usual and the whole
test runtime classpath through D8 (R8 9.6.3, `--min-api 35`), run on R8's host ART 15 by a JUnit
runner of the method's own. Gradle: a warm daemon, configuration cache on, compile up to date,
`./gradlew <task> --rerun`, median of 3; host ART a fresh process each run, median of 3.

| Module | Tests | Ran on host ART | Passed | Failed | Gradle, Xeon VM | Host ART, Xeon VM |
|---|---|---|---|---|---|---|
| `playground:demos` (Android library, JUnit 4, API 35 framework and layoutlib on the boot classpath) | 19 | 19 | 19 | 0 | 6 s | 1.6 s |
| `protocol` (pure JVM, Jupiter, 121 classes) | 16,789 | 16,623 | 16,602 (+1 assumption failure) | 0 | 76 s (two forks) | 144 s (one process), 76 s (two) |

The same `protocol` tests on another machine, GitHub's hosted 4-vCPU runner (2 physical cores),
2026-12-23, also not quiet-gated ([run](https://github.com/auto-mobile-oss/simee/actions/runs/51363586515)).
The two machines' times are not comparable with each other:

| `protocol` on the GitHub runner | Time |
|---|---|
| Host ART, one process | 22-23 s |
| Host ART, two processes | 13-14 s |
| Host ART, three processes | 14-15 s |
| Host ART, four processes | 15 s |
| Gradle, warm | 26-28 s |

A process past the physical cores gained nothing there, so `host_test`'s `jobs` defaults to them.

- **What didn't run, and why.** 166 of `protocol`'s tests (20 classes) never ran: D8 refuses a
  class holding a method named for a backtick test with a comma in it. No test failed on the
  runtime itself. (Since #4694 such names are changed before D8 sees them, and those tests run:
  [host-test.md](../host-test.md).)
- **Faster where it is for.** A small test of the Android runtime starts and finishes in a
  process of 1.6 s with no daemon and no emulator; the same class through Gradle's warm task is
  6 s, and cold costs minutes more. For the CPU-bound `protocol` it depends on the machine: on the
  VM two processes tie Gradle's two forks (76 s each) and one is slower (144 s); on the GitHub
  runner one process and two are both quicker than the warm task, whose time includes Gradle's own.
- **Not for Robolectric's tests.** 333 of the 969 test files (2,879 of 7,683 tests) of
  `ondevice/android` run under Robolectric; what they call is listed in
  [host-test.md](../host-test.md#not-yet).
- **A dex is not a class file.** ART loads dex, so a JUnit engine finds its services only if the
  jars' `META-INF/services` files travel with the dex (D8 drops them); `test-dex.py` merges them.

## 12. M3 proof: an Activity on host ART (#4487)

It works, on Linux x86_64 and on a Mac. The playground app's unmodified debug APK starts, draws and
takes taps in one host process: no emulator, no hypervisor, no device. Measured 2026-12-26;
everything here is **[verified]** unless tagged.

| | Linux x86_64 | Mac, Apple silicon |
|---|---|---|
| Runtime | ART 15, API 35 framework, layoutlib 15.0.1 | ART 16, API 36 framework, layoutlib 16.0.1 |
| `AppCompatProbeActivity` | draws, counts each tap | draws, counts each tap |
| `MainActivity` (Compose) | draws; Next, Skip and "Continue as Guest" lead to the main screen | the same |
| Screens dumped as `uiautomator` does | simee's own reader reads them | simee's own reader reads them |
| `Application` created | 1.8 s | 1.1 s |
| Activity resumed | 1.9 s | 1.2 s |
| Whole process, one tap | 4.7 s | 3.8 s |
| Peak memory | 349 MB | 462 MB |

Smoke times, median of 3, on a Fly machine with 2 CPUs and no `/dev/kvm` and on a busy Mac: not
benchmark rows, and not comparable with each other. 0.7 to 1 s of each start goes to finding and stubbing
natives, which a real tier would do once, and 1.5 s before the first picture and 0.5 s per tap is a
fixed wait.

**How it works.** One Kotlin file and one small C library, on the runtime and natives `host_test`
already uses:

- **Services.** Proxies in `ServiceManager`'s cache answer for the system's AIDL services, put there before
  the APK's manifest is parsed. Few answers had to be written, mostly for packages, displays and windows.
  A call without one gets a default (0, null, an empty list) and is logged: 38 methods on the longest path.
- **Natives.** 3,300 framework natives that nothing registers (3,866 on the Mac) are found by their entry
  point and given a function that does nothing.
- **Start.** `ActivityThread.attach`, `handleBindApplication`, then launch, start and resume, called by
  reflection as an activity manager's transaction would.
- **Drawing.** Android's own `HardwareRenderer` into an `ImageReader`. A software canvas also works, but
  not for an app that uses `RuntimeShader`.
- **Input.** A `MotionEvent` through the window's own input stages.

**What broke on the way**, for whoever builds the real thing:

- `Choreographer` compares `SystemClock` with `System.nanoTime()`. On the Mac the two were 54 days apart,
  so no frame ever came due. Both must read one clock.
- layoutlib 15.0.1 ends the process in `SystemProperties.find()` and in `ApkAssets.nativeIsUpToDate`. Both need
  a native of their own.
- Framework classes load JNI libraries by name (`stats_jni`, `media_jni`, two of connectivity's). The
  loader finds stand-ins on `LD_LIBRARY_PATH` or `DYLD_LIBRARY_PATH`, never through `java.library.path`.
- Destroying a `HardwareRenderer` while a ripple runs crashes layoutlib 16.0.1. Keep one for the process.

**What it doesn't show.** One app, of simee's own. No service, broadcast, WebView, video, camera or app
with native libraries was tried. Section 13 adds a second Activity, dialogs, typing and a comparison
with an emulator. A stubbed native can hide a failure: the app is told that something worked.
The fakes follow private framework classes, so each Android release needs its own check.

**What a real tier needs** **[inferred]**: the fakes as a maintained module with a test per API level;
an error, not a default, where an app depends on an answer nobody wrote; `observe`, taps and
screenshots behind simee's methods; frame timing ([#4517](https://github.com/auto-mobile-oss/simee/issues/4517));
and the same screens compared with an emulator's. Robolectric's tests ([#4692](https://github.com/auto-mobile-oss/simee/issues/4692))
need the same services and natives.

The code is on the research branch
[`bench/host-activity`](https://github.com/auto-mobile-oss/simee/tree/bench/host-activity/scripts/host-art/activity),
which is never merged.

## 13. A live session on host ART, compared with an emulator (#4487)

One host process now stays up and answers `observe`, taps, long presses, swipes, text, back and
screenshots. The same 18 steps ran on host ART and on simee's API 35 emulator, one after the other on one
Linux x86_64 runner ([run 52039730044](https://github.com/auto-mobile-oss/simee/actions/runs/52039730044),
2026-12-26). They also pass on a Mac with API 36. **[verified]** unless tagged.

| Screens | Named nodes | Size and position | Pictures, without the system bars |
|---|---|---|---|
| 11 screens before the first swipe: onboarding, login, settings, a bottom sheet, demos, back | the same | every node compared has the same size; median offset 0 px | at most 0.28% of pixels off by more than 16 of 255 |
| After 3 swipes, and a menu opened there | nearly the same: the list stands 75 to 143 px further along on host ART | the same but for 2 nodes at an edge | not comparable |
| A form, a focused field, typed text | the same but for one at the lower edge | the same size; median offset 0 px | the form matches; then the emulator shows its keyboard and host ART has none |

"Compared" means a name used once on both sides. `observe` took 6 to 14 ms on host ART. Through
`uiautomator dump` on the emulator it took about 2 s, which is that tool's time and not `simee observe`'s.

**What it took**, beyond section 12:

- **An activity stack** behind `activity_task`: start, finish, results, back, new intents. Permission requests are
  granted without a dialog, and a share sheet goes to the app's own match.
- **Window layout**: each window's gravity, size and parent, the system bars' insets, dimming, focus, and which
  window a touch reaches.
- **Drawing every frame.** A window with no surface is never drawn, and Compose finishes a scroll's layout in the draw
  pass. Until each dirty window was recorded every frame, `observe` described the screen before the scroll.
- **An accessibility service that is on.** Compose posts its node updates only then, 100 ms after a change.
- **On API 35**, `AssetManager.openNonAssetFd` throws the wrong exception, and an app's own fonts are silently
  replaced. It has to be a `FileNotFoundException`; the font is then read as a stream.
- **The light** `ThreadedRenderer` sets: without it nothing casts a shadow.

**Still open.** Swipes end further along than on the emulator. There is no on-screen keyboard, so nothing resizes
for one and back doesn't close one. Services and broadcasts get default answers. Only one app was tried, and it is
simee's own.
