# crates/emu-elfload: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The loader of an app's native libraries for `host_app`: arm64 on an Apple silicon Mac, and x86-64 on x86-64 Linux (#5573). `loads`, `dl`, `jni` and `calls` are the same on both. `build.rs` compiles `src/` a second
time, as the library ART's process loads, and `lib.rs` embeds it. `emu-elfmath` judges every number of a file, `emu-libset` says
which library comes next, and this crate maps, writes and calls.

- `activity.rs` (`NativeActivity`: an activity in a library, and what it is told)
- `android.rs` (the end of a process that calls what the host doesn't have, with the names)
- `arch/` (what depends on the CPU. `arm64/`: `calls.rs` arguments Android and Apple pass differently, variable ones and those on the stack, and a native's entry, `entries.rs` the entries in assembly, as macros a module invokes, `thunk.rs` the instructions written at run time. `x86_64/`: `calls.rs` the System V `va_list`, the entry for `...`, a native's entry, and the arguments of Java's natives that are on the stack, `entries.rs` the entries, `thread_pointer.rs` the scan of a library's code for what it reads of `%fs`, `thunk.rs` the code written at run time, as bytes)
- `assets.rs` (the app's assets, through its `AssetManager`)
- `audio.rs` (`libaaudio.so`: streams that take sound at a speaker's pace and throw it away, a thread that asks a library's callback for it; no microphone)
- `bionic/` (Android's C library over the Mac's: `mod.rs` the table by name, `checked.rs` the fortified functions, `data.rs` variables that libraries read, `proc.rs` the files of `/proc`, `zlib.rs` the Mac's zlib, `events.rs` `epoll`, `eventfd` and `timerfd` on kqueues, `files.rs`, `fonts.rs` the phone's fonts by their paths, `kernel.rs` Linux's system calls, `maps.rs` memory, locks and `poll`, `print.rs` the printf family with Android's `long double`, `process.rs` limits, properties and memory by size, `signals.rs` signal numbers, sets and handlers, `sockets.rs` addresses, options and messages without a network, `streams.rs` `FILE`s, `text.rs` characters and locales, `users.rs` users and groups, `threads.rs` mutexes, semaphores, keys and a thread's exit)
- `bitmap.rs` (`libjnigraphics.so`: a Java Bitmap's size and pixels)
- `calls.rs` (what JNI's calls from a library need on every CPU: ART's JavaVM and `simee.host.Natives`, the kinds of a method's arguments, `Call<Type>Method` with `...` or a `va_list`, and the questions Java answers about classes)
- `camera.rs` (`libcamera2ndk.so` on a phone with no camera: a manager that lists none)
- `configuration.rs` (`AConfiguration`: the phone's language, screen and keyboard)
- `dl.rs` (`dlopen`, `dlsym`, `dlclose`, `dlerror`, `dladdr`, `dl_iterate_phdr`)
- `errno.rs` (what Android calls its error numbers; the host's own are mapped by `os/`)
- `exports.rs` (what a library gives to others: names, addresses, thread-local variables)
- `film.rs` (`SurfaceTexture.updateTexImage`: the last picture of one, as a texture of the app's own OpenGL, on both hosts)
- `gl.rs` (EGL and OpenGL ES for an app's own renderer, from simee's ANGLE on SwiftShader, on both hosts: the Mac's wrappers for stacked and byte arguments are built there alone, and Linux asks for ANGLE's headless display; a window's surface is drawn off screen and copied at each swap)
- `input.rs` (`AInputQueue`, `AInputEvent`: the touches and keys of a window an activity in a library draws)
- `java_gl.rs` (Java's own OpenGL ES and EGL classes: one function for all their natives, over `gl.rs`, on both hosts)
- `jni.rs` (the JNI environment a library gets, `RegisterNatives` and `Java_*` functions, `FindClass`)
- `lib.rs` (`LIBRARY`, the embedded bytes, and what keeps a file from doing harm before its code runs)
- `library.rs` (one library, from its file to its functions: read, map, link)
- `lock.rs` (which version of a crate the build uses: the one `Cargo.lock` names, never the newest unpacked; `build.rs` includes it)
- `loads.rs` (`Runtime.nativeLoad`: which libraries are loaded, in `emu-libset`'s order, and running their code)
- `looper.rs` (`ALooper`: a thread's Looper, and the files a library has it watch)
- `memory.rs` (the image and the pages of code written at run time)
- `ndk.rs` (the NDK's own libraries by name, the same on both hosts: looper, configuration, input, window, activity, assets, bitmap, sound, camera)
- `os/` (what depends on the host's operating system. `macos/`: `sys.rs` the system calls, declared by hand, the library links no crate, `errno.rs` the Mac's error numbers as Android has them. `linux/`: `sys.rs` the same for Linux, `errno.rs` (the same numbers), `thread.rs` thread-local variables through `__tls_get_addr`, `bionic/` Android's C library over glibc: `mod.rs` what `abi/names.tsv` says each name is and the functions written for it, `checked.rs` the fortified entries glibc lacks, `events.rs` `epoll` and `eventfd` as the looper asks, `files.rs` `open`, `stat`, `fopen`, `access` and kin with the phone's font paths answered and every other path glibc's, `java.rs` the natives of `simee.host.Natives` this host answers, `jump.rs` `sigsetjmp`, `siglongjmp` and the `setjmp` family on bionic's 12-word buffer, `log.rs` liblog, `net.rs` `getaddrinfo`, `getnameinfo`, `gai_strerror` and `freeaddrinfo` on Android's structure and numbers over glibc's, `printf.rs` the formats with a `long double` and the wide `swprintf`, `scan.rs` `sscanf`, `fscanf` and their `va_list` forms as bionic reads them, `sem.rs` semaphores of bionic's 16 bytes over the futex, `signal.rs` `sigaction`, `signal`, masks and sets of bionic's layout, `stdio.rs` `__sF` and the stream functions, `sysconf.rs` `sysconf` with bionic's numbers, `threads.rs` mutexes of bionic's initializers)
- `phone_fonts.rs` (which paths of a phone's are its fonts and which file of the fonts folder each is: one rule for both hosts, and the folder `Natives.systemFonts` names)
- `plan.rs` (a file's headers, tables and relocations, from its bytes)
- `quad.rs` (Android's 128-bit `long double`: arithmetic and text)
- `said.rs` (what the loader and the log say, on the standard error the process began with)
- `tests/` (`c_functions.rs` semaphores, `sysconf`, signals and the fortified entries on x86-64 Linux, on Android-sized objects between guard bytes, `c_host.rs` host names, `getnameinfo` and `sigsetjmp` the same way, `c_text.rs` the wide `printf` and `scanf` the same way; `made.rs` builds libraries byte by byte; `many.rs` several at once, `java.rs` a stand-in for ART, `fonts.rs` the phone's fonts by their paths on x86-64 Linux, `mac.rs`, `registers.rs`, `calls.rs`, `bionic.rs`, `pure.rs`, `sound.rs` AAudio and the camera's list with an emulator's answers, `guard.rs` pages that nobody may touch, `ifunc.rs` functions chosen at load time on libraries made byte by byte, `linux.rs`, `loaded.rs` (libraries through `loads` and the Java stand-in) and `x86_64.rs` what the x86-64 Linux host runs, with `x86_64/` the libraries the NDK built for it (`jnidemo.cpp` is the fixture app's) and `build.sh` that builds them)
- `tests.rs` (what the tests share, such as the check that pages are given back)
- `thread.rs` (Android's thread pointer block, thread-local variables, and a thread's end)
- `wide.rs` (wide characters)
- `window.rs` (`ANativeWindow`: a surface a library draws in, as pixels in memory)
