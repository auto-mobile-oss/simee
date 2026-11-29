# Memory-tool fixtures

No emulator or adb was available when these were added, so none was captured from an Android
guest. Each file says where it came from; replace them with captures from a booted AVD as
issue #415's "device checks" get done (docs/research/android-memory-tools.md).

- `smaps-linux-6.1.txt`, `smaps_rollup-linux-6.1.txt`: `/proc/<pid>/smaps` and `smaps_rollup`
  of a `sleep` process on a Linux 6.1 host, verbatim. Android kernels print the same fields; the
  Android-only mapping names (`[anon:dalvik-main space]`, `[anon:scudo:primary]`) appear only
  in the unit tests' header lines.
- `meminfo-d-maps-nexus5.txt`: the `adb shell dumpsys meminfo -d com.google.android.apps.maps`
  sample in Android's dumpsys documentation (developer.android.com/studio/command-line/dumpsys,
  "View memory allocations"), verbatim. A Nexus 5 era layout with a `Swapped Dirty` column and no
  `Rss Total`; the parser reads the header, so newer layouts use the same code.
- `unreachable-readme.txt`: the second `dumpsys meminfo --unreachable` report in libmemunreachable's
  README (android.googlesource.com/platform/system/memory/libmemunreachable), verbatim. The format's other lines (`referencing`, `similar`, contents,
  `Failed to get unreachable memory`) are tested from `Leak::ToString` and
  `GetUnreachableMemoryString` in that directory's `MemUnreachable.cpp`.
- hprof: no real ART dump was available either. `hprof.rs`'s tests build a file with the record
  layout `art/runtime/hprof/hprof.cc` writes (identifier size 4) and one in the JVM's layout
  (identifier size 8).
