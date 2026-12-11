# Other ways to give Android Auto a head unit (arm64 Linux and anywhere Google ships none)

Issue [#2244](https://github.com/auto-mobile-oss/simee/issues/2244). Companion to
[car-head-unit-arm64.md](car-head-unit-arm64.md), which settles the certificate question for a head
unit of simee's own. Owner decision, 2026-12-11: "simee should build its own head unit and explore
additional options." Another worker builds that head unit's protocol; this page covers the rest.

Written 2026-12-11 from published pages only. **Nothing here was run**: no phone, no KVM, no arm64
host. Every claim is tagged **[read]** (a source says it; cited) or **[reasoned]** (derived from
what was read; not checked). Nothing is measured, so `docs/benchmarks-pending.md` gets no bullet.

Background that every option shares. The DHU is a host program; the phone runs the Android Auto app
and starts a head unit server. The DHU reaches it over USB (Android Open Accessory, `--usb`) or
over `adb forward tcp:5277 tcp:5277` (`--adb`), needs glibc 2.32 or later and `libc++1` and
`libc++abi1` on Linux, and has `--headless`, `screenshot` and a stdin script mode **[read]**
([DHU page](https://developer.android.com/training/cars/testing/dhu)). Its download is Google's;
simee fetches it and never redistributes it (terms read in [car-pairing.md](car-pairing.md)).

## Summary

| # | Option | Works without Google's DHU archive | Cost | License | Needs from the user | Rank |
| --- | --- | --- | --- | --- | --- | --- |
| 1a | x86_64 DHU under FEX-Emu | yes (still Google's binary) | low code, high unknowns | FEX MIT | arm64 Linux, FEX, an x86_64 RootFS, DHU by `-provision` | 2 |
| 1b | x86_64 DHU under box64 | same | low code, high unknowns | box64 MIT | arm64 Linux, box64, host x86_64-compatible libc++ | 3 |
| 2 | aasdk / OpenAuto / Crankshaft as a subprocess | yes | medium; they bring their own UI | GPLv3 | a build, a head unit certificate, the phone's trust | 5 |
| 3 | Wireless transport for simee's own head unit | n/a (a transport) | medium | none (protocol is read from open notes) | phone and host on one Wi-Fi, Bluetooth | 4 |
| 4 | Android Automotive OS image | yes, no certificate | none new | Google's image terms | an `android-automotive` image | 1 for app checks, not for projection |
| 5 | x86_64 DHU in an x86_64 emu guest or container | yes, on any host | high | as 1 | KVM or HVF, a guest with GL and USB or network | 6 |
| 6 | Car App Library test host, Robolectric | yes, no head unit | low | Apache-2.0 (androidx) | the app's own unit tests | 1 for app-level checks |

## 1. The x86_64 DHU under FEX-Emu or box64 on arm64 Linux

**What the tools are.** FEX runs x86 and x86-64 programs on Arm64 Linux, needs ARMv8.0-a or newer
with FEAT_FP and FEAT_CRC32, an x86-64 RootFS (a `FEXRootFSFetcher` downloads one), is MIT-licensed,
and can forward OpenGL and Vulkan calls to the host's libraries through thunks **[read]**
([FEX README](https://github.com/FEX-Emu/FEX),
[library forwarding](https://wiki.fex-emu.com/index.php/Development:Setting_up_Library_Forwarding),
[ThunkLibs](https://github.com/FEX-Emu/FEX/blob/main/ThunkLibs/README.md)). Thunks are built with
`BUILD_THUNKS`; the host libraries go in `/usr/lib/fex-emu/HostThunks/`, the guest ones in
`/usr/share/fex-emu/GuestThunks/`, mapped by a `ThunksDB.json` **[read]**. box64 is MIT-licensed,
runs x86_64 Linux programs on ARM64, RV64 and LoongArch with a dynamic recompiler, "leverages native
system libraries (libc, libm, SDL, OpenGL)" instead of emulating them, and needs 64-bit host
libraries **[read]** ([box64 README](https://github.com/ptitSeb/box64)).

**GL window.** The DHU draws its window with a GL stack the page doesn't name **[read]: the DHU page
lists no GL requirement beyond the host OS**. Under FEX the guest's libGL either runs emulated
on the RootFS's Mesa (software or the RootFS's driver, which has no arm64 GPU access) or goes through
the GL thunk to the host's driver **[reasoned]**. Under box64 the x86_64 program's `libGL` call
lands in the host's native GL **[reasoned from the README's wording]**. Whether the DHU's GL version,
extensions and window system (X11 or Wayland) fit either path is unknown. **Not run.**

**Audio.** The DHU plays the phone's audio and takes microphone input (`mic begin`, `mic play`)
**[read]**. Which audio API it uses is not published, so whether ALSA, PulseAudio or PipeWire
sockets pass through FEX's RootFS or box64's native libs is unknown **[reasoned]**.

**USB and TCP.** TCP (`--adb`) is plain sockets, which both translators pass to the host kernel
**[reasoned]**; simee already runs `adb forward` for it. `--usb` needs the DHU's bundled `libusb`
(x86_64, as the DHU page says it ships beside the binary **[read]**) to open `/dev/bus/usb` through
the translator; usbfs ioctls with 64-bit layouts should pass, but nothing says FEX or box64 test
them **[reasoned]**. Use `--adb`; it needs no USB access from the guest.

**Other dependencies.** glibc 2.32 and `libc++1`/`libc++abi1` for the DHU **[read]**; with FEX they
come from the RootFS (pick one with glibc 2.32 or later), with box64 the host must carry x86_64
builds of them or box64's wrapped set must cover them **[reasoned]**: the harder part of box64.

**Cost.** simee's side is small: detect `FEXInterpreter` or `box64` on `PATH`, prefix the DHU's argv,
say so in the result. The unknown is fidelity. **License:** simee neither bundles nor links either
tool (a subprocess), and the DHU stays Google's download. **From the user:** install FEX or box64,
a RootFS for FEX, and run `emu -provision` for the Linux x64 DHU on an arm64 host (the
`NoArchive` refusal in `crates/emu-sdk/src/dhu.rs` is where an opt-in would hook in).

**First experiment (FEX, the better-documented route).** On an arm64 Linux host with a phone
attached: build FEX with thunks, fetch an Ubuntu 24.04 RootFS (glibc 2.39), unpack the Linux x64
`extras;google;auto` archive by hand, run
`FEXInterpreter ./desktop-head-unit --adb=5277` after `adb forward tcp:5277 tcp:5277`, and record: does
the window open, does `screenshot x.png` produce a picture, does a `tap` reach the phone, does
`mic play` return audio. Repeat with `--headless`, which needs no GL at all and so separates GL
failures from protocol ones. Then repeat with box64.

## 2. aasdk, OpenAuto, Crankshaft and forks built for arm64

**What they are.** aasdk is GPLv3 (copyright 2018 f1x.studio), a C++ Android Auto SDK that lists Boost,
libusb, Protocol Buffers and OpenSSL as dependencies and "SSL encryption" as a feature **[read]**
([aasdk](https://github.com/f1xpl/aasdk)). OpenAuto is GPLv3, depends on aasdk, Boost, Qt, RtAudio and,
on the Pi, Broadcom ilclient and OpenMAX IL; it runs on Linux, Raspberry Pi 3 and Windows, supports a
wireless mode through the phone's head unit server, and says "This software is not certified by
Google Inc." **[read]** ([OpenAuto](https://github.com/f1xpl/openauto)). Crankshaft (opencardev) is
GPLv3, "a turnkey GNU/Linux solution that transforms a Raspberry Pi to an Android Auto head unit",
with an image builder, 734 commits and open issues **[read]**
([Crankshaft](https://github.com/opencardev/crankshaft)). None of the three pages states an arm64
Linux desktop build or its upkeep; Pi 3 and 4 are arm64-capable but that is a hardware fact, not a
tested target **[reasoned]**. Their descriptions were not checked for current release status.

**Certificate.** The phone's app trusts one anchor, the Google Automotive Link root, and open head
units ship a certificate whose private key is published, so "the user supplies one" in practice means
using a leaked or published Google-issued certificate **[read]**
([AARE certificates](https://github.com/prototux/AARE/blob/main/docs/certificates.md)). The same page
gives a leaf expiry of 2026-12-31 for Google's phone-side chain **[read]** (that is the phone's own
certificate, not necessarily the head units'; whether a published head unit certificate expires, and
when, was not found **[unknown]**). simee would not ship one: it would be Google's key material
(see [car-head-unit-arm64.md](car-head-unit-arm64.md)), so the user must supply it, as a path argument.

**Driving one as a subprocess.** Possible only through what each exposes: OpenAuto is a Qt GUI with
no documented control interface **[read: none mentioned]**. simee could run it, show its window
as the DHU's window is shown, and capture frames from the display, but taps and sensors would need
the Qt window or a patch. Because it is GPLv3, linking aasdk into simee's Apache-2.0 crates is
excluded **[reasoned, not legal advice]**; running it as a separate program is a normal use.

**Fit.** Weak. It brings a UI simee can't script, a certificate the user must find, and a GPL
dependency, for a result simee's own head unit would give with control channels simee chooses.
Worth keeping as a reference to read protocol behavior against the other worker's implementation, not
as a run-time dependency.

**First experiment.** Build aasdk and OpenAuto on an arm64 Linux host from source, give them a user-
provided certificate, connect through the phone's developer head unit server over
`adb forward tcp:5277`, and note whether the phone's app accepts the connection at all with a current
Android Auto version. If it doesn't, the row is closed.

## 3. Wireless projection as a transport for simee's own head unit

**How it works.** The head unit registers a Bluetooth RFCOMM service "Android Auto Wireless"
(UUID `4de17a00-52cb-11e6-bdf4-0800200c9a66`, channel 8); the phone pairs and connects; the head
unit sends a `WifiStartRequest` with the IP and port of its TCP server (typically `10.0.0.1:5288`);
the phone answers with a `WifiInfoResponse` (SSID, key, BSSID), joins that Wi-Fi network and opens the
TCP connection; the protocol session, including TLS, runs on that socket **[read]** (summarized by a
search of [open-android-auto's setup notes](https://github.com/mrmees/open-android-auto/blob/main/docs/wireless-bluetooth-setup.md);
the page itself was not fetched). It notes the phone matches SSID and BSSID. Open implementations
exist: aa-proxy-rs (Rust, `bluer`), the Rust crate
[`android-auto`](https://lib.rs/crates/android-auto) with a `wireless` feature, ESP32 firmware that
only does the RFCOMM step, and a BeagleY-AI bridge with BlueZ, hostapd and Python **[read]**.

**What it gives simee.** A transport that needs no USB and no `adb`, so a head unit could run on a
host with no phone cable, and, **[reasoned]**, between a phone *emulator* and a head unit on the same
machine if the emulator's Bluetooth and Wi-Fi reach the host, which simee's current emu doesn't give
a guest (virtual Bluetooth is the open item of [car-pairing.md](car-pairing.md) section 2). The
certificate requirement is the same: wireless changes the transport, not the trust anchor
**[reasoned]**.

**Needs.** A host with a BlueZ-capable adapter that can run an access point (or hand the phone
credentials for a network the host is on); the phone's Wi-Fi radio. Linux-only in practice.
**License:** protocol facts only; no code taken. **Cost:** medium: RFCOMM server, Wi-Fi handoff, and the
same session code the wired head unit uses.

**First experiment.** With a phone and a Linux host with Bluetooth: run aa-proxy-rs or the `android-auto`
crate's example as is, to confirm the handoff works on a current phone, before simee writes any of it.
Record the app version. Then decide whether simee's head unit takes the TCP socket from this handoff
(a `--wireless` option) after the wired path works.

## 4. Android Automotive OS images (no certificate)

**What simee runs.** The `car` form factor is `android-automotive`: 34-ext9 r5 was checked offline only (fstab,
modules, `build.prop`, the VHAL pipe `qemud:car`); simee serves the
vehicle HAL and virtio-snd, but "no car image has been booted on them yet" and EVS, the cluster display
and the rotary controller aren't modeled (`docs/form-factors.md` known gaps and
[android.md](../android.md#automotive)).

**What Google publishes.** Automotive images exist for arm64 and x86_64 at API 28 to 35, with or
without Play Store; the 35-ext15 ones carry Car App Library 1.9 (revision 4 and later)
**[read]** ([emulator page](https://developer.android.com/training/cars/testing/emulator)). They run
car apps (Car App Library apps through the Google Automotive App Host) with no certificate, because
the car is the OS, not a phone's projection target. This **cannot** test Android Auto projection
(the phone app, phone-side behavior of an app's `CarAppService` under the projected host) but does test
the same templates on a different host **[reasoned]**.

**Android Auto receiver on an AAOS image.** Google's page says `user` images of the Pixel Tablet
Android Automotive build (UAA1.250513.001 and later) can act as an Android Auto receiver: open the
Android Auto app on the tablet and pair with the phone by Bluetooth; wired connections are
inconsistent, so wireless is advised; the image needs an allow-list form and is not CTS certified
**[read]** ([AAOS on Pixel Tablet](https://developer.android.com/training/cars/testing/aaos-on-pixel)).
It is a real head unit with Google's own certificate and needs no DHU. It is also a physical device
of one model, not an emulator image; the generic emulator images' page says nothing about a receiver
mode **[read: absent]**. Whether the generic images could do it with simee's virtual Bluetooth, and
whether their Android Auto app is even present, is unknown.

**Cost.** None new for the app-level path; the receiver path needs Bluetooth between a phone and the
car device (the same open item as [car-pairing.md](car-pairing.md) section 2). **From the user:**
an `android-automotive` image; for the receiver mode, a Pixel Tablet with allow-listed access.

**First experiment.** Boot `-provision 34` (Automotive with Google APIs, arm64) on simee, run the
smoke table's checks, and install a Car App Library app to see its templates render: this answers
form-factors' "never booted" gap and costs no new code.

## 5. The x86_64 DHU inside an x86_64 emu guest or a container, on any host

**Idea.** Run a Linux x86_64 guest (a simee Linux VM, or a container image on an x86_64 host) with
the DHU inside and send its window out. **[reasoned throughout]** Why it is worse than 1: simee's
VMM boots Android images, not general Linux distributions with a display server; on arm64 hosts
the guest would be x86_64 under full emulation (no Hypervisor.framework or KVM help), slower than
FEX and box64's user-mode translation. A container on an x86_64 Linux host is cheap, but x86_64 Linux
already has a native DHU, so the only gain is isolation. The phone link (`--adb`) works through TCP
to the host's adb server; `--usb` needs USB passthrough into the guest. On any host a headless DHU
(`--headless`, `screenshot`) in a container is plausible for CI **[reasoned from the DHU page's
options]**.

**First experiment.** Skip until 1 and 4 have an answer. If wanted: a Docker image of Ubuntu 24.04 with
`libc++1`, the DHU archive mounted in, `--headless --adb=host.docker.internal:5277`, and a `screenshot`.

## 6. Everything else

- **Car App Library test host.** `androidx.car.app:app-testing` (1.7.0 stable on the release page,
  with 1.8.0-rc01 and 1.9.0-alpha03 ahead) provides `TestCarContext`, `FakeHost`,
  `SessionController` and `ScreenController`; they drive a `Session` or `Screen` on the JVM with
  Robolectric, and record templates (`getTemplatesReturned()`) **[read]**
  ([releases](https://developer.android.com/jetpack/androidx/releases/car-app),
  [API reference](https://developer.android.com/reference/androidx/car/app/testing/package-summary),
  [guide](https://developer.android.com/training/cars/apps/library/test-library)). The test host has no
  constraint service, so tests use the fallback content-limit table, not a real car's limits
  **[read]** (an OsmAnd PR note found by search). It needs no phone, no head unit and no certificate,
  and runs on any host. It does **not** show pixels, driving restrictions as Android Auto applies them,
  or the host's behavior **[reasoned]**. It is the app author's tool: simee can't drive it, but a
  `car_check` could report whether the app under test declares a `CarAppService` (a manifest check)
  and point to this library for the rest **[reasoned]**.
- **Distant Display and OEM emulators.** The emulator page lists Automotive Distant Display images (API
  32, 33) and OEM images from GM, Honda, Mazda, Polestar, Renault Group and Volvo **[read]**; they are
  Automotive variants, so they follow option 4. Distant Display is the closest the emulator gets to a
  projected screen.
- **Firebase Test Lab for real Automotive hardware** **[read]** (the testing index page): needs an
  account and is outside simee's local scope.
- **Open head unit projects with a Rust or Python core** (aa-proxy-rs, the `android-auto` crate,
  headunit-revived): useful as protocol references for the other worker's code; their licenses
  were not read and must be checked before any code is taken **[unknown]**.

## Ranked recommendation

1. **Car App Library testing + AAOS images (options 6 and 4)** for what most users actually need:
   app-level checks with no head unit. Cost: documentation now, one boot test of `-provision 34`.
   First experiment: boot the Automotive image and render a Car App Library app.
2. **FEX-Emu with the Linux x64 DHU (option 1a)** as the opt-in for real Android Auto projection on
   arm64 Linux until simee's own head unit exists. First experiment: the `--headless` then windowed
   FEX run above, which costs an afternoon and gives a yes or no on GL, audio and `--adb`.
3. **box64 (1b)** only if FEX fails: it's the simpler install but needs x86_64 libc++ for the DHU.
4. **Wireless handoff (3)** once simee's own head unit speaks the wired transport; first experiment is
   running aa-proxy-rs unmodified against a current phone.
5. **aasdk / OpenAuto (2)** as a protocol reference, not a dependency: GPLv3, a certificate the user
   must find, no control interface.
6. **x86_64 guest or container (5)**: only for headless CI on hosts that lack a native DHU.

What this changes in the issue's recommendation: option 3 (refuse with the reason) stays right for
`car_start` today, and the opt-in translation is still the only route to Google's own DHU on arm64.
Run experiment 1 before building the opt-in: if the DHU's window and `--adb` work under FEX, the code
is a few lines in `crates/emu-sdk`; if not, the other two top options still serve app authors.
