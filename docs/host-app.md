# host_app: an app's screen with no emulator (experimental)

This page is about Android up to [iOS apps](#ios-apps), which are at the end.

`host_app` (#4487) starts an APK's activity on **host ART**, Android's runtime as a process on this host, does a
list of steps in it, says what each showed, and ends. No device, no emulator, no KVM, and nothing left running unless the
call asks for it ([Runs that stay](#runs-that-stay)).
[`prototype` with `device: host-art`](prototype.md#with-no-device-host-art) keeps its app running in its own way. A patch to
the spec's data, its state or a whole node changes that app; another window, theme, storage or asset takes a new one.

It is experimental. No Android system runs behind the app: simee answers what the app asks of one, and where it
only had a default answer it says so. Use it to see a screen quickly; use a device to decide that an app works.

```bash
simee host-app app-debug.apk --install                      # start the launcher's activity and list its elements
simee host-app app-debug.apk --step 'tap Settings' --step 'screenshot settings.png' --step back
simee host-app app-debug.apk --steps-file login.steps --strict
simee host-app --from "Pixel 9"                              # the app in front of a running emulator or simulator
simee host-app push app-debug.apk --to "Pixel 9"            # the other way: onto a device, booted if it is off
simee host-app setup                                        # what this computer needs for it, and getting it
```

The method is `host_app` (`simee call host_app '{...}'`, and an MCP tool, a task there). It takes an APK, [an iOS app](#ios-apps) or
[an app on a device](#from-a-device). It has a native path only: the stock path, the same steps on a booted device, doesn't exist yet (#5583).

## What it needs

An Apple silicon Mac or Linux x86_64, with the runtime, layoutlib and system image that
[host_test](host-test.md)'s `framework` takes; `--install` fetches the first two, checked against their pins. The
first run also builds a small C library, which needs a C compiler (`xcode-select --install`, or gcc or clang).

### Getting it in one call

`host_app_setup` says whether this computer can run an app at all, what is missing, and gets it (#6466):

```bash
simee host-app setup --dry-run                                         # what is missing, and how large; changes nothing
simee host-app setup                                                   # asks, then gets it
simee host-app setup --platform ios --runtime 26.5
simee call host_app_setup '{"platform": "android", "dry_run": true}'   # the same over the API; `confirm: true` is the yes
```

`ready: true` means that an app can start. Each of `items` has a `status`. `needs_license` names a license to read: nothing
under it is downloaded until a call says `accept_android_sdk_license: true`. `needs_action` is for you to do, such as
installing a C compiler or Xcode. Without the optional `simee-renderer` an app has no OpenGL ES, and without the `boot-image` it starts slower.

## From host_app to a device

`host_app_push` puts the app on an emulator or simulator and opens it there (#6468). It boots the device when it is off:

```bash
simee host-app push app-debug.apk --dry-run          # which devices can take it, and why not
simee host-app push app-debug.apk --to "Pixel 9"     # boots it if needed, installs, opens
simee host-app push Build/App.app --to "iPhone 17"
simee call host_app_push '{"app": "/path/app-debug.apk", "device": "Pixel 9"}'
```

- `app` is an `.apk`, a directory of splits or a `.app` built for the simulator.
- The platform, the OS version and the CPU libraries are checked before anything boots.
- The same build already there isn't installed again (`installed: false`).
- An app there with another signature is refused: replacing it would delete its data. Nothing is uninstalled.
- The app's data doesn't come along yet (#6469), and physical devices aren't supported yet.

## Boot image

On a Mac and on Linux, simee compiles the part of Android that every app uses at its start, once, on the user's own machine, and later runs
start from the result (a boot image, #5702). It takes about 8 s, 18 MB on disk and 150 MB of memory while it is made.
`--install` makes it before the run; `simee serve` makes it after the first run that had none, at low priority; any other run
goes without and says so in `no_boot_image`. The answer's `boot_image` says whether this run had one.

- Which code goes in comes from a run of simee's own sample screen, in the sandbox. Nothing of an app's goes in.
- The table of the system's fonts is kept with it (0.7 MB). A run maps it, as an app on a phone does, where building it takes over 20 ms.
- The images are in `simee/host-art/host-app/boot-image` in the SDK's folder, which only the user can write to. A start uses one
  only if its owner, its mode and the SHA-256 of each file are still what they were; otherwise the run goes without it
  and another is made. An app in the sandbox can read it and not change it.
- It is at an address of its own, drawn at random when it is made. After the Mac has restarted, the server makes another at a
  new address, as macOS does with its own shared libraries.
- One that fails isn't tried again until the runtime or the system image changes. Deleting the folder starts over.

### The prototype template

A prototype's app has the code of the template it was stamped from, so simee compiles that code once too and every
prototype starts from it (#5729). It takes about 7 s, 10 MB on disk and 120 MB of memory while it is made. It is made when a
boot image is there: by `--install` before the run, and by `simee serve` after the first prototype that ran without it. The
answer's `compiled` says whether this run had it.

- It is compiled from the template simee stamps from and from what a run of simee's own sample spec used, never from the app
  that asked for it. A run uses it only if its APK's dex files have the template's names, checksums and sizes. Any other
  app, and a prototype stamped from another template, starts as before.
- The compiler is confined as an app is. What it makes is in `app-code` beside `boot-image`, kept and checked in the same way,
  and belongs to one boot image: after a new one it is made again.
- Only the code a start uses is compiled, because ART on a Mac copies compiled code into each app's memory.

## Bundles

Many apps come as a base APK with splits. `host_app` takes an `.apkm`, an `.xapk`, an `.apks` or a directory with the
APKs in it, and uses the base, every feature, and the splits for this host's ABI (arm64-v8a on a Mac, x86_64 on
Linux), English and the density nearest to the screen's 420 dpi. It unpacks them once and keeps the last few. Parts of different apps or versions are refused.

## From a device

`host_app` also takes the app from a running emulator or simulator, in place of a file:

```bash
simee host-app --from                                     # the app in front of the one device that runs
simee host-app --from "Pixel 9" --app com.example.shop --step observe
simee host-app --from "Pixel 9" --dry-run                 # would the app in front run here, and if not, why?
simee call host_app '{"from_device": "emulator-5554", "bundle_id": "com.example.shop", "steps": ["observe"]}'
simee call host_app '{"from_device": "emulator-5554", "dry_run": true}'   # the app in front: would it run here?
```

`from_device` is an emulator's serial or AVD name, or a simulator's UDID or name. Without `bundle_id` it is the app in
front. The APK set, or the `.app`, is copied from the device and run as a file is, in the sandbox unless the call says
otherwise. Nothing is installed or changed on the device, and it keeps running. The app's data doesn't come along (#6469).
The answer has `from: {device, bundle_id, version, copied, path}`: `path` is the kept copy, which `apk` or `app` takes.

Before anything is copied, the app is checked, and each refusal says what to do instead:

- the launcher or a system app (the refusal lists the apps you installed);
- an app that isn't installed;
- native libraries, none of them for this host's CPU;
- a `minSdk` newer than the Android that host ART is;
- on iOS, a simulator whose iOS version `host_app` wasn't walked on (`runtime` names another, `force` tries it all the same),
  or a build that isn't for a simulator on Apple silicon.

`dry_run: true` does these checks and nothing else, and answers `{supported, reason?, from: {device, bundle_id,
version?}}`. A refusal about the app or this host is `supported: false`; an error means the device couldn't be read. A
runtime that isn't installed yet isn't a refusal.

Copies are kept in simee's cache (`host-app-from`) under the app's identity: its package or bundle id, its version, and
the sizes and SHA-256 of its files (on iOS, what `install`'s `if_changed` compares). A second start of the same build
copies nothing. Past 4 GiB the longest unused copies are deleted, except any used in the last hour. A copy reports its
progress and stops when the call is canceled. On iOS the files are cloned where the file system can, and the app never
runs from the simulator's own folder.

Native only, as `host_app` is. Copying from a physical Android phone hasn't been tried.

## The sandbox

The app's code is confined before it starts. It can write only in its run's own folder, which is gone afterwards, and
read that, the runtime, its APK and the system files its runtime needs. It has no network of any kind, can't start
another program, can't signal, trace or read the memory of another process (yours included), and gets none of your
shell's environment and none of your open files. The answer has `sandboxed: true`.

**On a Mac the sandbox doesn't hide what your other programs were started with.** The app can read the start commands and the environment of
the programs you run, access tokens in them included. macOS has no sandbox rule that stops it. Confined, an app has no network and so no way to
send them out. With `--no-sandbox` it has your network ([The network](#the-network)): run only apps you trust that way. On Linux the app can't read them.

- **When the sandbox can't be set up, the app isn't run.** `--no-sandbox` (`sandbox: false`) runs it as you, with your
  files and network. Use that only for an app of your own.
- **Each run tests the sandbox first.** It starts a process confined the same way and has it try to read, create and
  truncate a file outside, open a socket of each kind, attach to and signal this process, set up io_uring and start a
  program; the run is refused if one of them works. On a Mac it has it start a program, and the app's process starts beside
  that test, already confined: it sets up Android's own part and opens nothing of the app's until the test has passed. When
  it fails, that process is killed and the run is refused.
- **On a Mac it is `sandbox-exec`.** Apple marks that program as deprecated and still ships it (seen in macOS 27.3.1).
- **On Linux (x86-64) it is the kernel's own, no helper program and no root:** [Landlock](https://docs.kernel.org/userspace-api/landlock.html)
  for files and a seccomp filter for system calls, both set in the app's process just before it starts. It needs
  **Landlock version 3, Linux 6.2**: `landlock` in the list of `cat /sys/kernel/security/lsm`. Version 3 is the first that stops `truncate` on a file the app may only
  read; before it the filter would have to forbid `truncate` altogether, and the run's own folder couldn't be shrunk.
  A kernel with less, with Landlock off, or another CPU is refused with the feature it lacks and `--no-sandbox`; the app
  never runs half confined. User namespaces aren't used, so nothing about them (a container, AppArmor's restriction of
  them on Ubuntu) matters.
- What it may read besides the run's folder, the runtime and its APK: the program's loader and libraries (the ones
  `ld.so --list` names, glibc's), `/etc/ld.so.cache` for the loader, `/dev/urandom` for random numbers,
  `/sys/devices/system/cpu` for the processors ART may use, and its own `/proc/PID` for its memory map and its threads.
  Another process's `/proc/PID`, with its memory and environment, is not there to read.
- **With simee's Android renderer installed, also the system libraries ANGLE links, as files** (owner's decision, 29 December 2026,
  [#5841](https://github.com/auto-mobile-oss/simee/issues/5841)): the files `ld.so --list` names for the renderer's `libEGL.so`,
  `libGLESv2.so` and `libvk_swiftshader.so` (`libX11.so.6`, `libXext.so.6`, `libxcb.so.1` and through them `libXau`, `libXdmcp`, `libbsd` and
  `libmd`, besides glibc's), each read-only, by its real path. ANGLE's `libGLESv2.so` needs them listed in its dynamic section, and the
  loader opens them before anything runs, though the headless mode uses none. Nothing else is opened for it: no folder of the system, no
  X server and no socket, no network, no write, and the filter is the same. One the loader can't find is left out: the app then has no OpenGL
  and the log says why. Without the renderer's folder in a run, the rules are what they were. A Mac's profile is unchanged.
- What the filter refuses (with `EPERM`) besides all of `socket` (Java code that opens a datagram socket gets one that
  nothing reaches, made of a pair of the process's own; sending fails as without a network): connecting, binding and accepting on an inherited
  socket, and a pair of sockets that isn't of streams or sequenced packets (a datagram socket can send to any socket it
  names); `ptrace`, `process_vm_readv`, `pidfd_open` and `kcmp`; a signal to anything but the process itself, and
  `F_SETOWN`, `F_SETOWN_EX`, `FIOSETOWN` and `SIOCSPGRP`, which have the kernel send one; limits (`prlimit64`) of any
  process but itself; io_uring, file handles (`open_by_handle_at`), `execveat`, `memfd_create`, `userfaultfd`, `bpf` and
  `perf_event_open`; System V shared memory, semaphores and message queues, and POSIX message queues (`mq_*`);
  `inotify`, `fanotify` and `F_NOTIFY`; `F_SETLEASE`; `setsid` and `setpgid`, so that a child stays in the group the
  run's end stops; namespaces, mounts (`open_tree`, `open_tree_attr`, `fchroot`) and kernel modules; `quotactl` and
  `quotactl_fd`; and a file's mode, owner, times, attributes, flags, write hint and extended attributes, by name
  (`setxattrat`, `removexattrat` and `file_setattr` among them) or by a descriptor opened for reading (Landlock doesn't
  cover them). `clone3` answers "not implemented", which glibc takes as a cue to use `clone`, whose namespace flags are
  refused. Calls of another architecture, and x32's, end the process.
- **An `ioctl` is allowed for six commands and answers `ENOTTY` ("not a terminal", what a descriptor that doesn't know
  a command says) for every other one:** `TCGETS` and `TIOCGWINSZ` (is this a terminal, and how wide), `FIONREAD` (how
  much there is to read), and `FIONBIO`, `FIOCLEX` and `FIONCLEX` (descriptor flags). A command that changes a file or a
  folder through a descriptor opened for reading (fs-verity, a file's version, flags and attributes, an encryption
  policy, a subvolume) is no check of Landlock's, so the filter names what is allowed and not what isn't. A run of the
  Playground asked for `FIONREAD` only (seen with `strace -f -e trace=ioctl`, besides one probe of f2fs that is answered
  the same way and one for `userfaultfd`, which the filter refuses); the other five are the start of the list.
- **A call the kernel's table doesn't have answers "not implemented" (`ENOSYS`)**, as a kernel that is too old for it
  would, and glibc and ART take that. `sandbox_syscalls_x86_64.tbl` is that table and `sandbox_allowed_x86_64.txt` names
  every call of it that the filter lets through; a test compares them, so a call added to the table shows in review.
- **On macOS `host_app` hasn't been tested with System Integrity Protection on**, which is how macOS ships. The runs so
  far were on Macs with it off.
- **What it doesn't stop.** An app can still see whether a file exists anywhere on the machine and read its size, times and
  owner, and read its extended attributes (Landlock has no right for that); read its own `/proc/PID`, whose `net` lists the machine's connections and
  sockets (a thread's `task/TID/net` is in the same folder, so no narrower rule is possible); use as much processor
  time and memory as it likes until `--timeout-s`; start threads and child processes; start the program it runs in
  again, and the dynamic loader with a file of its own as the argument, which runs confined the same way (no other
  program starts); change the priority or processor of another process of yours (`setpriority`, `sched_setaffinity`:
  the runtime sets its own threads' by thread number, which a filter can't tell from another process's); and run code of
  its own that it writes into its own memory. Landlock before version 6 doesn't scope signals or abstract sockets;
  the filter does the same on every version.

## Native libraries

On an Apple silicon Mac, `host_app` loads the APK's own `lib/arm64-v8a` libraries, and on Linux x86_64 its `lib/x86_64` ones
(#5573): `System.loadLibrary`, the libraries they need, JNI, C++ exceptions, thread-local variables and `dlopen` work as on
Android. The code runs as it is, in the same confined process, with Android's C library answered by the host's (macOS's, or
glibc: `emu-elfload`, one crate for both, and `docs/research/elfload-x86-64.md` for what Linux does differently).

- **On Linux the thread pointer stays glibc's.** A library whose code reads another of bionic's slots, or reaches a variable
  by an initial-exec offset, is refused when it is loaded, with the instruction. Android's own NDK builds read only the
  stack guard and the pointer to the block, which mean the same on both sides.
- **An APK without a library for the host's ABI runs without them, as before.** On Linux an APK with arm64 libraries only
  lists them as `library`; on a Mac it is refused.
- **On Linux a library has windows, input queues, loopers, the app's assets, bitmaps, the phone's configuration and, with simee's Android
  renderer installed, OpenGL ES and EGL, as on a Mac** ([#5841](https://github.com/auto-mobile-oss/simee/issues/5841); [OpenGL](#opengl-es)
  says how, and what the sandbox does to it). Without the renderer a library that asks for OpenGL ends the run with the function's name.
  A library that opens the phone's fonts by their paths (`open`, `openat`, `fopen`,
  `stat` and the rest of the file functions, with their 64-bit names) finds the files of the folder `Natives.systemFonts` names, as on a Mac;
  only a name directly below `/system/fonts/` (and the list, `/system/etc/fonts.xml`) is answered that way, any other path is glibc's.
- **A library is read whole into memory, and its code is looked through for what it reads of the thread pointer** before it
  runs; the cost is in `docs/research/elfload-x86-64.md`.

- **A function simee has no answer for ends the run**, and `error` names it and the library. It is never a stand-in that
  returns 0. Functions are added as apps need them.
- Of Android's own libraries, the C, math, dynamic linking and log ones have functions so far. Graphics, media, zlib and the
  NDK's bitmap, asset and window functions have none yet.
- An APK without libraries for the host's ABI runs without them. They are listed as `library`.

### OpenGL ES

With simee's Android renderer installed (`emu -provision-renderer`; nothing is fetched for a run, and without it the phone says it has no
OpenGL), an app's own library, Java's `GLES10` to `GLES32`, `EGL14` and `GLSurfaceView`, and a `SurfaceTexture`'s pictures in the app's own
OpenGL (`updateTexImage`) work on a Mac and on Linux x86_64 through one set of modules (`emu-elfload`'s `gl`, `java_gl` and `film`).
`host_app` finds the renderer's `gles_angle` folder the way the emulator does and tells the app's process where it is.

- **It draws on the CPU.** ANGLE's OpenGL ES 3.1 runs on SwiftShader's Vulkan, so there is no GPU and no Vulkan for the app. A window is
  drawn off screen and copied at each swap.
- **On Linux it asks ANGLE for its headless Vulkan display** (`EGL_PLATFORM_ANGLE_NATIVE_PLATFORM_TYPE_ANGLE` set to
  `EGL_PLATFORM_VULKAN_DISPLAY_MODE_HEADLESS_ANGLE`, from `EGL_ANGLE_vulkan_display`), so it needs no `DISPLAY`, no Wayland and no
  `/dev/dri`. ANGLE's default display wants X11: with a `DISPLAY` that names no server it fails to initialize, and without one it has
  only configurations with an alpha channel and none for a window, where Java's `GLSurfaceView` asks for 8 bits of each color and none of
  alpha. An ANGLE that doesn't know the mode is asked again with its default.
- **The calling convention is Android's on both CPUs.** x86-64's System V convention is the same on Android and here: arguments past the
  registers take eight bytes of the stack each, and clang's callers widen a byte to 32 bits. So on Linux what a library calls is ANGLE's own
  function, and the Mac's wrappers for the many-argument functions (`glTexImage3D`, `glBlitFramebuffer`, ...) and for byte arguments are
  not built there. Java's natives read the arguments in registers and on the stack through `emu-elfload`'s `arch`.
- **ANGLE is the host's own library, loaded with `dlopen` in the app's process** and not by the loader of the app's libraries, so
  its thread-local variables, its use of glibc and its own `dlopen` of SwiftShader (from the folder, through the ICD file there) are
  the system's, beside the loader whose thread pointer stays glibc's.
- **In the sandbox it works, with the system's X11 libraries readable as files.** ANGLE's `libGLESv2.so` links `libX11.so.6`, `libXext.so.6` and
  `libxcb.so.1` (and through them `libXau`, `libXdmcp`, `libbsd` and `libmd`), which the headless mode doesn't use and the dynamic loader needs
  before anything runs. The sandbox lets the app's process read those files, exactly those that `ld.so --list` names for the renderer's three
  libraries, and nothing else ([The sandbox](#the-sandbox) says what is and isn't opened). The system call filter, tried alone around ANGLE and
  SwiftShader drawing off screen, refused nothing they asked for. The Vulkan loader inside also looks in `/usr/share/vulkan`, `/etc/vulkan` and
  `/sys/class/drm`, which the sandbox refuses and the loader takes as a folder with nothing in it.
- **Its three tests (`e2e_host_app`) run in the sandbox, wherever the renderer is installed.** Without one they say `not run:`. The CI job
  `host-app` installs it with `emu -provision-renderer` (`scripts/ci/host-app.sh`), so there they run confined.

## Keys

An app that keeps keys in `AndroidKeyStore` finds it (#5806): AES, HMAC, RSA and elliptic curve keys are made, imported, used and
deleted by Android's own provider, and simee is the service behind it. A key does only what it was made for, with the same
errors as on an Android 16 emulator in a test screen that tries each kind.

- The keys are in the app's process and end with the run. None is put in the Mac's keychain, and none is read from it.
- `KeyInfo` says software, as on an emulator. A StrongBox key is refused as on a phone without one. So is a key with an
  attestation challenge: simee makes no certificate that vouches for a key. An emulator does make one.
- There is no screen lock and no fingerprint, so a key that asks for its owner can't be made.
- Ed25519 keys and importing a wrapped key are refused.

## Steps

| Step | What it does |
|---|---|
| `observe` | lists the window's elements (`elements`, as the `observe` method does) |
| `screenshot [PATH]` | a PNG of the 1080 x 2400 screen (2400 x 1080 when it is turned), in the answer when there is no path |
| `tap TEXT`, `tap X,Y` | taps the element whose whole text or description is TEXT, or a point |
| `hold TEXT`, `hold X,Y` | a long press |
| `swipe X,Y X,Y [MS]` | a drag from the first point to the second |
| `text TEXT` | types into the focused field |
| `back` | the back button |
| `network offline`, `network online`, `network 3g`, `network latency_ms=800`, ... | changes the network ([Shaping it](#shaping-it-and-changing-it-between-steps)); Android, on a network |

Each step's answer waits until the app has drawn what it asked to and its other threads are done, for up to 10 seconds; an
animation that never stops is given 1.5.

A step that can't be done ends the run (or only the call, in one [that stays](#runs-that-stay)), and the ones after it are not in the answer. Every step says what the
window's texts are, which activity is on top and whether the app went `home`.

## Runs that stay

With `keep: true` the app stays running after the call, and later calls go on in it (#5838). Android and iOS work the same way:

```bash
simee serve &                                            # the app lives in the server, not in the command
simee host-app app-debug.apk --step 'tap Settings' --keep   # prints the run's name, such as 4711-1
simee host-app step 4711-1 'tap Network' 'screenshot net.png'
simee host-app runs
simee host-app stop 4711-1
```

Over the API these are `host_app {apk, keep: true}`, `host_app {run, steps}`, `host_app_runs {}` and `host_app_stop {run}`.

- **The name** is the server's process id and a number, so a name from an earlier server never reaches another app. An
  ended run's name answers with why it ended.
- **Steps.** A call about a run takes `steps` (`observe` without any) and `timeout_s`, and its `steps` are numbered and
  answered as in the first call. Everything else was settled at the start and is refused: the sandbox, the network, the
  permissions and the dependencies can't be changed in a running app. One call at a time is in the app; another waits for its turn.
- **A step that can't be done** ends that call, not the run. A crash ends the run, and so do a canceled call and one past its
  `timeout_s`, because the app is then in the middle of a step: `running` is false and `output` has what its process printed.
- **`exact` is about the whole run**, so one that became `false` stays so. `stood_in` lists only what is new.
- **An unused run ends** after 300 s without a call, or `idle_s` (1 to 3600), and every run after 24 hours. Listing runs isn't a use.
- **When the server stops, so does every app it kept**, before the server is gone. When it is killed, the app sees that its
  steps' pipe has closed and ends itself. An app too stuck to see it is ended by the next start of a kept app, which finds its record.
- **Eight runs at most** stay at once. One more is refused, and the answer names those there are.
- **The sandbox is the one of a single run**, with the same test before the app starts. The run's folder, where the app keeps
  its data, is there as long as the run and is deleted with it.
- A server is needed: without one a `simee` command says so, as the app would end with the command.
- On iOS, don't rebuild the `.app` in place while it runs: the app reads its files from there. Build to another folder or stop the run.

## Later starts

Where an APK's code is packed so that Android's runtime can't map it, `host_app` starts from a copy it keeps under
`simee/host-art/host-app/apks` in the SDK. The runtime checks every byte of an app's code when it opens it. Once it has
done that for such a copy, simee leaves a note beside it (`.dm`), and later starts skip that pass, as a phone does it once,
when it installs the app. Each class is still verified when it is first used.

The note holds for that copy and that version of the runtime only: if the copy, the note or the runtime changed, all of
the code is checked again. Changes are told by the copy's size, inode, times and the checksums its directory lists, not by
reading it whole, so damage to the disk that changes none of them goes unnoticed. An APK used where it is gets no note.

## The network

In the sandbox, the default, the phone is in flight mode. Without it (`--no-sandbox`, `sandbox: false`) the phone is on Wi-Fi, and the app's
connections are your computer's; the answer has `network: true`. `--no-network` (`network: false`) keeps such a run in flight mode, and
`network: true` in the sandbox is refused.

- The app is told what a phone on Wi-Fi tells it: an active, validated, unmetered network with internet, its link, and Wi-Fi switched on. Its network callbacks are called.
- TCP, UDP and name lookups are your computer's. `127.0.0.1` is your computer too, so an app can reach a server you run there. An app without
  `android.permission.INTERNET` gets no socket, and plain HTTP is refused where the app's own settings refuse it, as on a phone.
- HTTPS works from Java and Kotlin, and certificates are checked as on a phone: the app trusts the system image's own certificates and what its
  `networkSecurityConfig` says. There are no certificates a user added.
- `dns` (`--dns` as JSON) gives the run its own names: `{"hosts": {"api.example.com": "127.0.0.1"}}` answers a name before anyone is
  asked, for a server of your own under its real name, and `"servers": ["127.0.0.1:5353"]` are asked for every other name in place of
  your computer's resolver (port 53 unless said, UDP, and TCP for an answer that is cut off). Java's and Kotlin's lookups,
  `DnsResolver` and native libraries' `getaddrinfo` all go by it. A certificate is still checked against the name asked for.
- An app's own native libraries have the same network: their sockets and name lookups are your computer's, an app without the
  permission gets no socket, and the system's certificates are at the paths a phone has them (`/system/etc/security/cacerts` and
  `/apex/com.android.conscrypt/cacerts`), for a library with its own TLS. On a Mac they see `lo` alone in `getifaddrs`, and
  `android_res_nquery`, the NDK's raw DNS question, finds no network.
- A `WebView` still loads nothing.
- A `PendingIntent` that asks or listens for a network is sent once, when the Wi-Fi is what was asked for, and never otherwise.

An online phone here still lacks what these would show an app, and `stood_in` names none of them:

- **A captive portal check.** The network is called validated without one, also when your computer has no internet or is behind a
  portal.
- **A VPN.** There is no VPN network, and the Wi-Fi says it isn't one. A VPN of your computer carries the app's traffic unseen.
- **A proxy from the settings.** `getDefaultProxy` is null and there is none to set; your computer's proxy settings aren't read.
- **DNS-over-TLS (Private DNS).** Names are asked in the clear, by your computer's resolver or `dns`'s servers.

On a Mac these checks are run by hand: CI's `host-app` job is on Linux. `cargo nextest run -p simee --test e2e_host_app
--run-ignored all` runs them. With `SIMEE_E2E_HOST_APP_EMULATOR` set to the serial of a running emulator two of its tests compare
host ART with it, and with `SIMEE_E2E_HOST_APP_PUBLIC` set to an `https` URL one asks that public server; by default nothing
leaves your computer.

### Shaping it, and changing it between steps

`network_shape` (`--network-shape` as JSON) says what network the run starts with, and a `network` step changes it for the steps after
it (#6177). Both take what the `network_shape` method takes and check it as that method does: `preset` (`offline`, `3g`, `edge`,
`lte`, `lossy`, `very-bad`, `none`), `offline`, `latency_ms`, `down_kbps`, `up_kbps`, `loss_pct`,
`fail: {kind, host?, limit?, duration_s?}` and `rules`.

```
simee host-app app.apk --no-sandbox --network-shape '{"preset": "3g"}' \
  --step 'tap Sign in' --step 'network offline' --step 'tap Refresh' --step 'network online' \
  --step 'network latency_ms=800 loss_pct=5' --step 'tap Refresh'
```

A `network` step is `network PRESET`, which replaces what there was; `network offline` or `network online`, which keeps the rest;
`network none`, no shaping; or `network FIELD=VALUE ...`, which keeps the rest too, with `fail` and `rules` as JSON without spaces
(`network fail={"kind":"dns","host":"api.example.com","limit":2}`). An unknown field or a value out of range ends the run at that
step (`step_failed`); in `network_shape` it is refused before anything runs, as is either of them on a run without a network.
Each step of a shaped run has `network: {profile, hits}`: the profile in force after it and the calls `fail` failed, with `fail`
and whether it ended, as `network_state` has them.

The shaping is done by a library in the app's own process, the one iOS simulators' shaping uses (`sim-netshape`'s `netshape.c`),
at the C library's socket calls and `getaddrinfo`. So `java.net`, `java.nio` and the app's native libraries see one profile.

- A server on your computer's `127.0.0.1` stands for a remote one and is shaped. A port the app itself listens on over TCP is not.
- `latency_ms` is a round trip: a new TCP connection pays it for its handshake and again for the first answer, and each answer on an
  open connection pays it once. A name lookup pays it too.
- `down_kbps` and `up_kbps` are shared by the run's connections.
- `loss_pct` is not packet loss as the emulator's is, since nothing here sees packets. Each new TCP connection has that chance of
  waiting a retransmission (1 s, doubling; it times out after 6), each read or write that chance of a stall of 200 ms plus
  `latency_ms`, and that share of UDP datagrams sent is dropped.
- `fail`: `refused` answers new connections with "connection refused", `dns` answers that a name doesn't exist. An app may remember
  a failed lookup for some seconds.
- `rules` give hosts their own values, by name, address or CIDR. While one keeps a host online, the phone keeps its network and
  calls to the offline hosts fail.

Offline with no host kept online is flight mode. The default network and every other callback that had it get `onLost`;
`getActiveNetwork()` is null; the flight-mode setting reads 1, Wi-Fi reads off, and `AIRPLANE_MODE_CHANGED`, `CONNECTIVITY_ACTION` and
Wi-Fi's broadcasts reach the receivers the app registered. The TCP connections already open are aborted (`ECONNABORTED`), new connections and datagrams
fail as unreachable and no name but `localhost` resolves. Back, the callbacks get `onAvailable` and capabilities with `VALIDATED` for
a new `Network`,
first without it.

An emulator under `network_shape {offline: true}` and back tells an app the same callbacks, broadcasts and state, and ends and fails
its connections with the same errors (compared on Android 16; `e2e_host_app` compares them again with an emulator that is running).

Where this differs from a phone or an emulator:

- A datagram still arrives on a socket that was open and connected to nobody.
- A `ContentObserver` on the flight-mode setting isn't called, and `android_res_nquery` finds no network either way.

## What stood in for the system

`stood_in` lists what got only a default answer, at the start and then for the step that used it first:

| `kind` | What it is |
|---|---|
| `service` | a call to a system service that simee has no answer of its own for |
| `native` | a framework function in C++ that isn't there |
| `library` | a native library in the APK that doesn't load on this host: see [Native libraries](#native-libraries) |
| `outside` | another app, a dialog, a share sheet, the on-screen keyboard, the network, a broadcast nothing here receives or answers, one the system keeps |

`from` is the app's own line that asked, when there is one. An entry has `harmless`, with the reason, when it is on
the reviewed list (`sim_core::host_app`): someone read what the framework does with the answer, and it can't
change what the app does or shows. `exact` is true only when every entry is on that list. **`exact: false` means
the screen may differ from a device's; `exact: true` doesn't promise that it won't**: the limits below hold either way.

`--strict` ends the run at the first entry that isn't on the list (`status: refused`), and refuses an APK with an
unreviewed native library before it starts.

The list has 60 entries: all that starting our Playground app uses on Android 15 and 16, and most of what 18 steps through it do. A copy of
that app without its native library starts under `--strict` with `exact: true`. Expect other apps to reach calls that
nobody has read yet; `stood_in` names them. A field that brings up the keyboard, a permission dialog, a name looked up
on the network and a native library that doesn't load here always make a run inexact.

## Known limits

- No on-screen keyboard is drawn, and `text` puts its characters straight into the field. A step that would bring one
  up lists it as `outside`.
- An app that hides the system bars is laid out as if they were still there, which is listed as `outside`.
- A window that forbids screenshots (`FLAG_SECURE`) is shown all the same.
- Pages of a pager that are off the screen are listed as if they were on it.
- A swipe's fling ends 75 to 143 px further along than on an emulator (three swipes of one list).
- The phone is one in flight mode unless it is [on Wi-Fi](#the-network), with an app that was installed a moment ago: an empty clipboard, no
  autofill service, and every system setting unset. An app that asks whether there is a network is told there is none,
  and that alone doesn't make a run inexact.
- Animations take their time, and a step waits for them, up to 1.5 s. `--no-animations` (`animations: false`) turns them off as
  a phone's developer options do: each is at its end at once. An app may behave differently then, and its own delays stay.
- A permission the user decides on is denied until the app asks for it, and then granted with no dialog shown (listed as
  `outside`). It is never refused. One that is given in the settings (all files, drawing over other apps) is granted when the app
  opens its screen there. `--grant PERMISSION` (`grant`) starts the app with one, as if you had given it before.
- Other apps don't exist. What every phone opens for an app that names no other (the browser, a share sheet, a screen of the
  settings, the choice of a file or photo, the home screen) is listed as `outside`: it opens and closes at once, so the app stays
  in front and hears that nothing was chosen. Starting any other app fails as it does where that app isn't installed.
- A `PendingIntent` is kept and sent as on a phone (immutable, one shot, changed, canceled) as long as the app or a library in it
  sends it. The ones it hands to an alarm, a notification or a widget are never sent, as nothing here sends them.
- An app gets the behavior of the version of Android it is built for (`targetSdkVersion`), from the lists in the system image
  that a phone goes by. Back goes to its `OnBackInvokedCallback`s when it is built for Android 16 and runs on it, or when its manifest says so
  (`android:enableOnBackInvokedCallback`), and to `onBackPressed` otherwise.
- The phone says it has a touch screen, Wi-Fi (switched off) and a speaker. It has no camera, SIM, Bluetooth, sensors or fingerprint reader.
  A native library's AAudio streams and OpenSL ES players play at a speaker's pace, so an app that keeps time by its sound goes on,
  but nothing is heard; one that records doesn't open (AAudio) or isn't made (OpenSL ES: `SL_RESULT_CONTENT_UNSUPPORTED`). OpenSL ES
  has the engine, an output mix and an audio player with a buffer queue (Android's simple one, or the plain one, which is the same) and
  PCM data (8, 16, 24 and 32 bits, and float through `SLAndroidDataFormat_PCM_EX`; up to eight channels, 8 to 192 kHz),
  its play, volume, effect send and Android configuration interfaces, and its callbacks on a thread of the player's own, in the order things happened. Not there: a recorder, a URI or file
  source, MIDI, 3D, metadata, and every effect (an effect that is asked for and not required is left out, one
  that is required fails with `SL_RESULT_FEATURE_UNSUPPORTED`). `SetPlayState(STOPPED)` keeps the queued buffers and starts the first
  again, `SL_PLAYEVENT_HEADATEND` is never sent, the engine lists only the interfaces it has, and an object
  gives them before it is realized. At most 32 players are alive at once.
- Video plays in H.264, VP8, VP9 and AV1, 8 bits a color, and sound in AAC and Opus, through `MediaCodec` and what is built on it, as ExoPlayer is:
  video onto a surface or into the app's buffers, sound as 16-bit samples. simee decodes both on the CPU in a process of its own, which starts
  with the first of them, is in a sandbox like the app's and sees nothing but what it decodes. A `simee` you build yourself needs
  `--features openh264,vp8,vp9,av1,aac,opus`; the released ones have them. There is no HEVC, no encoder, no `MediaExtractor` or
  `MediaPlayer`, and none of this on Windows.
- `AudioTrack` is silent, as the C audio interfaces are: a track takes sound at the speed a speaker plays it, tells its position and time,
  repeats, changes speed and calls back at its markers, so a player that keeps time by its sound runs at the right speed. It takes 8, 16, 24 and
  32-bit and float samples; compressed sound straight to the speaker is refused. An app that asks for audio focus gets it, and the volume
  stays as it is. There is no recording.
- With simee's Android renderer installed (`emu -provision-renderer` does that), an app's native library can draw with OpenGL ES 3.1 on a Mac
  and on Linux x86_64, as Flutter apps do ([OpenGL ES](#opengl-es)). The renderer's ANGLE and SwiftShader draw it on the CPU, so the app reaches no
  GPU, and a heavy scene is slower than on a phone. Java's own OpenGL classes (`GLES10` to `GLES32`, `EGL14`, `GLSurfaceView`) use the same one.
  There is no Vulkan ([#5841](https://github.com/auto-mobile-oss/simee/issues/5841)). Without the renderer the phone says it has no OpenGL. On
  Linux the sandbox lets the app read the X11 libraries ANGLE links ([OpenGL ES](#opengl-es)).
- All of an app runs in one process. A service that its manifest puts in another (`android:process`) runs in it too. If it can't be made
  there, as a browser's page processes can't, the app goes on as if that process had died, and the service is listed as `outside`.
  A browser can then show its home page, and no web page.
- A `WebView` is empty: the screen around it works, and each page the app loads fails, [on Wi-Fi](#the-network) too: one from
  elsewhere as a name that doesn't resolve (`ERR_NAME_NOT_RESOLVED`), the app's own too
  ([#6084](https://github.com/auto-mobile-oss/simee/issues/6084)). Its settings, history and cookies work as on a phone, and no
  script runs. One that is made is listed as `outside`, so `--strict` ends the run there.
- An app that asks to be the phone's app for messages, calls, the home screen and so on (a role) becomes it, with no dialog shown
  (listed as `outside`), and simee doesn't check that the app meets the role's conditions.
- An app's files are in the run's folder. One that has `/data/data/PACKAGE` written into it, rather than asking Android, finds
  nothing there.
- An app can draw by itself with a `Canvas` in a `SurfaceView` or a `TextureView`, and from its native library (on a Mac or on Linux) in a window
  or surface (`ANativeWindow_lock`, OpenGL ES), as an activity in a library (`NativeActivity`) does. A screenshot shows them all, and an
  `ImageReader` gets each picture drawn into its surface. Where OpenGL is there an app can use a `SurfaceTexture`'s pictures in its own
  OpenGL (`updateTexImage`), each copied there; the time it gives for one is when it was drawn, also where an app set another
  (`eglPresentationTimeANDROID`). `observe` lists nothing inside such a picture, as on a
  phone.
- A broadcast reaches the app's own receivers as on a phone: an ordered one by priority, each with the result of the one
  before, and only those its permissions allow; a sticky one is kept. Reaching none is on the reviewed list unless the app asked
  for a result, which another app might have changed. Of the system's own
  broadcasts only the battery's is sent, full and on a charger as on an emulator. Registering for another that a phone
  answers at once (the ringer mode, the state of Wi-Fi, USB or Bluetooth audio) is listed as `outside`; the rest are not,
  as if nothing had happened.
- On a Mac, `android.system.OsConstants` has Android's numbers for errors, signals, options and flags, and the calls in
  `android.system.Os` take them and fail with them. `AF_INET6` is still the Mac's 30, and what an error or a signal is called
  in a message is in the Mac's words. A flag or an option a Mac has nothing for is refused with that error's number, never passed on.
- A `native` entry never has a `from`, and under `--strict` the run ends after the piece of work that called it, not
  inside it.
- A native library that doesn't load here is listed because the APK has it, whether or not the app asks for it.
- One screen: 1080 x 2400 at 420 dpi, English (United States), light theme. It turns when the activity in front asks for
  landscape, in its manifest or with `setRequestedOrientation`, and back when an upright one is in front; a step's answer then
  has `screen`, and points are the turned screen's. Nothing else turns it: there is no sensor.
- `host_app`'s tests run our Playground: on an Apple silicon Mac and on Linux x86_64, both on Android 16. On the Mac
  it has also been tried once with ten published apps, in the sandbox: six drew their first screen, and the others stopped or
  stayed on a splash screen or a message.

## What works on a Mac and on Linux

The Mac's cells are from runs on Apple silicon (Android 16 runtime) on 2026-12-28. Linux's are from a pass on x86_64 on Android 15, with the Playground that CI built on main, on 2026-12-28 and 2026-12-29; the runtime has been Android 16's since #5706. CI's `host-app` job runs every test of `e2e_host_app` (the Playground, the fixtures, video, OpenGL and the boot image) confined, on Android 16 and its API 36 image, and on 2026-12-30 all of them passed; the cells below are the Android 15 passes and have not been re-taken. An empty cell means there is no result to give.

| Feature | Mac | Linux | Issue |
|---|---|---|---|
| Playground, 18 steps (`e2e_host_app`, all six tests, no skip) | passes, in the sandbox | passes | |
| Playground walked by hand, 15 screens, 33 steps | | passes; text, fonts and icons drew, but three tab labels break inside a word | #5816 |
| `host_test` end to end (`e2e_host_test`, ten tests) | | passes after a filter fix; one needs Bazel | |
| `emu-hostart`'s tests with `--run-ignored all` | pass | 55 pass | |
| Sandbox | `sandbox-exec`, on unless `--no-sandbox`; not tested with System Integrity Protection on | Landlock and seccomp, on unless `--no-sandbox`; refused on a kernel before Linux 6.2 | #5573 |
| `prototype` with `device: host-art` (`e2e_prototype_host_art`) | passes | not run: the test is compiled for a Mac only | #5814 |
| A stamped spec, layout and text, in `host_app --no-sandbox` | | runs, `observe` reads its texts | |
| The APK's native libraries | load (arm64-v8a), with simee's own loader | load (x86_64), with simee's own loader; windows, loopers, assets and bitmaps as on a Mac. Tried on 2026-12-29 with `--no-sandbox` (that kernel had no Landlock): the 15 tests of `e2e_host_app` pass | #5573 |
| OpenGL ES and EGL for an app: its library, Java's classes with `GLSurfaceView` and a `TextureView`, `SurfaceTexture` pictures (`e2e_host_app`, three tests, with simee's renderer) | pass | pass, the same lines as the Mac's (the Android 16 emulator's), tried on 2026-12-29 with `--no-sandbox` on a kernel with no Landlock; in the sandbox in the `host-app` CI job ([OpenGL ES](#opengl-es)) | #5841 |
| Shaders, glass, video | the Playground's Glass Effects screen (Haze, Compose's blur, an AGSL shader) draws as on an Android 16 emulator to within 8 of 255 a color, text's edges aside; ExoPlayer plays a VP8 and a VP9 video, and `MediaCodec` answers test screens for H.264, VP8, VP9, AV1, AAC and Opus as Android 16's own software decoders do (`e2e_host_app`; 2026-12-30) | not tried | #5702 |
| Bundles (`.apkm`), media session, broadcasts (`e2e_host_app`) | pass | pass | |

## iOS apps

On an Apple silicon Mac, `host_app` also starts an iOS app **built for the simulator**, as one process on the installed iOS
runtime's own libraries, with no simulator booted. It is for many small UI and screenshot tests of your own apps beside the simulator, not
instead of it. [How it works](design/host-app-ios.md), and [what was measured](research/ios-host-app.md).

```bash
simee host-app Build/Products/Debug-iphonesimulator/MyApp.app
simee host-app MyApp.app --step 'tap Settings' --step 'screenshot settings.png' --runtime 26.5
```

**Run only apps you built yourself.** The sandbox holds back a mistake, not an attacker: the app reaches the GPU driver and the service that
hands it the GPU, and it can read what your other programs were started with ([more](#the-sandbox-on-ios)).

### What it needs on iOS

Xcode with an iOS simulator runtime that it was walked on: **27.2 (24B8117) or 26.5 (23F77)**. Another version is refused, because a private
name it uses may be gone or mean something else; `--force` tries it all the same, and lifts nothing else. The first run
builds a small library with your Xcode, and so does the first after Xcode, the runtime or simee changes. simee ships no Apple file.

It is **untested with System Integrity Protection on**, which is how macOS ships. The runs so far were on macOS 27.3.1 with it off.

### Steps and the answer on iOS

The steps are the ones above but for `back`, which iOS hasn't got. X,Y are the picture's pixels: the screen is an iPhone 17 Pro's, 1206 x 2622.
`tap TEXT` takes an element's whole label, value or placeholder, or the first line of a row's label.

The answer has `bundle_id` in place of `package` and `activity`, and each step has `settled`: false when the screen was still changing after
3 seconds. `exact` is always false, since nobody has reviewed what the stand-ins change. `pid` is the app's process. Calls side by side are separate
processes, and the app ends with its call (#5838 is about one that stays).

### The sandbox on iOS

The app, the runtime's shader compiler, the process that serves the GPU and, with `--network`, the runtime's `trustd`, which checks certificates,
are each confined. Of your files the app reads and writes only its run's folder, which is its home and is gone afterwards. It has no network unless you give
`--network`, and it can't start or signal another program. The run ends with simee, also when simee is killed; a folder that stays behind then goes
with the next run.

**`--no-sandbox` (`sandbox: false`) runs all of them as you, with no sandbox: the app can read and change your files and use your network.**
Use it only for an app of your own. It has the network unless you also give `--no-network`, which then takes away the network and nothing
else. The run still ends with simee, though an unconfined app can leave the run's process group; the app itself is ended by its PID.

What the sandbox **doesn't** keep from the app:

- **What your other programs were started with.** The app can read the start commands and the environment of the programs you run, access tokens
  in them included. macOS has no sandbox rule that stops it. Without a network, the default, the app has no way to send them out. With `--network`,
  run only apps you trust.
- **Which files exist.** It can't read or list your folders, but for any path it names it learns whether something is there, how large it is and its dates.
- **Your Mac's own servers, with `--network`.** That switch lets the app connect anywhere, this Mac's `localhost` and local network included, and
  also listen for connections itself.

Shaders that the app builds from source go through the runtime's compiler, which reads and writes its own folder and the system's files,
wherever a link or an `#include` of the app leads.

### What doesn't work on iOS

- Web views, the on-screen keyboard, share sheets, document and photo pickers, notifications, Face ID and StoreKit need processes that
  aren't there. They answer "not available here" and are listed in `stood_in` as `outside`. `text` types straight into the field.
- HTTPS needs `--network` or `--no-sandbox`. The runtime's own `trustd` then checks certificates, as on a simulator: an expired, self-signed or
  wrong-name certificate fails (`NSURLErrorDomain` -1202). No certificate you added to a device is there. Plain HTTP works too, but an app
  that keeps App Transport Security on refuses it itself.
- `dns` (`--dns` as JSON) works as on Android: `hosts` answers a name before anyone is asked, and `servers` are asked over UDP for every other
  name but `localhost` and `.local`. `URLSession`, `NWConnection`, `getaddrinfo` and `DNSServiceGetAddrInfo` go by it. There is no TCP
  retry for an answer that is cut off, and an app that sends its own DNS packets is not redirected.
- The keychain. Its calls fail; with `--network` they answer `errSecUnimplemented` (-4).
- One screen: light theme, portrait, one window.
- An `observe` or `screenshot` as the very first step may miss an element that the app names late, a moment after iOS's accessibility libraries
  are loaded. A `tap` on a text waits up to a second for it.
- `UIAccessibility` says that nothing is on while the app starts, and that it is once the first screen stands still: iOS loads some 480
  libraries for it, which takes longer than the app's own start. Every step after that answers with the screen's texts.
- No stock path yet (#5583): do the same steps on a booted simulator with `launch`, `tap` and `observe`.
- An `.ipa`, an App Store app or a build for a device is refused.
