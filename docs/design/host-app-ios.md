# host_app for iOS apps (experimental)

`host_app` starts an Android app's screen with no emulator ([host-app.md](../host-app.md)). This extends it to iOS: an app
built for the simulator runs as one process on an Apple silicon Mac, on the installed runtime's own libraries, with no
simulator booted. It is for many small UI and screenshot tests of your own apps beside the simulator, not instead of it.
What it rests on, with the measurements: [research/ios-host-app.md](../research/ios-host-app.md).

## The method

The same `host_app`, with `app` (a `.app` directory) in place of `apk`. One call is one run: it starts the app, does `steps`,
answers and ends the process. Calls side by side are separate processes.

| Parameter | For an iOS app |
| --- | --- |
| `app` | the `.app`, built for the simulator. A device build, an `.ipa` or an app for another platform is refused |
| `steps` | as on Android: `observe`, `screenshot [PATH]`, `tap`, `hold`, `swipe`, `text`. X,Y are the screenshot's pixels, as in `tap` and `observe` on a simulator. `back` is refused: iOS has no such button |
| `runtime` | the iOS version, such as `26.5` (default: the newest installed one that is on the list below) |
| `force` | run on a version that isn't on the list |
| `network` | the app may use the network (default: no; yes with `sandbox: false`) |
| `dns` | the run's own names, on a network: `{hosts?, servers?}`, as on Android. `native/dns.c`, injected into the app, answers them |
| `sandbox` | `false` runs the run's processes unconfined, as this user |
| `timeout_s` | as on Android |

`activity`, `strict`, `install` and `system_image` are Android's, and an iOS call that gives one is refused. The answer
has Android's shape, with `platform`, `bundle_id`, `pid` and `sandboxed`. `exact` is always false. A feature that needs another
process is listed in `stood_in` as `outside`, with the words "not available here".

There is a native path only, as on Android; the stock one, the same steps on a booted simulator, joins #5583.

## Parts

- **`sim-core`, pure and tested:** the steps, the list of iOS versions that work (one table: 27.2 build 24B8117 and 26.5 build
  23F77), the checks of the app (`Info.plist`, the Mach-O platform and architecture), the sandbox profile's text, and the results file.
- **`crates/sim-hostapp`, new, safe Rust:** finds the runtime and its library cache, builds the native half, starts and ends
  the process. `emu-hostart`'s `supervise` already gives a process group, a recorded PID, a deadline and a cancel; it moves
  to a place both can use.
- **The native half, C and Objective-C in that crate:** the launcher and the libraries put into the app, from the research
  sources. As with `host_app`'s C library and the network shaper, simee carries the source and the user's Xcode builds it once. So a
  release holds no binary of it and no Apple file, and `unsafe` needs no new entry in `repo-rules.toml`.

**Private names.** One table in the native half lists each class, method and function it uses. The library looks them all up before it
changes anything, and a missing one ends the run as `Error::Unavailable` with the name. An iOS version that isn't
on the list is refused before a process starts, unless `force`.

## The sandbox

On unless the caller says `sandbox: false`; `force` is about the iOS version alone. The launcher is told by its MODE argument
(`sim_core::host_app_ios::launch_mode`), not by anything in the app or the environment: `open` confines nothing, `offline` only takes the
network away. Everything below is about a sandboxed run. A run is three confined
programs, four with the network, each with a profile of its own (`sim_core::host_app_ios::profiles`):

| Program | What it may do |
| --- | --- |
| The app | as with Android's `host_app`: read and write its run's folder, read the runtime, its own `.app` and the system's files. No network unless asked for, no starting a program, no signals |
| The shader compiler, the runtime's `MTLCompilerService` | the same, with a folder of its own for temporary files and no network |
| With the network only: the runtime's `trustd` | read the runtime, the app, the device type and a home of its own; ask which process a question comes from; the network, for revocation checks |
| The launcher, which serves the GPU to the app through macOS's `MTLSimImplementation`, as CoreSimulator does | the GPU, its own shader cache, one file saying how the run ended, and signals to its own children |

The simulator's Security asks for a certificate check by the name `com.apple.securityd`, and also `com.apple.trustd`: the library put into
the app gives it `trustd`'s port for both, and the launcher has no other keychain to offer. What `trustd` trusts and how it checks are the
runtime's alone; `revoked.badssl.com` is accepted here and by a booted iOS 27.2 simulator alike (checked 2026-12-30).

The launcher runs each program through itself: that process confines itself, tries to read and write a file outside, 127.0.0.1, starting a
program and signaling its parent, and becomes the program only if all five were stopped. The app starts suspended, and runs only once the
launcher has confined itself too. If any of it fails, nothing of the app runs.

None of them can leave the run's process group, which is how a run is ended; the app is also ended by its own PID and start time. The launcher
watches the process that started it and ends the run when that is gone. simee keeps a record of each run, so the next one removes the folder a killed
simee left.

The launcher's source has no switch for a test: the tests that need one without a sandbox change a copy of its text. Xcode's compiler gets none of
simee's environment, and is always the one of macOS's own `xcrun`.

**What no profile stops [verified]**, on macOS 27.3.1 with SIP off: the app can read the start commands and the environment of the user's other
programs. Every rule we tried left it so. Without a network, the default, the app can't send them out. The owner decided to say so plainly and to
ship it as experimental: [host-app.md](../host-app.md) says it for iOS and for Android's `host_app` on a Mac, where it is the same.

The profiles hold back a mistake or a curious library, not a determined attacker: the app has the GPU driver and the
launcher's Metal service to attack. So only your own apps.

Tried on 2026-12-28 with a changed copy of the research launcher **[verified]**, on macOS 27.3.1 with System Integrity Protection off:

- The Playground, on 27.2 and on 26.5, ran under the profile: a tap, typed text, the accessibility tree and a picture.
- Reading and writing a file outside, connecting to 127.0.0.1, starting a program and signaling the launcher were each refused.
  Without the profile each one worked.

Then with the launcher that `host_app` uses and all three confined **[verified]**, same Mac and day: Playground screens on both versions were
pixel for pixel those of a run with the GPU service open. The checks are tests in `crates/sim-hostapp/src/run_tests.rs`, each also
with a launcher that was changed to confine nothing, where each one works.

## System Integrity Protection

This is **untested with SIP on** until someone runs it there, and the docs and `help` say so. What each step should need:

| Step | With SIP on |
| --- | --- |
| Libraries put in with `DYLD_INSERT_LIBRARIES` | [Apple](https://developer.apple.com/library/archive/documentation/Security/Conceptual/System_Integrity_Protection_Guide/RuntimeProtections/RuntimeProtections.html): purged for protected processes. The app and the launcher are ad hoc signed, without the hardened runtime, so they aren't protected **[inferred]** |
| No bootstrap port, and the GPU's ports handed over at the start | the same page: a protected program resets its children's special ports. `sandbox-exec` and `env` are protected, so they are left out: the launcher calls `sandbox_init` itself |
| Signing and entitlements | none are added; the app runs as Xcode signed it |
| Apple's files | only read |

## What stays out of the first version

Web views, the on-screen keyboard, share sheets, pickers, notifications, biometrics and StoreKit answer "not available here". `host_test` for XCTest, a second
window, rotation, other screen sizes, Intel Macs and tvOS are later work. The README gets nothing until memory
and time are measured on a quiet Mac.

## Tests

Unit tests need no runtime: the pure parts, and the crate over a fake launcher, as `emu-hostart` does with a fake
`dalvikvm64`. An ignored end-to-end test walks the Playground's 26 screens on 27.2 and 26.5 and compares elements and pictures with a simulator.

## Order

1. The pure parts in `sim-core`.
2. The crate and its native half.
3. The method, the CLI, `help`, the MCP task and [host-app.md](../host-app.md).
4. The end-to-end test.

Then **an app that stays running between calls** (#5838), for both platforms: [host-app.md](../host-app.md#runs-that-stay). The app
reads its steps from a pipe that simee holds (`native/kept.m`), in the sandbox of a single run.
