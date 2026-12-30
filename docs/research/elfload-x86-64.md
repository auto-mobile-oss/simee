# The loader on x86-64 Linux (#5573)

`emu-elfload` loads an Android library into the process it runs in. On a Mac that is arm64 code; this is the x86-64 half
for an x86-64 Linux host, with the same design: the loader maps, relocates and calls, and the library's C functions are
the host's own where they mean the same (`abi/names.tsv`, [elfload-abi.md](elfload-abi.md)). What it covers so far is
the library itself (`File::read`, `map`, `link`, constructors, exported functions) and, since the second stage, the ART side:
`loads` (`System.loadLibrary`, `emu-libset`'s order), `jni`, `dl` (including `dl_iterate_phdr`, which C++'s unwinder asks), the
looper, windows, input, assets, bitmaps, the configuration and, since #5841, OpenGL ES and EGL (`gl`, `java_gl` and `film`, which load
ANGLE with the host's `dlopen`; [host-app.md](../host-app.md#opengl-es)). These are the same code as on a Mac: only the calling
convention (`arch/x86_64/calls.rs`, the entries and the code written at run time), the host's calls (`os/linux/`) and the
names of Android's C library (`os/linux/bionic/`) are written for Linux. The System V convention needs none of the Mac's wrappers for arguments past the registers or of one byte, so `gl` leaves them out.

## The second stage: the library ART's process loads

- **One library, two builds.** `build.rs` compiles this crate a second time as the library that ART's process loads
  (`libsimee_loader.so`, as a dylib on a Mac), and `simee` embeds its bytes. It does so with the compiler Cargo names, on
  sources that `emu-elfmath`, `emu-libset` and `emu-x86dec` give out as text. `emu-x86dec` decodes with `iced-x86`, a crate of
  the registry (and that one with `lazy_static`) which gives out no text: the build script looks in Cargo's registry for their
  sources (`registry/src`, the highest version) and compiles them too, and asks `cargo metadata --offline` only where they aren't
  there (that fails in a workspace with a crate that isn't downloaded, as the desktop's build was, which is why it isn't first). The other choices were an `include_str!` of paths relative to the workspace (which a
  published package has no copy of), the decoder compiled by Cargo as a build dependency and found among `target/`'s files
  (a hash in each name), and a second Cargo for the whole library (it writes a lock file where a published package can't, and
  needs the network a build may not have). It costs about 15 s on the first build of an `OUT_DIR`.
- **One `dl_iterate_phdr`.** The first stage kept a list of its own for C++'s unwinder; now `dl::iterate` walks what `loads` has
  loaded, as on a Mac, and hands out the library's own name and headers, never a copy.
- **Callbacks into Java with `...`.** `Call<Type>Method` with variable arguments is `calls.rs` (shared) over each CPU's `Registers`
  and `Arguments` (`arch/*/calls.rs`); the entry for each of JNI's 235 functions is a few bytes written at run time
  (`thunk::forwarding`, `thunk::variable`). A registered native with `r10` and `r11` set goes through `native_entry!`, which
  swaps the first argument for the library's own environment and jumps to the library's function.
- **What a library gets of `/proc`, fonts and its thread's number** is the host's own on Linux: `Natives.proc` answers "none",
  `threadId` is `gettid`, and `systemFonts` keeps nothing (a library that opens the phone's fonts by path finds none).

## Choices, and why

- **Pages.** The loader's model of a page stays 16 KB (`emu-elfmath`'s `PAGE`, which the proofs use). Every 16 KB boundary is a
  4 KB one, so `mprotect` takes them, and `sys::map` aligns an image to 16 KB so a library's own alignment holds. Libraries
  built for 4 KB pages (NDK r27 and earlier) are shifted into it as on a Mac (#5867).
- **Thread pointer.** It stays glibc's; no thread is changed. A library's `%fs` reads must mean the same on both sides:
  `%fs:0` (the block's own address) and `%fs:0x28` (the stack protector's guard, which code only reads). Bionic's other
  slots are glibc's thread descriptor, its dynamic vectors and its pointer guard here, so `arch/x86_64/thread_pointer.rs`
  decodes each section of code (`emu-x86dec`) and refuses a library with any other `%fs` operand, naming the instruction.
  It is not a guard against hostile code (an instruction that starts inside another is not seen); the sandbox confines that.
  **Cost (#5888):** the scan is a sweep of every section's code with a full decode. It runs on several threads, each over a
  chunk of 512 KiB from the chunk's first byte (a guess), and the true sweep from the chunk before is joined to that guess at
  the first position both visit, so the answers are those of one sweep from the start (a test keeps the old scan and compares
  them on the test libraries, generated code and random bytes). It builds an instruction only when one of its bytes is 0x64.
  The timing test is `cargo test --release -p simee-emu-elfload -- --ignored how_long_the_scan`.
  Bionic's slot numbers (`SELF` 0, `THREAD_ID` 8, `APP` 0x10, `OPENGL`, `OPENGL_API`, `STACK_GUARD` 0x28, `SANITIZER`,
  `ART_THREAD_SELF`, `DTV`, `BIONIC_TLS`, `NATIVE_BRIDGE_GUEST_STATE`) are from `bionic/tls.h` as read earlier, not
  re-checked against a source here; the refusal is by offset, the name only helps whoever reads it.
- **Thread-local variables.** Below Android 10 (minSdk < 29) the NDK emulates them with pthread keys (`__emutls_get_address`
  inside the library): nothing is needed. From 29 they are the ELF's own: `DTPMOD64`/`DTPOFF64` write an index and the code
  calls `__tls_get_addr`, which `os/linux/thread.rs` answers from a block per thread under one pthread key. The module number
  is the library's block plus one. `TPOFF64` (initial-exec) needs a fixed place below every thread's pointer and is refused by
  number; `TLSDESC` is refused too, as bionic has it for arm64 and riscv64 only
  ([bionic's elf-tls.md](https://android.googlesource.com/platform/bionic/+/refs/heads/main/docs/elf-tls.md)).
  The thread's block is freed on the second call of its key's destructor, so thread-local objects that libraries made later,
  whose destructors run in the first round, still find their variables.
- **Functions chosen at load time (#5875).** `R_X86_64_IRELATIVE` and `STT_GNU_IFUNC` symbols (from `JUMP_SLOT`, `GLOB_DAT` and
  `64`, in the library or another's) are written with what their resolver answers. Bionic's source says (`linker_relocate.cpp`,
  `linker.cpp`, `linker_soinfo.h`, `bionic_call_ifunc_resolver.cpp`, as read on 2026-12-29): an `IRELATIVE` calls
  `call_ifunc_resolver(load_bias + addend)` where it is relocated and writes the answer; `resolve_symbol_address` of an `STT_GNU_IFUNC`
  symbol calls the resolver of `st_value + load_bias` each time it is asked (relocations and `dlsym`), so `dlsym` answers the
  chosen function; on x86-64 the resolver takes no arguments (arm64 gets `hwcap` and an `__ifunc_arg_t`, and is not done here);
  `protect_relro` comes after `relocate`. Bionic maps code executable from the start, so it can call a resolver in table order.
  This loader writes its pages first, so: every ordinary relocation of the library is written (RELR, packed, `rela`, `plt`), then
  `Image::execute` gives each page its segment's use (code read and execute, data read and write: never both, as `Layout`
  proves), then the resolvers are called in the tables' order and their answers written to the data, then `Image::finish`
  seals RELRO. A resolver reads a variable that a `RELATIVE` after it in the table writes, and gets it. The `%fs` scan has
  passed in `Image::new`, before any of it. A resolver's address that `Image::function` doesn't find in the library's own
  code (an `IRELATIVE`'s addend, or an exported symbol's value, checked through `Exports::resolver`) is refused naming the
  relocation or symbol, and an exported one that another library asks for before its own library is linked is refused too;
  `dlsym` then answers none ("undefined symbol"). The answer of a resolver is not checked, as bionic's isn't. No NDK was
  available, so no library an NDK built with an ifunc was tried: the tests are libraries made byte by byte (`tests/ifunc.rs`).
  Limit: a resolver runs inside `link`, before `loads` publishes the library's thread-local blocks, so one that reaches an ELF
  thread-local variable (`__tls_get_addr`) finds no block (bionic sets its TLS modules up before relocating); a resolver
  that avoids them, as CPU-feature ones do, is fine.
  The arm64 Mac is unchanged: `Target::Chosen` is made for x86-64 files only, an arm64 `STT_GNU_IFUNC` symbol is refused as
  before and its `dlsym` ends the process; the arm64 tests were not run here (the Mac lint passes).
- **`...` and `long double`.** The System V `va_list` is one structure on both sides, so `printf`'s arguments are handed to glibc
  as they are. Android's `long double` is IEEE binary128, which this convention passes in one vector register; glibc's is the
  x87's 80 bits. A `%Lf` is written by `quad`; what is before it in the format goes to glibc with the same list.
- **C functions.** `names.tsv` decides. `same`: glibc's, found by `dlsym` on the name. `struct`, `shim`, `ours`: a function
  in `os/linux/bionic/`, or none, and then the name is missing and the call ends the run naming it. Weak imports are 0, as on
  Android. The process must already have the math library (`sys.rs` keeps the linker from dropping it): no library is
  mapped from a file at run time.
- **`__sF`.** The NDK's static C++ runtime is built for API 21 and asks for it. Three places stand for standard input,
  output and error and every stream function turns them into glibc's.
- **Mutexes, condition variables, read-write locks.** Objects have the sizes of glibc's and 4-byte alignment where glibc's
  is 8. A mutex and a read-write lock hold `int`s that glibc operates on with 32-bit instructions, which are fine on a
  4-aligned address. A condition variable has two 64-bit words with locked operations (offsets 0 and 8): on a cache line
  boundary that is a split lock, slow, and a bus error where `split_lock_detect=fatal`. So its glibc object is kept apart
  (8-aligned, from a table by the number in the library's first word, made on first use because bionic's static
  initializer is all zero, given back by `pthread_cond_destroy`). Bionic's static recursive and error-checking mutex
  initializers put the type in the object's first word, where glibc keeps its lock; the first use converts the object, but
  only while every other word is zero and the kind is 0, 1 or 2: a priority-inheriting glibc mutex held by a thread whose
  number is 16384, 32768 or 49152 has the same first word and a kind of 32 and up. Semaphores (16 against 32 bytes) are not
  written.
- **Format with numbered arguments and `long double`.** `%1$d` and the rest of a format go to glibc; with a `%Lf` in the same
  format the run ends naming it, as glibc would read an 80-bit value where the 128-bit one is.

## What the sandbox (#5825) must allow

The loader itself: `mmap` of anonymous private memory read and write, `mprotect` of it to read, read and write, or read and
execute (never write and execute together, `emu-elfmath`'s `Layout` proves it), `munmap`; `write` and `fcntl(F_DUPFD_CLOEXEC)`
for what it says; `_exit`. The scan of a library's code (#5888) also starts threads (`clone3` or `clone`, `futex`, `madvise` for their stacks, `sched_getaffinity`
to count them); where it can't, it runs on the calling thread and says the same. It maps no file, calls no `memfd_create` or `execve`, and needs no executable file mapping. The
library's own calls are glibc's, so whatever a library calls needs the system calls glibc makes for it. The kernel here has no
Landlock, so none of this ran inside it.

## Tests

`cargo test -p simee-emu-elfload` runs on x86-64 Linux: the entries (`tests/x86_64.rs`), the C library (`tests/linux.rs`),
and three libraries the NDK built (`tests/x86_64/`: `fixture.c` for API 21, `tls.c` for 29, `cpp.cpp` with the C++ runtime
inside). `build.sh` builds them (NDK r27c, 27.2.12479018); with `NDK` set a test builds them again and compares.
Reading the headers and relocations of an x86-64 file, and refusing one of the other machine, run on every host.

## Not done

The ART side on Linux; semaphores and other names `names.tsv` calls `struct` or `shim` that nothing
writes yet (a call ends the run with the name); stdio's `__sF` for the wide and scanf families; `strtold_l` and the
wide `printf` family; fonts' paths (`/system/fonts`, which a Java environment answers on a Mac); libraries built with 16 KB
alignment have not been tried; Landlock has not been run.
