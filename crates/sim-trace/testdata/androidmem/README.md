# Memory-tool fixtures

Each file says where it came from. The `api36` files were captured on 2026-12-03 from emu-booted
API 36 AVDs (#698; docs/research/android-memory-tools.md "Checked on a device"): a `google_apis`
(userdebug) image, with Settings and a small debuggable test app (`com.example.memtest`,
targetSdk 28). The others came first, with no emulator at hand.

- `smaps-api36-excerpt.txt`: 50 whole mapping blocks of the test app's `su 0 cat /proc/<pid>/smaps`,
  verbatim and in their order: the first block of each kind of name (one boot-image `.art`, one
  `.so` …), out of 3093. The whole file's `Rss` lines summed to its `smaps_rollup`'s.
- `smaps_rollup-api36.txt`: that process's `smaps_rollup`, verbatim.
- `smaps-names-api36.txt`: every distinct mapping name of the test app's and Settings' `smaps`,
  sorted, one per line (the anonymous name `""` left out).
- `meminfo-d-api36-settings.txt`: `dumpsys meminfo -d <pid>` of Settings, verbatim (API 36's
  `SwapPss Dirty` and `Rss Total` columns, the `App Summary`, `Native Allocations`, `SQL` and
  `DATABASES` blocks).
- `unreachable-api36.txt`: `dumpsys -t 40 meminfo --unreachable <pid>` of the test app, verbatim: the
  meminfo report, then libmemunreachable's, without backtraces.
- `unreachable-api36-system-app.txt`: the last five lines of the same command on Settings: its
  refusal, the same on the `google_apis_playstore` image.
- `smaps-linux-6.1.txt`, `smaps_rollup-linux-6.1.txt`: `/proc/<pid>/smaps` and `smaps_rollup`
  of a `sleep` process on a Linux 6.1 host, verbatim.
- `meminfo-d-maps-nexus5.txt`: the `adb shell dumpsys meminfo -d com.google.android.apps.maps`
  sample in Android's dumpsys documentation (developer.android.com/studio/command-line/dumpsys,
  "View memory allocations"), verbatim. A Nexus 5 era layout with a `Swapped Dirty` column and no
  `Rss Total`; the parser reads the header, so both layouts use the same code.
- `unreachable-readme.txt`: the second `dumpsys meminfo --unreachable` report in libmemunreachable's
  README (android.googlesource.com/platform/system/memory/libmemunreachable), verbatim. The format's other lines (`referencing`, `similar`, contents,
  `Failed to get unreachable memory`) are tested from `Leak::ToString` and
  `GetUnreachableMemoryString` in that directory's `MemUnreachable.cpp`.
The `native-heap-api35-captured.txt`, `*-api34-*`, `*-api35-*` and `*-playstore-*` files are from the
device lane dv-dl (2026-12-09, main f7170e113, `emu` AVDs API 34 and 35 `google_apis` (userdebug) and
API 36 `google_apis_playstore` (user), arm64; #698, #699). The app is the repo's `leakapp`
(`crates/sim-android/testdata/leakapp`, package `com.rl01.leak`, debuggable). No host path or serial is in them.

- `native-heap-api35-captured.txt`: a real `am dumpheap -n` of the leak app launched with
  `malloc_stack_logging` (what `mem_alloc_sites` runs), trimmed from 11 765 records to 15 (the
  4096 x 50 site, the 8192 site's two records, 12 large others) and to the mappings of libleak.so,
  libc.so, libart.so and boot.oat. `Total memory` is the whole process's; `Allocation records` is the
  15 kept. Records, pcs and the build fingerprint are verbatim.
- `smaps-api34-google-apis-excerpt.txt`, `smaps-api35-google-apis-excerpt.txt`: the first whole
  mapping block of each kind of name out of the leak app's `su 0 cat /proc/<pid>/smaps` (about 3 000
  blocks, 2 MB each), in order. API 35's has a `[page size compat]` guard: 4 KiB, `---p`, every
  counter 0 (507 of them in the whole file).
- `smaps_rollup-api34-google-apis.txt`, `smaps_rollup-api35-google-apis.txt`: the same processes'
  `smaps_rollup`, verbatim.
- `smaps-api36-playstore-no-su.txt`: what the same read prints on the user build (no `su`).
- `meminfo-d-api34-google-apis-leakapp.txt`, `meminfo-d-api35-google-apis-leakapp.txt`,
  `meminfo-d-api36-playstore-leakapp.txt`: `dumpsys meminfo -d <pid>` of the leak app on each image, verbatim.
- hprof: no dump is committed (the test app's is 42 MB: the boot image's objects are in every one).
  `hprof.rs`'s tests build a file with the record layout `art/runtime/hprof/hprof.cc` writes
  (identifier size 4) and one in the JVM's layout (identifier size 8); `mem_heap` read the device's
  dumps on both API 36 images (603 k objects, 23 762 classes).
