# crates/emu-elfload: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The loader of an app's arm64 native libraries for `host_app` on an Apple silicon Mac (#5573). `build.rs` compiles `src/` a second
time, as the library ART's process loads, and `lib.rs` embeds it. `emu-elfmath` judges every number of a file, `emu-libset` says
which library comes next, and this crate maps, writes and calls.

- `activity.rs` (`NativeActivity`: an activity in a library, and what it is told)
- `android.rs` (the end of a process that calls what the host doesn't have, with the names)
- `arch/` (what depends on the CPU, arm64 so far: `arm64/calls.rs` arguments Android and Apple pass differently, variable ones and those on the stack; `arm64/entries.rs` the entries in assembly, as macros a module invokes; `arm64/thunk.rs` the instructions written at run time)
- `assets.rs` (the app's assets, through its `AssetManager`)
- `bionic/` (Android's C library over the Mac's: `mod.rs` the table by name, `checked.rs` the fortified functions, `data.rs` variables that libraries read, `proc.rs` the files of `/proc`, `zlib.rs` the Mac's zlib, `events.rs` `epoll`, `eventfd` and `timerfd` on kqueues, `files.rs`, `fonts.rs` the phone's fonts by their paths, `kernel.rs` Linux's system calls, `maps.rs` memory, locks and `poll`, `print.rs` the printf family with Android's `long double`, `process.rs` limits, properties and memory by size, `signals.rs` signal numbers, sets and handlers, `sockets.rs` addresses, options and messages without a network, `streams.rs` `FILE`s, `text.rs` characters and locales, `users.rs` users and groups, `threads.rs` mutexes, semaphores, keys and a thread's exit)
- `bitmap.rs` (`libjnigraphics.so`: a Java Bitmap's size and pixels)
- `configuration.rs` (`AConfiguration`: the phone's language, screen and keyboard)
- `dl.rs` (`dlopen`, `dlsym`, `dlclose`, `dlerror`, `dladdr`, `dl_iterate_phdr`)
- `exports.rs` (what a library gives to others: names, addresses, thread-local variables)
- `gl.rs` (EGL and OpenGL ES for an app's own renderer, from simee's ANGLE on SwiftShader; a window's surface is drawn off screen and copied at each swap)
- `input.rs` (`AInputQueue`, `AInputEvent`: the touches and keys of a window an activity in a library draws)
- `java_gl.rs` (Java's own OpenGL ES and EGL classes: one function for all their natives, over `gl.rs`)
- `jni.rs` (the JNI environment a library gets, `RegisterNatives` and `Java_*` functions, `FindClass`)
- `lib.rs` (`LIBRARY`, the embedded bytes, and what keeps a file from doing harm before its code runs)
- `library.rs` (one library, from its file to its functions: read, map, link)
- `loads.rs` (`Runtime.nativeLoad`: which libraries are loaded, in `emu-libset`'s order, and running their code)
- `looper.rs` (`ALooper`: a thread's Looper, and the files a library has it watch)
- `memory.rs` (the image and the pages of code written at run time)
- `os/` (what depends on the host's operating system, macOS so far: `macos/sys.rs` the system calls, declared by hand, the library links no crate; `macos/errno.rs` error numbers and their texts, as Android has them)
- `plan.rs` (a file's headers, tables and relocations, from its bytes)
- `quad.rs` (Android's 128-bit `long double`: arithmetic and text)
- `said.rs` (what the loader and the log say, on the standard error the process began with)
- `tests/` (`made.rs` builds libraries byte by byte; `many.rs` several at once, `java.rs` a stand-in for ART, `mac.rs`, `registers.rs`, `calls.rs`, `bionic.rs`, `pure.rs`)
- `tests.rs` (what the tests share, such as the check that pages are given back)
- `thread.rs` (Android's thread pointer block, thread-local variables, and a thread's end)
- `wide.rs` (wide characters)
- `window.rs` (`ANativeWindow`: a surface a library draws in, as pixels in memory)
