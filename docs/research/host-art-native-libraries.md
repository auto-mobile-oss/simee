# An app's native libraries on host ART on Linux

Research for [#5573](https://github.com/auto-mobile-oss/simee/issues/5573), part of [#4483](https://github.com/auto-mobile-oss/simee/issues/4483)
([host-art.md](host-art.md)). Host ART links glibc; an app's `lib/x86_64/*.so` is built for Android's C library (bionic) and
loader. Three ways to run those libraries on x86_64 Linux are compared. Section 8 gives the recommendation.
This is a research pass: the code behind it was a throwaway prototype and is not in the repository.

**Decision (28 December 2026, the coordinating session, after reading this document): way A.** Apps' x86_64 libraries load
through simee's own layer over the host's C library, in `emu-elfload`, the crate the Mac uses, with an x86-64 half and what both
CPUs can share kept shared. Reason: A is the only way that ran an app-shaped library on host ART here with JNI working, it
leaves ART and glibc alone, it keeps the rule that a function neither the same in both C libraries nor a shim stops the run with
its name, and the Mac needs the same crate. This is not the owner's approval; the owner can overrule it.

Every claim carries one tag, as in host-art.md:

- **[verified]**: run or read on 2026-12-28 on this session's Linux x86_64 VM (kernel 6.1.189), command given.
- **[read]**: read in a fetched source file at the tag named; not built.
- **[inferred]**: reasoned from the above, not run.

## 1. The ways

| | A: our own layer over glibc | B: Android's own libc beside glibc | C: ART built for `linux_bionic` |
|---|---|---|---|
| Whose C library the app's code gets | a table of shims and pass-throughs to glibc | the real `libc.so`, `libm.so`, `libdl.so` from an Android image | the real one, for the whole process |
| Who loads the library | our loader | our loader (bionic's own can't start beside glibc) | bionic's linker, embedded in the executable |
| Hosts it can serve | Linux x86_64 now; the Mac's arm64 loader already exists | Linux only | Linux only (`HOST_CROSS_OS=linux_bionic`) |
| Ran here | yes, 12 of 13 tests | loaded and called; startup does not complete | not built |

## 2. What was run

The test library `tlib` (351 lines of C, plus a helper library and a C++ one with exceptions) was built for
`x86_64-linux-android35` with clang and lld, against headers written for it (no NDK), with RELR packing and 16 KB segment alignment.
It has 11 native tests (strings, varargs, `long double`, stdio, errno, threads, thread-locals, `setjmp`, `dl*`, system calls, C++
exceptions) and a JNI part (`RegisterNatives`, by-name binding, a call back into Java, a thread attached to the VM, an exception
thrown from native). Java's side is `simee.test.Tests`, run by the pinned host ART (`art-15.0.0-beta2`, the one `host_test`
installs) with the boot classpath `sim_core::host_art::launch` uses on Linux x86-64.

### A

```
$ prototypes/linux-native/run-art.sh target/release/libproto_a_loader.so testlib/out
loaded libtlib.so (3 libraries) in 4980 us, process RSS 33536 KB before and 35884 KB after
PASS strings (24 us)
PASS varargs (14 us)
FAIL long_double (1 us): check 1
PASS stdio (165 us)
PASS errno (20475 us)
PASS threads (50960 us)
PASS thread_local (462 us)
PASS setjmp (2 us)
PASS dl (123 us)
PASS system (5279 us)
PASS cxx (315 us)
PASS jni (Java to native by RegisterNatives and by name, back into Java, a thread attached to the VM, an exception thrown from native)
1 FAILED                                                                                  [verified]
```

The whole run takes 0.49 s wall clock. The loader was 1,507 lines of Rust (`elf.rs`, `load.rs`, `dl.rs`, `tls.rs`, `jni.rs`,
`system.rs`) over the existing pure crates `emu-elfmath` and `emu-libset`.

The failure is `long double`. Android's x86_64 `long double` is IEEE binary128 and glibc's is the x87 80-bit type, so
`printf("%Lf")` can't pass through; this is the same reason `crates/emu-elfload/src/quad.rs` exists for the Mac. A passes
everything else because the test only calls what the layer's list names; the layer's own rule is that a name that is neither the
same in both libraries nor a shim stops the run with the name, never returns 0.

How much of bionic's `libc.so` that list would have to cover: the image's `libc.so` exports 1,460 functions
(`exp-libc.txt`); 255 have no answer in the prototype's small list, among them the whole `_Unwind_*` family, `__system_property_*`,
`__assert2`, `__errno`, `android_crash_detail_*`. The prototype's list was written for the test library, so this is the size of
the work, not a coverage number for apps **[verified: nm-style export list of the image's `libc.so`, `libm.so`, `libdl.so`]**.
`libm.so` lacks 3 and `libdl.so` 8 (`android_dlopen_ext`, `__cfi_*`).

### B

The real `libc.so`, `libm.so` and `libdl.so` (from a system image's runtime APEX; its version was not recorded; its segments are
aligned to 0x4000, i.e. a 16 KB-page build) loaded by the same loader, run on a separate thread pointer (`%fs`) block, one step per
child process:

```
$ for s in load strlen errno strerror snprintf; do target/release/b-harness $BIONIC $s; done
load      libc.so, libm.so and libdl.so (3 libraries) mapped and relocated in 13725 us; 1 import with no answer: libc.so:__loader_shared_globals
strlen    strlen("hello, bionic") = 13
errno     __errno() = 0x7fd2c9a1e310 (the block's bionic_tls is at 0x7fd2c9a22010)
strerror  strerror(2) = "No such file or directory"
snprintf  snprintf("%d-%s", 42, ...) = 8: "42-%d-%s"          <- the format's own text came back; not understood
$ target/release/b-harness $BIONIC preinit
  running initializer 0
  scudo: Scudo ERROR: CHECK failed @ external/scudo/standalone/flags_parser.cpp:170 (NumberOfFlags) < (MaxFlags)
  signal 6 at libc.so+0x5cb90                                   (`malloc` and `mutex` steps stop the same way)  [verified]
```

So bionic maps and its leaf functions work. Its startup does not: its initializers expect the loader's shared globals
(`__loader_shared_globals`, which bionic's linker provides and we would have to reproduce), and the allocator (scudo) reads
state they set. The `snprintf` result shows one leaf call that is wrong; the cause was not found.

The cost of two C libraries in one thread: switching `%fs` there and back is 18.6 ns with `wrfsbase` (the CPU's FSGSBASE, present on
this VM) and 738 ns with `arch_prctl`. Bionic's libraries store to `fs:8` (its `TLS_SLOT_THREAD_ID`), which in glibc's block is
the thread's dtv. A store of a bionic slot there killed the process with SIGSEGV on the next read of a thread-local variable from a
`dlopen`ed library:

```
$ gcc -O2 -mfsgsbase -o fsswitch b-fs/fsswitch.c -ldl -lpthread && (cd /tmp && ./fsswitch)
a there-and-back with wrfsbase: 18.6 ns; with arch_prctl: 738 ns
a dlopen'd library's thread-local variable before the store: 7
after a store to fs:8 (bionic's TLS_SLOT_THREAD_ID): killed by signal 11 (Segmentation fault)   [verified]
```

The blocks therefore have to be separate, and every transition between app code and ART or glibc (every JNI call, every callback,
every signal) is a switch **[inferred]**; the harness only did the switch around calls it made itself.

### C

Not built. This machine had no Android source tree and about 12 GB of disk. What was done is reading `android-16.0.0_r4`
(the tag `host-art` pins; `art` at that tag is commit 1690c691):

- Soong has the OS: `LinuxBionic = newOsType("linux_bionic", Host, false, Arm64, X86_64)` (build/soong `android/arch.go` 326-328),
  selected with `HOST_CROSS_OS=linux_bionic` and `HOST_CROSS_ARCH`, only from a Linux build host (build/make `core/envsetup.mk`
  143-162). Output is x86_64 only for ART's tests **[read]**.
- Bionic's libc, libdl, libm and linker have `linux_bionic` variants; every host executable embeds the runtime linker
  (`--entry=__dlwrap__start`, no `PT_INTERP`; `host_bionic_linker_asm`, `linker_wrapper.cpp`) **[read]**.
- ART's own `Android.bp` disables only `darwin` and `windows`, so `dalvikvm`, `libart`, `libnativeloader` get a variant by
  default **[inferred: Soong not run]**; `libnativeloader` takes the plain `dlopen` path there (no linker namespaces)
  (`native_loader.cpp` 470-516) **[read]**.
- Nothing builds or schedules it: `art/test/run-test --bionic` exists, `default_run.py` 375-378 says "currently we cannot
  create the frameworks/libcore with linux_bionic so we need to use the normal host ones", and the build-bot script that
  `art/CleanSpec.mk` names was removed **[read]**.
- `host-art`, simee's Soong-less build of ART, knows only `linux_glibc` and `darwin` (`gen.py --os`, `bp.py`
  `Host.target_keys`), has 31 AOSP repositories and no bionic, no libc++ for bionic, no `prebuilts/gcc` crt files. A `linux_bionic`
  target would add bionic's sources, a second toolchain (triple `x86_64-linux-android`, `-nostdlibinc`), the linker-embedding step,
  and a rebuild of what `layoutlib` loads (skia, freetype, harfbuzz, libhwui and more than 15 other repositories), because
  layoutlib's native library is glibc-linked and can't load into a bionic process **[read; the sizes are mine, from the
  repository trees]**.

## 3. What each costs in code and upkeep

| | A | B | C |
|---|---|---|---|
| New code | the loader (prototype: 1.5 kLOC) plus the table of Android's libc over glibc, grown per import; arm64's exists in `emu-elfload` (6.4 kLOC, `bionic/` the table) | the loader, a thread-pointer switch at every boundary, our own versions of what bionic's linker gives libc (`__loader_shared_globals`, ...) | build system work: a bionic toolchain and sysroot in `host-art`, and a rebuild of ART's neighbors |
| Does it track Android | each new bionic function an app imports is ours to add | follows the image's libc, but its startup contract with the linker changes per release | follows AOSP, if it builds there |
| Failure when something is missing | a named stop (our rule) | a crash inside bionic | a link error at build time |
| Mac | the same crate ports to arm64 (done); one table per CPU | none: no bionic on Mach-O | none |

`emu-elfload`'s library (not its tests) type-checks for x86-64 Linux once its five arm64 assembly entries are stubbed out and one
vector type is swapped (`cargo check -p simee-emu-elfload --target x86_64-unknown-linux-gnu`: `Finished`, one warning; 33 lines
added and 32 removed across 8 files). Its tests don't: they have arm64 register names in inline assembly (7 errors,
`invalid register x0` and others) **[verified]**. It was never run. The arm64 assembly (variable-argument and stack-argument calls) needs x86-64 replacements, where the System V
convention makes most of it simpler **[inferred]**.

## 4. The sandbox (Landlock and seccomp, PR #5825)

`host_app` on Linux confines the app with Landlock (files) and a seccomp filter set between `fork` and `exec`.

- A runs inside ART's process and adds no process, no new kind of file access and few system calls. `strace -f` of ART alone and
  ART with `libtlib.so` loaded through A: 26 distinct call names against 27, the extra ones `clock_nanosleep`, `exit`, `getcwd`
  (a throwaway script over the two traces, not in the repository). The
  library files are mapped read and execute (46 `PROT_EXEC` lines against 42 for ART alone, the four extra being the loader's
  mappings), so a filter that forbids `PROT_EXEC` mappings of files outside the runtime directory would stop A; one that allows
  ART's own would not **[verified: the call names by that script, the `PROT_EXEC` counts by `grep -c PROT_EXEC` on each trace]**.
- B raises the system-call surface: bionic's own `libc.so` issues raw system calls (it does not go through glibc), including its
  own `clone`, `prctl(PR_SET_VMA)` names for anonymous maps and scudo's `madvise` use. The filter would have to allow them, and
  seccomp can't tell a bionic call from a glibc one **[inferred: not traced, B did not start]**.
- C changes the filter's base: a process of bionic only, run by an embedded linker, with the allocator and thread start of
  bionic **[inferred]**.
- None of the three is a sandbox on its own: the app's native code runs as the user inside ART's process, so Landlock and
  seccomp are what bound it, the same for all three.

## 5. Licenses

The license files of ART, the pinned `host-art` build and bionic were **not read** for this document; the prototype's test
library links only the host compiler's `libgcc_eh` and `libsupc++` statically (test code, not shipped). A ships nothing of Android's: it is simee's
own code (the issue's rule: not another project's). B needs Android's `libc.so`, `libm.so` and `libdl.so` from a system image; whether
the user's own image can be the source (nothing redistributed) was not checked. C ships a build of ART plus bionic, which `host-art`'s
notices (`THIRD_PARTY_NOTICES.md`) would have to extend.

## 6. Android 14 to 17

- 16 KB pages (Android 15's change [inferred: from the image's alignment, not from release notes]): the image's `libc.so` above is
  aligned to 0x4000 **[verified]**. The prototype's test library was built at 16 KB and at 4 KB (`PAGE=4096`) segment alignment. A
  loads the 16 KB one and refuses the 4 KB one with "its segments can't be laid out in 16 KB pages (built for 4 KB?)", the Mac's
  rule, though this Linux host has 4 KB pages and could map it. The issue's open question (refuse, or copy into 16 KB pages)
  is a choice on Linux, not a need **[verified: both libraries run through `run-art.sh`]**.
- A tracks the surface apps import, which is stable across 14 to 17 for the common functions and grows per release; the missing
  ones are named at run time. Nothing in the prototype depends on a bionic version.
- B's startup contract (`__loader_shared_globals`, the order of its initializers, scudo) is internal and is where a release
  changes things; one image's `libc.so` was tried, its release not recorded. Android 14 and 17 images were not tried.
- C: source read for 16 only. Android 15 and 17 were not read, and 14 not tried.
- The pinned host ART is 15.0.0-beta2 for the runs, and the Android 16 sources for the reading; no 14 or 17 runtime was run.

## 7. What was not tried

- Step 1 of the issue, counting the imports of a wider set of public apps' libraries. One library's 146 undefined symbols are in
  the issue; the 255 in section 2 are bionic's exports the prototype doesn't answer, not what apps need.
- Any real app's library on A or B. Only the test library ran, so nothing here says an app reaches its first screen.
- A real `long double` pass-through, JIT or `dlopen` of a second library by the app at run time beyond the test's, `fork` in
  app code, signal handlers of the app's own, Rust libraries that call `getrandom`, `epoll` or `__sF`.
- B past bionic's initializers; seccomp or Landlock with B or C running; the `snprintf` anomaly.
- C: building anything; any Android 14, 15 or 17 source or image; Soong; the cost of `layoutlib` for bionic.
- The Mac: nothing here ran there. `emu-elfload` is the arm64 loader already in the tree and its tests are its own.

## 8. Recommendation

**A, extended from the Mac's `emu-elfload` to x86_64 Linux.** It is the only way that ran an app-shaped library on this host's
host ART with JNI passing, it leaves ART and glibc alone, it keeps the missing-import rule ("a named stop, never a stub that
returns 0"), it adds almost nothing to the sandbox's view, and the Mac already needs it, so Linux is a second table and an
assembly port rather than a new design. The price is that Android's libc stays ours to maintain: 255 of 1,460 exports have no
answer yet, the `_Unwind_*` family and `long double` need real code, and each release adds some.

B is not recommended: the real libc is attractive, but its startup is a contract with bionic's own linker that this loader
doesn't keep, a second thread pointer has to be switched at every call across the boundary, and a store to a slot glibc owns is a
crash, not an error. C is the cleanest result and the largest job (a bionic toolchain, 50 repositories instead of 31, a rebuilt
layoutlib) for a configuration AOSP builds for tests but nothing in the tree exercises with libcore.

What would change it:

- Step 1's count shows apps needing a wide, fast-growing share of bionic (stdio internals, `locale`, `pthread` internals, the
  property area): then B's real libc is worth another attempt, starting with `__loader_shared_globals` and the init order.
- Google ships `linux_bionic` ART in a release, builds it in CI, or `host-art` gains a bionic toolchain for other reasons: then C.
- `long double` or unwinding through app frames turns out to be common and costly in A: then more of the work is exact
  floating-point and unwinder code, which tilts toward B.
