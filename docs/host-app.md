# host_app: an app's screen with no emulator (experimental)

`host_app` (#4487) starts an APK's activity on **host ART**, Android's runtime as a process on this host, does a
list of steps in it, says what each showed, and ends. No device, no emulator, no KVM, and nothing left running.
[`prototype` with `device: host-art`](prototype.md#with-no-device-host-art) is the one caller that keeps its app running. A patch to
the spec's data, its state or a whole node changes that app; another window, theme, storage or asset takes a new one.

It is experimental. No Android system runs behind the app: simee answers what the app asks of one, and where it
only had a default answer it says so. Use it to see a screen quickly; use a device to decide that an app works.

```bash
simee host-app app-debug.apk --install                      # start the launcher's activity and list its elements
simee host-app app-debug.apk --step 'tap Settings' --step 'screenshot settings.png' --step back
simee host-app app-debug.apk --steps-file login.steps --strict
```

The method is `host_app` (`simee call host_app '{...}'`, and an MCP tool, a task there). It is Android only and
names no device. It has a native path only: the stock path, the same steps on a booted device, doesn't exist yet (#5583).

## What it needs

An Apple silicon Mac or Linux x86_64, with the runtime, layoutlib and system image that
[host_test](host-test.md)'s `framework` takes; `--install` fetches the first two, checked against their pins. The
first run also builds a small C library, which needs a C compiler (`xcode-select --install`, or gcc or clang).

## Boot image

On a Mac, simee compiles the part of Android that every app uses at its start, once, on the user's own machine, and later runs
start from the result (a boot image, #5702). It takes about 8 s, 18 MB on disk and 150 MB of memory while it is made.
`--install` makes it before the run; `simee serve` makes it after the first run that had none, at low priority; any other run
goes without and says so in `no_boot_image`. The answer's `boot_image` says whether this run had one. Linux's runtime comes
with an image of its own parts and gets none of these.

- Which code goes in comes from a run of simee's own sample screen, in the sandbox. Nothing of an app's goes in.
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
APKs in it, and uses the base, every feature, and the splits for arm64, English and the density nearest to the
screen's 420 dpi. It unpacks them once and keeps the last few. Parts of different apps or versions are refused.

## The sandbox

The app's code is confined before it starts. It can write only in its run's own folder, which is gone afterwards, and
read that, the runtime, its APK and the system files its runtime needs. It has no network of any kind, can't start
another program, can't signal, trace or read the memory of another process (yours included), and gets none of your
shell's environment and none of your open files. The answer has `sandboxed: true`.

- **When the sandbox can't be set up, the app isn't run.** `--no-sandbox` (`sandbox: false`) runs it as you, with your
  files and network. Use that only for an app of your own.
- **Each run tests the sandbox first.** It starts a process confined the same way and has it try to read, create and
  truncate a file outside, open a socket of each kind, attach to and signal this process, set up io_uring and start a
  program; the run is refused if one of them works.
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
- **On Linux a library has windows, input queues, loopers, the app's assets, bitmaps and the phone's configuration, as on a
  Mac, but no OpenGL yet** ([#5841](https://github.com/auto-mobile-oss/simee/issues/5841)): a library that asks for it
  ends the run with the function's name. A library that opens the phone's fonts by their paths finds none there.
- **A library is read whole into memory, and its code is looked through for what it reads of the thread pointer** before it
  runs; the cost is in `docs/research/elfload-x86-64.md`.

- **A function simee has no answer for ends the run**, and `error` names it and the library. It is never a stand-in that
  returns 0. Functions are added as apps need them.
- Of Android's own libraries, the C, math, dynamic linking and log ones have functions so far. Graphics, media, zlib and the
  NDK's bitmap, asset and window functions have none yet.
- An APK without libraries for the host's ABI runs without them. They are listed as `library`.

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
| `screenshot [PATH]` | a PNG of the 1080 x 2400 screen, in the answer when there is no path |
| `tap TEXT`, `tap X,Y` | taps the element whose whole text or description is TEXT, or a point |
| `hold TEXT`, `hold X,Y` | a long press |
| `swipe X,Y X,Y [MS]` | a drag from the first point to the second |
| `text TEXT` | types into the focused field |
| `back` | the back button |

Each step's answer waits until the app has drawn what it asked to and its other threads are done, for up to 10 seconds; an
animation that never stops is given 1.5.

A step that can't be done ends the run, and the ones after it are not in the answer. Every step says what the
window's texts are, which activity is on top and whether the app went `home`.

## Later starts

Where an APK's code is packed so that Android's runtime can't map it, `host_app` starts from a copy it keeps under
`simee/host-art/host-app/apks` in the SDK. The runtime checks every byte of an app's code when it opens it. Once it has
done that for such a copy, simee leaves a note beside it (`.dm`), and later starts skip that pass, as a phone does it once,
when it installs the app. Each class is still verified when it is first used.

The note holds for that copy and that version of the runtime only: if the copy, the note or the runtime changed, all of
the code is checked again. Changes are told by the copy's size, inode, times and the checksums its directory lists, not by
reading it whole, so damage to the disk that changes none of them goes unnoticed. An APK used where it is gets no note.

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
- The phone is one in flight mode, with an app that was installed a moment ago: no network, an empty clipboard, no
  autofill service, and every system setting unset. An app that asks whether there is a network is told there is none,
  and that alone doesn't make a run inexact.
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
- On a Mac with simee's Android renderer installed (`emu -provision-renderer` does that), an app's native library can draw with OpenGL ES 3.1,
  as Flutter apps do. The renderer's ANGLE and SwiftShader draw it on the CPU, inside the sandbox, so the app reaches no GPU, and a heavy scene
  is slower than on a phone. Java's own OpenGL classes (`GLES10` to `GLES32`, `EGL14`, `GLSurfaceView`) use the same one. There is no Vulkan
  ([#5841](https://github.com/auto-mobile-oss/simee/issues/5841)). Without the renderer the phone says it has no OpenGL.
- All of an app runs in one process. A service that its manifest puts in another (`android:process`) runs in it too. If it can't be made
  there, as a browser's page processes can't, the app goes on as if that process had died, and the service is listed as `outside`.
  A browser can then show its home page, and no web page.
- A `WebView` is empty: the screen around it works, and each page the app loads fails as it does on a phone without a network, the
  app's own pages too ([#5775](https://github.com/auto-mobile-oss/simee/issues/5775)). Its settings, history and cookies work as on
  a phone, and no script runs. One that is made is listed as `outside`, so `--strict` ends the run there.
- An app that asks to be the phone's app for messages, calls, the home screen and so on (a role) becomes it, with no dialog shown
  (listed as `outside`), and simee doesn't check that the app meets the role's conditions.
- An app's files are in the run's folder. One that has `/data/data/PACKAGE` written into it, rather than asking Android, finds
  nothing there.
- An app can draw by itself with a `Canvas` in a `SurfaceView` or a `TextureView`, and from its native library (on a Mac or on Linux) in a window
  or surface (`ANativeWindow_lock`, OpenGL ES), as an activity in a library (`NativeActivity`) does. A screenshot shows them all, and an
  `ImageReader` gets each picture drawn into its surface. An app can't yet use a `SurfaceTexture`'s pictures in its own OpenGL
  (`updateTexImage`, [#5841](https://github.com/auto-mobile-oss/simee/issues/5841)). `observe` lists nothing inside such a picture, as on a
  phone.
- A broadcast reaches the app's own receivers as on a phone: an ordered one by priority, each with the result of the one
  before, and only those its permissions allow; a sticky one is kept. Reaching none is on the reviewed list unless the app asked
  for a result, which another app might have changed. Of the system's own
  broadcasts only the battery's is sent, full and on a charger as on an emulator. Registering for another that a phone
  answers at once (the ringer mode, the state of Wi-Fi, USB or Bluetooth audio) is listed as `outside`; the rest are not,
  as if nothing had happened.
- A `native` entry never has a `from`, and under `--strict` the run ends after the piece of work that called it, not
  inside it.
- A native library that doesn't load here is listed because the APK has it, whether or not the app asks for it.
- One screen: 1080 x 2400 at 420 dpi, English (United States), light theme.
- `host_app`'s tests run our Playground: on an Apple silicon Mac (Android 16) and on Linux x86_64 (Android 15). On the Mac
  it has also been tried once with ten published apps, in the sandbox: six drew their first screen, and the others stopped or
  stayed on a splash screen or a message.

## What works on a Mac and on Linux

Linux's cells are from a pass on x86_64 (Android 15, the Playground that CI built on main) on 2026-12-28, the Mac's from runs on
Apple silicon (Android 16 runtime) the same day. An empty cell means there is no result to give.

| Feature | Mac | Linux | Issue |
|---|---|---|---|
| Playground, 18 steps (`e2e_host_app`, all six tests, no skip) | passes, in the sandbox | passes | |
| Playground walked by hand, 15 screens, 33 steps | | passes; text, fonts and icons drew, but three tab labels break inside a word | #5816 |
| `host_test` end to end (`e2e_host_test`, ten tests) | | passes after a filter fix; one needs Bazel | |
| `emu-hostart`'s tests with `--run-ignored all` | pass | 55 pass | |
| Sandbox | `sandbox-exec`, on unless `--no-sandbox`; not tested with System Integrity Protection on | Landlock and seccomp, on unless `--no-sandbox`; refused on a kernel before Linux 6.2 | #5573 |
| `prototype` with `device: host-art` (`e2e_prototype_host_art`) | passes | not run: the test is compiled for a Mac only | #5814 |
| A stamped spec, layout and text, in `host_app --no-sandbox` | | runs, `observe` reads its texts | |
| The APK's native libraries | load (arm64-v8a), with simee's own loader | load (x86_64), with simee's own loader; windows, loopers, assets and bitmaps as on a Mac, no OpenGL. Tried on 2026-12-29 with `--no-sandbox` (that kernel had no Landlock): the 15 tests of `e2e_host_app` pass | #5573 |
| Shaders, glass, video in a prototype | effects draw; video not checked | not tried | #5702 |
| Bundles (`.apkm`), media session, broadcasts (`e2e_host_app`) | pass | pass | |
