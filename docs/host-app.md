# host_app: an app's screen with no emulator (experimental)

This page is about Android up to [iOS apps](#ios-apps), which are at the end.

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

The method is `host_app` (`simee call host_app '{...}'`, and an MCP tool, a task there). It takes an APK or [an iOS app](#ios-apps) and
names no device. It has a native path only: the stock path, the same steps on a booted device, doesn't exist yet (#5583).

## What it needs

An Apple silicon Mac or Linux x86_64, with the runtime, layoutlib and system image that
[host_test](host-test.md)'s `framework` takes; `--install` fetches the first two, checked against their pins. The
first run also builds a small C library, which needs a C compiler (`xcode-select --install`, or gcc or clang).

## Bundles

Many apps come as a base APK with splits. `host_app` takes an `.apkm`, an `.xapk`, an `.apks` or a directory with the
APKs in it, and uses the base, every feature, and the splits for arm64, English and the density nearest to the
screen's 420 dpi. It unpacks them once and keeps the last few. Parts of different apps or versions are refused.

## The sandbox

The app's code is confined before it starts. It can write only in its run's own folder, which is gone afterwards, and
read that, the runtime, its APK and macOS's own system files. It has no network, can't start or signal another program,
and gets none of your shell's environment. The answer has `sandboxed: true`.

- **When the sandbox can't be set up, the app isn't run.** `--no-sandbox` (`sandbox: false`) runs it as you, with your
  files and network. Use that only for an app of your own.
- On a Mac it is `sandbox-exec`, tried before each run. Apple marks that program as deprecated and still ships it (seen in
  macOS 27.3.1).
- **`host_app` hasn't been tested on a Mac with System Integrity Protection on**, which is how macOS ships. The runs so far
  were on Macs with it off.
- **Linux has no sandbox yet** (#5814), so a run there needs `--no-sandbox`.
- An app can still see whether a file exists anywhere on the Mac, and use as much processor time and memory as it likes until
  `--timeout-s`.

## Native libraries

On an Apple silicon Mac, `host_app` loads the APK's own `lib/arm64-v8a` libraries (#5573): `System.loadLibrary`, the
libraries they need, JNI, C++ exceptions, thread-local variables and `dlopen` work as on Android. The code runs as it is, in
the same confined process, with Android's C library answered by the Mac's.

- **A function simee has no answer for ends the run**, and `error` names it and the library. It is never a stand-in that
  returns 0. Functions are added as apps need them.
- Of Android's own libraries, the C, math, dynamic linking and log ones have functions so far. Graphics, media, zlib and the
  NDK's bitmap, asset and window functions have none yet.
- An APK without arm64 libraries, and any APK on Linux, runs without them. They are listed as `library`.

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
  `outside`). It is never refused.
- Other apps don't exist: a share sheet or a browser is listed as `outside` and nothing opens.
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
  stayed on a splash screen or a message. A known gap is `WebView` (#5775).

## What works on a Mac and on Linux

Linux's cells are from a pass on x86_64 (Android 15, the Playground that CI built on main) on 2026-12-28, the Mac's from runs on
Apple silicon (Android 16 runtime) the same day. An empty cell means there is no result to give.

| Feature | Mac | Linux | Issue |
|---|---|---|---|
| Playground, 18 steps (`e2e_host_app`, all six tests, no skip) | passes, in the sandbox | passes | |
| Playground walked by hand, 15 screens, 33 steps | | passes; text, fonts and icons drew, but three tab labels break inside a word | #5816 |
| `host_test` end to end (`e2e_host_test`, ten tests) | | passes after a filter fix; one needs Bazel | |
| `emu-hostart`'s tests with `--run-ignored all` | pass | 55 pass | |
| Sandbox | `sandbox-exec`, on unless `--no-sandbox`; not tested with System Integrity Protection on | none: `--no-sandbox` | #5814 |
| `prototype` with `device: host-art` (`e2e_prototype_host_art`) | passes | refused: no sandbox, and the test is compiled for a Mac only | #5814 |
| A stamped spec, layout and text, in `host_app --no-sandbox` | | runs, `observe` reads its texts | |
| The APK's native libraries | load, with simee's own loader | listed as `library`, not loaded | #5573 |
| Shaders, glass, video in a prototype | effects draw; video not checked | not tried | #5702 |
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
hands it the GPU.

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

The app, the runtime's shader compiler and the process that serves the GPU are each confined, and there is no switch for it: `--no-sandbox` is
refused. The app reads and writes only its run's folder, which is its home and is gone afterwards. It has no network unless you give
`--network`, and it can't start or signal another program.

### What doesn't work on iOS

- Web views, the on-screen keyboard, share sheets, document and photo pickers, notifications, Face ID and StoreKit need processes that
  aren't there. They answer "not available here" and are listed in `stood_in` as `outside`. `text` types straight into the field.
- HTTPS fails even with `--network` (`NSURLErrorDomain` -1202), since the process that checks certificates isn't there. Plain HTTP
  works, tried with a server on 127.0.0.1. An app that keeps `App Transport Security` on refuses plain HTTP itself.
- One screen: light theme, portrait, one window.
- No stock path yet (#5583): do the same steps on a booted simulator with `launch`, `tap` and `observe`.
- An `.ipa`, an App Store app or a build for a device is refused.
