# bionic and glibc, name by name: what the x86-64 Linux loader can pass through (#5573)

`emu-elfload` gives an Android library the C functions it imports. On the Mac each is an adapter over the Mac's
library. On x86-64 Linux the host library is glibc, whose names mostly match bionic's, so the question for each of the
784 names of `bionic::find` is whether glibc's function can be handed over as it is. The
[way chosen](host-art-native-libraries.md) keeps ART's glibc and Android's code in one process, so a structure or a
constant that differs between the two libraries is a bug that writes outside an object or passes the wrong number.

This is the table and the measurements behind it. Nothing in `crates/emu-elfload/src` changes with it.

## Files

All under `crates/emu-elfload/abi/`:

| file | what |
|---|---|
| `layouts.def` | every type a table function takes or returns, or that a library's code reads: size and alignment, and the offset and size of the fields that matter |
| `constants.def` | the constants a library passes to those functions or gets back, in groups (`sc` for `sysconf`'s names, `eai`, `open`, `socket`, …) |
| `probe.c` | includes both lists twice: a program that prints them (built with glibc and run), and constants that clang's `-S` leaves in the assembly (built for the NDK) |
| `probe.sh` | `probe.sh <ndk-sysroot> [api]` rewrites the three files below; it is the only way they change |
| `glibc.tsv`, `bionic-x86_64.tsv`, `bionic-aarch64.tsv` | the numbers, one row per line, the same rows in the same order in each (792) |
| `names.tsv` | the class of each name, and what goes through it |
| `../tests/abi.rs` | the tests; they read these files and the loader's source and load nothing of the loader, so they run on every host |

What the numbers were measured with: glibc 2.35 (Ubuntu 22.04's, the C compiler here, run); bionic by NDK r27c
(27.2.12479018), `x86_64-linux-android35` and `aarch64-linux-android35`, compiled to assembly and read back. An NDK
program runs only on Android, so bionic's numbers are the compiler's, not a program's output. `FILE` is left out: bionic's
is opaque in its headers (API 23 and later), so there is no size to compare.

## The classes

`names.tsv` says, for each name, the column `class`:

| class | meaning | rows |
|---|---|---|
| `same` | glibc has the function and each structure and constant that goes through it agrees (below); the table's claim is "pass it on" | 477 |
| `struct` | the function is the same and a structure through it differs: an adapter converts it (signals, `getaddrinfo`, `termios`, `jmp_buf`, `sem_t`, bionic's mutex, condition and read-write lock objects) | 45 |
| `shim` | glibc has no such function, or its meaning, its constants or its text differ: an adapter or this crate's own code; `open`, `stat` and `fopen` and kin (`open64`, `openat64`, `__open_2`, `__openat_2`, `stat64`, `lstat64`, `fopen64`, `freopen`, `access`, `faccessat`) answer the phone's font paths themselves (`os/linux/bionic/files.rs`, over `phone_fonts.rs`), and the stream functions turn `__sF` into glibc's streams | 151 |
| `ours` | no libc counterpart is used: this crate answers (the loader, assets, the looper, properties, the log, Android's users) | 110 |
| `missing` | no answer exists yet: a call ends the run with the name, never a stub that returns 0 | 1 |

The counts are of the 784 names; the three families `find` answers by prefix (`AMEDIAFORMAT_KEY_*`, `SL_IID_*` and zlib's names) add rows: two `ours`, one `missing`.

The owner asked for a fourth class "same but for a structure". I read it as `struct`: the function is glibc's, and only
a structure keeps it from being `same`. A name whose constants differ, as `sysconf`'s, is a `shim`.

`through` lists what goes through the name, and each entry is checked:

- `type`: size, alignment and the offset and size of every field agree. Used when the library reads the fields.
- `type:opaque`: the library only hands the object to functions. glibc's must fit where bionic's is: its size and
  alignment no larger. Used for the pthread objects, `sem_t`, `mbstate_t`.
- `#group`: every constant of the group has the same value.

`same` needs every entry to hold and `struct` needs at least one type to fail, so the table cannot drift from the
numbers. `basis` is `measured` when an entry was compared and `read` when the claim rests on reading documentation
alone. **A `same` with basis `read` (no structure or constant goes through it) is a judgment from the documentation of
both libraries, not a run on Android:** no bionic function was run for this table.

## Structures that differ, bionic x86-64 against glibc

Sizes in bytes. Every row is measured; the test of the same name is in `tests/abi.rs`.

| type | glibc | bionic | what differs |
|---|---|---|---|
| `sigset_t` | 128 | 8 | glibc's `sigemptyset` clears 128 bytes of an 8-byte object |
| `struct sigaction` | 152 | 32 | the order: bionic `sa_flags@0 sa_handler@8 sa_mask@16 sa_restorer@24`; glibc `sa_handler@0 sa_mask@8 sa_flags@136 sa_restorer@144` |
| `ucontext_t` | 968 | 816 | `uc_sigmask` 128 against 8 bytes. A handler gets the kernel's frame, which is bionic's shape |
| `addrinfo` | 48 | 48 | `ai_addr` and `ai_canonname` swapped: glibc 24 and 32, bionic 32 and 24 |
| `pthread_mutex_t`, `pthread_cond_t`, `pthread_rwlock_t` | 40, 48, 56 | 40, 48, 56 | same size; bionic aligns them to 4, glibc to 8, and an initializer's bytes mean other things (`threads.rs` keeps a host object behind each) |
| `sem_t` | 32 | 16 | glibc's does not fit |
| `jmp_buf`, `sigjmp_buf` | 200 | 88, 96 | and `setjmp` returns twice, so no wrapper can stand in for it |
| `regex_t` | 64 | 32 | `re_nsub@48` against `@8`; `regmatch_t` fields 4 bytes against 8 |
| `mbstate_t` | 8, align 4 | 8, align 1 | the same size; glibc's may be read misaligned |
| `glob_t` | 72 | 88 | `gl_pathv` at 8 against 32, and every later field |
| `fpos_t` | 16 | 8 | |
| `termios` | 60 | 36 | `c_cc` 32 against 19 bytes, and glibc adds speeds. `ioctl(TCGETS)` fills the kernel's 36 bytes, so `ioctl` itself is `same` |
| `nlink_t` | 8 | 4 | only a type; `stat`'s `st_nlink` is 8 in both |
| `mallinfo` | 40 | 80 | glibc's has ints, bionic's size_t |

Measured the same, though a structure was suspected: `struct stat` (144), `statvfs` (112), `statfs`, `utsname` (390),
`passwd`, `group`, `lconv` (96), `dirent`, `flock`, `msghdr`, `cmsghdr`, `sockaddr*`, `tm`, `timespec`, `rlimit`,
`rusage`, `sysinfo`, `epoll_event` (12 bytes, packed, on both), `pollfd`, `iovec`, `dl_phdr_info`, `Dl_info`, `pthread_attr_t`
(56, opaque), `pthread_mutexattr_t` and the other attribute objects (bionic's are the larger).

The measurement also shows that **bionic's two CPUs differ**, which the arm64 code in the shared files assumes away
(`bionic-aarch64.tsv`): `struct stat` is 128 bytes on arm64 and 144 on x86-64 (`st_mode` at 16 against 24), `jmp_buf` 256
against 88, `epoll_event` 16 against 12, `ucontext_t` 4560 against 816, and `O_DIRECT`, `O_DIRECTORY`, `O_NOFOLLOW`,
`O_LARGEFILE`, `O_TMPFILE` swap or move.

## Constants that differ

Same function, other numbers: a library passes bionic's and glibc reads its own.

| group | glibc | bionic | names of the table affected |
|---|---|---|---|
| `sc` | `_SC_PAGESIZE` 30, `_SC_NPROCESSORS_ONLN` 84, … | 39, 97, … (21 of the 22 measured differ) | `sysconf` |
| `pc` | `_PC_NAME_MAX` 3, `_PC_PATH_MAX` 4, `_PC_PIPE_BUF` 5 | 4, 5, 6 | `pathconf` |
| `eai` | `EAI_AGAIN` -3, `EAI_NONAME` -2, … | 2, 8, … | `getaddrinfo`, `gai_strerror`, `getnameinfo` |
| `ai`, `ni` | `AI_NUMERICSERV` 1024, `NI_NUMERICHOST` 1, … | 8, 2, … | `getaddrinfo`, `getnameinfo` |
| `fnm` | `FNM_PATHNAME` 1, `FNM_NOESCAPE` 2 | 2, 1 | `fnmatch` |
| `fexcept` | `FE_ALL_EXCEPT` 61 | 63 | `feclearexcept`, `feraiseexcept`, `fetestexcept` |
| `limits` | `BUFSIZ` 8192, `HOST_NAME_MAX` 64, `PTHREAD_KEYS_MAX` 1024, `SOMAXCONN` 4096, `MB_LEN_MAX` 16 | 1024, 255, 128, 128, 4 | compiled into libraries; no function takes them |
| `openlf` | `O_LARGEFILE` 0 | 0x8000 | none by itself: the x86-64 kernel accepts the flag on a 64-bit open and ignores it (kernel documentation, not run here). It has its own group so `open`'s other flags are checked and agree |

Agreeing, measured: signals and their flags, `errno` numbers (including every one used), `open`/`fcntl`/`mmap` flags,
socket levels, options and message flags, `poll` and `epoll` bits, clock ids, `rlimit` resources, pthread's mutex types
and scheduling policies, `RTLD_*`, locale categories and masks, `AT_*`, `wait` options, `ioctl` numbers.
`SIGRTMIN` is a function call in glibc 2.35, not a constant, and was not measured; no function of the table takes it.

## Names glibc lacks or means differently, by reading

These are `shim`, `ours` or `missing` by documentation, not by measurement:

- absent from glibc 2.35: `strlcpy`, `strlcat` (2.38), `arc4random*` (2.36), `getprogname`, `__errno`, `funopen`,
  `pthread_gettid_np`, `sigsetjmp` (a macro over `__sigsetjmp`), and bionic's own fortified entries (`__strlen_chk`,
  `__strchr_chk`, `__write_chk`, `__FD_SET_chk`, …);
- present with other arguments or text: `__assert`, `__fread_chk`, `basename` (GNU's, so `"a/b/"` gives `""`),
  `strerror_r` (GNU's returns a pointer) and every error text;
- locale: Android's C locale is UTF-8, glibc's is ASCII. The multibyte and wide-character functions and `newlocale`
  need a `C.UTF-8` `locale_t`, as `text.rs` does with the Mac's;
- `long double` is 128 bits on Android and 80 bits in glibc: `strtold`, `wcstold` and the `printf` and `scanf` families go
  through `quad.rs` and `print.rs`, which stay shared;
- `dlopen`, `dlsym` and the others glibc has by the same name are `ours`: the loader must answer an Android library's
  request, never the host's;
- `__sF` is `ours`: a library built for API 22 or earlier (the NDK's static C++ runtime is, whatever the app's minSdk) indexes it and passes `&__sF[n]` to each `FILE` function, so the functions that take a stream turn it into glibc's (`os/linux/bionic/stdio.rs`).

## What a step 1 must not fix, and finds

The first pull request moves files and changes no behavior, so none of these is fixed in it. They are what the
numbers show the shared files assume (from reading `src/`, not run):

- `bionic/files.rs` writes arm64's `struct stat` (128 bytes, `size_of::<Stat>() == 128`) and maps open flags to and from
  arm64's numbers by a table. On x86-64 the first is wrong in size and offsets and the second names other flags
  (`0x4000` is `O_DIRECTORY` on arm64 and `O_DIRECT` on x86-64).
- `bionic/events.rs` declares `struct epoll_event` and says it is packed on x86 alone; on arm64 bionic it is 16 bytes.
- `bionic/signals.rs` hands a handler arm64's `ucontext_t` and registers.
- `bionic/threads.rs` makes a host object per bionic one, sized for the Mac's; the objects' alignment differs on glibc.
- `bionic/text.rs` names `uint64x2_t` (arm64's vector type).
- `errno.rs` maps the Mac's numbers to Android's; on Linux the two sides share the kernel's.
- `bionic/mod.rs`'s `sysconf` maps bionic's names to the Mac's, a table that does not apply as it is. (On x86-64 Linux, `os/linux/bionic/sysconf.rs` has since taken bionic's numbers and values from its source, #5877; likewise `sem.rs` for `sem_t` and `signal.rs` for `sigset_t` and `struct sigaction`; `net.rs` for `struct addrinfo` and the `EAI_*`, `AI_*` and `NI_*` numbers, `jump.rs` for `sigjmp_buf`, `scan.rs` for `scanf` and `printf.rs` for the wide `printf`, #6087.)

## Regenerating

```sh
crates/emu-elfload/abi/probe.sh <ndk>/toolchains/llvm/prebuilt/linux-x86_64/sysroot   # NDK r27c or later
cargo test -p simee-emu-elfload --test abi
```

`names.tsv` is edited by hand: a new name in `bionic::find` fails
`every_name_of_the_table_has_a_class_and_nothing_else_does` until it has a row. A structure or constant added to
`layouts.def` or `constants.def` is used by naming it in a row's `through`.

## Not covered

- No function was run on Android or against bionic's library: every `same` that no structure or constant goes through
  rests on both libraries' documentation (`basis` is `read`).
- `FILE`, `locale_t` and the `__sF` array have no comparison.
- Layouts and constants are those of API 35's headers; an older level was not compared (some of these types do not exist at 24).
- Only x86-64 glibc 2.35 was measured. A newer glibc adds names (`strlcpy` in 2.38) and changes none of these layouts as
  far as its release notes say; `glibc_rows_are_what_this_hosts_glibc_prints` fails when a host's glibc prints other numbers.
