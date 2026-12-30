# Changelog

Notable changes to simee. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
and versions follow [Semantic Versioning](https://semver.org/). Don't edit this file in a
change: add a fragment under [changelog.d/](changelog.d/README.md), and `scripts/release.sh`
moves the fragments, and any entries already under `## [Unreleased]`, under the new version.

## [Unreleased]

## [0.7.1] - 2026-12-29

### Highlights

- **Older Google images on x86_64 Linux.** `emu` boots Google's API 29 to 33 images, phones and cars, and the API 34 to 36 images it refused there before. Run `emu -provision-renderer` once (#6013).
- **adb keeps its connection** during large copies and long logs on x86_64 Linux, and Android XR's system interface no longer crashes as it starts there: two known limits of 0.7.0 (#5894, #5900).
- **iOS taps land.** A touch right after `rotate` or `launch` is no longer lost, and taps by selector on an iPad and in an open Notification Center are no longer refused (#5923, #5926, #5927, #5850).
- **iOS recordings and streams are upright** when the device is in landscape (#3055).
- **`android_test`** runs an app's androidTest suite on several devices at once and answers one report.
- **TalkBack and VoiceOver** can be driven with their own gestures: `simee screen-reader` and `screen_reader_nav`.
- **No JDK needed** on the host to observe and control Android devices (#6012).
- **`host_app` for iOS, experimental:** on an Apple silicon Mac, `simee host-app MyApp.app` runs your own simulator build with no simulator booted (#5855).

### Before you update

- **Wear OS:** `rotary` with a positive number now turns the crown forward, down a list. Swap the sign in scripts that turn a Wear OS crown (#5972).
- **Go client:** code that reads results may need a change to compile: whole numbers are `int64`, and strings from a closed set have types of their own (#5971).
- **Closing an API connection cancels the boot it started.** Keep the connection open until the reply arrives.
- **Streams of an iOS device in landscape:** a viewer that turned the picture itself must stop doing so (#3055).
- **Android `reset`** also removes files that came to `/sdcard`'s media and document folders since the capture; `reset` with action `status` lists them first (#5585).
- **`boot --profile slim`** turns off more of iOS's own services. Boot without it to sign in to an Apple Account, or to test Ask to Buy, iCloud Keychain or Screen Time's restrictions (#2735).

### Known limits

- `host_app` is experimental, and on a Mac it has only been run with System Integrity Protection off (#4487).
- Android XR on x86_64 Linux: a screenshot can have black areas (#5445).
- x86_64 Linux without KVM: Android API 29 doesn't boot, and API 30 takes 12 minutes (#6013).
- `adb pull` is slower than before on Android guests with an older Linux kernel, such as API 35 and 36, in exchange for keeping the connection (#5894).
- Android disks: power cuts were tested on Linux, not on a Mac (#3273).
- x86_64 Linux without KVM: a few interrupts in millions still wait 1 to 3 ms (#4837).

### Added

- TalkBack and VoiceOver can be driven as their users drive them: `screen_reader_nav` and `simee screen-reader on|off|next|prev|activate <device>` send the reader's own gestures (activate on iOS is an accessibility action, with the double tap where an app refuses it), wait for its focus to move, and answer the element it is on and what the reader says of it; the desktop's Accessibility pane has the same controls (#673).
- `privacy` on iOS has a `notifications` service: grant an app's notifications before its first launch so it never prompts, deny them, reset them, and read the state with its alert, badge and sound settings.
- `simee prototype-stamp --platform ios` makes an iOS simulator app of a prototype spec, with its own id, name, icon and permission reasons. `prototype_launch` starts it, and it can post and schedule notifications, which a prototype shown inside another app can't. The template is AutoMobile's viewer app, which `scripts/ondevice-build.sh ios:prototype-viewer` builds.
- `prototype_stamp {platform: ios}`: the app carries and plays video, sound and captions given as `assets`, with full screen and the player's controls, as a stamped Android app does (#4052, #4078).
- `prototype_run` and `simee prototype-run` run a prototype spec with no emulator or simulator: they tap, type, patch, move its clock and wait for its events, and answer with the last screen.
- iOS prototypes draw the Material 3 Expressive components: `loadingIndicator`, the wavy `progress`, the connected `segmentedButton`, a button's `split` menu and a floating button's `menu` (#4074).
- Stamped iPhone and iPad apps: picture-in-picture for a `videoPlayer`, by its button, by `media.enterPictureInPicture` or by leaving the app while it plays, as in stamped Android apps (#4078).
- Prototypes: a `videoPlayer` shows its `captions`, from an uploaded WebVTT file or from `/data`, on Android and iOS. The built-in controls have a button for the tracks, and `media.setCaptions` chooses one.
- Prototypes: a `videoPlayer` can fill the window, on Android and iOS. `fullscreen: true` adds a button to its built-in controls, and `media.enterFullscreen` and `media.exitFullscreen` do the same from an action.
- Prototypes: a `videoPlayer` plays a video that was picked or captured (`mediaLibrary.pick`, or `prototype {action: media, op: inject}`), on Android and iOS, and loads the next one when `/data` names another.
- Prototypes: in a stamped Android app a `videoPlayer` can go on in a small window over other apps. `pictureInPicture: true` adds a button and keeps a playing video there when the person leaves the app, and `media.enterPictureInPicture` does it from an action. Turning the device no longer starts a stamped app over.
- Prototypes: a `videoPlayer` plays a video from an https URL in CtrlProxy and the iOS prototype agent. It is downloaded first, at most 64 MiB, under the same rules as remote images.
- A prototype's notification can ask to be a live update on Android 16 with `"promote": true` in its `progress`.
- Prototypes on Android can schedule a notification with `notifications.schedule`, as on iOS. It comes even if the app's process has ended by then.
- The container image for Android devices on x86_64 Linux hosts with KVM can be pulled without a sign-in, from v0.7.0 on: `ghcr.io/auto-mobile-oss/simee:VERSION` (docs/install.md "Linux: a container image", #4245).
- `network_inspect` with `trust: "image"` works on x86_64 devices on Linux: `emu` adds the CA to the system store in memory at each boot, so a Play Store image without root takes it too (#4728).
- `android_test` and `simee android-test` run an app's androidTest suite on several devices at once. Each device takes the next class when it is free, and a test that crashes or hangs is an error in the one report, never missing.
- A recording can stand as a regression test: `simee plan-run --screens DIR` compares the screen after each step with the ones `record-calls --screens` or `plan-run --write-screens` kept, and exits 4 at the first that differs, saying what was expected and what was there, with a picture of both. Rules leave out text that changes on its own (#5476).
- `host_app` (experimental) on x86-64 Linux loads an app's own `lib/x86_64` libraries: `System.loadLibrary`, the libraries they need,
  `JNI_OnLoad`, natives by registration or by name, `dlopen`, `dlsym`, `dladdr`, `dl_iterate_phdr`, thread-local variables and C++
  exceptions work, inside the sandbox. A function simee has no answer for still ends the run and names it (#5573).
- `host_app` on a Mac: an app's native library can end a thread with `pthread_exit`, whose cleanup blocks run, and use more of the wide-character functions, `setitimer` and `tmpfile` (#5573).
- `add_media` and `add_files` take `replace: true` on Android: a file of the same name is overwritten instead of getting
  a numbered copy (#5585).
- `app_info` on Android says whether the app is `hidden` or `suspended` for the current user (#5586).
- `session_close` lists what it took off the device: `uninstalled`, `cleared`, `failed` and `files_removed` (#5587).
  `reset` no longer lists an app as uninstalled or cleared when that step failed.
- `push_readiness` says whether a real push from FCM or APNs can reach an app on a device, and what is in the way, check by check (#5631).
- A guide to testing real push notifications (docs/push.md), and `capabilities: ["real_push"]` in a session's or pool's `requirements`, which takes only devices that can receive them (#5634).
- `host_app` (experimental) on x86-64 Linux gives an app OpenGL ES 3.1 and EGL, as on an Apple silicon Mac, when simee's Android
  renderer is installed (`emu -provision-renderer`): an app's own library, Java's `GLES10` to `GLES32`, `EGL14` and `GLSurfaceView`, and a
  `SurfaceTexture`'s pictures in the app's own OpenGL. ANGLE draws on the CPU with SwiftShader through its headless display, with no
  `DISPLAY` and no GPU. Without the renderer nothing changes: the phone says it has no OpenGL (#5841).
- `host_app` on Linux x86-64 gives an app OpenGL ES and EGL in the sandbox too, once simee's Android renderer is installed: the app's process may read, as files and read-only, the system libraries ANGLE links (`libX11`, `libXext`, `libxcb` and what they need). Nothing else opens (#5841).
- `host_app` on a Mac: an app can use what is drawn into a `SurfaceTexture` as a texture in its own OpenGL (`updateTexImage`,
  `attachToGLContext`, `detachFromGLContext`, `getTransformMatrix`, `getTimestamp`), with the answers an Android 16 emulator gives (#5841).
  `EGL14.eglInitialize` works without the arrays for its version, as on a phone.
- `host_app` for iOS, experimental: on an Apple silicon Mac, `simee host-app MyApp.app` starts an app of your own, built for the simulator, on the installed iOS runtime's libraries with no simulator booted. It takes pictures, lists the elements, taps, swipes and types as for an APK, always in a sandbox, on iOS 27.2 and 26.5 (#5855).
- `host_app` (experimental) on x86-64 Linux loads libraries that choose a function when they are linked: `R_X86_64_IRELATIVE`
  relocations and `STT_GNU_IFUNC` symbols, from the same library or another, and `dlsym` of one answers the chosen function.
  A resolver outside the library's own code is refused, naming the relocation or symbol (#5875).
- `host_app` on Linux (#5877): an app's x86-64 library can call more of Android's C library. Semaphores (`sem_init`, `sem_wait`, `sem_timedwait`, `sem_post` and kin) keep bionic's 16-byte object and its counting on the futex call, never glibc's 32-byte one. `sysconf` takes Android's numbers and answers with Android's values. `sigaction`, `signal`, `sigprocmask`, `pthread_sigmask` and the signal set functions use Android's 8-byte sets and its `struct sigaction`, and a handler gets the kernel's own frame, chained after ART's by the process's `sigaction`. The fortified entries glibc lacks (`__strlen_chk`, `__write_chk`, `__FD_SET_chk` and others) check as bionic does and end the run naming what they prevented. `strtold_l` and `wcstold` read Android's 128-bit `long double`. The wide `printf` and `scanf` families are still missing.
- `devices_partial` and `runtimes_partial` list the platform that answers when the other doesn't, as `{devices, missing}` and `{runtimes, missing}`. `simee list` and `simee runtimes` print what there is, say on stderr which platform is missing and why, and exit 1 (with `--json`, that object in place of the array). An AVD or system images folder that exists and can't be read is now an error instead of an empty list. `devices` for Android alone no longer waits for the simulator service to read the links, unless an Android device is linked with a simulator (#5902).
- `host_app` on Linux (#5912): an app's own library that opens the phone's fonts by their paths (`/system/fonts/Roboto-Regular.ttf`, `/system/etc/fonts.xml`) with `open`, `openat`, `fopen`, `freopen`, `stat`, `lstat`, `fstatat` or `access` now reads the files of the folder the program names, as on a Mac. Only a name directly below `/system/fonts/` is answered that way; every other path goes to the host's function unchanged. On both hosts `/system/fonts/..` and `/system/fonts/.` are no longer taken for fonts.
- `requirement_resolve` answers `runtimes`: every installed iOS runtime or Android system image that runs the hardware simee would create for the requirement, newest first, with its release and API level. One call tells which releases an `os` can name (#5919).
- `fold` on an iPhone Duo says in `display_source` whether `folded` and `display` were read (`settled`, `springboard`) or are a guess after 3 seconds (`fallback`) (#5970).
- The Go and Python clients have an example reply of every method and a check of a reply against its output schema, for the tests of programs that use simee (#5971): the Go package `simee.dev/go/schema` and Python's `simee.schema`.
- A client says when the server has another method table (#5971): `identity` answers `table_hash`, a hash of what every method takes and answers, and the Go and Python clients compare it with the one they were generated from when they first connect. They warn once, on stderr (`Options.Warn` in Go, `simee.TableMismatchWarning` in Python), and never fail a call; `Options.SkipTableCheck` and `Client(table_check=False)` turn it off. A fake server in your tests sees that one `identity` request. A release's `methods.json` has the same `table_hash`.
- `screen_reader_nav` takes `backend`: on Android, stock makes TalkBack's swipes with the device's `uinput` command and says that no stock command confirms where the focus went; on iOS it is `unsupported` (#5993).
- `host_app` can start an app with the phone's animations off (`animations: false`, `--no-animations`), so that a tap or `back` doesn't wait for them (#6011).
- `observe`, `watch`, UI actions and simee's own path for settings on Android need no JDK, `d8` or `android.jar` on the host: simee carries the two programs it runs on the device already built, and `doctor` no longer asks for a JDK (#6012).
- `emu` on x86_64 Linux boots Google's API 29 to 33 images, phones and cars, and the API 34 to 36 images it refused there because they draw with the host's GL.
  They draw through simee's own renderer, so run `emu -provision-renderer` once (#6013). API 29 and 30 need KVM: without it, API 29 doesn't boot and API 30 takes 12 minutes.
- The shared cache of iOS runtimes can be a bucket: `s3://bucket/prefix` for `--cache` or `SIMEE_RUNTIME_CACHE`, on AWS or on the S3-compatible store the host names in `SIMEE_RUNTIME_CACHE_ENDPOINT`. Credentials come from the environment or the AWS CLI (version 2), and simee only reads the bucket. For every runtime download, addresses go to curl on its standard input and messages show them without the query (#6014, docs/farm.md "A shared runtime cache").
- `apk_check` answers `version_name` beside `version_code`: the base APK's `android:versionName`, or null, with a
  `not_checked` entry when the manifest names a resource instead (#6015).
- `simee tooling xcode prepare --print` (`tooling_xcode {prepare: "plan"}`) prints what of an Xcode's setup needs root as a script an administrator runs once; it accepts the license it names only with `--accept-license`, and runs only an Xcode in `/Applications` that nobody but root and that administrator can change. `tooling_setup` for a user who can't use sudo ends in `needs_admin` with that script instead of trying `sudo` (`--try-sudo` tries it), and `doctor` and `tooling_check` say per Xcode `license_accepted`, `first_launch_done` and `needs_root` (#6016).
- An iOS settle wait that times out names the busiest process, and the boot's result lists the busiest ones (`busiest`). `golden_ensure` has `on_unsettled: "keep"`, which records a golden that didn't settle with its last load instead of deleting it: `boot_many {clone_from}` warns about it, and the next `golden_ensure` boots it again until it settles.
- `simee doctor --platform ios|android` (`doctor {platform}`) judges a host for one platform's devices: the other's findings are left out, for `--check` and `--fix` too, and `summary.platform` says what was judged (#6024).
- After Previous, Next or Activate in the desktop's Accessibility pane, the element TalkBack or VoiceOver is on is outlined on the device's picture until the reader is off or the screen changes (#6047).
- `host_app` turns the screen for an activity that asks for landscape: it is started again or told, as its manifest says, and gets its result on the way back. A turned step answers `screen` with the size (#6054).
- `host_app` on Linux (#6087): an app's x86-64 library can call more of Android's C library. `swprintf` and `vswprintf` (wide `printf`, with the 128-bit `%Lf`), `vprintf`, and `sscanf`, `fscanf`, `vsscanf` and `vfscanf` as bionic reads them (`%Lf` into Android's `long double`, `%b`, `%m`, `%w8d`, scan sets, widths, a stream put back as bionic's buffer does). `getaddrinfo`, `freeaddrinfo`, `gai_strerror` and `getnameinfo` use Android's `struct addrinfo` and its `EAI_*`, `AI_*` and `NI_*` numbers and look names up with the process's own. `sigsetjmp`, `siglongjmp` and the `setjmp` family keep bionic's 12-word buffer. The wide `scanf` family (`swscanf` and kin) and `sem_clockwait` are still missing.

### Changed

- Android API 31 and later: the log simee keeps of every device takes less CPU, most of all while Android starts its apps after a boot (#2720). It leaves the guest through a port of its own instead of a terminal, which stopped for the host up to four times a line. `EMU_GUEST_LOG=stock` or `-unmodified-image` turns it off.
- `boot --profile slim` turns off three more iOS daemons, for Ask to Buy, iCloud notices and iCloud Keychain (#2735): about 38 MB less per device on iOS 26.5 and 10 MB on 27.2 (measured on a busy Mac). An app that tests one of those should boot without `slim`.
- `boot --profile slim` turns off three more iOS daemons, for the Apple Account, iCloud subscription features and Screen Time's restrictions (#2735): about 40 MB less per device on iOS 26.5 and 26 MB on 27.2 (measured on a busy Mac). Sign in to an Apple Account, or test the ManagedSettings framework, on a device booted without `slim`.
- iOS recordings and streams are upright, as screenshots are: a device in landscape and an iPhone Duo's inner screen no longer lie on their side. A stream's viewer that turned the picture itself must stop doing so; touches sent through the stream land where the viewer sees them, and keep doing so after the device is turned by something else (#3055).
- Prototypes: showing the prototype on screen again keeps the position of each video in `media.players`, on Android as on iOS. `prototype` with `action: show` takes `reset: true` (`--reset`), which starts everything over: videos, pages and screens.
- Android on x86-64 Linux without KVM: programs that go all over tens of MiB of memory run faster. Random loads in 64 MiB take 0.56 of the time they
  took, and in 32 MiB 0.54 (#4835).
- Android on x86-64 Linux without KVM: code that jumps between many small pieces close together, as a bytecode interpreter does, runs faster. A call to
  one of 8 addresses in the same 64 bytes takes 17 ns in place of 123 (#4837).
- Android: `a11y_tree`, `a11y_element` and `a11y_audit` read through simee's own UI reader by default, several times faster than `uiautomator dump`. The tree now holds every window on the display, so element ids change and a saved audit baseline may need recording again; `backend: stock` keeps the dump (#5160).
- Android: `locale` changes the device's language without restarting the framework, in well under a second instead of several, and open apps keep running, as when a person changes it in Settings. A script that relied on every app being stopped can `terminate` its app, or pass `backend: stock` for the restart (#5160).
- Android: `biometric` `enroll` reads Settings through simee's own UI reader, so enrolling a fingerprint takes about half as long (#5160).
- Android: `mem_heap` no longer waits half a second after the dump is written on Android 10 and newer, where `am dumpheap` returns only once it is (#5160).
- iOS: `accessibility` and `accessibility_reset` start no programs in the device for notifications and for VoiceOver's state, so they answer several times faster (#5160).
- simee's own x86-64 CPU (#5367): an instruction that reaches a device no longer has a new block translated from the next instruction on
  each time. That comes only at places the guest gets to often.
- Android's `reset` removes the files that came to /sdcard's DCIM, Pictures, Movies, Download and Documents since the
  capture, with their media store rows, and lists them in `files_removed` (#5585). That includes files put there by hand
  after the capture; `reset` with action `status` lists them first. A baseline captured before this
  release holds no file names, and a reset to it removes none: capture it again.
- `host_app` and `prototype` on host ART start faster on a Mac: simee compiles what every app uses of Android once, on the user's own machine, and starts from that. `simee host-app APP --install` or `simee serve` makes it; the answer's `boot_image` says whether a run had it (#5702).
- `host_app` starts an app faster from its second run on (#5702): Android's runtime checks every byte of the app's code once,
  as when a phone installs it, and not again at each start. A copy that changed since is checked again.
- Apps on host ART on a Mac start sooner (#5729): the table of the system's fonts is made once, with the boot image, and each start reads it. As on a phone, `SystemFonts.getAvailableFonts()` now lists the fonts, and a font asked for as `arial` or `georgia` keeps that family name.
- Apps on host ART start about 17 ms sooner on a Mac: the two tests of the sandbox before each start run at the same time instead of in turn (#5729).
- Apps on host ART start sooner on a Mac: the process starts while its sandbox is still being tested, and opens nothing of the app's until the test has passed (#5702).
- Prototypes on host ART start faster on a Mac: simee compiles the prototype template's own code once and every prototype starts from it. `simee serve` makes it after the first prototype, or `simee host-app APP --install` before a run; the answer's `compiled` says whether a run had it (#5729).
- A stamped prototype checks its spec faster at its start on Android: for each node only the fields it has and the ones it must have are looked at, not every field its type may have (#5729).
- Release and CI builds use one pinned nasm on Linux and Windows and one WiX package, each checked against its SHA-256 before it runs (#5776).
- `boot_many` says how many devices booted at once at most and why: `concurrency` is now what a boots cap or the host's verdict let start, not only what was asked for, and `concurrency_why` names the call's own number, the default, or what allowed no more (#5812).
- `host_app` on x86-64 Linux loads a native library faster: the scan of its code for reads of the thread pointer runs on several threads and decodes instructions without building the ones that have no 0x64 prefix byte, with the same findings and the same message (#5888).
- `session_open` makes a device when others hold every matching one and the host admits another, instead of refusing with `device_cap`; `create: never` keeps to the devices that are there. `requirement_resolve` predicts it. Opens at the same moment share the farm's ceiling and caps: a device being made or booted counts before it runs (#5918).
- emu on Linux with KVM: the Play Store images of API 35 and 36 use less CPU while Android draws, as the other images already did: the graphics driver sleeps while it waits for the renderer (#5968). `EMU_GUEST_WAITS=stock` boots it as shipped.
- The Go and Python clients' result types say what the server sends (#5971). **Go code that reads results may need a change to compile:**

  - A count, byte size, port, pid, id, time stamp or whole `*_ms` is an `int64` (`*int64` where it may be missing) and no longer a `float64`. Fractions stay `float64`: points on a screen, percentages, rates, and durations measured as one (`BootS`, `ParkResult.StopMs`).
  - A string from a closed set has a type of its own with constants and `IsKnown()`: `FarmStatusResult.Headroom[i].Verdict` is a `Verdict`, `SessionCloseResult.ResetReason` a `*ResetReason`, `BackendUsed` a `Backend`, `Platform` a `Platform`. Comparing with a string literal still compiles; passing one to a `string` needs `string(v)`. A value the client doesn't know still decodes.
  - `Lease` in `Devices` and `DevicesPartial` is a `Nullable[Lease]`: null is a free device, absent one whose lease couldn't be read.
  - Four lists of strings are lists of such a type, so `strings.Join` no longer takes them: `DemoListResultClipsItem.Needs`, `DoctorResultVolumesItem.Uses`, `FocusNavigateResult.Escapes` and `WakeAndUnlockResult.Steps`.
  - These are structs and no longer `map[string]any`: a session's `Requirement`, `Receipt` and `ResetLeft` and `RequirementResolveResult.Requirement`; `FarmStatusResult.Devices`; `A11yAuditResult.Findings`; a recording's `Video`; `DoctorResult`'s `Chip`, `Macos` and `Xcode`; `HostResult`'s `Averages` and `Thresholds`; `ObserveResult.Focus`; and each `Bounds` in `observe` (windows, covered and hidden regions), `focus_navigate`'s path, `share_sheet`'s targets, `system_alert`'s buttons and `screenshot_compare`'s text changes (`From` too). `SessionOpenResultReceipt` is now `Receipt`, the type the other session methods share.
  - Schemas that didn't fit what the server sends are right now: `Delete` and `ClipboardSet` return a result beside the error (nil, or the links that went with the device and the warning about a long text), `StorageResult.Bytes` and `ReclaimableBytes` and the same in `Totals` are pointers (a listing without sizes has none), `ObserveResult.Errors[].PID` is one (null for an error of no process), and `PrototypeResult.Device` is a `json.RawMessage` (a name or an object).

  In Python the same fields are `int`, `Literal` and `TypedDict` types; nothing changes at run time. `output_schema` in `methods.json` and MCP tool lists says `integer` where these do.
- **Breaking:** `rotary` with a positive number now turns a Wear OS watch's crown forward, down a list, as it does an Apple Watch's; it went back before. A script that turns a Wear OS crown has to swap the sign, and a recording of such turns made before plays them the other way. The desktop's "Rotary up" and "Rotary down" buttons now do what they say (#5972).
- `host_app` doesn't read and hash an APK again that hasn't changed since the last run, so each start is shorter by the time that takes, which grows with the size of the APK (#6010).
- simee's own renderer is `simee-2026.12.31` (#6013).
- Closing an API connection cancels the `boot`, `boot_many`, `golden_ensure` or `session_open` still running on it, and the devices it started are shut down, with those a `boot_many` had already booted and the clones it made. One that another owner has leased since runs on. A script that sends `boot` and hangs up without waiting for the reply loses its boot: keep the connection open until the reply arrives. Shutting down only the sending side (`nc -N`) is fine.

### Fixed

- `info` on an Android device, and `boot_many` of several, no longer open the simulator service to read the devices' links, unless one is linked with a simulator (#256).
- A pool pass that is killed while its devices boot no longer leaves them behind: the pool records each device as soon as it is made, so `pool_drain` and `pool_delete` find and delete it (#2466).
- `screenshot`, `screen` and `safe_area` called while an iPhone Duo folds or unfolds wait for the screens to swap, instead of answering sideways for up to a second. After another tool turned the device, the first answer comes about 0.6 s later (#3054).
- A recording or stream of an iPhone Duo follows the screen in use when the Duo is folded or unfolded, instead of going black (#3055).
- The iPhone Duo: `global_action` opens Notification Center, Control Center and the app switcher, which it refused as if the Duo were a watch (#3055). On the unfolded Duo, `hit_test` finds the rows of a sidebar such as Settings', and Notification Center left open on the outer screen no longer covers the app there.
- A recording in which the device was turned (or an iPhone Duo folded) shows each picture in its own shape once it is a WebM or an exported MP4, on black where it doesn't fill the video. The later pictures were stretched to the first one's shape (#3055).
- A device's boot, and an image's golden being built, no longer miss that Android has started when the renderer's own output lands in the middle of `emu`'s log line (#3273). A golden's build could wait for its whole time limit then and fail.
- `stream_start` works from the Linux builds of `simee` and the desktop: they were built without the DTLS that WebRTC needs, so every stream was refused with "no DTLS backend in this build". It is now in every Linux and Windows build (#3657).
- Prototypes on Android: a bottom sheet has round top corners, a search bar has its pill-shaped background, and a snackbar's action is readable on the dark bar (#4074).
- iOS prototypes: a filled button's label is readable in dark mode, a slider takes the theme's color, and a row, a box or a bar no longer cuts off the shadows inside it: as on Android, only a node with a corner radius, a corner style or a glass surface clips its content. The text in a drawer or on a Material floating button has no shadow of its own, and a Material bottom sheet starts with its handle at the top (#4074).
- iOS: in a stamped app and in a prototype embedded in an app, the page under a full-screen video, the sign-in chooser or the purchase sheet is out of the accessibility tree, so a selector can't find a covered button (#4078, #4094).
- Android on x86_64 Linux: videos play on the Play Store images of API 35 and of Automotive API 34, which `emu` refused to boot before. `emu` can
  now change files on their compressed vendor partition, in memory (#4729).
- Android on x86-64 Linux without KVM: a virtual CPU no longer stops for about a millisecond each time `emu`'s cache of translated code grows into
  another 2 MiB (#4837).
- Android on x86-64 Linux without KVM: a program whose busy code happens to clash with a library's in one of `emu`'s tables no longer runs
  slower until it ends. About one in 20 shell commands was affected: a loop took a quarter longer on average, and at most 2.7 times as long (#4840).
- With `SIMEE_REQUIRE_SERVER=1` a command waits up to 10 s for the server's first answer. It gave up after 1 s, so a command failed when the machine was busy (#5476).
- On a Mac, `scripts/check.sh` no longer fails on the parked-device test, whose display socket path was too long under the leak check's temporary directory (#5487).
- Streams: an iPad at the default size plays in a browser that answers H.264 level 3.1 instead of ending at once; `stream_status` says so in `level_note` (#5491).
- `host_app` and `host_test` leave no folder behind in the system's temporary folder (#5573): one that the app had made read-only stayed, often
  with hundreds of megabytes in it, and so did the folder of a simee that was killed. The next run removes those.
- `host_app` (experimental, Linux): two runs of one simee process that start at the same moment no longer fail now and then with "File exists"
  (#5573).
- `prototype` on host ART always says why the app ended when it ends during a call. Before, an app that died after it had taken the request was only reported as a lost connection, with advice that didn't fit (#5769).
- `host_app` on a Mac: errors, signals, socket options, `mmap` flags and `sysconf` names have Android's numbers in an app's Kotlin and Java code, as they already had in its native libraries, and work with them. `AF_INET6` is still the Mac's.
- `host_app` on a Mac starts faster again: it finds the numbers it gives an app by name, not by going through all of their class for each one.
- iOS 26.5 (#5850): `observe` lists an open Notification Center above the app in front, and `act` presses
  its nodes. The app counted as on top, so every press there was refused as covered.
- Android production images, API 34 and later (Play Store, TV, Wear OS 36): simee keeps the device's log, which was empty before. On Play Store phones it now follows Android when the screen turns, so screenshots and taps match what is shown (#5860).
- Android: when adb loses the device while simee reads a Compose trace, a method trace or an APK's signing block, the answer is now an error that says so (#5894). Before, a Compose trace could be measured from half its data, and an app's signature could be reported as missing.
- Android: adb no longer loses its connection in the middle of a large copy or a long log on guests with a Linux kernel before 6.17
  (before 6.12.68 in that series), such as API 35 and 36. `adb pull` is slower on these guests; others are as fast as before (#5894).
- Android XR's SystemUI no longer crashes as it starts on x86_64 Linux hosts whose KVM can't fill graphics memory ahead of the guest, such as Intel hosts with `kvm_intel.eptad=N`: `emu` puts 2 MB pages behind the headset's buffers there (#5900).
- `fold` on an iPhone Duo whose hinge is already there answers what confirms it, `angle_source` `springboard_current` or `screen`, and one that moves without changing screens answers `springboard_sweep`, instead of `requested`, which now only means that nothing read confirms the angle (#5916).
- `observe` on an unfolded iPhone Duo includes the app in front again; its window was left out, so no app was in front for `scope.focus` and taps by selector found only the home screen. Such a tap is also no longer refused because of the home screen icons of the dark outer screen, and right after a launch it waits for the home screen to leave (#5917).
- Queued boots no longer overtake a `session_open {admission: "wait"}` that waits for the host's room to have a device made: a boot behind it that finds room lets it look first, for 10 s at most. A session that waits for a held device only still holds back no boot (#5922).
- A `boot`, `boot_many` or pool pass and a `session_open` started at the same moment no longer both take the farm's last place. While a ceiling or a cap is set, a boot counts the devices other callers are making or booting before they run, and they count its own. Two boots at the same moment don't pass the limit together either. `admission: ignore` still boots past a limit. A session under a cap on boots at once (`android_boots`, `ios_boots`) no longer counts a device that is booting twice (#5922).
- iOS: on an iPad, `tap` by selector presses rows and navigation bar buttons it refused as covered by a "Toolbar" or by the list below the bar.
- iOS: a touch right after `rotate` waits until the device takes touches again; it was dropped and still answered success. Without a server, `simee rotate` ends about a second later.
- iOS: the first `tap` by selector after a `launch` waits until the element holds still (0.5 s, 4 s at most) and answers `after_launch`; it could be dropped, or press the row that had moved there. A tap by `x` and `y` doesn't wait.
- iPad: after Home with a floating window, `foreground`, `a11y_tree` and `screen_identity` name the Home Screen instead of the app parked at the screen's edge.
- macOS: the desktop app installed by Homebrew no longer says `emu` isn't signed when it is, and it finds its own package's `emu` when it is opened from Finder (#5953).
- A `session_open` no longer takes the device another open has just made and not leased yet. Such a device counts as held, so with room each open gets a device of its own, and without room the second is refused with `device_cap` instead of `host_hold`. `requirement_resolve` shows it as held (#5960).
- The desktop's "Crown up" and "Crown down" buttons move an Apple Watch list that snaps to its rows by one row; they seemed to do nothing in one.
- iOS: `tap` by selector presses a notification banner over the home screen. It was refused as covered, because `observe` put the home screen above the banner.
- iOS: with Display Zoom on, `observe`, `a11y_tree` and taps by selector use the scale the screen is drawn at, so boxes match the picture and taps are no longer refused (#6008).
- `wait_for` on Android goes on when the UI reader couldn't read the screen the first time, as on a device that has just booted and is still busy. It gave up at once, while the same failure on a later read was waited through (#6009).
- iPad: with Display Zoom set to "More Space", `pointer` and trackpad `scroll` land where they are aimed (#6017).
- `tooling_stage {platform: ios}` no longer reports a runtime as `failed` when `xcodebuild` installed it and then exited with an error: the item is `installed`, with xcodebuild's error as a warning and a line in the tooling history (#6021).
- `tooling_inventory` and `tooling_check {platform: ios}` give an SDK pairing only fixes that work: a point release's SDK (Xcode 26.6's iOS 26.5.1) is a `substitute` on the installed 26.5 runtime, a `match set` never names a runtime that runs a single device model, and a build Apple's catalog doesn't list has no download fix, with the reason (`tooling_inventory` doesn't ask the catalog, and marks a download it offers `fix_unverified`). `tooling_stage` with no items no longer asks xcodebuild for such a build (#6022).
- In a namespace (or a `SIMEE_IOS_DEVICE_SET`) whose iOS device set nothing has made yet, `runtimes`, `device_types`,
  `devices` and `farm_status` answer instead of failing, and don't make it (#6025). In a new
  namespace, `shutdown_all` stops the Android devices, and a call finds one by `booted` or its display name.
- A new namespace's iOS device set is `ios-set.noindex`, which Spotlight doesn't index. A namespace that has an `ios-set`
  keeps using it (#6026).
- simee run through a link (a release unpacked in a versioned directory and linked from a `bin/`) finds the `emu` that came
  with it, and the iOS camera shim and prototype agent, viewer and templates too: it looks beside the path it was run by, then
  beside the file that path links to (#6027).
- A canceled `golden_ensure`, `boot`, `boot_many` or `session_open` that is waiting for its device to settle stops at the next settle sample: it shuts down the boot it started, frees the golden build lock and answers `canceled` with the timings so far. An MCP client that goes (its stdio streams or its HTTP connection) cancels them too. A device another owner has leased since is left running, and the error says so. While a canceled call's device is shut down, no other call may boot, shut down, delete or lease it, not even one that names the owner of its lease: the refusal says to try again in a few seconds.
- With VoiceOver on, `act click` on an iOS control that refuses the accessibility action now presses it with VoiceOver's double tap (`gesture: double_tap`), or answers `accepted: false` with the reason when that can't be sent. It sent one tap, which only selects the control, and answered `accepted: true` (#6046).
- emu: on a computer without an adb key, the first device could stay `unauthorized` for good when adb started at the same moment and replaced the key emu had just made (#6052). emu now waits about 2 seconds, once per computer, until the key is settled.
- `global_action` `notifications` and `quick_settings` on iOS say in `showing` whether Notification Center or Control Center came up, and swipe again when the first swipe went unheard.
- With TalkBack or VoiceOver on, `tap {selector}`, `ensure_checked`, `type {selector}` and a plan's `tapOn` press their element instead of only moving the reader to it, and a long press on iOS holds it; each says so when nothing was pressed. On Android, `tap` and `type` with `selector` and an explicit `backend: stock` are `unsupported` while TalkBack is on, because the stock screen read restarts it (#6066).
- A session that times out on an iOS device in another device set (a namespace can have two) is reset in that set, and a pool member there is no longer taken for lost.
- The desktop shows an empty simulator list, with the path and a New device button, for a device set that nothing has made yet (a new namespace), instead of an error.
- x86_64 Linux: API 29, 30 and 31 images have the Intel HDA sound card they have on a Mac, so their audio service no longer crashes when something records (#6080).
- `hit_test` and `a11y_element` answer the buttons of a dialog a web page shows in Safari on iOS, not the page behind it.
- A server that accepts a connection and then sends nothing no longer blocks `tooling_stage` for an iOS runtime: a download that stays under 1 KB/s for a minute is tried again from where it stopped, up to three times, and then the next source is used. For stalls and dropped connections alike, the three are counted anew after a try that brought 64 MB or more, so a few breaks in a long download no longer discard it. A stage where `xcodebuild` leaves no image also says why the cache and the catalog weren't used, in `native_skipped` (#6121).
- On iOS with the keyboard up, `hit_test` answers what is above the keyboard instead of the keyboard's empty window. An app's keyboard is listed over the app's own alert with a text field, so its keys are found and a tap by selector on one is no longer refused as covered.

  A text field under a scroll bar that iOS lists over it, as in an alert, can be tapped by selector or `act`, and `hit_test` answers the field.
- `wait_for {for: stable}`, and any condition with `quiet_ms`, no longer times out on a screen with a running stopwatch or another text that changes with nearly every read. Such a text is ignored after its third change, as AutoMobile does, and `volatile_nodes` says how many were.
- The device view of `simee mcp` sends taps and swipes to the right place after a folding device folds or unfolds while the view streams, and its status line shows the new size.

## [0.7.0] - 2026-12-28

### Highlights

- **A Go client.** `go get simee.dev/go`: a typed call for every API method. On macOS and Linux it can also install and start simee itself (#4126, #5622). A Python client is written, but isn't on PyPI yet.
- **No QEMU on x86_64 Linux.** `emu` runs Android on simee's own board, with KVM or on simee's own x86-64 CPU. A few hosts can do neither and stay on 0.6.0 (#5252).
- **What an Android app has synced to its disk survives a power cut or a crash of the host**, by default, once the device's first boot is over (#3273). Making a device on Linux stays as fast as before (#5786).
- **iOS simulators can move to another drive** with `simee relocate`; they get a new UDID (#5613).
- **Sound recordings made in a busy Android guest keep their sound**, a known limit of 0.6.0 (#5683).
- **Notifications:** wait for one, or follow them as a feed, on Android and iOS (#5630). On iOS each has a stable `key`, a locked simulator is listed too, and `unlock: true` unlocks it first (#5632, #5633).
- **Prototypes without a device:** `prototype` with `device: host-art` runs a spec's app on this Mac and updates it while it runs (#5769).

### Before you update

- x86_64 Linux: unset `EMU_X86_BOARD=qemu` and `EMU_QEMU`, or `emu` ends with an error.
- Android disks now write to the drive when the guest asks for it. `-disk-cache unsafe` or `SIMEE_DISK_CACHE=unsafe` brings the old behavior back.
- macOS: if you installed the service with `simee service install --launchd` for an account other than root, install it again. It said it started, but never ran (#4280).
- iOS: the answers of `notifications` and `notification {action: find}` no longer have `time` and `stacked`; `posted_ms` says when a notification came (#5632).
- Intel Macs: simee's files for them are now built with the macOS 26.5 SDK instead of 15.5 (#5897).
- Homebrew users who saw "Failed changing dylib ID" with 0.6.0 no longer need the `0.6.0_1` rebuild (#5807).

### Known limits

- `host_app` is experimental, and on a Mac it has only been run with System Integrity Protection off (#4487).
- Android XR on x86_64 Linux: the system interface can still crash and start again on a warm start on hosts before Linux 6.11, and where `/sys/module/kvm_intel/parameters/eptad` says `N`: Intel CPUs before 2013 and some cloud VMs (#5900).
- iOS 26.5: `act` can refuse parts of an open Notification Center while an app is in front; `notification` works (#5850).
- x86_64 Linux with KVM: adb can lose its connection for about a second while a command copies or prints a lot, mostly in the first minute after a boot. `adb exec-out` then ends early **with exit code 0**, so its output can be cut short without an error. `adb pull`, `adb shell` and `adb logcat` report one. Seen with the API 35 and 36 Play Store images; other hosts and images weren't tested (#5894).
- Android disks: power cuts were tested on Linux, not on a Mac (#3273).
- x86_64 Linux without KVM: a few interrupts in millions still wait 1 to 3 ms (#4837).

### Added

- Prototypes: under `theme.design: platform`, the adaptive layout and the video player's controls follow iOS's own look (#4074).
- Prototypes: under `theme.design: platform`, iOS draws the `ios.bottomAccessory` of a `tabBar` or `bottomNav` above its tabs. It is now checked like the rest of the spec, so a spec with a mistake in one is refused (#4074).
- Prototypes: under `theme.design: platform`, chips, cards, floating action buttons and badges follow iOS's own look (#4074).
- Prototypes: under `theme.design: platform`, a `listItem`'s trailing switch and checkbox are iOS's own (#4074).
- Prototypes: `theme.design: platform` draws `tabBar`, `bottomNav` and `topAppBar` with iOS's own bars, and `ios.navigationTitle` works there (#4074).
- Prototypes: under `theme.design: platform`, `menu` opens iOS's own menu and `dialog` looks like an iOS alert (#4074).
- Prototypes: under `theme.design: platform`, `bottomSheet` looks and moves like an iOS sheet (#4074).
- Prototypes: under `theme.design: platform`, list items, snackbars, tooltips, drawers and popovers follow iOS's own look (#4074).
- Prototypes: under `theme.design: platform`, `ios.tab.role: search` on a `tabBar` or `bottomNav` sets its last tab apart as iOS 26 does (#4074).
- Prototypes: under `theme.design: platform`, a `bottomSheet` on an iPad is a card of the size `ios.sheet.sizing` names (#4074).
- Prototypes: under `theme.design: platform`, text fields, search bars and icon buttons look like iOS's own (#4074).
- The built-in fake store works in prototypes on iOS simulators too: `commerce.purchase` and `commerce.restore`, with purchases kept in the simulator's Keychain. A second `auth.signIn` right after the first is no longer refused with `too_many_in_flight` there.
- A client library for Go (`go get simee.dev/go`, Go 1.24 or newer), published for the first time
  ([#4126](https://github.com/auto-mobile-oss/simee/issues/4126)). It needs nothing besides the standard library, can install and start simee itself on macOS and Linux, and has a
  typed call for every API method ([docs](https://github.com/auto-mobile-oss/simee/blob/main/docs/clients.md)). The Python client can do the same, but isn't on PyPI yet: use it from a checkout.
- `crash_reports {wait_ms}` waits, up to 60 s, for the reports of processes that just crashed and answers `{reports, pending, unreported}`, naming each process still without one (#4283). macOS files a simulator app's report many seconds after the crash; call it before `session_close`.
- `host_app` on a Mac: `PendingIntent`s work, an app gets the behavior of the Android version it is built for, and the package `android`, the device's `ANDROID_ID`, its storage volume and its name for the system (`Linux`, not `Darwin`) and the hardware it has are there for apps and libraries that ask. Native libraries can name classes that Android lacks, have native methods that start with an underscore, bring a `DT_INIT` function, and read the phone's fonts by their paths. The browser, the settings and the choice of a file open and close at once instead of ending the app. A Bitmap's pixels can be copied to a buffer and back, with a phone's order of colors, and a window that asked for a new layout is laid out before it is drawn (#4487).
- `host_app` starts apps that come as a bundle of a base APK and splits (#4487): an `.apkm`, `.xapk` or `.apks` file, or a
  directory of them.
- `host_app` answers more of what apps' native libraries call (#5573): the phone's list of fonts, a thread's processor time,
  performance hints, `fscanf`, `freopen` and names to addresses. Waking a thread no longer ends some apps.
- `host_app` runs an app confined on Linux x86-64 (#5573): Landlock for files and a seccomp filter for system calls, so the app writes only in its run's folder, reads only that, the runtime and its APK, has no network of any kind, can't start another program or signal, trace or read another process, and gets none of your environment. It is tried before each run, and a kernel without Landlock version 3 (Linux 6.2) is refused with the kernel feature it lacks and `--no-sandbox`, never half confined. `--no-sandbox` is no longer needed on a kernel that has it.
- `host_app` answers 135 more C library functions that apps' native libraries call (#5573): text, math, time, memory
  maps, file locks, `poll` and the size-checked ones.
- `host_app` on a Mac loads native libraries built for 4 KB pages, as many published apps still bring (#5573).
- iOS: `crash_reports` takes `bundle_id` for one app's reports, and `details: true` lists each report's process, bundle id, pid, bug type and time instead of its path (#5588).
- iOS: `add_files {any_type: true}` puts photos, videos and any other file in the Files app, where an app's document picker finds them (#5589).
- `simee relocate` moves iOS simulators too, to another device set on any volume, by CoreSimulator or `simctl`
  (`backend`). The simulator keeps its apps, their data and its settings, and gets a new UDID (#5613).
- Android: `notification` with `action: wait` waits for a notification that arrives after a cursor, or with `absent: true` for none to arrive. `notifications_watch` is the list as a feed of what was added and removed, and each listed notification says when it was posted (#5630).
- iOS: each listed notification has a `key`, its `bundle_id` and when it was posted. `notification` takes that `key` and acts on the right one of two that read the same, or refuses when nothing on the screen tells them apart: the same app, title and text in the same minute, each alone in a thread of its own. `notification {action: wait}` and `notifications_watch` work on iOS too (#5632, #5630).
- iOS: `notification` with `unlock: true` unlocks a locked simulator before it taps, dismisses, replies or clears (#5633).
- An app made with `prototype_stamp` can record voice notes (#5704): `audioRecorder.start` asks for the microphone with Android's own dialog,
  and the app can play what it recorded. Only an app whose spec asks for the `microphone` permission declares `RECORD_AUDIO`.
- An app made with `prototype_stamp` carries the license texts of the libraries in it, as `assets/licenses.txt` (#5713).
- `SIMEE_CALL_SPANS=<file>` has `simee serve` write where each request's time went, step by step; `prototype_stamp` and `host_app` name theirs, the app's process included. `scripts/bench/prototype-frame.py` turns them into a table from a prototype's spec to its first frame.
- `prototype` with `device: host-art` shows a spec with no device at all: it runs the spec's own app on this Mac's ART and keeps it running, so a patch changes the running app, keeps its state and says when the new frame was drawn.
- `host_app` runs apps that use a `WebView` (#5775): it is empty, each page fails as on a phone without a network, and the run's
  answer names it. An app can ask for a role, such as the phone's app for messages, and open a datagram socket.
- `host_app {grant}` (`simee host-app --grant PERMISSION`) starts an app with permissions it would otherwise ask for, also those a
  phone gives in a settings screen, such as access to all files (#4487).
- `host_app` (experimental, Apple silicon): Java's own OpenGL ES works, with `GLSurfaceView`, `GLES10` to `GLES32`, `EGL14` and `GLUtils`, on the
  renderer in software that an app's native libraries use (#5841).
- `host_app` (experimental) on a Mac runs apps whose native library draws with OpenGL ES 3.1, Flutter apps among them, when simee's Android
  renderer is installed (`emu -provision-renderer`). It draws on the CPU, inside the sandbox (#5841).
- `host_app` (experimental) shows what an app draws by itself: with a `Canvas` in a `SurfaceView`, and on a Mac from its native
  library in a window or surface (`ANativeWindow_lock`), as an activity in a library (`NativeActivity`) does (#5841).
- `host_app` (experimental) shows what an app draws in a `TextureView`, and gives an `ImageReader` the pictures drawn into its
  surface (#5841).
- Android: `crash_reports {details: true}` lists each report's time, kind, tag, process, pid, package and summary beside its text, as on iOS (#5874).

### Changed

- What an Android app has saved survives a power cut or a crash of the host by default (#3273). Once a new device has finished
  its first boot, what its guest flushes reaches the drive; a cut before that starts the first boot over. `-disk-cache unsafe`
  is the old behavior.
- simee's own renderer is `simee-2026.12.30` (#5317).
- iOS: `notifications` and `notification {action: find}` read what the simulator keeps as delivered instead of opening Notification Center, so a locked device is listed too (#5632, #5633). `time` and `stacked` are gone from their answers, where `posted_ms` says when, and `app` is the app's own name instead of the capitals the row shows. `notifications` with `source: screen` answers the drawn rows as before, and `source` in the answer says which it is.
- Checking which capabilities a prototype's spec needs walks the spec once instead of once per capability, so `prototype_stamp` and the other prototype methods start sooner on a large spec.
- Apps made with `prototype_stamp` are about 20 MB smaller and use less memory: R8 shrinks the code of the `base` and `map` templates (#5729).
- Making an Android device from its image's golden on Linux doesn't wait for the drive (#5786). The device's next start puts it there
  while Android boots, and makes it again from the golden if the host lost power or restarted before that.
- Intel Mac files are now built with the macOS 26 SDK, as the Apple silicon ones already were. On macOS 26 the desktop app may look different on an Intel Mac.

### Removed

- Android on x86_64 Linux: `emu` no longer starts, finds or downloads a QEMU ([#5252](https://github.com/auto-mobile-oss/simee/issues/5252)). v0.6.0 was the last release with it. Guests run on simee's own x86 board, on KVM where `/dev/kvm` is usable and else on simee's own x86-64 CPU, as they did by default in v0.6.0. If you set `EMU_X86_BOARD=qemu` or `EMU_QEMU`, unset it: the start now ends with an error. If the host has no usable KVM and can't run simee's own CPU either, `emu` says why and stops. That CPU needs SSE3, SSSE3, SSE4.1, SSE4.2, POPCNT and CMPXCHG16B, and a system that lets a process run code from a memory file. The fixes are access to `/dev/kvm`, another CPU type for the virtual machine (`host` or `x86-64-v2-AES` in place of Proxmox's `kvm64`, for example), or `vm.memfd_noexec` set to 0 or 1 by root on the host. A host with none of these stays on v0.6.0 ([which hosts, and what to do](https://github.com/auto-mobile-oss/simee/blob/main/docs/install.md#hosts-that-cant-run-android)). A QEMU that an older version fetched, in `<sdk>/simee/qemu/`, can be deleted.

### Fixed

- `perf_watch` answers `host.load_per_cpu`, one of its default metrics, without `SIMEE_PERF_SAMPLE`; the desktop's Performance pane records it too, so `perf_check` can tell a window it recorded on a loaded host (#2469).
- iOS: `notification` replies and presses a notification's buttons on iOS 27, where holding a row in Notification Center opens nothing: it opens the notification with the row's View button (#2471).
- Android's `notification` works with `backend: stock` when the shade holds no focused view, and answers only once the shade it closed has slid away, so the next tap reaches the app (#2471).
- A power cut right after `emu` made an image's settled user data (its golden) could leave it damaged without `emu` noticing, and
  every device made from it later with it (#3273). It is now on the drive before `emu` uses it.
- A power cut within about half a minute of making an Android device could leave its `config.ini` empty, and `emu` then refused to
  start it (#3273). The device's settings are on the drive when `emu` says it is created.
- iOS prototypes: a test id on an adaptive layout no longer replaces the test ids of everything inside it (#4074).
- iOS prototypes: a linear `progress` takes the theme's primary color, as a circular one does (#4074).
- iOS prototypes: the `testTag` of a `tabBar` or `bottomNav` names the bar once instead of every item, and a tap on the bar's empty part no longer runs its `onTap` (#4074).
- The Python client passes `mypy --strict`: five generated methods that take `params` (`plan_run`, `db_query` and others) declared the name twice (#4126). ruff and mypy, pinned in its `uv.lock`, check it in CI (`scripts/python-client.sh`).
- macOS: `simee service install --launchd` starts for an account other than root (#4280). The daemon's log in `/var/log` couldn't be
  created by that account, so launchd never started simee, while `install` said it had. Install again to fix a service that is there.
- `host_app` (experimental): Back in an app built for Android 16 (on Android 16), or one whose manifest turns `enableOnBackInvokedCallback` on, goes to its
  `OnBackInvokedCallback`s and not to `onBackPressed`, as on a phone (#4487).
- `host_app` starts more apps (#4487). An app finds its own content providers by authority and is told who signed it,
  the size of `/data` is known, a toast's text is in the output, flags to open a file have Android's numbers in Java
  too, and a screen that takes seconds to start is waited for. Native libraries get Android's answers about users,
  groups, file attributes, file systems, processors and memory; `epoll`, `eventfd`, `timerfd`, `ALooper`, signals and
  semaphores; the app's assets, a Bitmap's pixels and zlib; the memory and mappings `/proc` tells of; relocations in
  Android's packed form, and code that asks for a cache line's size; and sockets as on a phone in airplane mode. An app
  gets the system image's shared libraries its manifest names, such as `org.apache.http.legacy`. One that ends its own
  process says what made it do so, and one whose libraries are all for another processor is refused with that reason.
- `host_app` starts apps that open a media session (#4487), TV apps among them. It now sets up the framework's modules (media,
  telephony, NFC and the rest) as Android does when an app's process starts.
- `host_app` (experimental): a service that an app has in another process (`android:process`) and that can't start in this one no longer
  ends the app; it is listed as `outside` (#4487).
- On x86_64 Linux without KVM, an interrupt could wait milliseconds for a guest whose memory accesses all miss the TLB, a fraction of one for a
  long backward or overlapping copy, and 0.4 to 0.8 ms now and then for a guest that keeps rewriting its code (#4837). For that last one, a
  few waits of 1 to 3 ms in millions of interrupts are left.
- `emu` shares the memory an app maps with `vkMapMemory` with the GPU on API 33 guests with software Vulkan too
  (#5317): on macOS with `-gpu lavapipe`, `software` or `off`. It needs simee's renderer `simee-2026.12.30` or newer.
- `host_app` on a Mac loads native libraries larger than 127 MB, as browsers bring, when the code that has to be changed isn't that far from the library's end (#5573).
- iOS: a video the simulator can't read (a damaged one, or a VP9 `.mp4`) no longer ends simee when `add_media` is given it. `add_media` now reads the Photos library back and answers `indexed` and `asset_id` for each file, with the reason for one the device refused (#5590).
- x86_64 Linux with KVM: Android XR's system interface no longer crashes on a warm start because its textures took too long to copy
  ([#5591](https://github.com/auto-mobile-oss/simee/issues/5591)). `emu` now has KVM map a new graphics buffer of 1 to 256 MB in one step (Linux 6.11 or
  newer, and a CPU whose accessed bits KVM can use: `/sys/module/kvm_intel/parameters/eptad` isn't `N`), where the guest stopped at each 4 KB page of it, and a buffer that goes no longer takes the guest's other memory mappings along (Linux 6.12 or newer).
- `simee tooling setup` makes the directory `--xcode-dir` names before it installs an Xcode there. `xcodes` refuses a directory that doesn't exist (#5612).
- iOS: `notification {action: clear_all}` and `dismiss` no longer fail with "Notification Center still shows it" when two notifications read the same (#5632).
- iOS: `notification` scrolls to a row before it touches it when the row lies in the pile at the bottom edge or under the status bar. A swipe there could dismiss another notification. It no longer takes the buttons of iOS's own question "Keep receiving notifications?" for the row's either, nor the list's own `Clear`, which made a reply fail once older notifications were listed (#5632).
- A prototype's platform call into a place an open call already writes to ends the older call, on Android as on iOS; before, both ran on Android, and a second sign-in on iOS failed with the first (#5642).
- Android: keys, buttons and typed text reach a device that a stock emulator runs. Its console accepted them and dropped them, and simee reported success; they now go through adb's `input` there, and `backend: native` is refused with the reason (#5656).
- Android: a recording no longer goes silent partway when the guest is busy ([#5683](https://github.com/auto-mobile-oss/simee/issues/5683)). The sound card returned every recording buffer the guest had queued, the guest's driver then saw no progress and queued no more, and the rest of the recording had no sound. The card now keeps the last buffer until the guest queues another.
- `host_app` and `host_test` on an Apple silicon Mac give memory back after a garbage collection (#5702): the runtime they install
  is now `art-16.0.0_r4-2`. The one before filled freed memory with zeros, which kept all of it in use.
- In one server, a call on `booted` keeps its own device from being parked after a second device boots: before, the park could freeze the call midway. Calls that touch no device (`scene_describe {body}`, `device_finish {body}`, `recordings`, `camera_links`, `audio_transcribe` and others) no longer wake the one parked device or keep it from being parked, and a call with `platform: ios` no longer keeps an Android device from being parked, or the other way round (#5719).
- Android's `notification` taps and dismisses with `backend: stock`, and on API 30 with both backends (#5745). By the stock path it failed with "the screen doesn't show them" over an open shade, and on API 30 it found no row. A row partly under the shade's shelf is now swiped above it, so dismissing the last one shown works.
- The libraries simee puts into iOS simulators no longer carry the path of the machine that built them. Homebrew rewrote
  that path and signed them again; they now install as released. For 0.6.0, `brew upgrade` to `0.6.0_1` fixes "Failed
  changing dylib ID" and the broken signature of `simee.app`.
- The desktop shows the release's version instead of 0.1.0: in About simee, in Finder and in the Windows file properties.
- iOS: a tap by selector on a text inside a tappable SwiftUI row, such as a prototype's `row` with `onTap`, is no longer refused as covered by the row itself (#5847).
- iOS 26.5: `notification` opens stacks, scrolls the list, replies with an app in front, and dismisses right after `unlock: true`. Each failed there with an error. On any iOS version it no longer takes a button of the app under Notification Center for one of the notification (#5850).
- Android: `select` selects text after a capital letter or a symbol was typed; on API 36 it only moved the caret (#5853).
- iOS: a tap by selector is no longer refused as covered by the keyboard after it slid away, or by the listing of a SwiftUI button's own container (#5879).
- Desktop: when Apple's simulator service is slow to answer at launch, the device list says it is waiting, shows Android devices meanwhile and fills in once the service answers. It used to show an error until simee was started again (#5898).

## [0.6.0] - 2026-12-28

### Known limits

- Android: when the guest is busy, a sound recording made in it can lose part of its sound, usually everything after some point ([#5683](https://github.com/auto-mobile-oss/simee/issues/5683)).
- `host_app` is experimental, and on a Mac it has only been run with System Integrity Protection off: whether it works with it on, as macOS ships, is unknown (#4487).

### Added

- `startup_time` on Android can start a named `activity`, compile the app first (`compilation`), empty the page cache before
  each cold start (`drop_caches`) and time each start to the app's `reportFullyDrawn()` (`fully_drawn`) (#166).
- `frame_stats` answers `fps_moving`, the frames a second an app drew while something moved, on Android and iOS: idle time of 250 ms or
  more between frames is left out and counted in `idle_gaps`. `refresh_hz` beside it is the display's rate.
- System traces on demand (#668): `trace_start`, `trace_stop`, `trace` and `traces`, and `simee trace`. Android records with the device's `perfetto` (templates, or atrace categories), an iOS simulator with `xcrun xctrace`. Each trace is kept in the performance store with a summary, and `perf_record_open` opens it.
- `accessibility {talkback: true|false}` turns Android's screen reader on and off, checks that it runs, and names the
  permission prompt it raises (#673).
- `launch {ui_trace: true}` and `ui_updates` count SwiftUI view updates on Apple Watch and Apple Vision Pro simulators too (#740).
- iOS recordings with audio say `audio.offset_ms` in their manifest: how much later than the app played it a sound is in the file, 55 ms as measured on iOS 27.2 (#1057). Nothing is shifted by it.
- `emu` boots the API 34 Automotive image with Google APIs on x86-64 Linux (#2239). It refused it before,
  because the image draws with the host's GL and there is none on Linux. It now draws through its own
  ANGLE, and videos play. The Play Store Automotive image and API 34 phone and Wear OS images are still
  refused, and the message says what doesn't work on them yet.
  In QEMU (`EMU_X86_BOARD=qemu`), `emu` now refuses Automotive images before API 36, which never finished
  booting there: that board has no sound card. simee's own CPU runs them without KVM.
- On arm64 Linux with KVM, `emu -avd NAME` attaches the gfxstream renderer, on software Vulkan (lavapipe), and `emu -provision` installs it. Images whose GLES isn't ANGLE (API 33 and older, most API 34) are refused with the reason. A full Android boot there is still unverified (#2239).
- `global_action` opens the App Switcher (`recents`), Notification Center (`notifications`) and Control Center (`quick_settings`) on iPhone and iPad simulators, where only `home` ran (#2429).
- iOS: `install`, `uninstall`, `launch`, `terminate`, `create`, `clone`, `shutdown`, `erase` and `delete` take `backend: auto|native|stock`. Stock runs `simctl` (#2451).
- iOS: `boot` takes `backend: auto|native|stock`. Stock runs `simctl boot`, with the same environment, profile, settle and readiness options (#2451).
- iOS: `location`, `appearance`, `content_size`, `push`, `open_url`, `status_bar` and `clear_status_bar` take `backend: auto|native|stock`. Stock runs `simctl`; `auto` uses it where the Xcode in use lacks the CoreSimulator call (#2451).
- CtrlProxy's iOS XCTest runner is imported from AutoMobile into `ondevice/ios/control-proxy`, with its `sdk-wire` package (#2455): the iPhone, tvOS, visionOS and watchOS variants, same targets, bundle ids and test identifier, built by `scripts/ondevice-build.sh ios` with `xcodebuild build-for-testing` (unsigned, Xcode 26.6 or 27.2).
- `ctrlproxy` on iOS simulators (#2458): `ctrlproxy {device, action: install|start|status|stop, xctestrun}` installs CtrlProxy's XCTest runner (built by `scripts/ondevice-build.sh ios`) and its host app, starts it with `xcodebuild test-without-building` on its own host port (the first free one from 8765), waits for its `/health` to name the device, and reads or stops it; `backend: native` installs through CoreSimulator and `backend: stock` through `simctl install`. CLI: `simee ctrlproxy <device> [action] --xctestrun <path>`.
- The end of a device lease also puts back what `locale`, `status_bar`, `network_shape`, `privacy` and
  `app_links` changed on both platforms, and `system` and `display_profile` on Android. `journal` says why
  `location` can't be put back: no platform tells which one was set (#2462).
- `journal` and `journal_revert` (#2462): under a `device_lease`, Android's `settings` put and delete record the value they replace, the lease's end (release, force, ttl, connection) puts it back, and `journal_revert` does it on demand. Each step compares the device first, leaves what someone else changed (`diverged`) and says which backend ran. The other setters are listed `not_journaled` until their prior readers land.
- `screen_awake` has a native backend on Android 11 and later: simee's guest agent writes the stay-on
  and screen-timeout settings with no `adb shell`, and `backend: auto` uses it. (#2463)
- `session_open` returns a ready device: one deadline, `timeout_s`, covers creating it, booting it,
  its first answer and installing the requirement's `apps` (paths to install, or ids that must be
  there), and an open that passes it is refused and gives the device back. When nothing matches, it
  creates a device. `os` in a requirement now matches a device by its runtime's release. (#2465)
- A device pool can make its own devices: `pool_set` takes `requirements` (what they are) and `reset` (how far one goes after a session). `pool_run` creates, resets and deletes them, boots a member again that stopped by itself, and quarantines one that keeps failing. `session_open` takes a matching idle member first and gives it back to its pool at the close. The host config file takes `reset` and `[pools.requirements]`. `pool_drain` empties a pool and keeps it empty until `pool_set` (#2466).
- `perf_watch` (#2469): a device's performance samples as a cursor long poll beside `failures_watch` and `logs_watch`, and `simee perf watch` to follow them. It samples the device while it is watched, without `SIMEE_PERF_SAMPLE`. `device_incidents` lists the emulators simee booted that went away without `shutdown`, with the exit code or signal, the end of `emu.log` and the last kept frame. `simee mcp` serves `simee://devices/{device}/failures`, `/perf` and `/incidents`, each with a subscription.
- Android `notifications` (the active notifications: title, text, channel, actions) and `notification_post` (a local notification, read back), with `simee notifications` and `simee notification-post`, by the guest agent or `adb` (`backend`, #2471).
- `notification` finds, taps, dismisses, answers and clears notifications on Android and iOS, and puts the shade or Notification Center away after (#2471). `notifications` lists iOS's Notification Center, and `notification_post` takes a `picture`.
- `notification_post` takes a `channel`, its `importance` and up to three action buttons on Android, posted by the guest agent and read back, and works on iOS as a push with the title and text (#2471).
- `manufacturer_profile` (#2484) makes a stock Android device behave to an app like one of 12 phone makers' (Samsung, Xiaomi, OPPO and more):
  keyboard, battery manager and display together, with the evidence for each part. `reset` puts it all back.
- AutoMobile's five iOS fixture apps (the playground, CarPlay, Files, UserDefaults and camera fixtures)
  are in `ondevice/ios`, built with Bazel by `scripts/ondevice-build.sh ios:fixtures`, and
  `scripts/automobile-harness.sh` installs them. A plan drives the playground on an iOS simulator. (#2488, #2468)
- The Android JUnit runner (`ondevice/android/junit-runner`) runs plans through `simee serve`: each
  plan gets a session on a device that meets its `requires`, with the apps the options name installed.
  A plan packaged in a jar works too. `-Dautomobile.runner.backend=daemon` keeps AutoMobile's daemon. (#2490)
- `device_snapshot` (`simee snapshot`, #2511) saves a running device's state under a name and puts it
  back later: each user app's binary and data, and the device's settings, on Android and iOS. It lists
  and deletes snapshots too. On a stock Android emulator it saves the whole machine through the
  emulator's own snapshot; simee's emulator can't do that yet (#173). Writing a file into an Android app no longer needs the `adb` binary.
- `seed` (#2512) fills an Android device's own contacts, calendar, call log and message inbox with made-up entries, contact photos included,
  from one plan. Rows are tagged by namespace: `reset` removes only what `seed` put there, and the answer counts what the providers list.
- `jobs` on Android knows WorkManager: `workers: true` lists an app's work by worker class, state, tags and unique name, and
  `run_worker` runs a worker's job by any of them. Jobs in a namespace, which is all of WorkManager's on API 34 and later,
  are listed and can be run; they were missing before (#2513).
- `integrity` on Android: what the device shows an app's root and emulator checks, and an `su`, `Superuser.apk` or missing
  `otacerts.zip` shown to apps or hidden from them, with no writable system image (#2514).
- `fault {kind: kill_profile}` on Android has AutoMobile's 21 recipes for what vendors' battery managers do to an app, up
  from 4: app ops, revoked permissions, the battery, another app or a dark screen, and a force-stop, each put back by
  `on: false` or `reset`. `fault_state {profiles: true}` lists them with their evidence (#2514).
- `type` on Android takes `mode: ime`, which commits text through CtrlProxy's input method as a soft
  keyboard does, and `mode: ime_keys` (#2516). `keyboard_profiles` lists the keyboards it can type like
  (Gboard, Samsung) and sets one.
- `keystore` (`simee keystore`) on Android (#2517) lists an app's KeyStore aliases, deletes one key or all of them, and exports a
  key attestation chain from the CtrlProxy app. Listing and deleting need no code in the app: a debuggable app, or an image with root.
- `db_query` with `core_data: true` reads an iOS app's Core Data or SwiftData store by its entities' and attributes' own names (`SELECT title FROM BookEntry`), with dates and UUIDs as text, and `db_tables` says which entity each table holds and which attribute each column is.
- `keychain_items` lists and deletes one app's keychain items on an iOS simulator, with no code in the app: class, account, service, server, access group, when each can be read, and its dates, never its secret. `delete` takes selectors (class, account, service, server, group) or `all: true`.
- `device_resources` (#2519) turns a booted device's background work on or off in named groups and reads it back: 38 on iOS (widgets, Live
  Activities, Siri, search and more) and 24 on Android (animations, backup, optional apps). `restore` puts back what it turned off.
- `mic_source` works on Android (#2520): apps on a device simee's emu runs hear a tone, a WAV file or
  silence in place of the microphone, fed through emu's sound card with no host audio device. The reply
  says whether an app is recording it and how much it has heard. On both platforms `mic_source` also
  takes `loop`, `delay_ms` and `duration_ms`, a file's `gain` goes up to 10, and a call with no
  `source` reads what is set.
- `media_session` (#2520): Android's media sessions with their state and metadata, a wait for a playback
  state, and transport keys that say which app took them. `audio_volume` takes `stream`: music, ring or
  alarm.
- `record_calls {touches: true}` (#2521) also records what a person does on an Android device's own screen: taps on elements by selector,
  swipes, pinches, typed text and hardware keys, as a plan `plan_run` runs again.
- `observe`, `watch`, `a11y_tree` and `foreground` read Apple TV, Apple Watch and Vision Pro simulators, where they answered `unsupported`. On an Apple TV the frame's `focus` is the control the remote is on (#2522).
- `focus_navigate` (`simee focus-navigate TV --label Settings --select`) moves the focus of an Android TV or an Apple TV to a control with D-pad or remote presses, searching down and along rows for one that isn't on screen yet, and says where focus went when it can't get there. The Android path also runs over plain adb (`backend: stock`) (#2522).
- `wear` on a Wear OS watch lists and removes: `action: list` reads the tile and complication providers, the watch faces and
  their slots; `action: remove` takes a tile out, empties a complication's slot or goes back to the last face. A face or
  complication the watch took and then ignored is now an error (#2523).
- `ble_peripheral` (#2524) puts a simulated BLE peripheral in the radio range of an Android device simee's
  emu runs: a name, services and characteristics an app can find, read, write and subscribe to. A call
  changes a characteristic's value, reads the peripheral's state or stops it. The device must be booted in a
  netsim group (`SIMEE_BT_NETSIM`), and every device in the group sees the peripheral.
- The desktop draws the shapes `highlight` keeps over the selected device's screen, as a screenshot with `highlights: true` does, and takes them off when they end (#2525).
- `prototype` works on iOS simulators: after `prototype_launch` starts your app with the prototype agent, `show`, `patch`, `dismiss`, `status`, `inspect`, `await_event`, `simulate` and `clear_storage` act on the prototype drawn over it, with the same specs, revisions and answers as on Android.
- A prototype's `request` actions and WebSocket and event stream channels work with `via: "host"`, the default: simee makes the call or keeps the channel on the Mac while the prototype is shown, on Android and iOS. Loopback and link-local destinations are refused.
- `prototype` can define mock backends: `define_backend` answers a prototype's requests, WebSockets and event streams at `https://<id>.mock.automobile.invalid` from a JSON definition (collections, routes, faults, rooms, broadcasts, actors) with no server and no network, on Android and iOS. `backend_log` shows what it saw, `publish` speaks to a room, and `show` takes `mock_backends`.
- MCP resources `simee://prototype/{id}/{web,embed,compose,swiftui}` (#2533), also read as `automobile:prototype/...`, export a prototype this server has shown; `prototype_export` takes its `id`, with `device` and `revision`, in place of `spec`, and returns a web page inline without `path`.
- `prototype_export` (#2533) turns a prototype spec into Jetpack Compose or SwiftUI source, or an embed envelope, on the host with no device.
- `prototype_export {format: web}` (#2533) writes a prototype as one HTML file that a browser opens from disk and that loads nothing: the screens in one of 14 device frames, with rotate, zoom, foldable postures and a 3D view.
- `prototype {action: serve}` (#2533) opens a web page of a device's prototypes on 127.0.0.1 that a browser loads again on each show and patch; `stop` ends it.
- `content_size` without `size` reads the text size in force, on iOS and Android.
- `slim-wallpaper`, an iOS launchd profile: `slim` with the home and lock screen wallpaper left on (#2736). `boot`, `boot_many`, `create`, `golden_ensure` and `profile` take it. Once the device settles, simee stops the wallpaper gallery's idle extensions, which hold most of the wallpaper's memory; `profile.posters_stopped` says how many.
- `widgets {action: place}` puts an app's widget on an Android home screen, and `widgets {action: remove, name}` takes one off it.
- `ui_updates` on Android is checked against an app that counts its own recompositions, where one change recomposes up to 1,008 composables, in a debug build and in a release build minified by R8: every count matched (docs/research/compose-inspector.md)
- iOS: a recording's Perfetto export draws the signpost intervals collected while it ran, a track per process on the recording's own clock (`signposts` and `recording_export {format: "perfetto"}`, #3305).
- A recording's signposts can be paged: `recording_events {track: signposts}` returns the intervals and events of an iOS `signposts` collection stopped while it recorded, and the desktop's recording timeline draws them on a lane of their own (#3305).
- `ctrlproxy` on Android (#3324): `ctrlproxy {device, action: install|enable|status|remove, apk}` installs CtrlProxy's APK with `adb install -r`, adds its accessibility service to `enabled_accessibility_services` after the services already there, reads whether it is installed, enabled, bound and answering `connected` on its WebSocket port, and removes it, putting the other services back. `backend: native` runs adb over simee's own client and `backend: stock` through the `adb` binary. CLI: `simee ctrlproxy <device> install --apk <path>`.
- `prototype` on Android (#3330): `prototype {device, action: show|patch|dismiss|status|inspect|await_event}` shows a prototype spec on the device through CtrlProxy's WebSocket, patches it, dismisses it and reads its taps and inputs. A spec is validated before anything is sent, every landed show and patch is kept as a revision, and a patch built on a stale revision is refused on the host. `backend: stock` answers unsupported (adb has no command for a prototype) and iOS waits for its agent (#2528). CLI: `simee prototype <device> <action>`.
- `system_alert` on Android (#3433): `system_alert {device, press?: accept|deny|<label>}` reports the system alert on top of the screen (an ANR or crash dialog, a permission prompt, any `AlertDialog`: its kind, title and buttons, or `alert: null`) and, with `press`, presses the button `sim_core::system_alert::pick` chooses. `backend: native` presses with `act click` on the button's node and `backend: stock` reads `uiautomator dump` and taps its bounds with `input tap`; an ANR of a system process is only ever answered with Wait. CLI: `simee system-alert <device> [--press accept|deny|<label>]`. iOS answers unsupported until #2449.
- `record_start` and `record_stop` take `backend: auto|native|stock` on Android (#3436). Stock records with `adb shell screenrecord --bit-rate <b> --size <WxH> --time-limit 180`, starts the next file when one reaches its limit, and on `record_stop` sends it SIGINT (so it finalizes), pulls the files and cuts them with the host's ffmpeg into the 2 s fMP4 segments the native path writes, so `record_status`, `recording_frame` and the exporters read both alike. `auto` falls back to it on an emulator that has no simee display socket (the stock emulator). A recording is stopped on the path that made it; the answer says `backend_used`. The stock path has no lease, shared encoder, logs, audio or events, and without ffmpeg it answers an error naming it.
- `logs_watch` (#3574, part of #2469): Android logcat as a cursor long poll beside `failures_watch`. The cursor is the newest timestamp seen and how many lines carry it, so a same-millisecond burst is delivered once and a read across New Year's Eve goes on. `bundle_id`, `tag` and `min_level` filter as in `logs`, on API 30 too.
- `emu` takes stock's `-partition-size`, `-cache`, `-cache-size`, `-encryption-key` and `-sdcard`. `-datadir` and `-initdata`, which stock takes and doesn't act on, no longer stop a boot (#3592).
- emu's `-delay-adb` (adb clients wait, the device `offline`, until the guest reports boot
  completed), `-shell` and `-shell-serial stdio` (the guest console on the terminal: stdin goes to
  it, its output to stdout, and `androidboot.console` names it, as stock sets it) are acted on
  (#3594); they were ignored with a warning. Other `-shell-serial` devices are refused.
- emu's `-ports <console>,<adb>` (two independent ports: `adb -s emulator-<console>` works with adb
  on the second), `-id <name>` (the `avd.id` a running-instance advertisement shows) and
  `-android-serialno <serial>` (the guest's `ro.serialno`, default `EMULATOR0EMURS0`) are acted on
  (#3594); they were ignored with a warning.
- emu's `-report-console` and `-quit-after-boot` (#3594), as stock's: `-report-console
  tcp:<port>|unix:<path>[,server][,max=<n>][,ipv6]` sends the bound console port as decimal text
  before the guest starts (a failure ends the launch with stock's message), and `-quit-after-boot
  <timeout>` exits 0 as soon as the guest reports boot completed. Both were ignored with a warning.
- `emu` acts on the SDK emulator's guest configuration flags instead of ignoring them: `-timezone`, `-change-locale`, `-change-language`, `-change-country`, `-selinux`, `-lowram`, `-append-userspace-opt`, `-bootchart`, `-dalvik-vm-checkjni`, `-phone-number` and `-no-sim`, with the properties stock gives API 30 and API 36 guests. `-feature` (and `ANDROID_EMULATOR_FEATURES`) turns nine image features on or off and still names the ones it ignores (docs/android.md, "Guest configuration flags").
- `emu` acts on `-dns-server`, `-http-proxy` (and the `http_proxy` variable), `-tcpdump` and `-no-ethernet`, and its console has stock's `network capture start|stop` and `proxy set|clear` (#3596).
- `emu` takes stock's `-screen`, `-vsync-rate`, `-webcam-list` and `-camera-hq-edge`, and `-camera-back` and `-camera-front` take the camera ids `-webcam-list` prints. Without `-camera-hq-edge` the guest's camera skips its high quality edge processing, as on stock (#3597).
- Release archives for Apple silicon carry `ios-helpers/`: the network shaper, the accessibility helper, the audio helper and the other programs and libraries simee uses in a simulator, already built (#3666). The first call that needs one no longer compiles it, and no simulator SDK has to be installed for it. A simee built from source still builds them on first use, and `doctor` says which it is.
- One install line per host (#3672): `curl -fsSL https://github.com/auto-mobile-oss/simee/releases/latest/download/install.sh | sh`
  on macOS (Apple silicon) and Linux, `irm https://github.com/auto-mobile-oss/simee/releases/latest/download/install.ps1 | iex`
  on Windows. Each checks the archive against its `.sha256` before unpacking it, installs for the
  current user (`~/.simee/bin`, `%LOCALAPPDATA%\Programs\simee`) with no sudo or administrator,
  adds it to PATH, and runs `simee setup` when the release has it (`--no-setup` / `-NoSetup` to
  skip). On macOS the curl-downloaded `emu` carries no quarantine, so it runs with no Gatekeeper step.
- On macOS `host` reports root daemons that spin (`mds`, `bluetoothd`, `WindowServer` and the rest) in `hogs` without running as root: their CPU time comes from their coalition, which the kernel tells any user (#3987). `host` and `devices_usage` also share one pass over the process table a second instead of two, and a process that refuses to be read isn't asked again.
- `nav_graph`, `navigate_to` and `explore` on Android and iOS: an app's screens and the calls that lead between them,
  learned from the accessibility tree with no code in the app; going to a known screen by replaying them; and an
  explorer that presses its way through an app, or checks which known ways still hold (#4035).
- `prototype {action: simulate}` on Android reaches the modules that read the device: a simulated battery level, network, audio route or
  location shows in the prototype and holds until you send the event with empty data, `location.request` answers with a simulated fix, and
  the next biometric prompt, permission request or other platform call can be given a result or an error. Everything made this way is
  marked `simulated`.
- `prototype {action: simulate}` on iOS simulators reaches the modules that read the device, as on Android: a simulated battery level, power
  state, network, audio route or location shows in the prototype and holds until you send the event with empty data, `location.request` answers with
  a simulated fix, and the next platform call can be given a result or an error. Everything made this way is marked `simulated`.
- `prototype` on Android can `simulate` a platform event, the next platform call's outcome or a step of the prototype's clock (#4049), keep
  prototypes on the device (`save`, `list_saved`, `delete_saved`, `clear_storage`, a home-screen shortcut with `pin`), and send images, fonts,
  shaders and media with `assets` (#2530).
- `prototype_stamp` and `simee prototype-stamp` (#4050) make a prototype spec an installable Android app with its own icon, name, permissions and link scheme, on the host with no Android SDK, JDK or Gradle.
- `prototype` sends video, audio and WebVTT files (`assets` on `show`) to an iOS simulator too, up to 64 MiB
  each (#4053): through the app's container, checked there by size, type and SHA-256. On both platforms a
  media file is read and sent 1 MiB at a time instead of being held in memory, and a refused one says why in
  the same words, such as `(sha256_mismatch)` or, for a full device, `(count_limit)` and `(total_limit)`.
- Prototype share bundles and saved prototypes hold specs up to 4 MiB, up from 1 MiB, and carry the video, audio and caption files a spec names (#4054). A bundle or saved prototype with media is format version 2; one without stays version 1, which older readers open.
- `prototype {action: simulate}` answers `mediaLibrary.pick` with 1 to 64 host files and `camera.capture` with
  one (PNG, JPEG, WebP, MP4 or WebM), on Android and iOS simulators (#4055). The device keeps them as media items
  with their size, length and a thumbnail, EXIF orientation applied, and a spec draws one with `asset: {data:
  "/pointer"}`. `prototype {action: media}` lists, pulls byte for byte, injects and removes them.
- A prototype can record a voice note (#4055): `audioRecorder.start`, `stop` and `cancel` work in CtrlProxy's prototypes on
  Android and in `prototype_launch`'s on iOS simulators, with the level and the elapsed time in `/platform/audioRecorder`. The recording is a device media
  item, so `prototype {action: media}` lists and pulls it. `prototype {action: simulate}` answers `audioRecorder.stop`
  with an audio file from the host (M4A, MP3 or Ogg).
- `cargo xtask prototype-models` writes the Kotlin and Swift prototype models under `ondevice/` from simee's own copy of the prototype contract (#4056), which took AutoMobile's TypeScript generator before. With `--check` it writes nothing and names the stale file, and a test fails when either file is stale.
- iOS prototypes open realtime channels (#4060): WebSocket and server-sent event channels, from the app itself (`via: "device"`) or through the connected host (`via: "host"`), with reconnects, sends that wait for the connection, and `simulate_prototype_platform` for `realtime.frame`. The prototype agent advertises `prototype_platform_realtime_v1` and `prototype_platform_realtime_device_v1`. An app's own channel follows its App Transport Security settings and the same address policy as its requests.
- ProtoViewer on Android asks you to accept its terms of use once, before your first share; importing never
  asks, and the library links to the terms. In a release build a prototype's web view stays on the page its
  spec names: links open in the browser, and forms and frames are blocked (#4065).
  Deleting, hiding or blocking a prototype also clears the pictures prototypes loaded from the internet.
  The privacy policy and support page are in `docs/protoviewer/`.
- Prototypes have two new nodes behind the capability `prototype_context_menu_v1`: `contextMenu`, a menu of 1 to 12 entries that a long press on its child opens, and `popover`, a surface beside its parent in a window 600 dp or wider and a sheet in a narrower one.
- Prototypes: `scroll.edgeEffect` works on Android, as a gradient fade, and `theme.design: platform` draws a switch, a segmented button and a select with iOS's own controls, a checkbox and a radio group with its checkmarks (#4074).
- Prototypes: a derived value can read one field of the first matching row, `reduce: {op: "first", field: "title"}` on a `collection`. With a `where` on the selected id, a detail screen reads its row from the same data as the list: text, formats, conditions, and lists inside the row as a repeat's source (#4075).
- `prototype_stamp` takes video, audio and captions, so an app made from a prototype plays its own files (#4078).
- The `videoPlayer` node plays an uploaded MP4 inside a prototype (#4078): with Media3's ExoPlayer on Android (CtrlProxy and the stamped app shell) and with `AVPlayer` in the iOS agent. Play, pause, seek, rate, volume, mute, loop, autoplay, the position in a state key, the playback state and the end and error events follow the contract. A prototype saved in CtrlProxy plays the media saved with it. A URL is refused for now, and iOS refuses WebM and Ogg and says why. ProtoViewer has no player. The real players take the place of the fake ones, so in CtrlProxy's debug build and the iOS agent a media queue (`prototype_platform_media_queue_v1`) is refused, and `prototype {action: simulate}` can send `media.ended` and `media.error` but no longer moves a player's clock with `advanceMs`.
- Android prototypes play media queues on the fake player: `media.next`, `previous`, `skipTo`, `setShuffle`, `setRepeat`, `setRate` and `setSleepTimer` work, `media.itemChanged` fires, and `prototype {action: simulate, event: media.statusChanged, data: {player, advanceMs}}` moves the player's clock without playing anything
- iOS prototypes (the injected agent) have the `media` module on fake players, queues included: `media.*` calls work, `/platform/media` shows each player, and the host's simulation request moves the clock without playing anything
- A prototype's `share.open` call opens the system share sheet on Android and iOS and reports the app the user chose, or `cancelled` when they close the sheet (#4090).
- Prototypes on Android post real notifications (`notifications.post` and `notifications.cancel`): channels, styles, progress, groups, actions and inline replies, with taps, replies and dismissals back as events and the posted set in `inspect`.
- A prototype can sign a user in with a built-in fake identity provider, on Android and on iOS simulators: `auth.signIn` opens a chooser of
  the spec's accounts, the session is stored encrypted on the device, survives a relaunch and expires, and `auth.signOut` or
  `clear_storage` ends it. `prototype {action: simulate}` queues any sign-in result or error and ends a session with
  `auth.sessionExpired`.
- A prototype can sell its spec's products with a built-in fake store on Android: `commerce.purchase` opens a
  sheet marked "No real charge", entitlements are stored encrypted on the device, survive a relaunch and expire, and `commerce.restore`
  reads them again. `prototype {action: simulate}` queues any purchase outcome, settles a pending one, and renews, refunds or ends a
  subscription with `commerce.entitlementsChanged`; `clear_storage` deletes what was bought.
- Prototypes have a Bluetooth Low Energy module, `ble`: scan, connect, read, write and subscribe, with notifications landing in `/data`. There is no
  radio behind it yet, so the calls answer `unavailable`, until `prototype {action: simulate, event: ble.adapter}` describes peripherals; from then
  on they answer the same way on Android and iOS, and the host can send notifications, drop a link or turn Bluetooth off.
- The `map` node on Android (#4098): ProtoViewer draws it with MapLibre Native, in a new optional module (`prototype-map-maplibre`) that CtrlProxy never links, over a plain offline style with no tile source or key bundled and no network request made. The camera, `fit` of markers or route, polylines, markers with titles, icons and assets, a marker tap that runs `onMarkerTap` with `markerId` in every emit, the camera written back by `onCameraIdle` and the user's position with `showUserLocation` (#4683) follow iOS. ProtoViewer advertises `prototype_platform_map_v1` and `prototype_platform_map_maplibre_v1`; a host that does not register the module still refuses a spec with a `map` node.
- `share_sheet` (#4100): list an open share sheet's targets, pick one by label or package, or close the
  sheet, on Android and iOS.
- `screen`, `screenshot`, `tap` and `swipe` reach the displays Android apps create and overlay displays: `display: virtual:<package>:<name>` or `overlay:<n>`, the `key` that `observe` now gives each one.
- `stylus` on an iPad simulator takes `pressure`, `tilt`, `hover` and `leave` on iOS 27.2: apps read the Apple Pencil's force, altitude and azimuth, and `UIHoverGestureRecognizer` sees it over the screen (#4124).
- The Python client types every method's result (`simee.results`), follows the live feeds (`client.follow(client.logs_watch, device=...)`), starts a server when none answers (`simee.Client(start=True)`), and its errors carry the server's code, class and retry hint. `clients/methods.json` has each method's output schema and toolsets, the shared types and the error codes, and is attached to each release with the method table's hash added.
- A Go client, `clients/go`, with no dependencies: it finds or starts a server, opens a session that heartbeats itself, and has a typed method, parameters and result for every API method, typed errors, and iterators over the live feeds (`session.FollowLogsWatch`).
- `emu -provision-renderer` installs simee's pinned lavapipe (Mesa 26.2.8, LLVM 22.1.8, release `lavapipe-26.2.8-1`) into the renderer overlay on Linux x86_64 and arm64, checked by size and SHA-256, so arm64 Linux has a software Vulkan driver (#4158).
- On Linux `emu` prints the Vulkan device it draws on, and stops with the reason when a driver can't share its memory with the guest, instead of booting to a black screen (#4031, #4159).
- `network_flows` (#4193): `page: true` answers `{flows, first_seq, next_seq, dropped}` and says `seq_status` `dropped` or `not_yet` for a seq the 500-flow log does not hold, and `host` and `process` keep only that host (and its subdomains) or process. `Access-Control-Allow-Credentials` is no longer redacted, and the "turn on network_inspect" hints no longer appear while inspection is on.
- `simee kill`, `write`, `rm`, `clear-container`, `ca-debug` and `select` take their parameters as bare words after the device (#4204).
- On iOS, `network_flows` and `network_stats` take `bundle_id`: only that app's requests, with its extensions' and its web views'. Each flow says its `bundle_id` beside its `process` (#4228).
- `failures_watch` works on iOS simulators: the crash reports the Mac files for the device, as a feed by cursor with each one's app, exception and text (#4241).
- `simee serve` and `simee mcp` log each failed API call as a warning, and each one's start and success at `debug`, with `method`, `device`, `session` or `lease`, the error `code` and `elapsed_ms`; never a parameter's value. With any `--log-*` setting given they also log a heartbeat every 30 seconds, with the calls in flight and the oldest one's age. With `--log-format json` panics, shutdown messages and a server's last error are JSON lines too, and `simee --log-dir DIR` moves an auto-started server's `serve.log` (#4242).
- `farm_ceiling` takes `android_vcpus`: at most that many vCPUs asked for by the running Android devices together. A boot past it is held or refused like one past the other caps, and `farm_status` lists the budget's use (#4244).
- `farm_ceiling` takes `android_boots` and `ios_boots`: at most that many boots of a platform in progress at once, counted across every simee process of the user. A boot past the cap waits or is refused as its `admission` says, and `farm_status` lists the boots in progress (#4244).
- A container image definition for Android devices on x86_64 Linux hosts with KVM (#4245): `packaging/oci` builds an
  image of `simee`, `emu` and the renderer's libraries from a release archive. It runs as a user that isn't root, with
  `--device /dev/kvm` and no `--privileged`, serves the API or MCP, and downloads platform-tools, the system image and
  the renderer into a volume on the first start, once `SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1` accepts Google's license. No
  image is published yet: `docs/install.md` says how to build and run it.
- iOS `observe` and its diffs say `visible: false` for a row scrolled out of its list (#4264), as `a11y_tree` does: such a row's box can lie over a control that is on the screen.
- Errors name their code where they happen: `error_detail` tells a lost device, a dead control connection, a lease or admission refusal and a failed app install or launch apart on both platforms, `not_ready` and `app_unavailable` are in the table, a farm ceiling's refusal is `device_cap`, and `help {errors: true}` lists every code (#4279). Those error texts now start with the code. `highlight`, `device_finish` and `sdk_events` refuse a device that doesn't exist.
- Run simee as a host service (#4280): `--config PATH` on `simee serve` and `simee mcp` sets a host up
  from one file, `simee config check` and `simee config apply` check and apply it (SIGHUP too), `simee service
  install --launchd` or `--systemd` keeps the server running, and declared pools stay warm with
  no outside caller. `ready` and `GET /readyz` say whether the host can take work.
- `GET /metrics` also serves devices by platform and state, boot times by kind (cold, warm, clone, unpark), active leases, broker sessions, warm pool members, the farm's ceiling, admission refusals by error code, and the host's CPU use and free memory (#4281).
- A session with `artifacts` gathers its screenshots, recordings, crash reports, logs and oversized MCP results in that folder, and `capture` records crashes, logs and the screen from open to close, with the crashes in the manifest's `incidents`.
- `scene_describe` and `scene_render` take `body`, a device type such as `iPhone-17-Pro` or `pixel_9`, and draw it with no device (#4335). `tooling_install` with an API level that doesn't exist answers from the tag's own site instead of reading every system image site first.
- Proofs with Aeneas (#4376): the virtio split ring's guest-controlled arithmetic moved into
  `simee-emu-virtq`, and `verify/` proves in Lean that its ring addresses never panic or overflow,
  that `need_event` matches its window, and that a descriptor chain a guest loops is refused after
  `size` reads. `scripts/verify.sh` checks the Lean model is current and the proofs hold
  (docs/verification.md). `Queue::add_used` no longer divides by zero on a queue of size 0.
- virtio-blk's bounds proved with Aeneas (#4377): the disk's range arithmetic moved into
  `simee-emu-diskmath`, and `verify/` proves in Lean that every bounds check accepts exactly the
  ranges inside the disk, that DISCARD and WRITE_ZEROES segments stay inside its whole sectors,
  that the chunk loops of ephemeral and shadowed disks stay in bounds and cover exactly the range
  asked for, and that a punched hole frees nothing outside it (docs/verification.md).
- virtio-vsock's credit accounting proved with Aeneas (#4378): the credit arithmetic moved into
  `simee-emu-vsockcredit`, and `verify/` proves in Lean that no counter a guest sets can make it
  panic, that the host never sends more than the guest's buffer has room for (across a 32-bit wrap,
  and with no wrapped huge credit when the guest's counters are inconsistent), that a received
  packet is accepted exactly when it fits the advertised buffer, and that the forward count never
  moves backwards (docs/verification.md).
- The userspace network stack's header math proved with Aeneas (#4379): the IPv4, TCP and UDP length
  checks and IPv4 fragmentation moved into `simee-emu-netpkt`, and `verify/` proves in Lean that no
  header a guest writes can make them panic, that every slice of a guest frame they bound is inside
  it, that fragments carry exact lengths and offsets and cover a datagram once, and that the checksum
  fold is the Internet checksum of its sum (docs/verification.md). Frames whose IPv4 header is shorter
  than 20 bytes are no longer treated as TCP control frames.
- The guest clock proved never to go backwards with Aeneas (#4381): the schedule behind `clock
  freeze`, `step` and `rate` moved into `simee-emu-guestclock`, and `verify/` proves in Lean that
  guest time never decreases as host time moves on at any rate, that no freeze, rate change or step
  moves the counter back, that a release makes the counter read exactly the schedule's time, and that
  none of it can panic or overflow (docs/verification.md).
- iOS `observe` and `watch` frames give the display's `safe_area` (#4454): the insets a full-screen app
  keeps clear of and the box of the notch or Dynamic Island, in pixels as the screen is turned, for every
  device type whose insets are measured.
- Plan selectors take AutoMobile's `sibling` (#4456): `tapOn` with `text: Email` and `sibling: true` taps the
  clickable element in Email's row, and `sibling: {text: Email}` beside `elementId: remove` names which one. The
  step was refused before. `container` written beside a `tapOn`'s `selector` now confines the search; it was
  ignored, so the step could tap a match outside it.
- `plan_run` runs `lookFor` in a `swipeOn` or `scroll` step (#4461, part of #4456): it swipes across the scroll container (the one `container` selects, else the innermost scrollable at the screen's center, else the screen) until the element shows, on Android and iOS alike, as AutoMobile's scroll search does. The end of the list is a swipe that moves nothing (`lookFor.maxUnchangedSwipes`, default 2); the search then sweeps back with half-container swipes, and a miss says it reached the end in both directions. `lookFor.maxTime` (15000 ms), `lookFor.maxSwipes` and `plan_cancel` stop it earlier. A step's `maxSwipes` no longer defaults to 10: with no cap the time limit ends the search. The loop is `sim_core::selector::scroll_search`, tested over a fake device.
- Android `observe` and `watch` take `view: automobile` and `display` (#4462): AutoMobile's tree of one display, with its extractor's pruning, nodes 95% covered gone and nodes covered in part marked (`native.occlusion_state`, `occluded_by`, `occluded_by_key`), windows bottom first and the reader's node keys kept, so `act` still names them. A view lists what it dropped as covered, with what covers it (`covered`), and says which API level's rules it used (`view.api`). A watch of a view diffs one view against the next. The default stays the frame as the reader read it. `simee observe --view automobile`.
- Android `observe` display insets and mid-read rotation (#4464, #4473): each display of the native reader's frame carries `insets` (system bars visible and stable, the cutout's edges and shape, gesture areas, `tappable_element`, which bars show; API 30 and later, read from the window manager's dump on every capture and left out when it can't be read), and `rotation` is dropped when a display change landed during the read. A tap on an app's node under a visible status bar or three-button navigation bar moves into the part the bars leave, and a node wholly under one is refused naming the bar. The stock path's frames have no insets yet (#4568).
- Android `observe` says why a window has no tree (#4468): the window's `incomplete` (`null_root`, `read_failed`) and, in the AutoMobile view, the frame's `incomplete` (`active_window_null_root`, `app_window_null_root`, `no_app_window_root`). `supplement: true` merges the nodes of a `uiautomator dump` that the reader didn't read into that window, coordinate-only, and says what it did in `supplement`.
- Android observe frames carry `primary_window` (AutoMobile's pick of the app in front), `foreground_activity` (`package/class`, from the reader's last window-state event, `window_state`) and `a11y_focus` (the node with accessibility focus) (#4469), and the diffs that change them.
- Android `tap` and `swipe` take `frame` (#4470): the `{epoch, seq}` (or `"epoch:seq"`) of the observe frame the coordinates were computed from. When the screen has changed since that frame was read (a content, window-state, windows, text or scroll event, or another reader instance) the gesture is refused with AutoMobile's error, `Stale frame context for input/tap; observe a fresh frame before retrying` (code `stale`), and nothing is sent; a call that names no frame is as before. The UI reader counts the events (a new `frame` op); `backend: stock` compares a fresh `uiautomator` dump with what the stamped stock read looked like. The answer says `frame {epoch, seq, current, via}`. A `watch` with `view` or `display` gets one empty diff carrying the reader's newer `seq` with its next answer when the reader moved on without changing what the view shows (it never ends a blocked wait), so its frame stays current.
- Android's app chooser is a `system_alert` of kind `chooser`, told by its ids in any language: `press` takes an app's name,
  then Just once or Always. `open_url` takes `bundle_id` on Android to open the link in that app past any chooser, and
  `accept_prompt` on iOS to answer "Open in ...?" (#4472).
- Android `observe` and `watch` frames say `hidden_regions` (#4474), the parts of a Compose screen whose content accessibility likely can't see, and a `tap`, `type` or `drag_and_drop` whose selector matches nothing names them in its error.
- `host_test` (#4486): an Android module's JUnit tests with no emulator and no KVM, answered in the shape of an instrumentation run (`am instrument`'s status codes and summary line). Native runs them on host ART, Android's runtime as a process on a Linux x86_64 host, from the Gradle module you name (`simee host-test --project . --module :app`, dexed on the way) or over dex files you give it (`--tests`); stock runs the project's Gradle unit test task and reads its JUnit XML reports. A test that calls `System.exit`, hangs or takes the runtime down is reported as that, never as a pass; a class that can't load, that D8 refuses or that the process died before is an error naming it; and with `backend: auto`, a module host ART can't run (Robolectric tests, a class D8 refuses, `android.os.Build`) goes to stock whole, with the reason. The pinned runtime (R8's host ART 15) is fetched through `emu-sdk`'s verified download on `install: true`, and `framework: true` boots an API 35 system image's `android.*` with layoutlib's natives. New crate `simee-emu-hostart` (the launcher). docs/host-test.md.
- `host_app` (`simee host-app`, experimental, not yet tested on a Mac with System Integrity Protection on): starts an APK's activity on host ART with no emulator, does a list of steps (`tap`, `hold`, `swipe`, `text`, `back`, `observe`, `screenshot`) and answers what each showed. It lists every system call and native function that only got a default answer, and `strict` ends the run at the first one that isn't reviewed as harmless; a simple app starts with none (#4487). The app's code is confined to its run's folder with no network, and isn't run where that can't be set up; `--no-sandbox` turns it off, and is needed on Linux for now (#5573). Native libraries of the app aren't loaded yet.
- `observe {view: automobile, display: all}` answers AutoMobile's view of the active display, with one of every other display in `other_displays` (#4552).
- `wait_idle {criterion: jank}` has a native path: from Android 11 it reads the app's frame report through simee's guest agent, with no adb shell a read, and `backend: auto` prefers it (#4556).
- iOS `tap` and `act` take `wait_settled`, and `tap`, `swipe` and `act` answer system alerts by
  `system_alerts` or the device's `system_alert_policy`, as on Android (#4560). `system_alert` reads and
  presses an iOS alert. `retry_if_no_change` is accepted on iOS and never repeats the tap, as in
  AutoMobile; the answer's `retry` says it was skipped. `plan_run` waits for a settled screen after an
  iOS tap, up to 1 s (1.5 s while only text ticks); `wait_settled: false` skips it.
- `plan_run`: `preTapStability: true` on an Android `tapOn` (#4561) reads the element again until two reads in a row agree on its bounds (3 px), within 2.5 s and 8 reads (10 s and 32 while a loading indicator shows), then taps the visible part of the node in the last frame; a target that vanishes, is covered or never holds still fails the step and sends no tap. iOS and a tap at `x`, `y` ignore the key, as AutoMobile does.
- Android `observe` and `act` on the stock path (`backend: stock`) give each display `insets` as the native reader does (#4568): the same system bars, cutout, gesture areas and `tappable_element`, read on the host from `dumpsys window displays` printed in the same `adb exec-out` call as the uiautomator dump (API 30 and later). A stock tap on a node under a visible status bar or three-button navigation bar now moves into the part the bar leaves, or is refused naming the bar, as on the native path. A dump that is missing, cut short, from an older API or of another size or rotation than the frame leaves `insets` out and the frame as it was.
- iOS `observe` and `watch` frames and diffs carry `screen_identity` (#4569), AutoMobile's `IosScreenIdentity` read off the tree already read: the navigation title, selected tab, an alert, sheet or popover, the focused element and the keyboard, `high`, `medium` or `low`, `null` with no signal. Android's is now `{platform, source, confidence, key, components}` with the confidence as a word, and says in `help` and the docs that a stock `uiautomator` read can't know the pane title (#4596).
- Android console (#4608): `help-verbose`, and stock's help and argument errors for `restart`, `grpc`, `qemu`, `physics`, `multidisplay`, `icebox`, `nodraw`, `resize-display`, `virtualscene-image`, `proxy` and `phonenumber`, taken from the SDK emulator 37.2.13. What they do on stock is not implemented: they say so where they used to answer "unknown command".
- `plan_run`: `ensureTap: true` on an Android `tapOn` (#4630) is `preTapStability` and `retryIfNoChange` together, as in AutoMobile (it wins over either set to `false`): the step waits for the element to hold still, and the tap asks for `retry_if_no_change`. iOS and a tap at `x`, `y` ignore the key and list it in `ignored`. A `doubleTap` takes the wait and no retry. A pre-tap read cut at 800 ms now says so (`within 800ms`) instead of naming the 15 s limit.
- `prototype_stamp` makes an app of a spec with a `map` (#4684): `scripts/ondevice-build.sh android` builds a second template, `map`, with MapLibre and an HTTP client that refuses every request, and simee picks it when the spec needs it.
- `host_test` runs a module's Robolectric tests through the project's Bazel build (#4692), with no Gradle: `simee host-test --project ondevice/android --module :protoviewer` runs `bazel test` on the module's `:tests` target, on a plain JVM with the classpath, SDK jars and JDK Bazel gives it, on macOS and Linux. It answers as host ART's runs do, the test that hung or ended the JVM named, and `filter`, `timeout_s`, `jobs` and a cancel work the same. `backend: auto` picks it when the tests selected use Robolectric; the answer's `bazel` says what ran. A Ctrl-C of `simee host-test` ends the tests it started. Gradle stays for a module with no Bazel `tests` target. docs/host-test.md.
- `SIMEE_XCRUN` names the `xcrun` simee runs in place of `/usr/bin/xcrun` (#4749).
- `sensor {name, reset: true}` puts an Android sensor back to the value it reads when a device boots, and answers what it then reads (#4750).
- `status_bar {read: true}` answers whether the status bar is overridden, and on iOS with what; Android's demo mode says only that it is on (#4751).
- `accessibility` reads and sets `voiceover` on iOS simulators: on once VoiceOver runs, off once it has ended (#4753).
- `tap`, `type`, `swipe`, `scroll` and `drag_and_drop` take an element instead of pixels: a `selector` with AutoMobile's keys, `ensure_checked` for a toggle, `direction` across a list, and `look_for` to scroll until an element shows (#4767).
- `wait_for` (`simee wait-for`) waits in one call for an element to appear, disappear, be tappable, have the focus or show a text, or for a count or the whole screen to stop changing (#4768).
- A `network_mock` rule can fail a request with a timeout or a TLS failure (`fail`), and any rule can end after `limit` requests or `duration_s` seconds, so a test can fail twice and then recover; `network_mocks` counts each rule's hits (#4769).
- `network_shape` takes `fail`: connections to a host are refused, or its name doesn't resolve, for a number of calls or seconds, on iOS (in the injected shaper) and Android (in `emu`'s NAT, `network fail`); `network_state` counts the calls it failed (#4769).
- `apps` with `type` or `search` answers each app's name, whether it is a user or system app, whether it can be launched, and its version (`simee apps --details`); without them it still answers the ids (#4770).
- `recording_export {format: mp4}` writes a recording as one H.264 MP4 (with AAC sound when it was recorded) that QuickTime, browsers and pull request comments play; without sound and before the transcode it needs no ffmpeg. `record_start` takes `max_duration_s`, after which the recording ends itself, and `video.quality` (`low`, `medium`, `high`) (#4771).
- `screenshot_compare` takes `baseline`: `mode: record` keeps the live screen, or one element of it (`target`), under a name, and `compare` checks the screen against it later, listing the text that changed and drawing the changed pixels to `diff_path`. Baselines are kept per screen size, density, text size and theme (#4772).
- `set_tool_enabled` in the MCP server (#4773): an agent turns tools or whole toolsets on or off for itself during a session and is told with `tools/list_changed`. `SIMEE_MCP_TOOLSETS` is now where a client starts, not a limit; a policy's `toolsets` and `SIMEE_MCP_DISABLED_TOOLS` still are, and disabling `set_tool_enabled` keeps the list fixed as before.
- MCP: a result over 64 KiB is kept as a file and answered with a summary and a `resource_link`, and a result that names a file on
  simee's host (an exported recording, a crash report, a HAR) links to it, so a client on another machine reads both as
  `simee://outputs/{id}`, whole or in ranges (#4774).
- MCP: `simee://devices/{device}/tree` is the UI tree as a resource to subscribe to, `simee://devices/{device}/apps/{bundle_id}` an app's details, and a device's apps, logs and processes are listed for Android too (#4775).
- `set_ui_state` (`simee set-ui-state`) sets a form's text fields, switches and pickers in one call on Android and iOS. It leaves
  what already has its value alone, scrolls to what isn't on screen, and reads back what it changes (#4776).
- `plan_runs` (`simee plan-runs`) lists the plan runs a host kept, filtered by plan, device, status and age, with each plan's and each
  step's average time, last time and pass rate, and the failed runs grouped by what went wrong (#4777).
- `screenshot` takes `crop`, a rectangle or an element, with `padding`, and says what it cut. `observe` takes `scope`: one element's subtree or the app in front, one region, or an outline of the screen.
- More device settings: `locale` sets the 12 or 24 hour clock (`hour_cycle`), `clock {host: true}` returns to the host's time, `screen_lock` takes a `pattern`, `fault doze` takes `light: true`, `location {clear: true}` takes the simulated location away, and `setprop` sets an Android system property and reads it back. On a leased device the clock, the screen lock and system properties are now journaled (#4779).
- Android `install` options (#4780): bundletool `.apks` sets and directories of splits; `bundle` signs an `.aab` with your keystore
  and picks its feature modules; `allow_destructive_recovery` uninstalls the app that is there, with its data, when it is newer or
  signed with another key, and installs again; `signing_sha256` names the certificates an installed app must have before `install` or
  `uninstall` touches it. `uninstall {keep_data: true}` keeps the app's data for its next install.
- `swipe` comes back to its start in the same touch with `return: true` (`return_pause_ms`, `return_speed`), and swipes inward from a screen `edge` with no points on both platforms, `inset` pixels in and `at` along it (#4781).
- `network_stats` sums a device's logged requests by host and endpoint: counts, error rate, and median and 95th percentile times. `network_flows` filters by `method`, `status`, `min_ms` and `limit`, and MCP clients can subscribe to only the failed or slow requests (#4782).
- `record_calls` keeps the calls made on a device and answers them as a plan: `begin`, then `end` with the YAML `plan_run` takes. Selectors stay selectors and points are fractions of the screen, so the plan runs on a device of another size. Plans can use AutoMobile's `tapAt` and `swipeAt`, and `sendKeys` and `pressButton` take the rest of their keys and buttons.
- `build_app` and `simee build-app` (#4784): build a project's app with Xcode, Gradle or Bazel and get
  the artifact to `install`. A build that fails answers its first error lines.
- Options AutoMobile had and simee lacked (#4785). An ambiguous device error lists the devices to
  choose from (id, name, platform, state). `tap` and `swipe` take `coordinate_space` (`normalized`
  or `percent`). `logs` takes `since_last_action`, and several comma-separated tags on Android.
  `port_reverse {probe}` says whether something on the host answers. `status_bar` on Android takes
  `hide_notifications`. `stylus` draws through `points` on both platforms and takes `tilt` on
  Android 11+, and `pointer` there is a mouse hover. `biometric` has `status` on both platforms and
  `unenroll` on Android, which removes every fingerprint. `fold` takes `rear-display` where the
  device's states offer it, and `rotary` turns and presses an Android Automotive device's rotary
  controller.
  `type`, `key`, `button`, `drag_and_drop`, `drag_path`, `pinch` and `multi_touch` take
  `system_alerts` as `tap` and `swipe` do, and a device's `system_alert_policy` now applies to them.
  `observe {suggest: N}` adds the N likeliest actions on the screen, best first, each as the `tap` or
  `swipe` that does it (AutoMobile's `identifyInteractions`; `simee observe --suggest N`).
- simee's own x86_64 board boots Android to a drawn launcher on x86_64 Linux with KVM and no QEMU, the renderer in emu's own process (#4801, #4802, #4803).
- The x86 machine's I/O APIC rules moved into `simee-emu-ioapic`, and `verify/` proves in Lean that no
  register write a guest makes can panic them, that a masked entry never sends, that a level interrupt
  is sent once until its end of interrupt and then again while its line is raised, and that an edge is
  sent once, even one that arrives while its entry is masked (#4813).
- `clock freeze`, `resume`, `step` and `rate` work on simee's own x86_64 board on KVM (#4824,
  Linux 5.16 or newer): the guest's time stamp counter, its CPUs' timers and
  kvm-clock move together. A step on any host no longer skips past the timers of a CPU that was busy in
  its timer interrupt.
- Linux with KVM (#4825): `profile` samples the guest's vCPUs on simee's own x86 board, kernel and user stacks, with nothing running in the guest.
- `emu -unmodified-image`, or `simee.image=unmodified` in an AVD's `config.ini`, boots the Android image exactly as shipped. By default emu
  changes a few things of it in memory, to boot faster or to keep known faults away; this turns all of them off at once
  (docs/android.md, "What emu changes in the Android image", which also says what it costs).
- `simee-emu-x86cpu`, a software x86-64 vCPU's registers, modes, control register rules and CPUID for the
  x86-64 translator, with the signatures of its interpreter, generator, cache, runtime and machine (#4827).
- `simee-emu-x86math`, the arithmetic the x86-64 translator will rest on, with `verify/` proofs in Lean: the
  software TLB's check passes exactly for accesses inside the tagged page, line masks cover exactly the lines
  a write touches, a branch reaches its target or is refused, a block's point table reads back what was
  written, and blocks in the code cache never overlap (#4827).
- simee's own x86-64 CPU (`simee-emu-x86soft`) runs under the native x86 board on x86-64 Linux, in place of KVM,
  with virtio, virtio-gpu graphics and the renderer's memory. An unmodified API 36 image boots on it to the home screen.
  `EMU_X86_CPU=soft` has `emu` run the guest on it even where KVM is usable.
  `EMU_X86_CHECK=1` compares every translated block with the interpreter as it runs (#4830).
- `simee-emu-lapic` is an x86 local APIC for a CPU whose hypervisor has none: xAPIC and x2APIC
  registers, priorities, end of interrupt, IPIs and the one-shot, periodic and TSC-deadline timer.
  `verify/` proves in Lean that no guest access can panic it, that the vector it delivers is the highest
  requested above the processor priority, that an end of interrupt ends exactly the interrupt taken
  last, that no access loses a request, and that a level-triggered LINT0 is let in again by its EOI.
  Nothing in the emulator uses it yet (#4831).
- The x86-64 translator's CPU model offers a guest the SHA and AES instructions on a host that has them: an Android 16
  guest executes 88 billion instructions in its first boot instead of 179 billion (#4832).
- `simee-emu-x86dec`, x86 decoding for the x86-64 translator: `iced-x86` against the CPU model an Android guest
  is offered, compared with a second decoder over every opcode, with a count of which instructions a booted
  guest executes (#4832).
- The x86-64 translator's interpreter runs a kernel's instructions too: control and debug registers, MSRs, segment loads, far
  transfers, system calls and `iret`, and exceptions and interrupts through the IDT of every mode, with single steps and
  hardware breakpoints. `turn` fetches, decodes, runs and delivers. Task switches aren't built: one stops the machine and says
  so (#4833).
- `simee-emu-x86interp`, the x86-64 translator's interpreter for integer code: moves, arithmetic, branches, strings
  and atomics in 16-, 32- and 64-bit code, compared with Intel's and AMD's CPUs through KVM (#4833).
- The x86-64 translator's CPU model offers a guest RDRAND and RDSEED on a host that has them, with the host's own numbers, so an
  Android guest's first programs don't wait for the kernel to gather randomness (#4834).
- `x86-diff` compares system and segment instructions too, each through a whole turn: control and debug registers, MSRs,
  descriptor tables, far transfers, system calls, interrupts and their frames, single steps and breakpoints. What a CPU or KVM
  does otherwise has a rule that names the instruction and the state (#4834).
- `x86-diff` (`crates/emu-x86diff`) compares simee's x86-64 interpreter with a real CPU through KVM: random cases of
  every instruction form in 16-, 32- and 64-bit code, with registers, memory, faults and the flags the manual defines,
  and each difference shrunk to one line. It runs each night on GitHub's runners, on whichever CPU they have (#4834).
- A software x86-64 CPU's address translation as its own crate, `simee-emu-x86walk`: the 4-level and
  5-level page walk with every page size, access rule and page fault code, and which TLB entries each
  invalidation drops. `verify/` proves in Lean that no page table a guest writes can panic the walk or
  keep it from ending, that it returns what the tables state, and that an invalidated entry is never
  found again. Nothing runs on it yet (#4835).
- `simee-emu-x86gen`, the x86-64 translator's code generator for 64-bit integer code and memory: it covers 93.6% of the
  instructions an Android guest executes, and its blocks gave a real CPU's results in 1.3 million comparisons (#4836).
- `simee-emu-x86run`, the host side of the x86-64 translator: the code cache's memory, an area for each vCPU, entering and
  leaving translated code, address translation misses and polls, and faults with the guest's exact state (#4836).
- `simee-emu-x86cache`, the x86-64 translator's block cache: lookups without a lock, links between blocks, code pages
  the guest or a device writes to, eviction by region and the waits that make freeing code safe, with Tear models of
  the races between vCPUs (#4837, #4838).
- simee's own x86-64 CPU keeps up with guest code that changes while it runs: stores from any vCPU, through another address or from a
  device, and pages that are remapped. A store beside code no longer leaves its block for the interpreter. `emu` doesn't use it yet
  (#4838).
- The x86-64 translator runs SSE to SSE4.2, MMX and x87 instructions, and SHA and AES on a host that has them: the host's CPU
  does the arithmetic, so rounding, NaNs and exception flags are its own, and an instruction between registers costs what it
  does natively. A guest's x87 registers are loaded only when a block uses them. `x86-diff` compares all of them with a real CPU too, and its tests compare
  generated code (#4839).
- simee's own x86-64 CPU runs several vCPUs, each on a host thread of its own. Its translated code links blocks, makes system
  calls and walks page tables without leaving for the interpreter, and a new block no longer stops every CPU. `emu` doesn't
  use it yet (#4837, #4838, #4840).
- Plans check `elementAbsent`, `textEquals` and `textContains`, `observe` waits for an element to go (`waitFor: {absent: ...}`), and an expectation type nobody evaluates is noted instead of failing the step, as in AutoMobile (#4855).
  A plan's `text: No`, `Yes`, `On` or `Off` is that word, not a boolean.
- `observe` takes `stock_timeout_ms` (`simee observe --stock-timeout-ms`) on Android: how long its `uiautomator dump` may wait for a still screen before it gives up. The default stays at three tries, about 34 s on a screen that keeps moving (#4913).
- `simee mcp`: the icon names a prototype spec can use, as `simee://prototype/icons?query=…` (#4964). The unknown icon error's `automobile:prototype/icons?query=…` reads the same list; it used to name a resource simee didn't serve.
- `intent {dry_run: true}` (`simee intent --dry-run`) says which apps would take an intent, and whether starting it opens one of them or the system's chooser, without sending it (#4966).
- iOS `network_shape {bundle_id}` shapes one app: offline, slow, lossy or failing, while the rest of the device stays online. `network_state` names the app. `inject: true` on a device whose processes have the shaper from their boot no longer fails with "setenv didn't take".
- Android on Apple silicon: `emu -allow-suspend` (or `simee.suspend=allow` in the AVD's `config.ini`) lets the device sleep with its screen off, as a phone does. A console `clock step` of 5 minutes or more then passes as sleep: the clock and alarms move on, uptime stays, and a step of a day no longer restarts Android's framework. adb drops while the device sleeps, so it is off by default.
- `simee host-test` runs a module's tests on Android's runtime on an Apple silicon Mac, with no emulator (#5102). Tests that touch `android.*` get an API 36 system image's framework.
- On x86-64 Linux, `emu` boots API 34 phone images by default, on the image's own ANGLE (#5317). It needs the
  renderer that no longer signals an exported fence early (#5355). Older API 34 revisions and
  Automotive with the Play Store are still refused; `EMU_GUEST_EGL=angle` tries them.
- On x86-64 Linux, `emu` boots the API 34 Wear OS image by default, on the image's own ANGLE (#5317).
- `session_open {admission: "wait"}` queues for a device in arrival order until `timeout_s` instead of refusing, and `requirements.state` restores a snapshot, or on iOS a clone of a golden, before the session is returned.
- `session_open {mcp: {inline_token: true}}` returns the session's MCP token itself in `mcp.token`, for a client that can't read the token file. Off by default; the value never reaches the audit log or the stored session.
- `observe` and `watch` take `view: automobile` on iOS (#5457): AutoMobile's iOS hierarchy of the app in front, from the
  same read, pruned as AutoMobile prunes it, each node with AutoMobile's attributes in `$` beside its own key and fields.
- `identity` answers `version` (`0.5.1`) beside `build`, always names its `app` (`simee` or `simee-desktop`) and says the `state_dir` in use.
- The PID file of `simee mcp --http --pid-file` has `url`, the endpoint with its scheme and `/mcp`, and `state_dir`.
- `simee serve --mcp-http ADDR` serves the JSON socket and MCP over HTTP from one process, with the bind, TLS, token and policy flags of `simee mcp --http`. `session_open {mcp: {}}` on the socket returns the session's own MCP endpoint, and `session_close` ends it.
- `session_watch` is a feed of what happens to broker sessions (opened, closed, lapsed, device_lost, recovered), read by cursor with a long poll; `simee session-watch` prints it and MCP clients can subscribe to `simee://sessions` (#5461). A session whose emulator exits without being stopped now ends as `device_lost`; before, it stayed open until its idle window passed.
- When a broker session is released can be set per server (`simee serve --session-windows idle_s=60,owner_gone_s=20`, `SIMEE_SESSION_WINDOWS`, or `[sessions]` in the host config) and shortened per session (`session_open {idle_s, owner_gone_s}`); `liveness` says `owner_gone_s` (#5462). The defaults are as before, and `idle_s` now goes down to 10.
- `simee serve` takes `--pid-file`, `--launcher-pid` and `--orphan-idle`, as `simee mcp --http` does.
- `simee mcp --session <id>` binds a stdio MCP server to one open broker session: calls that name no `device` or `owner` get the session's, any other is refused, and the session is heartbeated while the server runs.
- `requirement_resolve` and `simee requirement-resolve` say what `session_open` would do with a requirement: the matching
  devices, the one it would take or create, or its refusal, without booting, creating, installing or leasing (#5466). On
  Android `os` accepts `{api_level}` and `{api_level_min}`, which creates the lowest installed image that satisfies it, and
  the receipt has the device's `api_level`.
- `pinch`, `multi_touch`, `drag_path` and `drag_and_drop`'s points take `coordinate_space` (`normalized` or
  `percent`), as `tap` and `swipe` do; distances stay pixels (#5468). The CLI has `--coordinate-space` for them.
- `stand_ins` (`simee stand-ins <device>`, #5473) lists what an Android device's apps used that the device only stands in for or lacks: Google Play services or a Play Store the image doesn't have, a system service it doesn't run, an emulator's camera. Each app and feature is listed once per boot, with the log line that shows it, and `crash_reports` repeats a crashed app's under the report's first line.
- `apk_check` and `simee apk-check` (#5474): whether an app's APKs will install and run, read on the host and compared
  with a device when one is named: native libraries' ABIs, 16 KB pages, missing or mismatched splits, `minSdkVersion`
  and the signature. An `install` the package manager refuses carries the matching findings in its error.
- `session_open` takes a `request_id` of the client's, a random UUID: a retry after a lost reply returns the session the first call opened instead of a second one, also after a server restart (#5478). `reissue: true` returns that session, with a new scoped MCP token if it has one, and never opens another. `session_status` reads one session by its id or its `request_id`.
- A `match` entry of `system_alert_policy` can say `leave: true` instead of a button, which leaves that alert
  showing while the mode answers the others; the action's `system_alerts` says `left: true` (#5480).
- `simee --state-dir DIR`, for every command: `SIMEE_STATE_DIR` as a flag, so `serve` listens on `DIR/simee.sock` and clients given the same DIR reach it.
- `simee doctor --check` exits 1 when the host isn't ready and 2 when it couldn't be checked, and the report's `summary.ready` has the verdict.
- `devices` rows and `farm_status.devices` say who holds each device (`lease`: owner, session, time
  left), and `farm_status.headroom` counts the `booted`, `held` and `reusable` devices of each kind:
  how many sessions open next without a boot (#5504).
- `session_open {mcp: {preauthorized: [...]}}` over `simee serve`'s socket names destructive tools a session's token runs without a confirmation, on that session's device only. None are by default, an MCP client can't ask for it, and the audit log names the grant on each such call.
- `session_token {session, toolsets?, tools_disabled?, ttl_s?}` (`simee session-token`) makes another MCP token for a session opened with `mcp`, with the same tools as its first token or fewer. It ends with the session, after `ttl_s`, or when a `session_open` retried by its `request_id` replaces the first token.
- `observe` and `watch` take `screenshot: true`: the main display's picture taken right after the read, with the frame's `seq` and how far apart the two were (`skew_ms`). Every `screenshot` says `captured_ns`. Over MCP, an answer with a picture also has a `uri` in `structuredContent` that `resources/read` returns as the image, for a client that keeps only the structure.
- `session_open` takes `system_alert_policy` `{mode, match?}`: it applies while the session is open, also after a server restart, and ends with the session, so the next one on the device starts with none (#5512). A policy set on a session's device with its `lease.owner` is the session's too.
- `install {existing: <bundle id>, reset_data: true}` clears an installed app's data with no build, on Android and
  iOS (#5513). Over MCP it asks for confirmation, except for an app the client's own open
  session installed on that session's device.
- `open_url`, `intent` and `content` take `secret: true` for a URL that carries a secret in its path: the MCP
  audit log, recordings and the navigation graph keep only its scheme and host (#5518). `simee open-url --secret`
  and `simee intent --secret` too.
- `emu -allow-suspend` works for x86_64 images on Linux too: Android sleeps with its screen off, wakes for its alarms and for input, and keeps its framework through a console `clock step` of a day (#5550).
- `stream_start` publishes to `https` WHIP endpoints on any host, with the certificate checked against the public authorities; a server with a private CA's certificate is refused. `allow_plaintext: true` (`simee stream start --allow-plaintext`) also takes plaintext `http` to a host other than this one, never with a token: the token is not sent in the clear off the host, after a redirect either.
- The host stays awake while a device is leased, streamed or recorded: `simee serve`, `simee mcp` and the desktop hold off idle sleep (never the display's) with `caffeinate` on macOS and `systemd-inhibit` on Linux. `farm_status` reports `sleep_hold`, and `farm_ceiling {sleep_hold: "never"}` turns it off.
- A requirement's `hardware` accepts `{family}` (#5566): `iPad mini`, `iPad Pro 13-inch`, `iPhone Pro`, `pixel_pro`.
  `session_open` reuses any generation of it and creates the newest one an installed runtime runs. `device_types` lists
  each type's `families`, an unknown family is `unsupported_hardware` with the known ones, and AutoMobile's `model-type`
  is read as a family instead of being refused. The receipt's `device_type` says which type the device is.
- `session_open` records a `reset` baseline on a device that has none (#5570), one made with `simee create` or booted
  by the open, so `session_close` returns it to that state instead of failing. The receipt's `reset_baseline` says
  where the baseline came from, or `no_baseline` and why.
- `host_app` loads an APK's own arm64 native libraries on an Apple silicon Mac, inside the sandbox. A function they call that simee has no answer for ends the run, and the error names it (#5573).
- `--cache-dir`, `--download-dir` and `--run-dir` (`SIMEE_CACHE_DIR`, `SIMEE_DOWNLOAD_DIR`, `SIMEE_RUN_DIR`, and the same keys in `host.toml`) beside `--state-dir`, and `SIMEE_INSTALL_DIR` for the install scripts: every directory simee writes to can be moved, and `doctor` and `identity` say where each is.
- `--avd-dir`, `--android-sdk-dir`, `--ios-device-set` and `--xcode-dir` (`SIMEE_AVD_DIR`, `SIMEE_ANDROID_SDK_DIR`, `SIMEE_IOS_DEVICE_SET`, `SIMEE_XCODE_DIR`, and the same keys in `host.toml`) say where Android devices, the SDK, simulators and Xcodes are. Tools simee runs get the platform's own variables for them, and `doctor` prints the `export` line for your shell.
- `simee relocate DEVICE DIR` moves a shut-down Android virtual device to another AVD directory, on another drive too. It shows sizes and free space first and moves with `--run`. The original goes only after the copy was compared with it, and an interrupted move is finished by the same command. Simulators can't be moved yet.
- `simee doctor` says how much space a copied Android device takes, and about how long the copy takes, where the file system can't clone files (#5614).
- `simee doctor` tries the file systems its directories are on and says what each can't do and what that costs: clones, holes, file locks, sockets, private files, `noexec`, network drives. `emu` refuses to start a device where file locks keep nobody out, and no longer calls that "already running". `simee relocate` removes the original on an NFS drive too; it stopped there with "Directory not empty".
- When the host's disk is full, what an Android guest writes waits until there is space again, and `simee info` (`disk_full`) and the console's `disk status` say so. Before, the guest got an I/O error.
- Directories on a drive that isn't mounted: simee and `emu` refuse with the code `volume_missing` and name the drive, where they made the directory on the system disk before. An Android device whose drive goes away while it runs stops and says so.
- `simee shutdown --all` (API: `shutdown_all`) shuts every running device down at once within a time limit, 90 s by default, and says what became of each. Devices in a session or with a lease, and those the stock emulator runs, are left running and named unless `--force`. `packaging/systemd` has units that run it when the machine stops or an EC2 spot instance gets its notice, and `docs/farm.md` says what a host that dies without one loses. `SIMEE_DISK_CACHE=fsync` has the devices simee boots keep what they synced (#5618).
- The Python and Go clients find simee, install it when asked (`install`, checked against the release's SHA-256) and start it, with every directory it uses named by the caller (`install_dir`, `state_dir`, `cache_dir`, ...). Connecting never downloads anything by itself, and a running server that uses other directories is a typed error. Installing works from this release on (#5622).

### Changed

- iOS: `ui_updates {source: "instruments"}` says at once that a simulator runtime can't be recorded, and why, instead of failing in `xctrace` (#739). Source `trace` counts the same views.
- Software mode on x86_64 Linux hosts without KVM (#1654): simee's patched QEMU finds the next translated block, walks page
  tables and reads the guest's clock with less work, and is built with `-O3` and LTO. `emu -provision`
  fetches it, and `scripts/qemu-build.sh` builds it. Measurements are in docs/research/tcg-performance.md.
- Software mode: on a host with a steady time stamp counter the guest keeps time with it instead of the emulated HPET (#1654). A clock read costs a guest about a tenth of what it did, and scrolling drops fewer frames.
- New library crate `simee-api-stream` below `simee-api` (#1656): `stream_start`, `stream_status`, `stream_stop` and `streams`, with the `Ctx` trait `simee-api` fills in; `simee-api` re-exports the module.
- On Apple silicon Macs `emu` draws with simee's own build of the gfxstream renderer instead of Google's (#2102). `emu -provision` and `simee tooling setup --platform android` install it (2 MB); a Mac that has only Google's keeps using that, and the boot says that `emu -provision-renderer` installs simee's. `SIMEE_RENDERER_SOURCE=prebuilt` goes back to Google's. Their speed on a Mac hasn't been compared yet.
- On Apple silicon Macs and on x86_64 Linux with the QEMU board, `emu`, whose default is simee's own gfxstream renderer, now runs Google's instead when simee's doesn't load, and says which one runs and why (#2102). Boots on simee's own x86 board and Linux boots with `-gpu lavapipe` keep simee's and stop with its error. A renderer asked for with `SIMEE_RENDERER_SOURCE` is no longer replaced by the other: the boot stops with the reason, and `-dry-run` reports it.
- Feeds say when the device is a new boot and when something may have been lost (#2469). Android `logs_watch` and `failures_watch` answer `rebooted: true` to a cursor from another boot, and `logs_watch` then reads the new boot's log from its oldest line. A cursor ahead of a clock that was set back answers `missed` (`logs_watch`) or `missed_possible` (`failures_watch`) and goes on from now, instead of staying silent until the clock caught up. A `watch` feed that ended with events unread says `events_dropped: true`. `stream_start` answers the `bitrate` its encoder was opened with, and a `bitrate_note` when a stream that joined one asked for another.
- On iOS, `clipboard_get`, `clipboard_set`, `add_media`, `cert_install` and `type`'s pasted text run
  through CoreSimulator in process instead of `simctl` (#2535): a clipboard read takes about 8 ms
  instead of 110 ms. `backend: stock` still runs `simctl`.
- Apple Watch and Apple TV input under Xcode 27's `dtuhidd` switch (#2741): with
  `com.apple.coredevice.dtuhidd.active` set (Device Hub), a watch's taps, swipes and crown press and
  a TV's keys and Siri Remote arrows go through `dtuhidd` instead of being refused, with no
  `backboardd` restart. The TV remote's other buttons keep their own service; the crown's turn, watch
  gestures and the remote's touch surface are still refused until `repair_input`.
- New library crate `simee-api-core` below `simee-api` (#3380): argument parsing, call progress, the transport and the signal shutdown, with the `Methods` seam; `simee-api` re-exports them.
- New library crate `simee-prefs-links` below `simee-api` (#3424): app preferences and device links, with the hosts `simee-api` fills in; `simee-api` re-exports both.
- New library crate `simee-api-tooling` below `simee-api` (#3425): the `tooling_*` methods and `storage`, `reclaim` and `storage_mark`, with the `Ctx` trait `simee-api` fills in; `simee-api` re-exports the modules. `simee-api-core` takes `bounded` and `process::alive`.
- The desktop and the website build on Rune's `dev` of 2026-12-22 (#3613). Rune now has its own window, GPU, text and
  accessibility code in place of winit, wgpu and AccessKit, so the desktop locks 374 packages instead of 682. A headless
  `--video` can blend subframes for motion blur (`--shutter N`).
- emu asks a booting guest's adbd for a connection every 25 ms for the first 30 s instead of every 500 ms, so adb sees the device sooner after adbd starts (#3933).
- The Android guest's network answers small writes without a 10 ms wait: the NAT acknowledges at once, so an app that sends a request in two parts isn't held between them (#3936).
- `wait_idle` on Android (#3938): `quiet_ms` defaults to 200, not 300, so each step that waits for a still screen
  ends about 100 ms sooner. Its stock path and iOS keep 300, and a call that gives `quiet_ms` is unchanged.
- `emu` on x86_64 Linux draws with simee's own renderer and its lavapipe by default instead of SwiftShader, which cuts emu's CPU per frame while scrolling to about a quarter. `emu -provision-renderer` installs it; without it, or without the X11 libraries lavapipe needs, SwiftShader still runs and `emu` says so. It uses more memory: about 0.7 GB more for four phones at once. `-gpu swiftshader` and `SIMEE_RENDERER_SOURCE=prebuilt` go back.
- `network_har` (#4193) refuses a relative `path` (it wrote into the server's working directory) and, like `network_flows`, needs `reveal: true` with `bodies: true`.
- Android `biometric {action: match|nomatch}` answers `{action, finger_id, enrolled_count}` instead of `null`, and says so when no fingerprint is enrolled (#4207).
- Recordings and their background transcode are a crate of their own (`simee-api-record`, #4336), so a change to the rest of the API no longer rebuilds them. Nothing a caller sees changed.
- `defaults_write` stays (#4444): the removal announced for the next release is withdrawn. It is the only method that writes device-wide iOS defaults domains (`NSGlobalDomain`, `com.apple.*`), which `prefs_write` can't reach, so its reply no longer carries a deprecation warning and its help says it is for device-wide domains and `prefs_write` for an app's own preferences. `defaults_read` is still deprecated.
- The CLI prints text where it printed JSON or nothing (#4204, #4442, #4445): `connectivity`, `display-profile`, `screen-lock` and `hit-test` print what they read back as lines, and `--json` keeps the method's result; `kill`, `write`, `rm`, `clear_container`, `ca_debug`, `reset_keychain`, `select` and `type` say what they did. A script that parsed those commands' JSON adds `--json`.
- Behavior change for existing plans: element lookup follows AutoMobile's resolver on Android and iOS (#4459, #4456). A `tapOn`, `waitFor`, `highlight` or swipe container selector's `text`/`textAny` now matches the exact text first and, when nothing is exact, the text that contains it, ignoring case, quote and dash style and extra spaces (it also reads a node's content description); `match: regex`, `exactText`, `caseSensitive`, `index` and `selectionStrategy: unique` work as in AutoMobile. Nodes off screen are skipped, the best-ranked candidate is taken (topmost window, then the clickable ones for a tap, then the smaller box) instead of the first in the tree, and a tap goes to the center of the nearest clickable owner of the node found. A plan that relied on the old lookup can restore it with `plan_run {exact: true}` (`simee plan-run --exact`, also on `plan_suite`): the first node whose own text or id equals the selector's, case-sensitively and as written, nodes off screen included, with no ranking and no promotion to the clickable owner (a selector with `container`, `index`, `selectionStrategy` or `match: contains|regex` then fails the step naming it); per step, `exactText: true` and `caseSensitive: true` tighten the new comparison. A selector with a key it doesn't know now fails the step naming the key. `sim_core::selector` holds the resolver (`resolve`, `resolve_all`, `Query`), and its documented default is no longer exact and case-sensitive.
- A `tapOn` that finds nothing in a stock `uiautomator` dump (API 36 reads only the active window) now says that windows under the one on top aren't searched and names that window, instead of a bare "no element matches" (#4527).
- A call simee refuses for its parameters alone no longer wakes a parked device (#4541). Before `ensure_unparked` unparks a parked iOS or Android device, the call's method makes the refusals its parameters decide (`tap` with no `y`, `type` text that has no key, `select` with an unknown extent, `launch` with an iOS-only or Android-only parameter, `location` out of range, a `settings` request that doesn't parse, and the rest of `android::EARLY` and `refuse_early::IOS`): the error is the one a device that isn't parked gives, the park record stays, and the result never says `unparked`. A refusal that needs the running device still unparks first. Methods not covered yet are listed in `crates/sim-api/src/refuse_early_later.txt`, which only shrinks.
- `act {wait_settled}` on Android (#4559): the device's reader now waits for the action's own accessibility
  events to stop, as AutoMobile's CtrlProxy does, in place of a fixed 200 ms pause, so a screen that changes at once
  settles sooner. `settle.reader` says how long it waited and whether anything changed.
- simee's own host ART on macOS runs nterp, ART's assembly interpreter, instead of the switch interpreter (#4575).
- simee's own host ART on macOS compiles hot methods with ART's JIT instead of only interpreting them (#4576).
- `tap`'s `retry_if_no_change` (#4639) decides and retries as AutoMobile's `retryIfNoChange` does: it judges on one read 300 ms after the tap, also with `wait_settled` (a screen that changes at 400 ms is "unchanged", as there), and that read, bounded at 1500 ms, is the wait's first read when the tap isn't retried; a read that runs out is no retry, never a failed tap; a cancel before the retry sends nothing more and says the tap was sent (`retried: false`). `plan_run`: a `doubleTap` with the retry on (`ensureTap`, `retryIfNoChange`, or the call's `retry_if_no_change`) retries the whole pair, and an Android `tapOn` with a selector reads `retryIfNoChange` by itself.
  `plan_run`'s `doubleTap` on Android now puts 100 ms between its two taps, counted from the end of the first (#4655): they came under 40 ms apart, which `GestureDetector` takes for two single taps. The pair sent again by the retry has the same gap.
- `defaults_read` stays (#4641), as `defaults_write` did (#4444): the removal announced for the next release is withdrawn, so its reply carries no deprecation warning and `simee` prints none. It reads any domain on the device (`NSGlobalDomain`, `com.apple.*`, an app's); `prefs_read` is for one app's own preferences and gets no device-wide mode. No method is deprecated now.
- `plan_run`'s tap retry (#4649) judges a tap against the frame its element was found in, as AutoMobile does, not against a read just before the tap: a screen that changed between the lookup and the tap is "changed" and is not tapped a second time, and each such tap costs one read less.
- More calls simee refuses for their parameters no longer wake a parked device (#4541, #4672). On Android: `db_list`, `db_tables`, `db_query`, `db_exec`, `logs_watch`, `failures_watch`, `cert_install`, `cert_remove`, `ls`, `read`, `write`, `rm`, `du`, `clear_container` (a path outside an app's container, a write to the container itself or an APK, `pm_clear` outside a whole data dir, `write` with neither `text` nor `base64`), `port_reverse`, `fold`, `vehicle`'s `value`, `clone`, `wear`, `window_mode` and `button`. On iOS: the same `db_*`, `logs_watch`, `cert_*`, `clone`, `read`, `write`, `rm` and `clear_container`. Each is read by the function its handler reads, so the error is the one a device that isn't parked gives.
- The pinned gfxstream fork renderer is now `simee-2026.12.22`, which draws opaque Android layers without blending: about 4% less emu CPU per frame than `simee-2026.12.21` while scrolling an Android guest on Linux x86_64 with KVM, with lavapipe or SwiftShader (#4698).
- The pinned gfxstream fork renderer is now `simee-2026.12.21` and its lavapipe `lavapipe-26.2.8-3`: together they use 31–39% less emu CPU per frame than `simee-2026.12.14` with `lavapipe-26.2.8-2` in a scrolling Android guest on Linux x86_64 with KVM (#4698).
- The pinned lavapipe is now `lavapipe-26.2.8-12`, released from simee's Mesa fork
  ([auto-mobile-oss/mesa](https://github.com/auto-mobile-oss/mesa)). It fills shapes of one color
  and the inside of rounded rectangles without running their shader on every pixel, draws Skia's
  images, text and masks and Android's stretch effect and background blur on lavapipe's fast path,
  copies textures with less memory traffic, and no longer fills the screen with the clear color before drawing over it. On Linux x86_64 with KVM and no GPU, emu
  uses less CPU per frame; [the measurements](https://github.com/auto-mobile-oss/simee/blob/main/docs/benchmarks.md#shared-hosted-machines) are listed for each step (#4698).
- Android prototype validation (#4717): the path of a key is built without a regular expression match, which on Android allocated a native matcher for every key of the document.
- `host_test` starts its test processes faster (#4718): Android's runtime maps the tests' dex and the Mac runtime's boot jar from their files instead of copying them into memory, and no longer checks every byte of the dex simee just made at each start. Classes are still verified when they are first used.
- The on-device Android build compiles Kotlin lambdas as kotlinc does by default (`invokedynamic`), not as a class each, which is rules_kotlin's default (#4731).
- `host_test` on host ART makes a module's dex in the project's Bazel build (#4732), and no Gradle starts: `simee host-test --backend native --project ondevice/android --module :protocol` builds the module's `:tests_dex` target, so a run needs no python3, JDK or SDK build tools, an unchanged module takes no dexing and an edited test dexes the test classes alone. A class D8 refuses is still an error that names it, and a build that fails is an error, never a try with Gradle. The answer's `prepared_with` says `bazel` or `gradle`; Gradle stays for a module with no Bazel `tests` target. docs/host-test.md.
- The on-device Android modules build with Bazel alone: `ondevice/android` has no Gradle build any more
  (#4732). Android Studio can't open it as a project, and the Gradle-only release tasks (minified builds,
  Maven publishing, detekt) went with it; docs/bazel.md "On-device Android" lists them.
- `scripts/ondevice-build.sh android` builds CtrlProxy and the fixture apps with Bazel alone (#4732): it needs `bazel` and no JDK, Android SDK or Gradle, and `--changed-since` is gone, since Bazel's cache picks what to test. The APKs have Bazel's debug key, the same on every machine: uninstall one an earlier Gradle build put on a device first, or Android refuses the update (`simee ctrlproxy <device> install` now says so, and to run `simee ctrlproxy <device> remove`). A configured release keystore still signs CtrlProxy and the playground. CI's APKs now have native code for all four ABIs, not the build machine's alone, and the prototype template app is no longer debuggable. `scripts/ondevice-bazel-pin.py GROUP:ARTIFACT:VERSION` bumps a dependency. docs/bazel.md.
- Android on KVM: the kernel wakes a disk's or network's own thread when the guest has work for it (ioeventfd), on x86_64 and arm64, with no thread of emu's in between (#4806). On every host, the guest's log output is taken on the CPU that wrote it, without a thread switch.
- x86 machine: each virtio queue has its own interrupt (an MSI-X vector), so a guest handles a queue without checking its device's others, and can spread them over its CPUs (#4807).
- x86 machine: emu's timer thread sleeps until the guest arms a timer, where it woke ten times a second (#4810).
- x86_64 images of API 31 and later boot about 2 s faster (#4826): the first stage of their `/init` waits twice for a link that these
  images never make. emu changes two bytes of `/init` in the guest's memory so it doesn't wait. The image files stay as they are, and
  what Android verifies and mounts is the same. `EMU_INIT_WAIT=stock`, or `simee.init.wait=stock` in the AVD's `config.ini`, boots
  `/init` as shipped, and so does an `/init` emu doesn't know; the log says which happened (docs/android.md, "What emu changes in
  the Android image").
- On x86_64 Linux with a usable `/dev/kvm`, `emu` runs the guest on simee's own x86 board, in its own
  process, and needs no QEMU: `emu -provision` no longer downloads one there (#4826). `EMU_X86_BOARD=qemu` brings back QEMU on KVM for one release.
- The release's `emu` for Linux x86_64 (#4827) is compiled with a profile of an API 36 boot on simee's own x86-64 CPU, so Android
  starts faster without KVM.
  `cargo install` builds it without a profile.
- simee's own x86-64 CPU (#4830) keeps an instruction decoded that goes on in the next page, as it does others. Android runs a few
  of those millions of times a boot, and each run was decoded several times over and offered to the translator again.
- `EMU_TIMEOUT_MULTIPLIER` (1 to 100) now multiplies Android's timeouts on every CPU. Before, only a guest whose CPU QEMU
  emulates read it; now one on KVM, in QEMU or on simee's own boards, and on Hypervisor.framework does too. There too a value
  that isn't a whole number from 1 to 100 ends the boot with an error. Unset, nothing changes: 10 times as long on an emulated
  CPU, the image's own elsewhere. `emu -dry-run` says how far they are stretched (#4830).
- `EMU_X86_CHECK` no longer takes what the renderer writes to mapped memory for a mistake of a block, nor a loop that waits for the clock, and
  says why it compared a block only in part (#4834).
- simee's own x86-64 CPU finds what a page invalidation drops without a look at every cached entry, and makes a block from the bytes it
  needs, so a guest boots sooner. `emu` doesn't use it yet (#4835, #4836).
- simee's own x86-64 CPU runs `repe cmps`, `repne scas` and `jecxz` in generated code. Android's runtime compares strings with them, and each
  comparison went to the interpreter twice (#4836).
- simee's own x86-64 CPU (#4837) translates an instruction that goes on in the next page, which it left to the interpreter before. Android
  runs more than ten million of those in a boot.
- simee's own x86-64 CPU (#4837) finds the target of an indirect jump in its jump cache more often: two addresses in the same 16 bytes no longer
  take turns there. With 4 vCPUs compiling an app on the device takes 4 to 5% less time.
- simee's own x86-64 CPU (#4827) translates a block in about two thirds of the time: it is decoded in one go, nothing is
  allocated for it, and its instructions are written whole. The code it makes is the same.
- x86-64 translator: a block that is there for one process's address is copied for another's, and not translated again.
  Programs start faster (#4837).
- simee's own x86-64 CPU starts Android a little faster with several vCPUs: they wait less for each other when translated code is linked (#4837).
- x86-64 translator: vCPUs no longer wait for the block cache's lock to ask which block and which guest instruction are at a place in the
  translated code, and old blocks are forgotten 8 at a time between new ones, not 500 in one go (#4838, #4840).
- simee's own x86-64 CPU (#4840) keeps translated code in large host pages where Linux makes them, so Android
  boots faster. It needs no setting of the host and no more memory.
- simee's own x86-64 CPU looks a page up once for several accesses near each other off one register, or to the stack, so a block has less
  code between a guest's own instructions (#4840).
- On x86_64 Linux without a usable KVM, and with `-accel off`, `emu` now runs the guest on simee's own x86-64 CPU, in its own
  process, where it used QEMU (#4841). `emu -provision` no longer downloads a QEMU. `EMU_X86_BOARD=qemu` brings QEMU back for
  one release: `EMU_X86_BOARD=qemu emu -provision 36` fetches it, and `emu` needs the variable at each start. A host whose CPU
  can't run simee's gets QEMU as before, and `emu` says why. Boots, scrolling, file
  transfers and installs are faster than in the patched QEMU. Slower are: code that another process has run before, in a program that starts, random loads in a large area of memory and some
  interpreters; on some hosts also starting programs from `adb shell` (`echo`, `getprop`, `pm`, `dumpsys`). There are no published
  numbers yet. Known problems (#5377): in 345 rounds of continuous use, the API 36 Play Store image had three
  crashes that are not explained;
  KVM beside it had none in 401 rounds. The API 35 image with 16 KB pages crashes now and then, on KVM too. Automotive images of API 34 and 35 boot and draw, but on a slow host their car and audio services can time out and take apps down (#5402).
  `simee doctor` no longer calls a host without KVM unable to run Android: it warns that guests are slower. The console's `clock` changes and `profile start` don't work on this CPU, as they didn't in
  QEMU.
- iOS `clone` finds the files that name its template several times faster: it reads them on up to 8 threads and no longer clears a 1 MiB buffer for each.
- The pinned gfxstream fork renderer is now `simee-2026.12.29`, built on Google's gfxstream of December 23, 2026. It checks a graphics buffer's size and lifetime against the memory behind it, and memory that can't be shared on a Mac is an error the app gets instead of the end of the emulator (#5053).
- A broker session lasts while it is used, as AutoMobile's does, instead of for a fixed `ttl_s` (#5119). It is released 2 minutes after its last call ends, never during one, and about 10 s after its client's last heartbeat. `session_heartbeat` is new; `simee mcp` and the Python client send it every 2 s. A one-shot CLI session has no heartbeat and can ask for up to 60 idle minutes: `simee session-open <requirements> --idle-s 1800`. `session_open` no longer takes `ttl_s` or answers `expires_at_ms`: it answers `liveness`, and an ended session says why in `close_reason`. A session-scoped MCP token's calls now carry the session's owner, and the token lasts as long as the session.
- Screenshots (#5151): a PNG is compressed in strips on up to four threads, and read back the same way. The files
  are ordinary PNGs of the same size as before.
- A half-scale Android screenshot is quicker: emu shrinks the picture before it sends it (#5152).
- JPEG screenshots are encoded in bands on up to four threads (#5152), so a phone's screen takes a fraction of the time. The pixels are the same and the files are within 200 bytes of the size they were.
- JPEG screenshots take about an eighth less CPU to encode, and the files are the same (#5152).
- Methods that take a screenshot to work on its pixels (a part of the screen, `highlight`, `screenshot_compare` and `screen_compare`, thumbnails, scenes) and scaled or JPEG screenshots on Android, no longer encode the screen as a PNG and decode it again (#5153).
- Comparing two screenshots skips the rows that didn't change (#5154), so a small change on a phone's screen is found several times faster, with the same result. Two screens that differ everywhere are compared faster too.
- Decoded recording frames are converted for display about 13 times faster on x86-64, camera frames about 1.4 times and scaled screenshots over twice as fast, with the same pixels (#5155).
- Motion JPEG camera frames and `image:` JPEG sources are decoded with the CPU's vector instructions (#5156), with the same pixels.
- The desktop app for Linux and Windows is built with link-time optimization, as the CLI and emu already were (#5158). On Linux it takes 97 MB on disk, down from 140 MB.
- Android method traces are read in about half the time, and the class list of a heap dump about a quarter faster (#5159).
- `simee export`, `simee import` and the hash of a system image read, hash and compress on up to 8 threads (they hashed on one), and an export no longer reads a disk's holes (#5160). The bundles are byte for byte the same.
- Calls that run a short tool (`sqlite3`, `adb`, `codesign`, host ART) notice that it ended within about an eighth of its run time, not up to 10 to 100 ms later (#5160).
- The failures feed and `crash_reports` on iOS simulators no longer look at every crash report on the Mac at each call while none was added or removed (#5160).
- Installing SDK packages is faster (#5160): SHA-1 uses the CPU's own instructions, and a system image is unpacked on one thread while another writes it, zero blocks left as holes.
- `observe`, `watch` and `foreground` on iOS simulators answer sooner: each read looks at how the interface is turned over a display simee keeps open, instead of opening the device three times (#5160).
- Unpacking an Xcode `.xip` writes files of up to 1 MiB on four threads of their own (#5160). Files are still created in archive order.
- Unpacking an Xcode `.xip` no longer slows down with every file it writes (#5160): each of Xcode's 126,000 files searched all of its 11,000 folders first.
- Unpacking an Xcode `.xip` decodes its xz chunks about 1.4 times as fast (#5160), with `lzma-rust2` in place of `lzma-rs`. Still pure Rust with no unsafe code.
- Desktop: on an iPhone simulator, the Failures page shows a new crash within about 5 seconds and no longer lists every crash report again each time (#5166).
- An ended session's MCP token still gets `401`, and for 10 minutes the answer says why: `error_detail` has `session_ended`, and `WWW-Authenticate` a description. A session's token (`session_open {mcp}`) is refused when it names another `owner`.
- Closing a broker session that already ended answers how it ended, with `already_closed: true`, instead of an error, and `sessions {session: <id>}` returns one session, open or ended (#5467). `session_close` says why a device isn't clean in `reset_reason`: `no_baseline`, `baseline_mismatch`, `reset_failed`, `reset_incomplete`, `device_gone` or `remote` (#5517). `session_open` takes a `label` and an `owner` to find a session by, and `sessions` filters on `label` (`ci-*` for a prefix), `owner`, `state` and `device` (#5516). When a client names an `owner`, the calls in its session still carry `lease.owner`.
- On x86_64 Linux with KVM, Android takes less CPU while it scrolls: its graphics driver sleeps while it waits for the renderer, where it used to spin (#5470). `EMU_GUEST_WAITS=stock` or `-unmodified-image` turns it off.
- Boot admission counts CPU idle time (#5479): the load limit is 3 per CPU (was 1.5), a host over it still admits
  devices while its CPUs are at least 20% idle and the boots fit in that, and a load moving around the
  limit no longer flips the verdict. `host` reports both as `load1` and `cpu_idle_pct`. Memory,
  thermal and power rules are unchanged.
- On Android at 60 Hz too, `drag_path`, `drag_and_drop`, slow `stylus` strokes and slow touchpad swipes move once a frame of the display, not every 50 ms
  or more. The path, its points, the holds and the time are the same. iOS is unchanged.
- On x86_64 Linux with KVM, Android on API 34 to 36 takes another 3 to 9% less CPU in launcher swipes: its graphics driver sleeps 50 and then 100 µs while it waits for the renderer, not 1 and then 2 (#5582).
- `simee boot` waits up to 300 s by default, as `simee boot-many` and the API do (it was 120 s, too short for several devices on a slow disk). From 120 s on, it says what it is still waiting for.
- emu on Linux with KVM: Android's graphics driver sleeps while it waits for the renderer on images with 16 KiB pages (`google_apis_ps16k` of API 37.2, 36.1, 36 and 35) too, so scrolling takes less CPU (#5623).
- emu on Linux with KVM: Android's graphics driver sleeps while it waits for the renderer on API 37.2, 37.0 and 36.1 too, so scrolling takes less CPU (#5623). `EMU_GUEST_WAITS=stock` turns it off.
- emu on Linux with KVM: Android's graphics driver sleeps while it waits for the renderer on the watch images of API 37.2, 36 and 34 and the TV image of API 36 too, so scrolling takes less CPU (#5623). `EMU_GUEST_WAITS=stock` turns it off.
- `simee mcp`: a client's device limit now also covers sessions, pools and plans. A client limited to some devices can open, close or keep alive sessions, run, change or delete pools, and cancel plans only when every device in them is its own. It can read `farm_ceiling` and `perf_retention` but no longer set them. `sessions`, `pools`, `device_incidents`, `golden_list` and `plan_runs` show only its devices, `farm_status` counts only its devices as booted, held or reusable, performance records, memory artifacts and goldens are judged by their device too, and tools that reach any device without `device` ask it to name one. A token from `session_open {mcp}` starts from the policy of the client that opened the session, not the server's default. Clients without a limit see no change (docs/mcp-safety.md) (#5654).
- `host_app` (experimental, #5702) starts without reading every class of the framework, and maps an app's code from its file instead of copying it into memory.

### Removed

- `SIMEE_GPU_BACKEND=wgpu` no longer switches the macOS desktop to wgpu: Rune dropped that backend, so the desktop says so and
  draws with Metal, the default (#3613).

### Fixed

- Android: `locale {setting: rtl}` turns the layout around. It only stored the developer option, which moves nothing until Android's configuration is updated, and then answered as if it had worked.
- Android `startup_time {fully_drawn: true}` finds an app's "Fully drawn" report on a device that logs a lot: it read only the last 500 lines of the whole log, and an app that logs more than that as it starts was counted as `missing` (#166).
- `startup_time` with `kind: hot` or `warm` waits until the Android app has stopped before it times the next start, and a
  start Android reports no time for is left out (`discarded`) instead of failing the whole call with "printed no TotalTime"
  (#166).
- Network inspection no longer takes a host for pinned while requests to it are being decrypted: a request clears the app's early closes as it is logged, not when its connection ends, so a kept-alive connection counts.
- The desktop's header controls (Home, Lock, Rotate, Appearance, the Digital Crown, Back, Recents, Fold, Power) name themselves in every failure on the status line (`home failed: …`, `shut down failed: <device>: …`), in pop-outs too, and a control that works again takes its own older failure off the line (#251).
- iOS: `scroll` on an iPad, and the desktop's trackpad and mouse wheel over one, move the content by the distance asked for. A 24 px scroll moved 36 px and a 300 px one 315 (#1243).
- `emu -provision` fetches QEMU release `simee-2026.12.24.1`, which no longer runs old code after a guest remaps a 2 MiB page (#1654).
- The patched QEMU of `scripts/qemu-build.sh` no longer runs old code after a guest remaps a 2 MiB page, a bug of QEMU 11.1.3 (#1654).
- `emu` on macOS with simee's own renderer composes API 30 to 34 guests with GL, as it does with Google's: it now knows the pinned release's build, so their videos keep their colors.
- `act` on iOS presses an element where its app says to (its accessibility activation point) instead of always at its center, finds a custom action that is listed by its description (`Name:Edit mode...`), and runs on Apple Watch simulators (watchOS 27.2). On an Apple TV it answers `unsupported` and names `focus_navigate` (#2429).
- iOS `system_alert` reads only the alert when an app shows its own over a page: the page's title and
  buttons are no longer listed or pressed as the alert's. A contacts prompt whose text mentions
  locations is a `permission` alert, not a `location` one, and a privacy prompt's buttons are told
  apart in every language (#2449).
- `ctrlproxy` on Android (#2456): `status` through simee's own adb client now says when CtrlProxy answers (it
  always said it didn't), `bound` is right on Android 16, and `enable` right after `install` no longer loses the
  service when the system is still taking the package in.
- `journal_revert` and a lease's end put back a plain `rotate` on Android and every `rotate` on an iOS simulator (#2462):
  the journal recorded only Android's rotation lock. An iPhone Duo's turn can't be read back, and the journal says so.
- `simee serve` and `simee mcp`, stopped by a signal, put back what `screen_awake` replaced and what
  the leases ending with them changed, instead of leaving the device with its screen held on. (#2463)
- iOS `content_size` sets the size it was asked for: it set the next smaller one, and `extra-small`
  failed (#2464).
- `reset` puts Android's dark mode, Do Not Disturb, airplane mode, Wi-Fi, Bluetooth and mobile data back
  through the services that hold them, where writing the settings row alone left the device as it was. On
  iOS it captures and restores the appearance, text size, Increase Contrast, status bar overrides, Smart
  Invert, Reduce Motion, language, region, time zone and right-to-left setting (#2464).
- `session_close` no longer reports a clean release when `reset` answered `clean: false`: it returns
  `clean`, and `reset_left` with what the reset couldn't put back. (#2465)
- Android: `observe` no longer keeps answering the screen before the last navigation. The framework's
  node cache could hold a tree read while a busy app was still updating, until the reader restarted;
  each read now starts from the app's current tree. (#2468)
- A plan whose `requires` names an `os` runs on a device that has it: the release comes from the
  device's runtime. Before, such a plan was always skipped with "the device's OS version is unknown". (#2468)
- `${name}` in a plan step's selector or `waitFor` is filled from `params`. Before, only a call's own
  arguments and `swipeOn` were, so `tapOn: {text: "${user}"}` looked for that text. (#2468)
- A session whose emulator exited ends as soon as one of its calls finds the device gone (#2469). It stayed open, and its MCP session token kept working, until the idle window was over, and each further call restarted that window.
- `record_start` answers `bitrate`, what its encoder was opened with, and `bitrate_note` when the recording joined a running encoder and the bitrate it asked for (itself or by `quality`) wasn't used (#2469). It was ignored without a word.
- `privacy` with `action: read` answers `granted: true` when every permission it lists is granted (#2470); it always
  said `false`. On iOS a read or a change for an app that isn't installed says `installed: false`.
- Android: `logs {clear: true}` warns on API 30 and lower that the last 3 seconds of lines can stay, which is how Android's log service works there (#2477).
- `fault` (#2514): `memory_pressure` returns once the memory is held (it timed out after 30 s with the memory held);
  `inactive` unplugs the battery first, so the app really is inactive, and says so with a `note` when Android keeps it
  active; `package_hide` runs as root where the device gives it, since Android 16 refuses adb's own user; and `trim_memory`
  at a level the app already has answers `already: true` instead of an error.
- `record_start {audio: true}` on a device that played nothing warns that there is no audio track, and iOS `status_bar {read: true}` gives a time back as it was set, without a trailing space (#2536).
- iOS: swiping, dragging or pinching on several simulators at once no longer loses part of each gesture. simee now writes the simulator's input messages itself instead of calling SimulatorKit's builders, one of which dropped every move that came within 16 ms of the process's last one, whichever device it was for (#2745).
- `haptics` on Android 11 reads a device in any language, not only in US English, and gives each vibration's time to the millisecond instead of the second (#2954).
- `haptics` on Android 15 says when the vibrator service collapsed repeated vibrations: `collapsed` counts them and `collapsed_before` marks the event that ends each run. They used to be missing with nothing said (#2954)
- iOS `watch --events`: an app that announces in a burst has the system asked for its bundle id once a second, not once per announcement, and an event no one takes ends the wait it came in, not every wait after it (#3048).
- `fold` with a posture the device's hinge doesn't have names the ones it has, instead of the console's
  `Posture 5 not supported` (#3056).
- `doctor` compares the installed CoreSimulator with the selected Xcode's again (#3169). Xcode 26
  and 27 ship CoreSimulator in `XcodeSystemResources.pkg`, not as a framework in the app, so the
  Xcode side was never found and the comparison never ran; doctor now reads the version from the
  pkg's `PackageInfo`, and says which side couldn't be read when one can't.
- Setting a location works on Android 11 (API 30) devices on `emu`: `geo fix` was accepted but the guest's GPS service never saw a position. The same fix covers any guest program that waits on an emulator pipe with `poll` or `epoll`.
- Android 11 (API 30) devices on `emu` have a network: the emulator now answers the DHCP request those images make on `eth0`, with the same 10.0.2.15 the stock emulator gives. Without it the guest had no IPv4 address, so nothing on it reached the internet or the host.
- Vulkan works on Android 11 (API 30) devices on `emu`. The first Vulkan call of any app never returned, so Chrome, whose GPU process makes one, showed a black page and then crashed.
- `status_bar {read: true}` works on Android 11, whose SystemUI has no demo mode dump (#3275).
- A linked camera's frames reach simulators of another device set (`set`, `SIMEE_IOS_DEVICE_SET`) as surfaces too, not as bytes over a socket (#3279).
- `network_shape`'s help said `loss_pct` on iOS is the percent of new connections that time out. It isn't: the socket shaper delays them (and stalls reads and writes) as retransmissions would, and only the proxy fails connections. The help and docs/debugging.md now say what each path does.
- iOS: `ui_updates {skips: true}` counts the skips of views that existed before the call. It read 0 for all of them, so for nearly every view of a running app (#3283).
- `signposts {action: start}` on iOS answers once the log stream is attached, so what an app posts right after it is collected (#3305). On a busy Mac the first second was lost.
- The emulator console's `avd id` answers the name given with `-id`, as the stock emulator does, instead of the AVD's name (#3594).
- A Share or Record button that is dimmed while it works, and a dimmed line of a pane's menu, no longer take a click
  (#3613).
- The in-app shim (the simulator microphone among others) builds with Xcode 26's simulator SDKs, and the navigation reader builds for tvOS (#3666).
- adb no longer stays `offline` for the whole run on API 34 x86_64 images: their guest often never answers emu's first request for a connection to adbd, and emu now asks again.
- Android `launch` of an app whose launcher activity runs in a process of its own, as the Google app's does, answers with that process's `pid` at once. It used to wait 3 s and answer null (#3935).
- `wait_idle` on Android no longer times out while only the status or navigation bar changes, as with a download's animated icon: it answers the bars it `ignored`. A wait that does time out names the windows that kept drawing (#3938)
- Desktop failure groups (#4018): two apps that crash with only system frames on the stack are two groups.
- Desktop Processes pane (#4020): it draws up to 600 processes, not 200, and says how many are left out, so an app launched on an iOS simulator shows up.
- Desktop Performance pane (#4022): it samples simulators in the device set in use instead of only the default one, and records CPU and memory beside frames. An iOS frame monitor stops two minutes after its last read.
- `explore` puts an open keyboard away on Android before it goes on, and never presses its keys on either platform: it tapped elements behind the keyboard, and stopped after five refused presses.
- On Android 12 and later a prototype's precise `location.request` asks for high accuracy. It asked for a balanced one, which never starts
  GPS, so a device with no other source gave no position (#4050).
- An app made with `prototype_stamp` asks for the location with Android's own dialog; before, `location.request` failed without asking. It
  also no longer follows an old link again when it is opened after an update on Android 17 (API 37), which keeps the app's task (#4050).
- A prototype stays on the device while nothing calls `prototype`. simee didn't answer CtrlProxy's pings between calls, so CtrlProxy closed the connection after about 75 seconds and took the prototype off the screen.
- A prototype capability is written in one file, `crates/sim-prototype/contract/prototype-capabilities.json`. CtrlProxy, the embedded Android renderer, the app shell's template and the iOS agent get their lists from it through `cargo xtask prototype-models`.
- Prototypes on Android (#4058): the audio `route` names the output media plays through (API 33 and
  later), not any connected one, and muting the stream or switching outputs updates it; every
  `proximityNear` change arrives; a second biometric call while a prompt is up answers
  `too_many_in_flight`, and Android 10 takes a device PIN with no biometric enrolled; and one
  cancelled piece of work no longer stops a prototype's realtime messages.
- The iOS prototype agent (#4059): a map fitted to points on both sides of the 180th meridian shows them
  instead of the whole globe; repeated maps and web views bind their row in marker taps and navigation
  handlers; `notifications.dismissed` runs its handler, and `notifications.scheduledFired` does when the
  notification fires with the app in front; upload bodies accept `generate`, `now` and `lastGenerated`;
  battery readings keep updating when another prototype view stops; storage errors no longer log stored
  values; and a channel step that fails changes nothing. Validation refuses `lastGenerated` in a platform
  call's `onSuccess` or `onError` that generated nothing itself, which used to fail on the device. On
  Android, a secure storage key is read twice before it is given up as unrecoverable.
- A native `screenshot` of an overlay or app-created display on Android is opaque, like `screencap`'s. The parts the display draws nothing on, such as the bars beside a mirrored screen, were transparent.
- `network_shape` offline on an iOS simulator ends the TCP connections an app already has open, not
  only new ones (#4102): a WebSocket reports closed and a kept-alive connection fails its next
  request, usually within half a second. A rule that takes one host offline ends only that host's
  connections, whether the rule was there when they opened or was added later. The shaping proxy
  does the same for the connections it relays.
- iOS audio capture says what went wrong instead of returning silence (#4103). `audio_capture_start` and
  `audio_capture_stop` answer `permission`, with a `warning` that names System Audio Recording and how to
  allow it when a playing device sounds digitally silent (inferred: macOS has no public way to read that
  permission), and `simee doctor` has a row for it. A capture's WAV runs from its start to its stop, with
  silence where no audio came (`silence_ms`, `gaps`), and the old tap runs until the rebuilt one takes
  over when the device's audio apps change. A rebuild that keeps failing stops after six tries and the
  capture is reported as `degraded` from where the gap starts, and a reader that stalls loses buffers,
  which are counted, instead of growing the helper without limit. Headless setup is in docs/ios.md.
- Updating simee's lavapipe alone no longer adds an entry to the install history that says the renderer went from a release to itself (#4160).
- `emu` on x86_64 Linux plays video on Android 16 (API 36): the image's software decoder aborted on the first frame (`Assertion failed: !rcEnc->hasYUVCache()`), because the renderer wasn't given the features the image lists (`YUVCache`), as it is on macOS. And an image that draws with the host's GL (API 29 to 33, and API 34 phone, TV and Automotive images), which can't boot there, is refused with the reason instead of never finishing its boot.
- iOS `ime_action` with the hardware keyboard connected (#4198) runs the field's action every time: it
  now presses Return once the keyboard's return key is checked. The tap it sent before was lost as the
  software keyboard went away again, about half the time, while the call answered as if it had worked.
- On Android, `kill` with a `bundle_id` and a signal other than SIGTERM or SIGKILL is refused instead of stopping the app (#4204).
- Android `window_mode {mode: pip}` that fails says the app has to support picture in picture and that Home was pressed, and `rotate {user_rotation}` says when auto-rotate keeps the screen from turning; `app_info` gives an Android app's install and update times in UTC, as on iOS (#4207).
- `network_inspect` answers the CA's `label` and its whole `subject`, as `inspect_ca` does, and refuses `trust` on iOS instead of ignoring it. `network_replay` answers the flow it was logged as (`new_flow`), which is marked with `replay_of`. `cellular` answers the `rssi` it set (#4228).
- `boot_many` with `admission: "wait"` no longer starts devices past a platform or form-factor cap when the list mixes kinds, and a read-only MCP client can no longer set the caps beside `ceiling` (#4244).
- An SDK download names, and records your acceptance of, the license of the version it fetches (#4245). When Google
  listed a dev version of the same package under the preview license, `emu -provision` and `simee`'s installs asked for
  that license for the stable version, which is under the Android SDK License.
- The Linux release archives are built on Ubuntu 22.04 (glibc 2.35), so `simee` starts on Ubuntu 24.04 again (#4258); the release build fails when a shipped Linux binary needs a newer glibc, and the install check runs on the same image.
- `keyboard` and `ime_action` on Android (#4260): the native path's `return_key` is the focused
  editor's action, as the stock path's is, so it is right for a keyboard in another language, one
  that hides its keys from accessibility, and a field with its own action label.
- iOS `a11y_tree`, `a11y_element` and `a11y_audit` with `backend: stock` (#4264) mark a row scrolled out
  of its list `visible: false`, so a point over one answers the control drawn there. On both backends
  what is inside a hidden list row is hidden with it (#4190).
- Android (#4276): a native call right after a framework restart no longer loses its adb connection.
  The guest, short of memory, failed adbd's large writes, so simee now keeps the payloads of commands
  and guest-agent calls small (file transfers keep the large ones). A settings, `app_ops` or
  `notification_policy` call whose connection still drops is sent once more when running it twice
  changes nothing further; a notification post or an intent never is, and its error says it may have
  run. A service the restarted framework hasn't published yet is waited for, up to 5 s.
- Android: `launch` of a package that is not installed answers `app_not_installed`, as iOS does, not the retryable `app_launch_failed` (#4279).
- virtio-gpu scanouts checked and proved with Aeneas (#4380): a guest could name a `SET_SCANOUT_BLOB`
  of any width, height and stride, and the next flush allocated `stride * height` bytes for it (up
  to 16 EiB, aborting the emulator) or handed the renderer a buffer shorter than its rows; a 2D
  scanout wider than 2^30 pixels overflowed `width * 4`. `SET_SCANOUT` and `SET_SCANOUT_BLOB` now
  answer `ERR_INVALID_PARAMETER` past 16384 pixels a side, 1 GiB or a stride shorter than a row,
  and `verify/` proves in Lean that the check never panics and that every row fits the buffer
  (docs/verification.md).
- The Android emulator's goldfish pipe refuses a command whose buffers add up to more than 336 pages
  instead of reserving memory for all of it first, so a guest can no longer make the emulator abort
  by naming 4 GiB buffers. Command pages, reads and signaled-pipe entries near the top of the
  address space are refused rather than wrapped. The pipe's bounds and the qemud, clipboard and misc
  pipes' framing are now proved in Lean with Aeneas (`crates/emu-pipeframe`).
- The Android emulator's vhost-user and vfio-user servers (software mode) refuse what a frontend
  can't mean instead of wrapping or panicking: a memory region whose guest or frontend range passes
  2^64, a ring that only starts inside a region (its whole size must fit, so it can't run into the
  hole after it), guest RAM whose page-rounded size passes 2^64, and region reads and writes past a
  region's end. The checks are proved in Lean with Aeneas (`crates/emu-peermem`).
- adb's wire framing is proved in Lean with Aeneas (`crates/emu-adbframe`): a message header is
  accepted exactly when its magic matches, payload lengths are capped and never read past the buffer,
  and the payload checksum is the sum of its bytes. A `shell,v2` packet's length is now counted in 64
  bits, so its largest length no longer overflows a 32-bit `usize` (the website's wasm build).
- ext4: the reader and editor refuse an extent leaf entry that is empty, starts before the previous
  entry's end or maps blocks past the filesystem, as the kernel does, so a corrupt image can't send
  an edit into another file's blocks. The zero-run scanner `compact` punches, the bitmap bits, block
  groups, free-block search and extent checks are proved in Lean with Aeneas (`emu-blockmath`).
- Android Auto: a message's later frames are checked against its announced size before their bytes
  are kept, so a phone can't grow a message past the size it announced, even by one frame. Frame
  lengths and message reassembly bounds are proved in Lean with Aeneas (`sim-aapframe`).
- `build_app`: a Gradle build that found no JDK, or one too old or too new for it, says which JDK to install and how, first in `errors` (#4396).
- iPad `observe`, `foreground` and `act` in Windowed Apps, Split View and Stage Manager (#4451): the
  focused app comes first and has the focus, each window's boxes are where the window is on screen
  (they started at the screen's corner), and what the focused window covers is left out of the windows
  behind it. On every device turned to landscape or upside down, SpringBoard's elements (home screen
  icons, the Dock, the status bar, permission prompts) now have boxes where they show, so a tap at
  them lands. An `observe` no longer takes 8 s each time while a system view service on screen gives
  no answer: only the first one waits.
- iOS `observe`, `watch` and `act` during a rotation (#4455): the interface's orientation is read before
  and after the windows, and a read it changed under is made again, so a frame no longer pairs new
  boxes with the old `rotation`. `watch` now sends a frame for every rotation; it missed the ones where
  the app posted no accessibility notification, and those from one landscape to the other.
- Android `observe` and selectors see a Compose `testTag` in an app that doesn't set `testTagsAsResourceId`: Compose sends a tag only to a reader that asks for it, and simee's never asked (#4466).
- In software mode without KVM, Android now gets ten times longer before it shows an "isn't responding" dialog, since System UI and the phone app often start too slowly on an emulated CPU (#4490).
- Android stock path (#4502): a tap keeps off the on-screen keyboard, as on the native path. A stock `observe` frame lists the keyboard as a `keyboard` window with its box, read from the window manager dump the frame already carries (API 30 and later), so `act backend:stock` and `plan_run` on a stock read tap the part of a node above the keyboard and refuse a node wholly under it, naming the keyboard, instead of pressing a key.
- Android stock-path `act` (#4503, leftovers of #4460): a scroll swipes inside the part of the node a finger reaches (on its display and window, off the keyboard and any window over it) instead of the whole box clipped only to its window; the covered-node error says which window covers the node, no longer that it is "drawn over all of it" when a dialog and the keyboard cover it together; and a window of one of SystemUI's siblings (`com.android.systemui.*`, such as the accessibility menu) is a `system` window that lets a tap through, as AutoMobile's prefix test has it, not an app window that covers.
- `plan_run`: a cancel now reaches the reads inside a tap, swipe or other call (the alert check before and the settle wait after), not only the lookup and `waitFor` observes, so cancelling no longer waits for a UI server start in software mode (part of #4511). A cancel before a tap's gesture stops the gesture. A step a cancel cuts is `interrupted`, never `passed`, and its error says whether the call was sent: "not sent" only where that is certain, else "may or may not have been sent", with what the step's earlier calls and retries sent. Recording: the server's exit waits up to 600 s for stops that are running (a stock stop can take more than 135 s; it waited 60 s), says which recordings it is finishing, and the host service units allow 660 s before the manager kills it, and a stop that panics no longer leaves its take in the being-stopped list (part of #4481).
- An open `watch` on an Android device keeps delivering after the framework restarts (#4524), as `locale` does when it changes the language: it used to end with `the UI server didn't come back after the framework restarted: ... DeadObjectException` and no frame. The watch now asks for the UI server again, on the new system_server, for as long as a start takes (the device's start budget plus 40 s) while the framework is still coming up, and does not give a window-less frame as the screen. The first frame after the gap is a whole frame under `reset: true`. A device that is gone, or a framework that doesn't come back in time, ends the watch with the reason; a cancel or `observe_stop` in the gap ends it at once and stops the server that start had launched. A connect-time `NullPointerException` and a `DeadSystemException` (what a new system_server answers before its services register) are asked again too.
- EROFS editing: an image whose inode numbers, superblock, xattrs or directory names are out of
  range is refused with an error where the editor panicked or wrote a wrong offset (an inode number
  near 2^64, a sibling's labels too big for a new file's header, a metadata area past the new blocks,
  a directory name at the end of a 64 KiB block). The editor's address arithmetic is proved in Lean
  with Aeneas (`emu-erofsmath`).
- Android reader P3s (#4537, #4545, #4562): a window whose root read timed out says `incomplete: "root_timeout"`, not `null_root`, and one the pool couldn't start (all 8 workers stuck) says `read_busy`; the AutoMobile view's `truncation` includes the reader's own cuts, as `a11y_tree`'s does; a late active-window result is recycled; a server whose exit mark couldn't be written is still stopped for a locale restart; `locale`'s `restart_ms` leaves out the server's stop; and the host and the server write the exit file through temp files of their own.
- Android reader P3s (#4565, #4571): `locale`'s `restart_ms` is timed from the framework restart command, so the UI server's stop that runs while the framework restarts is inside it (it was subtracted, which read short by the whole stop); the display listener takes each display's size and rotation when it registers, so the first change event on a display that never turned no longer drops `rotation`; a late `getWindowsOnAllDisplays` result (API 30 to 32) is recycled; a tap isn't moved or refused under the bars for any window of a package that starts with `com.android.systemui` (it was the exact package), as AutoMobile's rule has it; and stale text about the reader's `incomplete` and `truncation` reasons is corrected.
- simee's own host ART knows its time zones (#4578): `TimeZone.getTimeZone("America/New_York")` was GMT and `ZoneId.of` threw. On macOS it also holds one copy of ICU instead of two.
- simee's own host ART on macOS (#4579) ends when it was started with `SIGQUIT` ignored, as a script's background job is, instead of hanging at exit. Crash reports and stack dumps have native frames and registers, and thread CPU times are real.
- A canceled `lookFor` search says what it really did (#4610): "nothing was sent" when no swipe went out, "may have landed" for a swipe that failed unsure, the cut swipe's own error (an alert button it pressed included), and "has scrolled" only after a swipe was answered. A recording stop that panics while the server exits no longer holds the exit for the full 600 s.
- `uninstall` without `user` no longer answers `already` when a user whose name contains `}` still has the app, and fails when `pm list users` prints a row it can't read (#4611). A `not installed for N` answer counts only for the user that was asked about. A UI server start retries an adb error while reading its log until its deadline (#4599).
- `watch` with `view` or `display` (#4612): a caller blocked on a feed isn't woken with an empty diff because another caller's answer gave it a position, and an empty diff that merges several reads keeps the `causes` of all of them. A real change, or an event of a kind the caller asked for, still wakes it at once.
- iOS `screen_identity` (#4617): a type-5 element on an alert controller's view is a `UIActionSheet`; a permission prompt over an app whose read failed is keyed to that app, not SpringBoard; an app's alert windows are read after its other windows. A typed value that equals its placeholder reads empty, and the docs now say the data can't tell the two apart (#4503).
- A password field's text is masked in the `xcui_debug` and legacy accessibility readers too: one `•` per character, never the text, in the value or the label (#4622).
- Typed text no longer reaches errors, the audit log or plan run records (#4625): a key error says `character 3 has no key on the US layout` instead of quoting the character; `settings` `value`, `notification_post` `text` and `title`, `audio_synthesize` `text`, a `key`'s `usage`, `content`, `intent` and `launch` extras, `db_query` and `db_exec` `params`, `network_release` `edit`, `sdk_request` `payload` and `plan_run`'s `params` and inline plan join the redacted arguments (redaction rules version 8), a plan run record redacts them all with the same list, and the old selector lookup no longer matches a password field by its masked value.
- The desktop's header controls that work off the window's thread (an iPhone Duo's Rotate and Fold, Android's Rotate, Fold and XR, in the main window and in pop-outs) take their own older failure off the status line when they work again, as the synchronous ones do. An outcome for a device that is no longer shown, or for an older press than one already shown, leaves the line alone (#4634).
- iOS `type` with the hardware keyboard off (#4652): a capital letter no longer makes the rest of the
  text, and the text of every later `type`, uppercase. The same goes for Option, Control and Command
  in key chords, `select` and the desktop's typing.
- `wait_idle {criterion: jank}` through adb says the app kept janking when its time ends while adbd hasn't taken the last read, instead of a raw adb timeout (#4653).
- iOS `screen_identity` (#4654, #4617): the selected item of an iPad's floating tab bar is the tab, so an iPad app with a bare navigation bar has an identity (`medium`) instead of `null`; a selected list row elsewhere is still no tab. A real action sheet reads as `UIAlertController`, as its view is an alert's in every way the tree shows, and the docs no longer promise `UIActionSheet` for it.
- `tap` with `retry_if_no_change` and `wait_settled` (#4657): a judging read that failed or was cut at 1.5 s no longer ends the wait. The wait reads on by itself inside its own `timeout_ms`, which the judging read's time counts against, and `retry.error` says why the tap wasn't judged.
- `retry_if_no_change`, `ensureTap` and `wait_settled` no longer read a pressed Android button's changed `drawing-order` as a screen change (#4660): a missed tap is retried, and a screen whose only difference is draw order counts as settled; text, bounds, `checked` and `selected` still count. `wait_idle {criterion: jank}` ends with "the app kept janking" when its last frame report read is cut short by the wait's own time, whatever was left (#4653); a real adb failure is still reported as one.
- `wait_idle {criterion: jank}` says "the read of the app's frame report didn't finish" when a read hung (it was given over a second and over four times the longest read that finished, and still never answered), on the first read or a later one, instead of "no frame report" or "kept janking"; an app that janks to the end of the wait still reads "kept janking", and a real adb failure is still reported as one (#4679). A stock `tap` or `swipe` carrying a `frame` read before two overlapping views swapped their drawing order is refused as `stale`; `retry_if_no_change` and `wait_settled` still ignore the draw order (#4660).
- `storage`, `reclaim`, `doctor`, `devtools`, the `tooling_*`, `pool*` and `farm_*` methods, `sessions`, `demo_list` and the plan records no longer wake the only parked device, and no longer keep it from being parked while they run: none of them works on a device (#4689).
- `host_test` on host ART (#4694) runs tests whose names a dex can't hold, such as Kotlin's `` `a, b` `` or `` `it's` ``. D8 refused each such class, so `backend: auto` ran the whole module in stock, and `test-dex.py` lost a D8 pass to every one. The names are now changed in the class files before D8 sees them and turned back in the results, and `filter` takes the source's name.
- On x86_64 Linux `emu`'s default renderer needs the host's X11 and xcb libraries (#4696), and without them `emu` names the missing one and draws with SwiftShader, which is slower: `apt-get install -y libx11-6 libx11-xcb1 libxcb1 libxcb-dri3-0 libxcb-present0 libxcb-randr0 libxcb-shm0 libxcb-sync1 libxcb-xfixes0 libxshmfence1`.
- Linux with KVM: an app, System UI or SurfaceFlinger no longer dies now and then with SIGILL while
  it draws (#4705). QEMU answered that a GPU buffer was mapped just before the guest could use it;
  `emu` now waits until it can.
- On Linux, `emu` no longer hangs when QEMU stops the GPU (a shutdown or a guest reboot) while it is still mapping a GPU buffer.
- Android guests can no longer create a GPU resource under an ID that is still in use, or under ID 0. The renderer would free the first resource while its mapping stayed in the guest, so a hostile guest kernel could have reached memory the renderer had freed.
- The pinned gfxstream fork renderer is now `simee-2026.12.23`. `emu screenshot` shows what Android shows instead of an old frame or an error (#4714), and software mode with `-gpu lavapipe` starts on Linux when the user can't open `/dev/udmabuf`.
- `host_test` with `framework: true` (#4720): the runner sets the image's build properties while layoutlib's library loads, which is when it derives `ro.product.cpu.abilist`, so `android.os.Build` has its ABI lists on host ART. On host ART, `localhost` is 127.0.0.1 alone, as on a device, and Conscrypt no longer tries its desktop JVM library, which ended the runtime.
- `emu` on x86_64 Linux plays video on the Android 15 (API 35) images `default` and `google_apis`: it fixes their graphics allocator in memory, as it already did on macOS, so SurfaceFlinger can draw decoded frames. The SDK's image file is never changed. The Google Play image isn't covered yet.
- On x86-64 Linux, an app on an API 34 image can no longer hang in a wait for the GPU (#4726). It showed on Wear OS,
  where the watch's own UI could hang on a first boot and Android said that Wear OS isn't responding. The fault is in
  the image's Vulkan driver; `emu` fixes it in memory, as it does for API 35, on the phone and Automotive images too.
- `emu` on x86_64 Linux no longer leaves some boots of the Android 15 (API 35) `default` image stuck on the boot animation: it fixes a fence wait in the image's Vulkan driver in memory (#4726). The SDK's image file is never changed.
- `ui_updates {causes: true}` on an iOS app that was running before the trace names a change of `@State`, `@StateObject` or `@ObservedObject` as `dynamic_property`, not `parent` (#4733).
- Android stock backend: `observe` lists a floating keyboard's window, and a tap on a node under it is refused or moved, as under a docked one (#4735).
- iOS `type` with the hardware keyboard off (#4737): accented and other non-ASCII text is no longer
  lost, and `clear` empties the field instead of deleting one character. iOS ignores Cmd+V and Cmd+A
  in that mode, so simee connects the hardware keyboard for the call, disconnects it again and says so
  in the answer's `hardware_keyboard`. `select` and `act`'s `set_text`, `append_text` and `clear_text`
  do the same.
- `ime_action` on Android (#4739): the native path presses the keyboard's own action key, or Enter when the
  keyboard shows no keys, so the app's `OnEditorActionListener` gets the field's action id. It got 0 before, and an
  app that checks for search, go, send, next or done ignored the call.
- On iPad, `observe`, `a11y_tree` and `act` place two windows of one app that have the same size, and leave out an app's windows that aren't on screen: a closed one used to be listed as full screen and focused, and kept the visible one from being placed.
- On an iPad with several windows, a tap or `act` press on a node of a window behind keeps 8 points clear of the front window, which iPadOS gives a touch that close to (#4746).
- `hit_test` on iOS answers the row under the pixel in Settings on iOS 27.2, not the empty container laid over the whole window (#4749).
- On a device simee's emu runs, `observe`, `act`, `global_action`, the accessibility tree, `logs {stream}` and a recording's logs and clock run over simee's own adb client: they no longer start the `adb` binary (#4749).
- `wake_and_unlock` on iOS no longer leaves the device unlocked behind a dark screen when it is called within about 1.3 s of the lock button, and says so when a screen stays dark (#4749).
- iOS `global_action {action: recents}` says whether the App Switcher came up (`showing`) (#4752).
- `logs` on a running Android device whose emulator was started without `-logcat-output` (by hand, by another tool, or the stock emulator) reads the device's own log; it answered no lines, or another boot's (#4754).
- `devices` in a namespace, or with a `set`, that has no simulators yet no longer prints "devices' links skipped" (#4755).
- `screenshot_compare` with an iOS `frame` no longer answers that any two screens are the same. iOS's system windows are each as large
  as the screen, and masking them hid all of it; now only the status bar's band and a shown keyboard are masked (#4772).
- `set_ui_state` types into a chip that opens a text field when tapped, such as the hour and minute of Android's time picker; it refused them as switches (#4776).
- Android on Linux: emu's own memory no longer grows by 2 to 4 MiB at each reboot of the guest (#4805).
- emu on Linux gives the memory its renderer freed back to the host at every guest reboot: over 20 reboots of an x86 guest, emu's own memory stays under 460 MiB, where it grew to 1.4 GiB (#4805).
- x86 machine: a driver that reads the high half of a virtio-pci function's MSI-X pending bits on its own (32 bits at 0x804) gets them, not 0. What a guest's PCI config, MSI-X and doorbell accesses name is proved in Lean (#4814).
- x86 machine: a kernel whose header asks for an address past the last one is refused with an error instead of a panic, and an initrd never lands on a kernel longer than its header says. Which guest addresses are RAM, on every board, and where the loader puts things are proved in Lean (#4815).
- x86 machine: a guest that asks the HPET or the PIT for a period of a few ticks no longer keeps emu's timer thread busy: periods under 100 µs are served at most every 100 µs. The timers' arithmetic is proved in Lean for every register value and uptime (#4816).
- x86 machine: a new rate or alarm written to the clock chip (RTC) no longer changes which ticks and alarms already passed, whatever emu had polled by then. Found by a Tear model of the timer thread (#4819).
- Linux with KVM (#4820): stopping the emulator no longer depends on starting one more thread, so a host that is out of threads can't leave it hanging.
- `emu` keeps a GPU buffer's memory when the hypervisor fails to remove it from the guest, instead of freeing memory the guest can still reach (found with #4821).
- KVM: a memory slot the kernel fails to delete stays in use, where emu took its number and range as free (#4821).
- simee's own x86_64 board has the goldfish battery stock has (#4822): Android
  reports a charge level and charging state there, and the console's `power` and the API's battery calls
  change them. The guest had no power supply at all before, and those calls changed nothing. The board on
  QEMU still has none.
- Android: a graphics buffer's block of the goldfish address space is freed when the last process that holds the buffer closes it. `emu` kept every block, so on an API 36 image apps began to abort with `hostMalloc failed` once the 16 GiB area was full, after about 4,600 launches of Settings (#4823).
- `simee tooling setup --platform android` works with `--accept-android-sdk-license` and with
  `SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1`: it had stopped before the plan, saying that `tooling_setup_plan`
  has no such parameter (#4826).
- On a host whose CPUs' time stamp counters are a few dozen cycles apart, as in some virtual machines, a guest on simee's own x86-64
  CPU no longer sees its TSC go back from one vCPU to another, for which Linux gives the TSC up (#4830).
- x86-64 translator: with several vCPUs, `EMU_X86_CHECK` no longer reports a block as wrong because another vCPU changed a page's
  entry whose `invlpg` is still to come (#4834). A block that is wrong is
  reported with what the page tables and both TLBs have for its address, and the counters at the end say how many runs were compared.
- x86-64 translator: `iret` from a 16-bit stack to 64-bit code no longer wraps RSP at 64 KiB (#4834), and the flags from before
  an `fcomi`, `fcomip`, `fucomi` or `fucomip` are kept for a CPU that sets none when the compare's exception isn't masked (#4839).
- `emu -provision` for a system image that Google lists beside another kind's (`android-automotive-ps16k`, `android-automotive-playstore`)
  says why the image can't be had, such as `no stable archive`, instead of reporting a 404, and asks for the license that image is under:
  it named the Android SDK License for images under the preview license. On Linux, the refusal to boot `ai-glasses` no longer advises a newer image (#4841).
- Android: `watch` reports changes on Compose screens, which send simee's reader no accessibility events
  (#4844).
- Common mistakes no longer come back as the catch-all `failed`: an app that isn't installed is `app_not_installed`, a node or window that is gone is `stale`, a host too busy to admit work is `host_hold` or `host_backoff`, and a refused parameter is `bad_request` (#4845).
- A touch on a device with no touch screen, or a button the device doesn't have, is refused with `error_detail` class `unsupported`, not `internal` (#4845).
- Parameters with two forms take both again: `tap` and `swipe` `frame` as an object, `system` `dnd: true`, `accessibility` `text_size` as an index, `window_mode` `bounds` as a list and `task` as text.
- Every method refuses a parameter of the wrong type by name before anything runs: `create {runtime: 26.5}` says to write `"26.5"` instead of picking another runtime, and `create` on Android refuses `runtime`, naming `system_image` (#4846).
- iOS: the first `foreground`, `observe` or `app_state` after `launch` names the app launched, not the one it
  replaced (#4849).
- iOS `status_bar` takes every network and battery state `simctl` takes, and setting one value keeps the others already set (#4850).
- iOS `status_bar`: every cellular mode shows the 4 bars and the operator `simctl` gives it, and simctl's `notSupported` is taken as a name (#4850).
- iOS `type`, `clear` and `act set_text` enter the text as given under a German, French or other non-US
  keyboard, and `clear` no longer closes the app under a French one (#4851).
- iOS `a11y_element` and `hit_test` share one walk and answer the row, tab button or heading at a point, not the containers iOS lays over the screen (#4852).
- iOS `button {button: lock}` answers once SpringBoard says the device is locked, so a `wake_and_unlock` right after it no longer reports an unlocked device that then locks (#4853).
- iOS `system_alerts: allow` and `system_alert` answer the contacts prompt's second page ("Share All"), which "Continue" only opens (#4854).
- Plans fail a step whose `${name}` has no value and a `tapOn` with an unknown key, and a tap on an iOS switch's own text turns the switch (#4855).
- iOS `observe` puts open Control Center above the app, with the focus, and taps on what it covers are refused (#4856).
- Taps, swipes and other touches on an Apple TV or Vision Pro are refused with what to use instead; they used to answer ok and do nothing (#4857).
- `network_flows`, `network_har` and `network_replay` undo Brotli bodies, as they do gzip and deflate (#4858). iOS and Chrome ask servers for Brotli, so most text bodies used to show as base64.
- `camera_links` says `linked` for a simulator's camera whose feed another simee process serves, so `simee mcp` beside `simee serve` no longer calls a live feed `saved` (#4858).
- Smaller fixes: iOS `logs` refuses a predicate it cannot parse, `install` gives the reason, `audio_route` refuses an unknown device, a pointer or stylus off the screen is refused, `keyboard_language` takes `en-US` and picks the home region for `de`, `open_url` says when iOS asks first and `system_alert` can accept that prompt, and `scene_record` refuses a `.webm` path (#4858).
- iOS: a `pointer` `up` or `move` and a `stylus` `up` past the screen's edge stop at the edge again, so a held button is always let go. `clear_container` on a booted Apple Watch or Vision Pro says why it can't before it stops the app.
- iOS `button side` locks an iPhone or iPad, as its side button does. It used to answer ok and do nothing (#4858).
- `perf_record_query {query: hangs}` on a `signposts` record no longer lists long system intervals (RunningBoard's open assertions) as hangs: only what a main thread ran counts (#4858).
- Android `observe_stop`, and whatever stops the reader first, no longer takes 15 s on Android 11: that version's `tr` spins for good on the process file of a reader that is just exiting, so `cat` reads it now (#4864).
- Below Android 14, `type` with `clear` empties the field while simee's reader runs: it reads the field through the reader (#4865).
- Android `locale` answers once apps can be opened again after the framework restarts (#4866).
- Android `connectivity` reads Wi-Fi from the Wi-Fi service, and warns when it is turned on where there is no Wi-Fi radio (#4867).
- Smaller fixes: `crash_app` reaches a debuggable app on an image without root, `tap` refuses a point off the screen, `connectivity` says what it had already changed when it fails, `open_url` names the app more often, and `a11y_audit` works on the stock emulator (#4868).
- `prototype` remembers what is shown between calls through `simee mcp`, so `patch`, `status`, `await_event` and `dismiss` find it, and a patch can run while another call waits for an event (#4874).
- `prototype` connects again by itself when the emulator or CtrlProxy restarted between two calls, and `status` no longer lists what the old one showed.
- `prototype` `patch` of `/state` works right after `show`; it failed with `baseRevision is required`. When the user changed any value since the revision the patch was built on, the patch is refused, says every value that changed, and the next patch can be built on that. A key in secure storage, which the device never reads back, is refused once and named.
- A plan's `launchApp` with `clearAppData: true` works on iOS simulators, and `clear_container` takes a `bundle_id` there: the app stops, its data goes, its permissions stay (#4890).
- iOS `observe` no longer waits 8 s on the second read after Safari starts, and that read has the web page: when a web view's process does not answer, the app is read again instead of asking the same element until the time is up (#4903).
- Android: a boot could end with no mobile data when the guest asked for the operator's name just before its radio was on (#4908).
- Android's stock `observe` and `act` on a screen that keeps moving (#4913): the error gives uiautomator's reason ("could not get idle state") and names the native backend. It used to give the device's uptime.
- iOS `tap` holds the touch for 40 ms instead of 10 ms. A `UISwitch` ignores a touch that begins and
  ends within one display frame, so on a busy Mac about half the taps on a switch did nothing while
  `tap` and plan steps reported success. `hold_ms` still sets any other length.
- A running stock emulator could be missing from `devices` for as long as it ran (#4949) when it was started by a launcher whose own command line names qemu.
- Android `app_import` (#4963): the app's data is cleared only once the whole archive is on the device, so a failed upload (a full disk, a lost adb connection) leaves the app as it was. The device needs room for both until then.
- Android: `observe`, `hit_test`, device settings and the Compose inspector work again on an emulator that was stopped right after simee pushed a helper to it. The helper was left with 0 bytes, taken as present, and every later call failed.
- On x86_64 Linux, the guest's graphics driver in API 36's 16 KB page image (`system-images;android-36;google_apis_ps16k;x86_64`) can map the renderer's memory: `emu` tells images that emulate 16 KB pages to size it in them. The driver was refused every mapping, so Android never finished booting (#4968).
- Android `crash_app` says that the app is gone when it exits by itself during the call on an image with no `su`, instead of that only a debuggable app can be crashed. Captured Brotli bodies are decoded one at a time, so their windows together take at most 16 MiB beyond the memory the proxy may hold.
- iOS: an app launched, or a link opened, right after `button home` comes to the front. When the home screen was already showing, the press took effect after the launch and hid the app, though both calls said they worked.
- iOS `network_shape`: a connection that is already open keeps its own host's latency, bandwidth and loss when the rules change (#4979), instead of those of whichever host now has its rule's place.
- The Android prototype agent (#4980): the event a platform call sends when it finishes counts the calls its `onSuccess` or `onError` start in `inFlight`, and still comes before their events.
- `plan_run` waits after `launchApp` until the app's window shows and holds still, and after a swipe until the screen does, so the next step no longer acts on the screen before it (#4982). `wait_settled: false` turns it off.
- iOS `network_shape {offline: true}` now looks like airplane mode to an injected app: `NWPathMonitor` says `unsatisfied` and URLSession fails with -1009 instead of -1003 or -1004. When the network is back, monitors, `NWConnection`s and requests that wait for connectivity all recover; those requests used to hang.
- Network shaping proxy (#5010): two profiles written one right after the other are both read. Going offline and straight back online could leave the proxy offline.
- On Windows the shaping proxy lets go of a connection it ends (a host going offline, inspection turned
  off) at once, not when the app closes its end (#5010): shutting a socket there doesn't wake the thread
  reading it, so its thread and sockets stayed.
- iOS: when a lease ends and the one-app network shaping from before it can't be put back (the app was uninstalled, or `network_inspect` is on), the lease's own shaping ends anyway, and the error says so.
- A screen where nothing moves no longer fails a frame rate budget (#5024): `perf_check`, `perf_baseline` and the desktop's Performance pane leave those seconds out and say so. In the desktop, the log keeps its place while you are scrolled up (#5025), and each row of Failures names the app (#5026).
- The pinned gfxstream fork renderer is now `simee-2026.12.25`. An app killed while it was sending the renderer a large transfer left a renderer thread running for good, and after that nothing an app had used on the GPU was freed: the emulator grew by hundreds of MB a minute until it was restarted (#5030).
- Mock rules (`network_mock`, #5034): a rules file written twice within a few milliseconds is read again, so the first version no longer stays in force.
- `host_test` with `framework: true` (#5040): `MotionEvent` reads the numbers it was made with.
- On Windows a connection simee ends lets go of the thread reading it, though the other side stays connected
  and silent (#5045): an emulator console session evicted to make room, the Bluetooth link to netsimd, a live
  logcat stopped while its guest hangs, and `audio_inject` into an emulator that never answers, which hung
  instead of failing.
- On Linux, `emu` now also advertises itself where the stock emulator does, `$XDG_RUNTIME_DIR/avd/running` (`/run/user/<uid>/avd/running` without that variable), so other tools find its ports and its gRPC service. On x86_64 Linux emu's own board now serves `-grpc`, which was silently ignored there; the QEMU board says it can't (#5050).
- `emu` on Linux now checks that a graphics buffer is as long as the mapping the guest asks for, and refuses the mapping if it isn't, on its own x86 board and in software mode. On its own x86 board, lavapipe's guest-visible memory no longer goes through `/dev/udmabuf`, which by default refuses a buffer over 64 MiB, and a buffer that couldn't be unmapped at a reset no longer keeps the last boot's graphics contexts (#5053).
- `emu` on its own x86 board could end on its own with `KVM_RUN failed: Bad address`: the renderer freed a graphics buffer that the guest still had mapped. Each buffer now lives until the guest's mapping of it is gone (#5053).
- `emu` checks more of what its GPU device and the renderer share: a graphics connection's render thread ends before the memory of its ring goes, a context or a ring that is live isn't made again, a blob is whole pages, and at a reset guest RAM stays until the renderer has finished with it (#5053).
- `emu` on arm64 Linux keeps a graphics buffer's memory until the guest's mapping of it is gone, as it does on x86_64: `KVM_RUN failed: Bad address` could end the VM when the renderer freed the buffer first. On macOS and Linux, a mapping that fails half way now leaves nothing behind, and a buffer never takes the place of another (#5056).
- A guest that hangs in the middle of a write no longer keeps simee's connection to it, and the threads that carry
  it, for good (#5061): the connection ends once the next write has waited 30 seconds. On Windows dropping a kept
  guest shell wakes its reader at once, and a connection the guest closes first lets go of both its threads.
- iOS `network_shape` rules for a hostname that is a DNS alias (such as `www.apple.com`) now match its connections: a rule that kept such a host online while everything else was offline still refused them with -1004.
- simee's own host ART has its security providers, conscrypt and Bouncy Castle (#5088): `MessageDigest`, `SecureRandom`, `UUID.randomUUID()` and `Files.createTempDirectory()` failed.
- simee's own host ART on macOS opens sockets and creates files through channels (#5090): libcore passed Linux's numbers for `AF_INET6`, `O_CREAT` and the errno values to macOS's C library.
- On simee's own host ART on macOS, a method handle passes its reference arguments on; a call to a virtual method ran with a null receiver (#5097).
- A text selector no longer finds a key of the soft keyboard in place of the app's element, and a tap on a text only a key has says so (#5106).
- On iOS a `tap` by selector lands in the part of the element that shows, off the keyboard, alerts and the clipped part of a list, and fails when nothing of it shows; it used to press the middle of the box (#5107). `act` and `tap` no longer take the empty place a dismissed keyboard leaves at the bottom of the screen for something covering it.
- `set_ui_state` types a text field unless it already holds exactly the value asked for, and no longer takes a changed sign, decimal point, letter case or address for the app's formatting (#5108): a field that held `15` counted as set to `1.5`.
- A plan step with `ensureChecked` no longer fails in a `plan_run` called with `retry_if_no_change: true` (#5109).
- `ensureChecked` on a plan's `tapOn` sets the toggle instead of being dropped, and `plan_run`'s record lists each step's `ignored` parameters (#5109).
- `plan_run` fills `${name}` in a step's `expect` and `when` (#5110): they looked for the placeholder itself, so a `notContains` always held. A name with no value fails the step.
- `wait_for` and a plan's `waitFor: {absent}` no longer take a read without the app's elements for proof that an element is gone or that the screen is still (#5111).
- A selector is looked for on the main display, where its gesture goes; a miss says when only another display has a match (#5112).
- `type` by selector and a plan's `sendKeys` find a field by its hint when a caption has the same text (#5113).
- `type {mode: "ime"}` is an error when the field didn't take all of the text, and answers `inserted` when it formatted it (#5114).
- `type {mode: "ime"}` sends the text again when the editor restarted before any of it landed (#5115).
- `type {mode: "ime"}` puts back the keyboard that an interrupted call left swapped (#5117).
- `set_ui_state` hides the keyboard when it covers the next field (#5118).
- A plan's `textEquals` and `textContains` compare the text an element shows, `textEquals` in its own case (#5120).
- A plan's `rotate` to portrait or landscape is right on an Android device built landscape (#5121).
- A plan's `tapOn` and `sendKeys` look for their element for 1.5 s, or for `searchUntil` (#5122).
- A plan's `swipeOn` without a container moves 80% of the list it is over, not a third of the screen (#5123).
- A plan's `${name}` works for a number or a flag, and inside `{...}` and `[...]` (#5124).
- JUnit runner: a test past its `timeout` cancels its plan and gives its device back, a plan whose `simee serve` went away mid-run is retried up to `maxRetries` once a server answers, and run ids no longer repeat when a process id does (#5125, #5126, #5127).
- Android `launch` answers an error with the exception when the app crashed as it started, and a warning when it has no process left (#5128): it answered success with a null `pid`.
- Android `privacy` and `content_size` act on the current user and read that user back (#5129): on Android Automotive they changed user 0, not the driver's.
- Android `launch` with `user` looks the launcher activity up for that user and stops only that user's copy (#5130).
- Android `launch` and `startup_time` start a TV app that declares only a `LEANBACK_LAUNCHER` activity (#5131).
- Android `app_state`, `wait_for_app_state`, `background_app` and `crash_app` find an app whose process is named `<package>:something` (#5132), and never call an app in front `terminated`.
- Android `notify` and broadcasts by `intent` to a package that isn't installed, or to a receiver that doesn't exist, are errors (#5133): Android reports them as sent.
- `hit_test` and `a11y_element` find what is under a view with an empty box, such as the icons of the iOS Home Screen (#5134).
- `wait_for` `text_equals` and `focused` without a selector match only an element on screen (#5135).
- A `container` id that iOS repeats on a view inside the element is the outer element (#5136).
- `tasks` lists both activities of a split task, with the task's root first (#5137).
- `a11y_audit` doesn't judge the contrast of text that the keyboard or another window covers, and counts it in `not_evaluated` (#5138).
- `a11y_audit` takes a number that is all a control holds for its name, as on a PIN pad (#5139).
- `explore` presses and counts elements that share an id and a text one by one (#5140).
- `network_shape {inject}`: an app with no free file descriptor when the profile changes keeps the profile it had and
  picks the new one up as soon as it can open the file. Before, it lost its shaping, offline mode included, until the
  next change.
- `cargo install simee` builds the same program as the release archives (#5160): the published crate left out its build
  script. Without it the program could stop at launch on an Intel Mac ("no LC_RPATH's found") and started more slowly on
  Apple silicon.
- Android: `emu` no longer waits forever for a machine that doesn't go down (#5170). When taking it down is stuck in one step for 10 s (a vCPU thread or a device that doesn't end) after the console's `kill`, `-quit-after-boot`, or the guest's own power-off, reset or fault, `emu` says which step it was and exits with status 1. A disk's last writes, and `emu`'s own output once the machine is down, still take as long as they need. Only a signal had a limit before.
- `emu` keeps a graphics buffer's memory for 100 ms after the guest frees it, unless the guest needs the space, so a copy the renderer starts in that time still has it. Before, such a copy could find nothing there, or write into the buffer that got the memory next (#5173).
- The emulator console: a client refused for a line that is too long, or because the token file can't be read, has a
  second to read the answer that says so. On Windows it could get a connection reset instead.
- Images of Android's minor releases (`36.1`, `37.0`, `37.2`) count as API 36 and 37 instead of an unknown level (#5199). In `emu`, watches on them get the heart rate and wrist tilt sensors, arm64 guests see the CPU's branch target identification, and netsim gets their SDK version, as it does from the stock emulator. `increase_contrast` sets the system contrast level on them too, and a refusal to create or boot an image for another architecture names the `emu -provision` command for that minor release.
- iOS: `network_shape` with `bundle_id` and `inject: "boot"` shapes the app's web views too. Without a boot injection its answer warns that they stay as they are (#5209).
- Android API 35 devices on a Mac no longer freeze, with a black or unchanging screen, once the Mac's apps and other devices
  keep about 2,000 Metal events between them: macOS gives out events a Metal 4 queue can't signal, and `emu` now passes over them (#5215).
- macOS with software Vulkan (`-gpu lavapipe`, `software`, `off`, or when MoltenVK doesn't start): graphics memory an app maps
  is its own until its mapping is gone, and starts as zeroes (#5219). API 34 devices now share that memory with the GPU there
  too. Devices from API 33 up need a renderer that can make shared memory: with the one from Google's emulator 37.2.13 the boot
  is refused, and `emu -provision-renderer` installs a newer one (`emu -provision` keeps 37.2.13).
- With simee's own renderer (the default on Linux and Apple silicon Macs), an app that draws with Vulkan, such as one with a web page, no longer freezes for good on API 36 devices (#5259). On a Mac, that renderer also no longer keeps about 80 fences for each start of an app that is killed later, on API 30 (#5264). On API 33, an app that uses Vulkan from more than one thread no longer hangs with it (#5316).
- adb no longer stays `offline` after a guest reboot on QEMU's x86 board: emu forgot the adb client that was waiting for the guest's adbd when the guest rebooted, and now offers it to the next boot.
- adb no longer goes `offline` for good at the end of about one boot in eleven of an API 36 watch: the image's USB service could stop adbd after the image had started it for the last time. emu now sets the USB properties that the boot ends with from the start, so nothing stops adbd.
- iPad: `observe` no longer takes 8 seconds the first time after `pointer` was used (#5277). It asked the daemon that draws the pointer for its tree, which never answers.
- Bluetooth stays up on the API 34 Automotive image (#5287). It crashed and restarted at random,
  because `emu`'s built-in Bluetooth controller refused vendor commands with an event Android 14
  misreads. It now refuses them the way the stock emulator does.
- An app on an API 33 device draws again when the thread that made its GL context or window
  surface has ended and another thread uses them (#5288). It drew nothing, without an error, because
  the renderer freed those objects with the thread.
- API 37.2: on an emulated CPU Android's timeouts are 10 times as long, as on the other images from API 31 on, and `EMU_TIMEOUT_MULTIPLIER`
  holds on every CPU (#5297). Before, they were 3 times as long, whatever was asked for: these images set `ro.hw_timeout_multiplier=3` in
  `/vendor/build.prop`, which `init` reads last. emu now turns such a line off in memory, in any partition; the image's files stay as they
  are, and `-unmodified-image` keeps the image's own number.
- iOS: on a device booted by `network_shape {inject: "boot"}`, `launch`'s `ui_trace` and `nav_reader`, `ui_updates {relaunch: true}` and prototypes get their library into the app. It was silently dropped. An app with a microphone source is refused there, with the reason, and so are a camera link, CarPlay and `drag_and_drop {icon_drags: true}`, which gave none (#5299).
- On x86-64 Linux, videos play on API 34 phone and Wear OS images booted with `EMU_GUEST_EGL=angle`, with the
  right colors (#5317). The image's decoder crashed before. `emu` fixes a few bytes of the image's Vulkan driver in
  memory, and says so in the boot plan. The images are still refused by default, because a screenshot can be
  unfinished (#5355).
- `emu` on macOS shares the memory an app maps with `vkMapMemory` with the GPU on API 33 and API 34
  Automotive guests (#5317). The calls succeeded, but what the app wrote never reached the GPU, and what
  the GPU wrote never reached the app, so vertices, textures and uniforms were missing. With a renderer
  build `emu` doesn't know, API 34 maps the memory another way, and on API 33 a line on stderr says that
  it isn't shared. Software Vulkan (`-gpu lavapipe`, `software` or `off`) on macOS, and Windows hosts,
  still have the problem.
- `emu` on Linux shares the memory an app maps with `vkMapMemory` with the GPU on API 34 phone and
  Automotive guests (#5317), which boot there only with `EMU_GUEST_EGL=angle`. Their screen was black and
  now shows the launcher and apps. The guest maps the memory through virtio-gpu, as on API 35 and newer.
- iOS `clipboard_get`: a copied link (Safari's share sheet > Copy) read as an empty clipboard. The answer now has the link in `url` (native backend), and `types` names whatever the clipboard holds besides plain text, on both backends.
- With simee's own renderer (the default on Linux and Apple silicon Macs), a screen or a video no longer shows an unfinished frame when an app destroys or resets a Vulkan fence right after it exported it (#5355), and a color buffer whose image is replaced forgets the old image's fence (#5289). A video frame with more rows or columns than its buffer, such as 1920x1088 for 1920x1080, is clipped where the picture used to stop changing (#5444).
- CtrlProxy reports a Compose `testTag` in an app that doesn't set `testTagsAsResourceId` (#5363).
- Android: an API 33 device has mobile data, so it has a network without `EMU_VIRTIO_WIFI=1`. The modem describes SIM files the way a USIM does, as stock's does; API 33's radio refused the old form, and the device never finished loading its SIM (#5409).
- Android: API 33, API 35 and Automotive 34 devices say which mobile network type they are on, as with the stock emulator. `gsm.network.type` read `Unknown` (#5409).
- Android on x86_64 Linux: a device that started on a busy host, such as four at once, could stay on a black
  screen and never finish booting (#5423). Android's graphics services sometimes started before the image's GPU
  driver was loaded. emu now has it loaded first on every x86_64 image from API 33 on, as it already did on API 37.
- On an Android AVD with `hw.lcd.vsync` above 60, `scroll`, `drag_path`, `drag_and_drop`, `pinch`, `multi_touch`, `stylus`, touchpad swipes and swipes on
  a second display move at least once a frame of the display, as `swipe` already did. The emulator sends its frames to every client at the
  display's rate instead of at most 60 a second, traces judge an app's frames against that rate (`refresh_hz` in the summary),
  and `scene_record` takes up to 120 frames a second.
- An Android AVD with `hw.lcd.vsync` above 60 draws at that rate in `emu` (#5435). At 120 Hz, API 36 kept apps at 60 frames
  a second, as it does in the SDK emulator; `emu` now raises the guest's `min_refresh_rate` after a boot, unless it is
  already set or the image boots with `-unmodified-image`. `swipe` moves the finger once a frame of such a display, so a
  drag can draw that often too.
- Wear OS 34, 35 and 36: the image's sensor service no longer restarts as the screen goes off or on, which it also does on the stock emulator (#5447). `sensor set wrist-tilt 1` now reaches the watch as a tilt.
- `tooling_install`, `tooling_setup_plan` and `tooling_setup` take `api` as a number or a string, so the command `simee doctor` prints for a missing system image runs as printed.
- iOS: `tap` and `act` with a selector no longer refuse an entry of an iPad context menu as covered: a view that takes no touches, such as the glass behind the menu, covers nothing (#5498).
- `farm_status` with `set` counts that device set's booted simulators in `headroom`; it counted those of the environment's set (#5504).
- The first iOS `session_open` in a new `SIMEE_NAMESPACE` makes the namespace's device set and a device in it (#5505),
  instead of failing because the set doesn't exist. A set named with `SIMEE_IOS_DEVICE_SET` must still exist.
- `simee --help` no longer calls `system-alert`, `system-alert-policy`, `app-links` and the `--backend` of `launch` and `install` Android-only: they work on iOS too.
- `prototype` on Android (#5545): files uploaded right after a `dismiss` are no longer deleted when the dismissed
  window's exit animation ends, so `dismiss` followed at once by `show` with `assets` works. The dismissed prototype's
  own files still go, and while they wait they don't count against the limits on uploads.
- A key or touch that comes while the guest is falling asleep wakes it however long that takes; after more than a second it could stay asleep until the next one (#5550).
- A sleeping x86_64 guest on Linux wakes on time for an alarm that a short `clock step`, a `resume` or a new clock rate brought closer; it could be up to 1 s late (#5550). `-dry-run` now says when the guest can't sleep because the boot would use QEMU's board.
- ProtoViewer asks for location when an open prototype calls `permissions.request` for it, instead of leaving that to Android's settings, and the prototype's `location` updates start with the grant. A prototype saved on CtrlProxy's launcher can also ask with `location.request`; the time in the prompt doesn't count against the call's deadline.
- `session_open`'s `hardware: {exact}` is the device type only (#5567): its identifier, product model or name, or an
  AVD's `hw.device.name`. A device whose own name or UDID happened to be that string was reused for it.
- `observe` and settings changes on Android no longer fail with a bare "No such file or directory" when `java` is a placeholder or `JAVA_HOME` names a JDK that is gone (#5575). simee builds its on-device programs with the first JDK that works (`SIMEE_JAVAC`, `JAVA_HOME`, the PATH, Android Studio's), and with none the error names each one tried and what is wrong with it. `simee doctor` has a row for the JDK.
- With `cache_dir` or `SIMEE_CACHE_DIR` set, the renderer's compiled shaders go there too. Mesa's drivers wrote them to `~/.cache` (#5611).
- Stopping an Android device on a slow disk: `simee shutdown` waits while the device writes its disks out, where it gave up after 15 s before, and `emu` no longer cuts that short after a signal.
- A device whose files moved to another host, or that a power cut ended, is no longer called running because an unrelated process has the PID its old emulator had (#5617).
- `simee boot` right after an Android emulator was killed starts a new one. It could take the dying process for a running device and wait for it until the time limit (#5618).
- `simee shutdown` has an Android device write its files to its disks before it stops, for at most 5 s. A file written right before the shutdown was lost. `--no-sync` (API: `sync: false`) skips it (#5618).
- `identity`'s and `doctor`'s documented results, and the clients' types for them, now include the `directories` they answer (#5622).
- `farm_ceiling`'s published schemas fit what it takes and answers (#5635): `by_form_factor` is a map of form factor to limit in both. The result schema asked for a key named `name`, so a client that checks results refused every reply. The Python and Go clients have it as a map of names to numbers.
- A session opens for an iOS app whose executable is over 512 MiB (#5636). `session_open` used to refuse it with "can't read its executable", as `install {if_changed}` did, and `app_info` called it unsigned. The executable is now read in pieces, so there is no size limit and memory use stays the same for any app. When an executable can't be read, the error says why.
- Android's `notification` finds a notification by what the shade draws for it (#5637): `contains` also matches a big text, an inbox's lines, a conversation's title, and its messages and senders, so an app whose own title and text only say "1 new update" can be found, tapped and dismissed by its sender or body. `notifications` lists them as `big_text`, `lines`, `conversation_title` and `entries: [{sender, text}]`, and the "no notification matches" error names them. A notification whose text has several lines no longer cuts the list short.
- Stopping an ffmpeg or another helper on macOS also ends a child it was just starting (#5639). Such a
  child could live on, and a WebM export past its time limit then waited for it instead of returning.
- emu on Linux: Android could start without its touchscreen on API 36.1 and 37, so that taps and swipes did nothing until the next boot. The touchscreen's driver now loads before Android starts (#5643).
- On macOS 27.3.1 a failed download no longer counts as a finished one (#5645). That release's `curl` exits 0 after its last retry failed, so a cut-short package list could stay in the SDK's cache for a day. simee now retries by itself and keeps a list only when all of it is there; a broken one already in the cache is fetched again.
- On a host without an adb key, such as a new CI runner, the first device emu booted could stay `unauthorized` in adb for good. emu now makes the key before the boot, as adb does on first use (#5662).
- The UWB service of the API 37.2 watch image no longer crashes every few seconds under emu: it gets the kind of port it opens (#5676).
- `host_app` (experimental, #5702): an app on a Mac no longer ends at its first garbage collection.
- `host_app` (experimental, #5702) looks at an app's screen once what the app loads on other threads is there: a stamped prototype was looked at before its spec was read, and its picture was blank.

## [0.5.1] - 2026-12-11

### Fixed

- simee builds and runs on macOS 15 and earlier again (#3105). 0.5.0 linked the system SQLite, but rusqlite needs SQLite 3.44, which macOS ships only from macOS 26. So `cargo install simee` 0.5.0 fails to link on older macOS, and its binary wouldn't launch there; 0.5.0 never got binary releases for that reason. SQLite is now compiled into simee.

## [0.5.0] - 2026-12-11

### Added

- iOS goldens (#1100): `golden_ensure`, `golden_list` and `boot_many {clone_from}`; each boot slot clones its own device just before booting it, and a golden can take a launchd profile for its one boot so its clones inherit a cheaper device.
- Desktop, Windows look (#2020): the Fluent UI System Icons (MIT) draw in place of the SF-style set, and the type is Segoe UI Variable with Cascadia Mono and the Fluent ramp (14-pt body, 12-pt caption). Set `SIMEE_LOOK=windows` to see it on macOS or Linux, where scenes use Selawik for Segoe UI's widths. The macOS look is unchanged.
- `observe`, `watch`, `observe_stop` and `act` (#2121, #2118, #2429): every window on every display with its accessibility tree in one read by a resident reader on the device (Android: a UiAutomation server started with `app_process`, no APK; iOS: an in-device accessibility helper), diffs as the screen changes, and accessibility actions on a node, in wire format v1 (docs/observe.md).
- Desktop headless video without ffmpeg (#2164): `--video out.mp4` encodes in process with simee's own H.264 encoder when ffmpeg isn't on the PATH (or with `--video-encoder simee`), each frame stamped with its virtual time; with ffmpeg present, runs behave as before.
- Android devices that simee's emulator runs no longer need the `adb` binary for shell commands, push, pull and APK installs: simee speaks the adb protocol to the device itself, with the user's `~/.android/adbkey` (created if missing). `SIMEE_ADB=native|binary|auto` picks the transport; `auto`, the default, falls back to the binary for other emulators.
- `simee devices` works as an alias of `simee list`, the name the API method and the MCP tool use; `simee --help` shows it.
- `create {install, boot}` (#2374) installs a missing system image or runtime, creates and boots in one step, and `tooling_install` installs system images, platform-tools and the renderer.
- `simee doctor --fix` runs the fixes that need no sudo or Apple ID after one confirmation, and `doctor` compares CoreSimulator's version with the selected Xcode's (#2382).
- `doctor` is an API method and MCP tool on both platforms (#2382), with KVM and WHPX floors and a fix per finding; the desktop has a Health page built on it.
- Two backends per device capability (#2428): the methods that have both a stock-tool path (`adb`, `xcrun simctl`) and simee's native path take `backend: auto|native|stock`, the result says which ran (`backend_used`, and `fallback_reason` after a fallback), and `help` lists each method's paths per platform, with `missing` where one isn't built yet.
- `app_state`, `wait_for_app_state`, `background_app`, `crash_app`, `foreground`, `app_info`, `keyboard`, `ime_action` and `wake_and_unlock` on Android and iOS (#2442, #2443, #2436, #2447, #2450).
- Android device methods (#2437-#2447, #2472-#2476, #2484, #2513, #2514, #2589): `settings`, `content`, `ime`, `intent`, `app_links`, `system`, `clock`, `connectivity`, `display_profile`, `screen_lock`, `users`, `getprop`, `jobs`, `alarms`, `app_ops`, `notification_policy`, `app_compat`, `push_file`, `pull_file` and more `fault` kinds, with raw keycodes, key combinations and long presses on `key`, and install options (`downgrade`, `grant_all`, `test`, `user`, splits, `existing`).
- CtrlProxy, the Android accessibility service, IME and device admin app, and its protocol are imported from AutoMobile into `ondevice/android` (#2454): same package name and protocol, built by simee. CI builds its debug APK and runs the modules' unit tests. The Koog AI recovery agent in the JUnit runner is not imported (#2490).
- `device_lease` (#2461): an owner leases a device for a time, and other owners' mutating calls on it are refused with `device_owned_by_other` while reads still work; requests to one device are serialized.
- `screen_awake` and `appearance {follow_host}` (#2463), restored when a device lease ends.
- `reset` (#2464) returns a booted device to a recorded baseline on Android and iOS, keeping AutoMobile's driver by default.
- `shake` on iOS (#2486): the SimulatorShake notification through CoreSimulator, or simctl.
- `highlight` (#2525): rectangles, circles, hand-drawn circles and labels kept per device and drawn over screenshots (`highlights: true`) and Linux streams; the device itself is untouched.
- Prototype specs (#2526, #2781): `sim-prototype` validates a prototype contract (limits, capability gates, JSON-path errors), keeps revisions and applies patches, a Rust port of AutoMobile's validator with its corpus.
- The prototype template app (`prototype-app-shell`) and ProtoViewer, the standalone app that opens saved prototypes, are imported from AutoMobile into `ondevice/android` (#2527), without ProtoViewer's agent. `scripts/ondevice-build.sh` builds their debug APKs and runs their unit tests. Opening a saved prototype on an AVD is not yet verified.
- `park` and `unpark` on Android under emu (#2717): the guest clock freezes and steps forward on unpark; `boot_many {park_spare}` parks spares; a `virtio_balloon` gives memory back without root (`balloon`, `balloon_mib`).
- `audio_transcribe` (#3012): Whisper speech to text of a captured WAV, behind a feature.
- `watch` (#3048) carries transient Android UI as it shows: toasts, accessibility announcements and snackbars.
- `install {if_changed}` skips an identical build (iOS 445 to 117 ms, Android 66 to 20 ms), and `reset_data` clears its data (#3051).
- `memory_sample` and `simee memory-watch` on iOS (#3085): a device's phys_footprint peak, sampled.
- `privacy` (#3090) denies, resets and reads a permission as well as granting and revoking, on Android and iOS.
- `touch_latency` (#3091): touch-to-frame latency on Android, taps and swipes, measured from simee's input to the first frame that changed.
- `screenshot_compare` and `screen_compare` (#3113): a perceptual diff of two screens (CIEDE2000 delta-E per pixel, regions mapped to tree nodes) and a same-screen score.
- `haptics` on Android (#3131): record the vibration and haptic events apps ask for and read them back.
- `add_files` (#3132) puts documents where the system file picker and the Files app find them, on Android and iOS.
- iOS universal links on the simulator (#3133): `app_links` reads and overrides the associations, and `open_url {route: "app"}` opens an https link in its app without the domain's server.

### Changed

- Android `clipboard_set` (#1420): over 1,000,000 bytes it still sets the text and answers a `warning`. An app reads the clip in one binder transaction, and pasting 1 MiB killed the app on API 30, 35 and 36.
- New library crates split out of `simee-core` (#2633, #2636, #2638): `simee-trace`, `simee-body`, `simee-plan`, `simee-recording`, `simee-a11y`, `simee-emu-proto`, `simee-apple-tooling` and `simee-prototype`; `simee-core` re-exports what moved below it.
- `wait_idle` (#2738) waits for the first frame after simee's own input on iOS and Android, so it no longer answers early; `SIMEE_CALL_TRACE` traces each call's time.
- On iOS, `a11y_tree` and `a11y_element` now read through simee's in-device accessibility helper (the one `observe` uses) instead of Apple's host-side AXPTranslator. Warm reads are faster on app screens, there is no 1 to 3 s translator load after a host boot, and the tree keeps the containers AXPTranslator folded away (more nodes, `source: "axserver"`, the application root has no label, some list items are `list_item` rather than `button`). `backend: "stock"` selects AXPTranslator, and `auto` falls back to it when the helper can't run.
- simee is licensed Apache-2.0 (#2807); `ondevice/android`, imported from AutoMobile, carries its NOTICE.
- `screenshot_compare` (#3146): on a dark-mode surface above black (CIELAB L* 10 to 18, such as iOS #1C1C1E) a region under one just-noticeable step is noise, so a faint tint there is the same screen; a card appearing on Android's dark surfaces (#121212 to #1E1E1E) is still a change. A luma pre-check keeps the color math off pixels far from black.

### Fixed

- Desktop headless captures (#2163): `--video`, `--frames`, `--out` and `--strip` wait for each frame's content before capturing it, so frame N of a recording's playback shows time N and two runs of the same script give identical frames.
- `audio_volume` (#2304) with a `level` that isn't a whole number says it is invalid and takes 0 to 100, instead of calling it missing.
- iOS CarPlay (#2304): `simee carplay <device> off` with CarPlay already off succeeds and no longer drives the session count negative; a device left with a negative count recovers on the next `on`.
- `simee exec --help` (#2304) prints exec's help; `exec <device> <program> --help` still passes `--help` to the program.
- MCP `shutdown`, `delete` and `erase` (#2304) of a device that doesn't exist report "no device matches" instead of asking for confirmation first.
- MCP `perf_retention` (#2304) with no limit named only reads the settings and no longer asks for confirmation.
- `simee thumbnail` (#2304) of a running device with no kept frame takes one instead of answering "no frame yet"; the result says whether the device is `running`.
- An AVD with no `hw.camera.back` or `hw.camera.front` key (every one `emu -create-avd` makes) now gets stock's defaults, an `emulated` back camera and no front, so the Camera app no longer crashes at launch; an explicit `none` still turns a camera off.
- iOS boot can't hang silently (#2380): the simulator service calls have a deadline, boot reports per-stage progress, and a timeout names the stage; a device stuck in Creating, Shutting Down or Unknown has a way out (#2381).
- iOS `create` prefers the runtime that runs the device type (#2854): a bare `27.2` no longer picks the iPhone Duo runtime.
- iOS `background_app {backend: native}` presses Home instead of failing with "`button` on iOS has one path"; iOS `kill {bundle_id}` signals the running app, as help says, instead of asking for `pid`; and the macOS release archives carry `ios-camera/`, so `camera_link` works on an iOS simulator from a downloaded simee (found by scripts/e2e-harness.sh).

## [0.4.0] - 2026-12-04

### Added

- `network` links (#427): `link {devices, kind: "network", ports?}` joins 2 to 16 devices of
  either platform. Android members' named ports are forwarded to the host (`net-forward`), and
  simulators, already on the host's network, need nothing.
- `export` records the device's links in the bundle's manifest as hints (kind, role, each peer's
  platform, name, form factor and system image or runtime), and `import` returns them as
  `relink_hints` without linking anything; `simee import` prints how to link again (#427).
- Linked devices are admitted as one unit (#427): `boot {companions}` with `admission` refuse or
  wait judges the whole group once and starts all of it or none, and `boot_many` keeps linked
  devices it lists together, phone first, and paces them as one unit.
- `devices` and `info` list each device's `links` (id, kind, its role, state and peers), and
  `devices_usage` rows carry their device's link ids, so a farm can sum a linked group (#427).
- Memory tools keep reports and graphs as artifacts: `save: true` on `mem_leaks`, `mem_vmmap`, `mem_meminfo` and iOS `mem_heap`, with `mem_artifacts`, `mem_artifact` and `mem_artifact_delete` to list, fetch and delete them (#686). All memory artifacts share one budget, `SIMEE_MEM_ARTIFACTS_GB` (4 GiB by default), and the oldest go first: hprof and memgraph dumps kept before this release count toward it, so the first save after upgrading can delete old dumps.
- Intel macOS builds (#240): the workspace compiles for `x86_64-apple-darwin`, CI lints it and
  links `simee` and `emu` on a hosted Intel runner (`lint-intel`), and releases carry an
  `x86_64-apple-darwin` archive. `emu` on an Intel Mac lists, creates and provisions AVDs, and
  says it can't boot one yet; it has no hypervisor backend there.
- Recordings carry a perf window and attachments (#1045): `perf/samples.jsonl` gets `frames.fps` and
  `frames.long` at 1 Hz while a take runs, then the perf store's points for any gap and for
  `cpu.pct` and `mem.footprint` at stop. `recording_attach` (`simee recording attach`) copies or
  hard-links a perf record's artifact or a file into `attachments/` with its range on the recording
  clock, and records the perf store commits during a recording of the same device (Perfetto and
  xctrace traces, `ui_updates`, heap dumps, memgraphs, budget breaches) are attached on their own.
- Environment effects in the desktop's 3D view (#1378): `environment` (API and MCP) sets, per device,
  a lit setting (the starter is `daylight`, with `time_of_day`, `weather`, `intensity`, `heading`,
  `coating`, `brightness` and `render_quality`) that the glass over the live screen reflects with
  Fresnel, sun glare that washes out contrast, rain and the hand's sway, at three quality levels
  with a frame-time HUD and a governor that holds 60 fps. The device's own frames are untouched.
- Highway drive (#1382): the `highway` environment puts a head unit or a phone in a mount inside a
  car. The road's vibration jitters the light, the curves sweep the sun across the glass, and the
  windshield shows a parallax road. At night the screen dims, the cabin's ambient light comes on and
  oncoming headlights flare; in the rain, wipers clear the windshield. Scenes `highway-day`,
  `highway-night`, `highway-rain` and `highway-mount`.
- Direct sunlight on the glass (#1379): the `sunlight` environment adds `cloud_cover`, `tilt`, `roll`
  and `polarized` to `environment`, a screen contrast ratio under the glare (in the API's answer and
  the 3D view's HUD), and polarized sunglasses that cut glare and dim the screen by its roll.
- Night city lights on the glass (#1380): the `night_city` environment mirrors streetlights, lit
  windows, neon signs and passing cars in the screen's glass as out-of-focus discs (the eye's own
  bokeh), dims the screen for the dark, and rates the screen against the street (`surround_ratio` in
  the API's answer, a line in the 3D view's HUD). Scenes `night-city`, `night-city-street`,
  `night-city-low` and `night-city-dim`.
- A forest hike (#1381): the `forest` environment lights the glass from under a leaf canopy, with
  sunflecks drifting over the screen as the user walks, a walking hand's sway, and the screen's
  contrast in shade and in a sunfleck (`shade_contrast_ratio`, `sunfleck_contrast_ratio`).
- Jogging on a trail (#1383): the `jogging` environment bobs and sways a phone in the hand or a watch
  on the wrist at the running cadence (`cadence`, `hold`), raises and turns the watch for a glance,
  passes the glass through the trees' shade, and draws the trail behind the device moving and
  motion-blurred while the screen stays sharp. `paused` and `motion_time` freeze any motion at a
  moment; the Look panel has Pause and Cadence.

### Changed

- **Breaking:** American spelling throughout. Output fields and values renamed: `pacing.cancelled`
  is `pacing.canceled` (`boot`, `boot_many` and the other admission-paced calls), `boot_many`'s
  `cancelled: true` is `canceled: true`, the `cancelled` progress phase is `canceled`, a
  `tooling_stage`, `tooling_apply`, `tooling_rollback` or `tooling_cleanup` item's `status:
  "cancelled"` is `"canceled"`, and errors from a canceled call start `canceled:` (`canceled:
  server shutting down` included). The Rust APIs `sim_api::call_cancelled` and
  `emu_sdk::Error::Cancelled` are `call_canceled` and `Error::Canceled`. Camera sources take
  `solid:gray`, and still take `solid:grey`. MCP's own names keep the spec's spelling: a
  canceled task's status is still `cancelled`, and `notifications/cancelled` is unchanged.
  `_typos.toml` now checks for `en-us`.

## [0.3.0] - 2026-12-01

### Added

- `park` and `unpark` (iOS, #653, #696, #786): a settled spare's processes under its `launchd_sim` stopped
  with SIGSTOP (never `launchd_sim`) and recorded by pid and start time, so it costs the host
  about nothing; `unpark` continues them and waits until the device answers. `simee serve` and
  `simee mcp` stop jobs started while parked every 5 s, a device method that needs the device
  running unparks it first (`unparked: true`) while `info`, `processes`, `screen` and `screenshot`
  answer parked (`parked: true`), MCP resources, subscriptions and confirmations never unpark, a
  park is refused while a call on the device runs in the same process, `devices` shows `parked`
  and `parked_since`, a stale ledger never reports parked, and `boot_many {park_spare}` parks the
  last n devices once they settle.
- simee's mark, a cut emerald, drawn from one description in `sim_core::mark` (its cut, light,
  colors and motion states): the macOS app icon (`.icns`), favicon, menu bar template, PNGs and
  SVGs in `assets/brand/` (`scripts/brand.sh` redraws them), and in the desktop window the
  activity indicator beside a running job, each device's state in the list and the empty stage.
  `scripts/desktop-app.sh` bundles the window as `simee.app` with its icon, the iOS camera shim
  and the camera and microphone usage descriptions, signed (#309, #854, #932).
- Recording (#1040, #1034-#1039, #1042, #1044, #1046-#1050, #1052, #1064, #1068, #1069, #1214, #1224,
  #1255): `record_start`, `record_stop`, `record_status` and `record_mark` (`simee record mark
  <id>`) capture a device's video (H.264 segments, then a background VP9 and Opus WebM transcode
  when the host has ffmpeg), input and device events, logcat or unified-log lines, the capture
  proxy's network flows and performance samples on one monotonic clock. `recordings`,
  `recording` and `recording_delete` list, read and remove them; `recording_events` pages one
  track (with `q`, `from_ns`, `to_ns`, `reverse` and a cursor) and `recording_frame` reads a frame;
  `recording_export` writes a HAR 1.2 or a Perfetto trace, at most 100000 rows per track, refusing a
  live recording. An owner process, a quota and a startup scan keep recordings consistent across
  processes.
- iOS: `ui_updates` reads SwiftUI view body evaluations from AttributeGraph's own trace and
  Instruments' SwiftUI template through xctrace, one window per app across processes, and
  `keep_trace` keeps the raw `.ag-trace` or `.trace` with the window's record (#724, #742, #775,
  #789).
- Android: `ui_updates` counts recompositions and skips per composable through simee's own
  JVMTI agent in the app's runtime, reads Compose's trace sections from a Perfetto capture, reads
  R8-minified apps through their `mapping.txt`, says why a views app measures zero, and records
  each window as a performance record (#721, #722, #730, #743, #747).
- A performance store and in-depth records: `perf_*` methods and `simee perf`, with Gorilla-style
  blocks, tiers and retention (#664), an always-on frame monitor counted on the host and a
  framerate HUD on the device canvas (#665, #667), `perf_check` budgets, baselines and
  regression checks (#670), and `simee serve` host load per CPU beside each device's series (#855).
  The sampler in `simee serve` is opt-in through `SIMEE_PERF_SAMPLE` (#1248).
- Per-app CPU and memory (#666): `devices_usage` rows of an iOS simulator gain `apps`, and the
  sampler under `SIMEE_PERF_SAMPLE` records each device's and each app's `cpu.pct`, `mem.footprint`
  and `energy.w` (Android apps read from the guest's `/proc`, CPU and memory); `perf_series` takes
  `app`.
- Network inspection: an HTTPS inspector whose per-host simee CA is added to iOS and to
  Android's user store, so Chrome trusts it; it is in default builds (#182, #714, #873);
  `network_har` exports inspected requests as HAR 1.2 (#710, #852); mock rules answer, delay and
  rewrite HTTP/1.1 and HTTP/2 requests (#708); breakpoints hold, edit and release requests and
  responses (#709); `network_replay` sends a captured request again through the device's proxy
  (#648); the feed is an MCP resource subscription that notifies only on new flows and survives
  a proxy restart (#711, #1187, #1200, #1275, #1292, #1296); `connections` reports bytes and open
  time per socket, and for iOS the time from NetworkStatistics (#649, #1188).
- Certificates: `certs` lists, installs and removes a device's trusted CAs on iOS and Android,
  and the desktop has a Certificates pane (#685, #898).
- Android device controls with the iOS shapes: `processes`, `kill` and `exec` (#414), app files
  (`containers`, `ls`, `read`, `write`, `rm`, `du`, `clear_container`, #413), network shaping,
  state, `connections` and traffic (#416), `settle`, `profile` and `device_types` (#420),
  `audio_state`, `audio_volume` and `audio_mute` (#417), `push`, `notify` and `biometric` (#419),
  `erase`, status bar overrides, contrast, hardware keyboard and memory warning (#418), and typed
  console controls `battery`, `cellular`, `phone_call`, `sms`, `sensor` and `shake` (#160).
  `reset_keychain` is refused with the reason.
- Android memory: the iOS memory tools' counterparts (smaps, `dumpsys meminfo`, `--unreachable`,
  `am dumpheap`), heap dumps kept as artifacts, and retained sizes and dominators from an hprof's
  object graph (#415, #700, #702).
- Boot admission: `admission_check` and a verdict with numbers on `boot`, `boot_many`, `create`
  and `clone`, with refuse and wait modes; a booted device's guest RAM is counted once (#275,
  #341, #1004, #1014, #1016, #1101, #1106). The desktop asks before a boot that is held or backed
  off (#374). `farm_status` and boots that queue in order across processes, with an optional
  ceiling (#207, #798).
- Streaming: `stream_start`, `stream_status`, `stream_stop` and `streams` publish device video over
  WHIP with leases and optional viewer input over a `simee-input` data channel, and
  `simee stream start|status|stop|list|watch` drives them through a running server; the answers
  carry the WHEP URL, and a server that refuses the data channel gets one retry without it
  (#264, #266, #271, #381, #1154). H.264 encodes on Linux through OpenH264 (#263).
- Cameras: `camera_sources`, `camera_link`, `camera_unlink` and `camera_links` link a source (host
  webcam, virtual camera, synthetic source, a video file, or another device's screen as
  `device:`) to an Android camera through the goldfish HAL, or to an iOS app or the whole
  device through an injected shim that gets the IOSurface over Mach. Links persist per device,
  and are reapplied on boot. On Linux: V4L2 capture and video files (#320-#325, #335, #348,
  #357, #375, #391, #679, #680, #682, #1269).
- MCP: Streamable HTTP with auth on by default, TLS through rustls, an OAuth resource server
  with offline JWT access-token checks, `simee mcp install` for client setup, resources and
  subscriptions for devices, screens, logs, processes and preferences, prompts for five
  workflows, and real progress, cancellation and partial results for long calls (#290, #291,
  #293, #295, #297, #338, #392, #434, #785, #1146).
- MCP safety for agents: confirmations, a device and tool policy, an audit log
  (`SIMEE_MCP_AUDIT_DIR` moves it), and a drain on SIGINT and SIGTERM (#294, #388, #462, #928).
- Pairing and links: Apple Watch and iPhone (`link`, `unlink`, `links`, `link_status`, #423); Wear
  OS pairs, including account-free pairing on rooted `google_apis` phones, kept in both AVDs
  and rebuilt on boot (#443-#445, #1230, #1237, #1263); headsets and phones (#535); Android Auto
  through Google's Desktop Head Unit, `car_start` and `car_stop` (#437). `boot {companions}`
  boots linked devices in dependency order (#1190).
- `vision` API, CLI and MCP surface for visionOS, with gaze, pinch and camera (#1134, #1155).
- `tooling_inventory`, `tooling_policy` and `tooling_pin`: the Android SDK and Apple toolchain
  inventory, an update check against the SDK manifests, approved changes only, staged apply and
  rollback, and a dry-run-first cleanup with plan tokens, image compaction and per-device
  deletion (#859-#865, #868, #876, #1006, #1078, #1093, #1157).
- iOS: `screenshot` takes `scale`, `max_size` and JPEG on both platforms (#200). `wait_idle` and
  screenshot caching by seed (#114). Any Unicode text types through the pasteboard, and Android
  `type_text` pastes non-ASCII text (#1120, #1121). Custom device sets (`--set`) so simee boots
  headless while Simulator.app runs (#409). An `automobile` launchd profile (AutoMobile's
  default: wallpaper, widgets and Live Activities off) (#871). Devices export and import as
  portable bundles (#421). The Xcode 27 CarPlay display renders through a 720x480 TVOut and a
  shim (#831, #1024).
- iOS and Android: `rename` a device with validation (#278, #608); `list` says which emulator
  runs each Android device (#833); an adb serial (`emulator-<port>`) resolves to its running AVD
  (#919); `SIMEE_EMU_PORTS` sets the console-port range (#658); Android's `package` is an alias
  of `bundle_id` (#805).
- `emu`: a Hypervisor-free Linux path with KVM on arm64 and x86_64 and a container backend
  (Redroid-style) with its own network namespace (#54, #210, #402, #432, #433, #469); a virtio
  Wi-Fi access point, off by default (#836); `net-segment`, one L2 segment between linked devices
  (#539); packet loss in the NAT for `network_shape {loss_pct}` (#499); a virtio-balloon with
  free page reporting and a `memory` method (#197, #776, #922, #997, #1119, #1168); reference-RIL
  data calls, so API 31-35 have cellular data (#1062); `-prop`, `-debug-boot`,
  `-sensors-on-change` and a host-side capture tap on virtio-snd (#204, #424, #497, #1230);
  XR pointer clicks (#1137); `-gpu metal` shares IOSurfaces instead of reading pixels back
  (#356); an x86 machine model and an `emu-whpx` skeleton for Windows (#247, #1236).
- Windows: the workspace builds for `x86_64-pc-windows-msvc`, the API runs over a named pipe
  only its owner can open and a client refuses a pipe another account owns, SDK and AVD homes
  and `.exe` lookup follow the host's rules, and children stop through the console (#244-#246,
  #644, #687, #1145).
- Desktop: the right sidebar hosts panes (Logs, Network, Camera, Certificates, Tooling,
  Resources) behind an animated tab bar; a data-driven tool registry with reorderable,
  hideable sections, favorites and a command palette (⌘⇧P); a step-by-step New device window;
  per-device jobs; pop any device out into its own window (⌘⇧O); ⌘S slides up a screenshot
  preview you can drag; dev overlays (grid, safe area, snapping ruler, pixel magnifier with
  color picks and WCAG contrast, #190); a versioned settings file for panes, frames and the
  last device; a fuzzy device list with collapsible groups and boot on click; SIGINT and
  SIGTERM quit like ⌘Q; `SIMEE_SET` and `SIMEE_ANDROID_SERIALS` scope the list; a mock editor and
  Run button in the Network pane; and a Duo hinge slider that streams angles (#154, #190, #276,
  #277, #279, #280, #286, #324, #361, #553, #554, #565, #662, #706, #707, #708, #835, #1194,
  #1261).
- Desktop 3D view (Rune's Metal backend, the default): realistic device bodies, XR headsets and
  AI glasses, car head units, TVs on a stand, watch straps, an iPhone beside its CarPlay head
  unit, the Pixel 9 Pro's three lenses, one fold for every foldable, and taps, swipes and drags
  on the drawn screen that reach the device (#193, #1220, #501-#506, #515, #590, #625, #655).
- iPhone Duo: folds like the real device (SpringBoard's timing, laptop and tent postures, the
  angle it ended at), continuous hinge angles through `fold {angle, continuous:true}`, and posture
  boundaries that follow SpringBoard (#880, #883, #887, #897, #952, #1193, #1284).
- `simee-bundle` imports resolve link targets through the bundle (#572).
- Cloud: standard cloud briefs and `simee cloud-environment` setup script (#529).
- The website: simee.dev with a live emu vs SDK emulator demo, light and dark themes, and
  Benchmarks, Debugging and Limitations pages (#333, #343).

### Changed

- **Breaking:** the desktop's default layout is now the rail, with the device list and panes
  in the window (#281, #1266). Three layouts can be tried with `SIMEE_LAYOUT` (#1249).
- **Breaking:** `recording_export` refuses `redact: false`; ask with `reveal`, which a read-only
  MCP client can't do and everyone else confirms (#1069).
- **Breaking:** `defaults_read` and `defaults_write` are deprecated and removed in the next
  release: use `prefs_read` and `prefs_write`. A deprecated method's reply carries a warning
  (#177, #1022, #1028, #1061).
- **Breaking:** a bare `rotate` turns from the device's own orientation, not simee's cache, and
  iOS `screenshot` and every coordinate input are upright in any orientation, the Duo's inner
  screen included (#810, #913, #899, #943, #949, #1173).
- **Breaking:** `camera_link` and `camera_links` resolve a `device:` source by its kind and id:
  bare UDIDs are simulators, a bare name both kinds answer to is refused at open, and
  `android:` links need an exact AVD id (#1269, #1272).
- **Breaking:** `network_flows` carries `proxy_id`, and `seq` begins again when the proxy
  restarts; an MCP feed that restarts announces `_meta.reset`, an aged-out cursor does not (#1296, #1292).
- **Breaking:** Android `-gpu swiftshader` is refused on macOS hosts, and a config's SwiftShader
  falls back to lavapipe with a notice (#397, #400).
- MCP: every `tools/list` stays inside its token budget in the default `core` toolset; a
  confirmation names a CA's subject, SHA-256 and store; `cert_remove` says a prefix is a prefix
  (#610, #614, #885, #898, #917).
- `simee serve`'s performance sampler and host sampling run only while someone reads, so an
  idle server costs nothing (#472, #478, #1248).
- Persistent Android disks sync once when the machine stops, whatever `-disk-cache` says, and
  `emu` drains the logcat spool and exits with `_exit` after dropping the advertisement and display
  socket (#388, #829, #933, #967, #980).
- `emu` rewrites its running-instance advertisement while it runs and launches as `<dir>/emulator/emu`,
  so a cleaned `TemporaryItems` or stock's `-grpc` sweep doesn't hide the device; stock 37's
  advertisements find stock instances (#832, #927, #984, #985).
- Android API 34 guests default to MoltenVK again, and API 35 stays on KosmicKrisp (#412, #495).
- A device's `rotate` reads display 0, answers within 3 s, and says when the guest stayed upright
  (#582, #593, #612).
- An over-long socket path is refused everywhere with the reason, and the desktop falls back to
  a short hashed path in `/tmp` (#725, #1206, #1227).
- The iPhone Duo is iOS's foldable: `form_factors` lists (iOS, foldable) as supported with the
  Duo's reference profile (2853×2007 unfolded, 1398×2034 folded, @3x), its devices and device type
  report `form_factor: foldable`, and `create --form-factor foldable` takes an iPhone Duo. Rotation,
  CarPlay's form factor check and the desktop's edge gestures treat it as the iPhone it is.

### Fixed

- `simee-rtc` on macOS: a WHIP server that replies and then resets the connection (an early
  error, or a request body it didn't read) no longer fails the request with "Invalid argument";
  its reply is read (#345).
- iOS falls back to an installed Xcode when the `xcode-select` Xcode is missing, and the
  not-found hint names the best installed one (#875, #909).
- iOS `prefs` hears in-app `UserDefaults` writes as `cfprefsd` announces them, not at its next flush
  (#235).
- Profile `undo` restores what was there before, in one result shape on every runtime (#878).
- CarPlay: the CarPlay screen renders after `enableCarPlay` follows the StarkConfig, `off`
  kills CarPlayApp without a SIGTERM-timeout report, a refused kill is reported, an iPad is
  refused before any shim, and the iOS 27 shim is injected before the display attaches (#831,
  #1023, #1033, #1083, #1084, #1180).
- iOS: a launch that SpringBoard refuses as being updated (LaunchServicesDataMismatch) says a reboot clears it (#339).
- `type` on iOS types even when `pbinfo` fails and reports every type a restore drops (#1174).
- Android: a CA list or record from an earlier boot never unmounts a store (#888); a quick stop
  keeps `profile`'s package disables (#551); a stock emulator run with `-read-only` is found
  among the host's qemus (#822); an `emulator-<port>` serial resolves (#919).
- `emu`: the balloon serves buffers queued before DRIVER_OK, so guest stats arrive (#914, #921);
  the console token file exists before the port binds (#900); software mode's QEMU dies with
  `emu` (#967); a Metal present gate refuses any GPU when the Mac is a VM (#356).
- Wear OS: failed `pm path` calls surface, the Play services upgrade is waited for before the second
  flag broadcast, and a `google_apis` LicenseChecker stub is not taken for the Play Store (#1230,
  #1282, #1283).
- Desktop: the 3D face is no longer black at first toggle or mid-fold (#896, #954); a hidden
  window drops its frame watch and shows its newest frame when it returns (#205, #567); an iOS
  device turns in the window however it was rotated (#800, #912); a landscape phone's first fit
  holds to the display (#809); a dropped late prefs answer no longer stops the current feed
  (#825); the New device sheet selects its suggested name on focus (#660); every window streams
  its own device's logcat (#656).
- Streams: a lost turn is reported and the turns thread restarts after a panic (#988, #999).
- MCP: a session's request is settled before its reply, a progress can no longer follow its
  call's response, and OAuth key reloads fail closed (#313, #552, #1164).
- Links: a booted member gets its dropped `net-forward` forwards back on the saved host port, a taken
  port reports broken, and a lock timeout keeps the records already unlinked (#535, #1018,
  #1148, #1163).

### Security

- The MCP policy judges what a call really touches: a named device in the call's device set
  (#549), a camera source as `sim-api` resolves it, without the call's platform and by AVD id
  (#1219, #1225, #1247, #1252), `boot {companions}` by device rather than link, with a failed main
  device undoing its companions (#1199, #1208, #1212), and every secret-bearing call through
  `reveals_secrets` (#986).
- `recording_frame` no longer writes host paths over MCP (#1218, #1222), and a camera link saves
  the resolved identity and kind of every `device:` source, so the device the policy approved is
  the one the feed opens, even when an AVD is named after a simulator's UDID (#1264, #1268, #1269,
  #1271, #1272).
- MCP OAuth access tokens must be typed `at+jwt` and key reloads fail closed (#1164); the HTTP
  transport resists slow clients, request smuggling and token-file tricks (#290).
- `network_har`, `network_flows` and `inspect` redact credential headers and secret query values
  by default, and `network_har` is a destructive tool that streams into its file (#852, #963,
  #981, #729, #752).
- Destructive perf-store tools need confirmation and oversized records are refused (#727).

## [0.2.0] - 2026-11-27

### Added

- `simee-host`, a new crate: a `host_health` method reporting load, memory pressure, thermal
  state, power source and the host's power preferences, with an admit/hold/backoff verdict
  (#273); and `devices_usage`, which attributes CPU, memory, I/O and energy to every running
  device and to simee itself (#274).
- `simee-rtc`, a new crate: a WebRTC publisher written in Rust on str0m that sends H.264 over
  WHIP, and feeds PLI and bitrate requests back to the encoder (#264).
- `simee-encode`, a new crate: an H.264 encoder on macOS VideoToolbox that takes device frames
  directly. iOS frames are encoded with no copy, and Android frames are copied once. Encoding is
  paced by the device's own frames, keyframes are sent on request, and output is Annex B (#263;
  there is no Linux encoder yet).
- macOS support matrix: each feature has a minimum macOS version, simee gives a clear error below
  it, and `simee doctor` reports where the host stands (#238).
- Desktop: orbit, pan and zoom the 3D device view, a 1:1 face-on view, saved views, and flip and
  rotate, all eased (#155).

### Changed

- MCP: every tool declares an output schema, returns `structuredContent`, and carries
  annotations taken from sim-api's catalog. Tools are grouped into toolsets: the default `core`
  set serves 22 tools, and `SIMEE_MCP_TOOLSETS=all` restores the full list. `processes`, `logs`,
  `connections` and `devices_usage` take `limit` and `cursor` for paging. Every default the
  schemas advertise now matches what the server does when the key is omitted (#292, #223).
- `emu` no longer refuses to load on macOS versions before 26 (#238).

### Fixed

- `contrast_check`: a card's drop shadow no longer hides failing text inside the card (#233).
- Android: two screenshots of one device taken at the same moment no longer overwrite each
  other's temporary file (#311).

## [0.1.0] - 2026-11-27

The first release: iOS simulator and Android emulator devices from one Rust core, published to
crates.io as `simee` (the CLI), `simee-emu` (the Android emulator) and the `simee-*` library
crates they are built from.

### Added

- `simee`, one CLI, JSON-lines socket API (`simee serve`) and MCP server (`simee mcp`) for both
  platforms: create, boot, shut down and delete devices, install and launch apps, screenshots and
  frame streams, touch, keys, buttons and text input, rotation and form factors (phones, tablets,
  foldables, watches, TVs, cars, XR), network shaping without root, per-device audio capture,
  processes, sockets, app containers and preferences, and memory tools.
- iOS: devices driven through the host's simulator service directly, headless, with no
  Simulator.app window; Xcode 26 and 27.
- Android: `emu`, simee's own emulator on Hypervisor.framework (Apple silicon) that boots
  unmodified SDK system images with the stock board, ports, console and `adb`, provisions images
  without Java (`emu -provision`), and runs on Linux in software mode (QEMU's TCG with emu's
  devices) where there is no KVM.
- A desktop window (Rune) for live, interactive devices of both platforms (built from `desktop/`,
  not published to crates.io).
