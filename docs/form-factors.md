# Form factors

Every device has a platform (`android` or `ios`), a form factor and the sub-platform that pairs
them. The model is `sim_core::form_factor`; `simee form-factors` and the API's `form_factors`
print it. Which iOS and tvOS runtime versions each feature works on: [ios-versions.md](ios-versions.md).

## Support

| Form factor | Android | iOS (Apple) |
| --- | --- | --- |
| `phone` | Android | iOS |
| `tablet` | Android | iPadOS |
| `foldable` | Android | iOS (the iPhone Duo, iOS 27.1 runtimes on) |
| `watch` | Wear OS | watchOS |
| `tv` | Android TV | tvOS |
| `auto` | Android Auto on arm64 Linux | `car_start` refuses: Google ships the Desktop Head Unit for macOS, Linux x64 and Windows only (`emu-sdk` names the hosts that have an archive). A head unit of simee's own can't be shipped: the phone's Android Auto app accepts only certificates chained to Google's root, and the only ones in the open are Google's own with published keys (finding and exit rule: [car-head-unit-arm64.md](research/car-head-unit-arm64.md), #2244). Translating the x86_64 DHU with FEX-Emu or box64 is the owner's fallback and hasn't been tried; the other options, ranked, are in [car-head-unit-options.md](research/car-head-unit-options.md). |
| Android Automotive | CarPlay |
| `vision` | Android XR | visionOS |

Every pair exists. iOS's foldable is the iPhone Duo (the iOS 27.1 and `iOS-27-2-iPhone19-4`
runtimes): `fold` and `display=outer|inner` drive its hinge and its two screens, see
[ios-versions.md](ios-versions.md#iphone-duo). A device type that isn't the form factor asked for
is refused with the reason:

```text
$ simee create x "iPhone 17" "iOS 26.5" --form-factor foldable
Error: device type `iPhone 17` is a phone, not a foldable
```

`auto` means different things on each side, and the labels say which: on Apple it is **CarPlay**,
the car display an iPhone simulator projects onto; on Android it is **Android Automotive OS**, the
OS running on the head unit itself (what the emulator's automotive images are). Android Auto, which
projects from a phone, isn't an emulator image. Linking a car to a phone (Android Auto's head unit,
Automotive over Bluetooth, CarPlay's display) is researched in
[research/car-pairing.md](research/car-pairing.md).

`vision` is a headset on both sides: **visionOS** on Apple, **Android XR** on Android. Google
publishes arm64 Android XR images that run on Apple silicon, from the `google_xr` repository site
(`sys-img/google_xr/sys-img2-*.xml`, listed in the SDK's site list): `google-xr`,
`android-xr-v3-playstore` and `android-xr-preview-playstore` (headsets, the last also XR glasses;
all carry the `android-xr` tag) at API 34, and `ai-glasses` (display glasses) at API 36. All are
developer previews.

## Reference profiles

What a new device of each kind gets unless told otherwise. Real devices report their own screen.

| Kind | Screen (px) | Density | Shape | Fold | Inputs |
| --- | --- | --- | --- | --- | --- |
| Android phone | 720×1280 | 320 dpi | rounded | — | touch, keyboard, buttons |
| Android tablet | 2560×1600 | 320 dpi | rounded | — | touch, keyboard, buttons |
| Android foldable (the Pixel Fold) | 2208×1840 (folded 1080×2092) | 420 dpi | rectangle | hinge at 180°, 0–180° | touch, keyboard, buttons, hinge |
| Android dual-screen (`--device surface_duo`) | 2784×1800 (two 1350×1800 screens, an 84 px hinge) | 401 dpi | rectangle | hinge at 180°, 0–360° | touch, keyboard, buttons, hinge |
| Wear OS watch | 454×454 | 320 dpi | round | — | touch, rotary input, buttons |
| Android TV | 1920×1080 | 320 dpi | rectangle | — | D-pad remote, keyboard |
| Android Automotive | 1024×768 | 160 dpi | rectangle | — | touch, head unit |
| Android XR headset | 2560×2558 (landscape) | 240 dpi | rectangle | — | eye tracking, hand tracking, keyboard |
| Android XR glasses (`ai-glasses` images) | 450×450 (landscape) | 160 dpi | rectangle | — | eye tracking, hand tracking, keyboard |
| iPhone | 1206×2622 | @3x | rounded | — | touch, keyboard, buttons |
| iPad | 1668×2420 | @2x | rounded | — | touch, keyboard, buttons |
| iPhone Duo (iOS foldable) | 2853×2007 unfolded (its inner screen as it lies open; the framebuffer holds it 2007×2853), folded 1398×2034 | @3x | rounded | closed at boot, 0–180° | touch, keyboard, buttons, hinge |
| Apple Watch | 416×496 | @2x | rounded | — | touch, Digital Crown, buttons |
| Apple TV | 1920×1080 | @1x | rectangle | — | Siri Remote, keyboard |
| Apple Vision Pro | 2732×2048 | @2x | rectangle | — | gaze, pinch, keyboard |
| CarPlay | 800×480 (iOS 27: 720×480) | @1x (the surface is 1x pixels) | rectangle | — | touch, head unit |

The Android phone keeps simee's deliberately small default: smaller screens boot markedly faster.
New Wear, TV, Automotive and XR AVDs follow the SDK's own device definitions (`wearos_large_round`,
`tv_1080p`, `automotive_1024p_landscape`, `xr_headset_device`, `ai_glasses_device`, from
`sdklib/.../devices/*.xml` in `platform/tools/base`). They get the `config.ini` keys avdmanager
writes for those devices: `hw.device.name`, the sensors (`hw.accelerometer`, `hw.gyroscope`,
`hw.sensors.*`, with orientation following the gyroscope), `hw.mainKeys`, `hw.dPad`,
`hw.trackBall`, `hw.gps`, `hw.battery`, TV's `hw.screen=no-touch` and the glasses'
`hw.touchpad0`. The sensors decide what the guest's sensors HAL is offered: a TV has no motion
sensors, and an Automotive head unit has only light (plus the uncalibrated variants, which default
on as in stock). Automotive gets the definition's 3686 MB of RAM. `emu -create-avd` and
`-provision -create-avd` shape AVDs from the image the same way `simee create` does.
The Android XR profiles are the SDK's own device definitions (`xr_headset_device`, 4 GiB;
`ai_glasses_device`, 2 GiB; both landscape), and a new XR AVD gets their RAM and
`hw.initialOrientation=landscape` too.
Foldable postures follow the stock emulator's hinge ranges: closed below 30°, half-opened below
150°, opened from 150° to 180°. A dual-screen adds tent (210–330°) and flipped (330–360°).

## How a device's form factor is found

- **iOS**: from the device type identifier (`iPhone-Duo` is a foldable; `iPhone-…`, `iPad-…`,
  `Apple-Watch-…`, `Apple-TV-…`, `Apple-Vision-…`), else the runtime (`watchOS-…`, `tvOS-…`, `xrOS-…`). An unrecognized type has
  no form factor and is labeled by platform only. CarPlay is never inferred: it isn't a device
  type.
- **Android**: from the AVD's `config.ini` and image. The image tag decides XR (`android-xr*`,
  `google-xr`, `ai-glasses`), watch (`android-wear`, `android-wear-signed`, `android-wear-cn`), TV
  (`android-tv`, `google-tv`, and 16 KB page-size variants such as `google-tv-ps16k`) and
  automotive (`android-automotive*`); a hinge sensor
  (`hw.sensor.hinge=yes`) or a `fold` device name makes a foldable; a smallest width of 600 dp or
  more (Android's own threshold) makes a tablet; otherwise a phone. A Wear device name with
  `square` or `rect` gets a rectangular screen, else round.

## Launching each form factor

| Kind | Create | Drive |
| --- | --- | --- |
| iPhone | `simee create P "iPhone 17" "iOS 26.5"` | touch, `button home\|lock\|side\|action` (`side` is `lock`), `type`, `rotate [--orientation …]` |
| iPad | `simee create T "iPad Pro 11-inch (M4)" "iOS 26.5" --form-factor tablet` | as iPhone, plus `swipe --edge bottom\|top`, `pointer X Y [click\|down\|up]` or `pointer X Y --to X2 Y2`, and `stylus X Y [tap\|hover\|down\|move\|up\|leave]` or `stylus X Y --to X2 Y2` (the Apple Pencil, with `--pressure` and `--tilt`) |
| iPhone Duo | `simee create D "iPhone Duo" "iOS 27.1" --form-factor foldable` | as iPhone, plus `fold <fold\|unfold\|half-opened\|angle>` and `--display outer\|inner` on `screen`, `screenshot`, `tap`, `swipe` and `touch` ([iPhone Duo](ios-versions.md#iphone-duo)) |
| CarPlay | a booted iPhone: `simee carplay P on` | `tap\|swipe\|screenshot … --display carplay`; `carplay P off` |
| Apple Watch | `simee create W "Apple Watch Series 10 (46mm)" "watchOS 26.0" --form-factor watch` | touch, `rotary <ticks> [--delta <crown units>]`, `button home` (the crown's press) `\|side\|action`, `watch-gesture double-tap\|wrist-flick` |
| Apple TV | `simee create TV "Apple TV 4K (3rd generation)" "tvOS 26.0" --form-factor tv` | `button select\|menu\|back\|home\|play-pause\|up\|down\|left\|right` (the Siri Remote), `remote-swipe up\|down\|left\|right` (its touch surface) |
| Vision Pro | `simee create V "Apple Vision Pro" "visionOS 26.0" --form-factor vision` | `button home`; touches are ignored: visionOS takes gaze and pinch (#1134), `vision gaze X Y`, `vision pinch X Y [click\|down\|move\|up]` (the screenshot's pixels), `vision look YAW PITCH` (degrees), `vision move DX DY DZ` (meters), `vision recenter`, on visionOS 26.5 and 27.2 (other runtimes are refused until checked there) |
| Android phone | `simee create P --platform android --system-image "system-images;android-36;google_apis;arm64-v8a"` | touch, `button back\|home\|recents`, `type`, `rotate` |
| Android tablet | the same image, `--form-factor tablet` | as phone, plus `stylus X Y [hover\|down\|move\|up\|leave]` or `stylus X Y --to X2 Y2` (a pen; [Tablets](#tablets)) |
| Android foldable | the same image, `--form-factor foldable` (a Pixel Fold) or `--device surface_duo` (a dual-screen) | as phone, plus `fold <fold\|unfold\|closed\|half-opened\|opened\|flipped\|tent\|angle>`; console `fold`, `unfold`, `posture <id>`, `fold status` |
| Wear OS | `--system-image "system-images;android-34;android-wear;arm64-v8a"` | touch, `rotary <ticks>`, `button back\|home\|power` |
| Android TV | `--system-image "system-images;android-34;google-tv;arm64-v8a"` | `button up\|down\|left\|right\|select\|back\|home` |
| Automotive | `--system-image "system-images;android-34-ext9;android-automotive;arm64-v8a"` (API 34 and 35 Automotive images exist only at extension levels; `emu -provision 34 -tag android-automotive` picks `34-ext9`) | touch, `button back\|home`, `vehicle <property> [<value>]` (gear, speed, ignition, ...; unverified, see below) |
| Android XR headset | `--system-image "system-images;android-34;google-xr;arm64-v8a"` (install: `emu -provision 34 -tag google-xr`) | `xr recenter`, `xr rotate X Y Z` (radians), `xr move DX DY DZ` (meters), `xr options day\|night PASSTHROUGH`, `xr input mouse\|hand\|eye`, `xr viewport pan\|zoom\|rotate`, `xr pointer X Y [move\|down\|up\|click]`, `xr hand\|eye X Y [aim\|press]`, `xr gesture right-pinch\|…`, `type` |
| Android XR glasses | `--system-image "system-images;android-36;ai-glasses;arm64-v8a"` | `touchpad X Y [down\|move\|up\|tap]` or `touchpad X Y --to X2 Y2` (the temple touchpad, in its 1542×297 units), the `xr` controls but `xr pointer` (no dual-mode mouse); unverified, see below |

The device type and runtime names above are examples: `simee device-types`, `simee runtimes` and
`emu -list-images -tag <tag>` list what your host has (`-tag android-xr` lists the XR headsets by
the tag they carry; `-provision` takes the tag in the package path, `google-xr`).

`simee xr DEVICE ...` (the API's `xr` method) goes through simee's `xr` console command, which
sends the guest what the stock emulator's XR controls send over the `qemud:xr_service` pipe
(stock only offers them over gRPC: `xr hand` and `xr eye` send what its `streamInputEvent`
`xr_hand_event` and `xr_eye_event` forward, message types 12 and 13), and `xr pointer` drives the virtio dual-mode mouse simee adds
to XR images. `adb emu xr status` says whether the guest's XR service is connected and what it
last answered. The desktop gives XR devices look-left, recenter and look-right buttons.

Checked against the stock emulator on the same `google-xr` API 34 r8 AVD (#1137): the guest logs
every `xr` message as it logs stock's. Neither emulator shows a change for `rotate`'s roll or
for `options` (the guest logs the new environment and passthrough, and the desert home
environment stays the same). This image's XR service predates message types 12 and 13. It
answers `xr hand` and `xr eye`, and stock's `xr_hand_event` and `xr_eye_event`, with "Received
unexpected message type". On this image, select with the pointer instead: `xr pointer X Y click` in mouse mode opens the
app under the pointer. Pan and zoom drags move and scale the home panel.

The guest decides the rest, and emu sends the same mouse events in every input mode (rechecked
on main, #1137):

- `xr input eye` switches (the guest logs "Switching to eye tracking input"), but the guest
  still draws the simulated hands. In eye mode the gaze trails the pointer: a click about 1 s
  after `pointer X Y move` sometimes selects the icon the gaze last rested on, one icon over.
  After a 3 s pause, five of five clicks hit the aimed icon. Mouse mode has no lag.
- In hand mode the button is a right-hand pinch. `xr gesture` poses the hands and selects
  nothing. A pinch after a gesture, or a click that misses the panel, hides the launcher.
- The launcher panel is a system panel. It hides when an app opens or when a click lands outside
  it, and it stays hidden after the app is force-stopped. Neither `recenter`, HOME nor the HOME
  intent shows it again. Stock 37.2.13 behaves the same. `adb shell input keyevent
  KEYCODE_ALL_APPS` toggles it (the guest logs "Opening panel LAUNCHER in front of user").

`--form-factor` on iOS only checks the device type; on Android it also shapes the new AVD (screen
size, a foldable's hinge sensor). An image can't boot another family's form factor:

```text
$ simee create T --platform android --system-image "system-images;android-34;android-wear;arm64-v8a" --form-factor tablet
Error: system image `system-images;android-34;android-wear;arm64-v8a` (tag `android-wear`) boots Wear OS · Watch devices, not tablet
```

## Foldables

On iOS the foldable is the iPhone Duo: two built-in screens, the outer one in use folded and the
inner one unfolded, with no hinge sensor; [ios-versions.md](ios-versions.md#iphone-duo) has how
simee folds it. The rest of this section is Android's.

A new foldable AVD follows a device definition, with the `config.ini` keys avdmanager writes for
it: `--form-factor foldable` is the SDK's Pixel Fold (`pixel_fold`: `hw.sensor.hinge.*`,
`hw.sensor.posture_list`, the posture ranges, `hw.sensor.hinge.areas=1080-0-0-1840` and the
1080×2092 outer screen as `hw.displayRegion.0.1.*`, checked key for key against
`avdmanager create avd -d pixel_fold`), and `--device surface_duo` a dual-screen. The SDK has no
dual-screen definition; that one uses Microsoft's published Surface Duo sizes (two 1350×1800
screens either side of an 84 px hinge, 401 dpi), turns through 360° with stock's five postures,
and shows its left screen when flipped. Both work with the SDK's `emulator` too: the keys are
stock's own.

The console takes stock's `fold` (to the AVD's fold posture,
`hw.sensor.hinge.fold_to_displayRegion.0.1_at_posture`: a Pixel Fold shut, a dual-screen folded
back), `unfold` (flat) and `posture <id>` (1 closed, 2 half-open, 3 open, 4 flipped, 5 tent), with
stock's replies (`KO: Device is not foldable`, `KO: Posture 4 not supported`); `sensor set
hinge-angle0` moves the posture too, and `fold status` (simee) reports the angle, posture, whether
folded, the display size and whether readers see the new layout yet (`view: shown|waiting`).
`simee fold`, the API's `fold` and the desktop's Fold / Half open / Unfold buttons go through
them, and under simee return once the new layout is on screen (up to 5 s, then an error).

What the guest sees, as stock gives it:

- **Pixel Fold images** (`DeviceStateOnBoot`, `DeviceSkinOverlay`) get the device states the
  image ships for the AVD's device (`data/misc/pixel_fold/devicestate/`, sent at boot as
  `androidboot.qemu.device_state`), so the guest follows the hinge sensor itself: `dumpsys
  device_state` goes CLOSED, HALF_OPENED, OPENED with `fold`, `posture 2`, `unfold`. Once booted
  the device's skin overlays are enabled (`com.android.internal.emulation.pixel_fold`, as stock
  does), which give the framework the fold (`config_display_features` `fold-[1104,0,1104,1848]`)
  and the posture of each device state, what Jetpack WindowManager's `FoldingFeature` is built
  from. Folding shows Android's own "Swipe up to continue" over the app, as a real Pixel Fold does.
- **Other foldables** (the dual-screen) get the `device_posture` and `display_features`
  (`hinge-[1350,0,1434,1800]`) global settings on every posture change, as stock's
  `sendPostureToSystem` writes them for Jetpack WindowManager's emulator support.

Folded, the device shows its outer (or one) screen. Stock gives a Pixel Fold that screen as a
second built-in display; simee's board has one display, so a folded device's display is forced to
the folded screen's size (`wm size 1080x2092`, `1350x1800`), which the guest lays out for (an
app's `screenWidthDp` becomes the outer screen's, `adb exec-out screencap` is 1080×2092), and
readers of the scanout see only where the guest draws it: the display socket and `screenshot`
stream 949×1840 for the Pixel Fold (the 1080×2092 screen at the inner screen's height) and
1350×1800 for the dual-screen, and the desktop's view takes that shape. Touches on those frames
(the display socket's, the desktop's) land on the folded screen. Readers see the new region
only once the guest has laid out for it: the old region until its configuration reports the new
size, the last old-layout frame while its display-change transition plays, then the new region
with the guest's turn, so no frame shows the old layout cut to the new region (#3056; measured in
docs/android.md "Fold and unfold frames"). The API's `screen`, `tap`,
`swipe` and `touch` are in the guest's layout instead (1080×2092, uiautomator's bounds): simee
scales their points onto the frames, so a tap at an element's bounds hits it; a screenshot stays
the 949×1840 frame. Unfolding resets the size, and so does stopping emu folded (`kill`, `adb emu
kill`, SIGINT) before the guest goes, so the AVD boots under the stock emulator at its own size; a
size emu couldn't reset (a crash, adb offline) stays recorded in `<avd>/simee/fold-wm-size` and is
reset at the next unfold, stop or simee boot. A `wm size` simee didn't set is left alone.

Checked on simee on 2026-11-26 (API 36 `google_apis` r7 image, Apple silicon host): a Pixel Fold
AVD and a dual-screen AVD each booted, folded, half-opened, unfolded and rotated; Settings opened
unfolded stayed in front through fold and unfold and was re-laid out for each screen; a tap on the
folded frame opened Settings search. The AutoMobile harness passed on both (all but the audio
tools, which reach a stock emulator's gRPC, and `deviceSnapshot`, which simee doesn't support),
and its observe, tap, swipe, launch and button tools passed with each folded. Later the same day:
folded, a `simee tap` at a Settings row's uiautomator bounds opened it, the harness passed folded
(40 of 41 tools, all but `deviceSnapshot`; audio tools not run; [the current score](automobile-tool-matrix.md#harness-score)), and after `adb emu kill` or
SIGINT folded the next boot's `wm size` had no override while a `wm size` set by hand survived a
boot; `simee fold` folded, opened and unfolded a Pixel Fold AVD run by the stock emulator 37.2.13
(its `dumpsys device_state` went CLOSED, OPENED).

## Tablets

What a tablet has under the stock tools and under simee. The Android column for stock is read from
the emulator's sources (`android-qemu2-glue/main.cpp`, `virtio-input-multi-touch.c`,
`multitouch-screen.c`) and the SDK's `pixel_tablet` definition; the touch screen's device codes were
also compared on a running stock emulator (phone, tablet and Wear; `docs/reference/stock-board.md`).

| Feature | Stock | simee |
| --- | --- | --- |
| Android screen, density | `pixel_tablet`: 2560×1600 (landscape is its natural orientation), xhdpi | the same 2560×1600 at 320 dpi (`--form-factor tablet`) |
| Android rotation | `rotate` turns the accelerometer's gravity; its window turns the screen to match, and its gRPC `getScreenshot` and `screenrecord screenshot` turn by the coarse orientation the accelerometer gives (`sensor set acceleration` alone turns them too). Checked on 37.2.13, a 1080×2400 phone: after 1 and 3 `rotate`s both are 2400×1080 and match `adb screencap`; after 2 they are the panel turned 180°, though the guest stays in landscape. Its gRPC touches stay in panel pixels | `screenshot`, the display stream (socket and frame ring) and the desktop show the screen turned as the guest rotated its display, which it logs as it rotates (not as the accelerometer says: with auto-rotate off, a portrait-locked app or a phone turned upside down the guest stays as it was, and so do simee's frames, matching `adb screencap` where stock's gRPC screenshots show the layout sideways), and `tap`, `swipe`, `stylus`, the API's `screen` and the console's `touch` and `pen` are in pixels of that upright screen (uiautomator's bounds), mapped onto the panel exactly in each orientation, a folded foldable's outer screen too. Phones, tablets and foldables only: TVs, cars, watches and XR never turn. Frames are turned once per frame only while turned and only for clients that don't turn them: the desktop asks for them as the panel lies and Rune turns them on the GPU as it draws ([android.md](android.md#performance-notes)) |
| Android stylus | every touch screen takes a pen on its own slot: `ABS_MT_TOOL_TYPE` pen, `MT_TOOL_MAX` with `BTN_TOOL_RUBBER` for the eraser, `BTN_STYLUS` for the barrel button, pressure; sent through gRPC (`PenEvent`). A pen at zero pressure gets no tracking id, so the guest sees no hover (checked with `dumpsys input` on 37.2.13, `docs/reference/stock-board.md`) | the same pen codes and pen slot on every touch screen, as stock has them on phones, tablets and Wear alike (`getevent -p` on both, 2026-11-26); `stylus` (API, CLI) and the console's `pen` send it; the desktop's Stylus button (tablets) makes the pointer a pen that hovers and draws. Checked on a Pixel Tablet-sized API 36 AVD: the guest lists the screen as `TOUCHSCREEN \| STYLUS`, a hovering pen reaches apps as `HOVER_ENTER`/`HOVER_MOVE`/`HOVER_EXIT` with tool type stylus (eraser: `ERASER`), a press with the button as `BUTTON_PRESS` with `BUTTON_STYLUS_PRIMARY`, and fingers stay `FINGER` after the pen; a finger held while the pen lifts stays touching, and so does a pen held while a finger lifts |
| Android mouse / trackpad | google_apis images enable neither `VirtioMouse` nor `VirtioTablet`, so stock gives a tablet no mouse device (a mouse device replaces the touch screen there); the host mouse is a finger | the same: the pointer is a finger, or the pen with the Stylus button |
| Android hardware keyboard | `hw.keyboard=yes` (`qwerty2`) | the same |
| Taskbar, split screen, freeform windows | the guest's own (large-screen launcher; split screen from the taskbar or recents; freeform behind the developer option) | the guest's own, unchanged. Checked on API 36: the 2560×1600 screen is `sw800dp xlrg land`; split screen (WMShell `splitscreen moveToSideStage`) put Settings and Clock side by side at 1270 and 1270 px; with `enable_freeform_support` a freeform Clock window opened at 776×1380 |
| Desktop window | — | a landscape tablet's screen is shown shorter so the window stays within 1440 points (other form factors keep the full-height screen) |
| iPad rotation, keyboard | Simulator.app's Rotate, hardware keyboard | `rotate [--orientation]`, `type`, `key`, `hardware_keyboard`. Checked on an iPad Pro 11-inch (M4), iOS 26.5: Safari turned to landscape and back, taps landed in the turned UI, and typing filled its address bar. Screenshots come back upright in the device's orientation, as `simctl io screenshot`'s do, and taps take the same upright pixels (#913, #943) |
| iPad multitasking gestures | Simulator.app's edge swipes (home, Dock, App Switcher) | `swipe --edge bottom` (fast: home; slow or `--settle`: the app switcher), `--edge top` (Control Center, Notification Center); see [Apple inputs](#apple-inputs-and-carplay) |
| iPad pointer, Apple Pencil | Simulator.app can send the host pointer to the device (I/O › Input); it has no Pencil input | `pointer` (hover, click, drag, both buttons) and `stylus` (the Pencil's taps, strokes and hover, with pressure and tilt); see [Apple inputs](#apple-inputs-and-carplay) |

## Apple inputs and CarPlay

Each Apple form factor gets its own HID messages, the ones Simulator.app sends, through
SimulatorKit's HID client. Its selectors are looked up first, so an Xcode without one fails the
input with `Unavailable`, never a crash. simee writes the messages itself (`sim_core::indigo`): the
same bytes as SimulatorKit's builders (`IndigoHIDMessageFor…`), which Xcode 26.6 and 27.2 agree on
and a test in `sim-coresim` compares with the installed Xcode's. Two things differ from calling the
builders. A new Xcode that changes a builder's arguments breaks nothing here. And the touch builder
drops a move that comes within 16 ms of the last one the process built, whichever device that was
for, so `simee serve` lost part of a swipe whenever it swiped on two simulators at once; no move is
dropped now. To tell a fault of simee's from one of Apple's, `SIMEE_HID_BUILDERS=1` in the
environment of the process that sends the input uses SimulatorKit's builders where there is one.

- **Apple TV**: `button` goes to the Siri Remote's own HID target (select `0x190`, menu `0x191`,
  TV `0x192`, play/pause `0x194`, volume, Siri), released with 0; the arrows are keyboard arrows,
  which the tvOS simulator maps to the remote's D-pad. `remote_swipe` sends a began → moved… →
  ended contact on the touch surface (the focus engine moves only for the whole sequence).
- **Apple Watch**: `rotary` turns the Digital Crown (`IndigoHIDMessageForDigitalCrownEvent`, split
  into steps of at most 200 units; one tick is 10 units, a calibration, or pass `delta`). Home is
  the crown's press; the side and Action (Ultra) buttons are hardware buttons. `watch_gesture`
  sends Double Tap or Wrist Flick (watchOS 11+, Wrist Flick 12+).
- **iPhone and iPad**: `rotate` sends the GSEvent orientation message Simulator.app's Rotate
  Left/Right send, to SpringBoard's `PurpleWorkspacePort`; without `orientation` it turns 90°
  clockwise from the last orientation simee set.
- **iPad**: `swipe --edge` (and `touch`'s `edge`) sets the edge flag Simulator.app sets on a
  drag that starts on the bezel (`IndigoHIDMessageForMouseNSEvent`'s `IndigoHIDEdge`: top 1, left
  2, bottom 3, right 4; SpringBoard logs them as `UIRectEdge` 1, 2, 4, 8). Without it a swipe from
  the edge pixel is an ordinary touch: it scrolls or draws in the app and never goes home. From the
  bottom a fast swipe goes home and a slow one (or `--settle`) opens the app switcher; from the top
  left Notification Center, top right Control Center, top middle the iPadOS 26 menu bar. iPhones
  take the same flag. In the desktop window a drag that starts in the 24 pt band just outside the
  screen (the bezel) is sent the same way, through the API's `touch` with `edge`, so home, the app
  switcher, Notification Center and Control Center open from the window as in Simulator.app;
  on an Android phone, tablet, foldable or watch it is an ordinary touch that starts on the edge
  pixel (gesture navigation's back and home, a watch's dismiss), since Android's edge gestures have
  no flag. TVs, Vision Pro, XR headsets and cars have no bezel. `pointer` creates the guest's mouse service
  (`IndigoHIDMessageToCreateMouseService`, whose message names the service's target) and sends it
  relative motion and button events (event types `0x11` and `0x7a41`, the layout SimulatorKit's
  `IndigoHIDMessageForPointerEventFromHIDEventRef` writes, built by `sim_core::indigo`); iPadOS
  then shows its pointer (in screenshots too), hover effects and Trackpad & Mouse settings. Motion
  is only relative, so the first call homes the pointer against the left and bottom edges (never the top,
  where iPadOS opens Notification or Control Center, nor a corner, which the rounded screen stops
  short) and moves in steps that slow to a stop, halving until the last report is at most 0.08 pt
  (an overrun of 0.04 pt); 10 pt steps with a last report of 0.3 pt were used until #122. iOS 27.2 carries
  the pointer on past a run of reports by half its last report (10 pt steps landed 5–11 pt long,
  median 7.9 pt over 12 targets), and pushes into an edge carry on into the next move; neither
  `HIDMouseAcceleration` (1.0 on both) nor backboardd's pointer acceleration preference changes
  that. Ending each run slowing down and pausing after the push into the bottom edge makes it
  exact on both (median and maximum error 0.0 pt over the same 12 targets on 26.5 and 27.2 with ten
  halving steps, read back by the probe app, 2026-11-26). With the six steps simee uses, 26.5 is
  still exact (0.0 / 0.0 pt) and 27.2 lands within a third of a point (median 0.32 pt, maximum
  0.36 pt over the 12 targets: about 0.1-0.2 pt long in x and 0.2-0.3 pt short in y). Each
  report is 16 ms. A server (`simee serve`) keeps where each call left the pointer, per boot, and
  the next call moves on from there in steps of up to 120 pt (which iPadOS also takes one to one),
  so a later click is a few reports instead of homing again (64 reports and a 400 ms settle for
  the Dock). It homes again after a failed call, a rotation through the API, a call whose reports
  went out more than 16 ms late (a stalled host), a call that ended on an edge or in a corner's
  40 pt square (where the guest may stop the pointer short), and every 100 calls.
  Touches (finger and Pencil, including the desktop window's, which sends no pointer events),
  idle time and relaunching the app don't move the pointer, and with the 0.08 pt last report its
  error doesn't add up: 120 calls to random points after one homing all landed within 0.32 pt on
  iOS 27.2, where 0.3 pt last reports had drifted to 0.78 pt (2026-11-27). Pointer input simee
  doesn't send (Simulator.app's pointer capture, another `simee` process or server driving the
  same device) moves the pointer without the server knowing until it next homes; so does a
  rotation from the desktop window, which turns the device without the API. Timings are in
  `benchmarks.md`. `pointer --to` drags in one call; a button held by `pointer … down`
  keeps the position for the next calls on the same server (`simee serve`) in the same boot. A
  `down` that runs in its own process (no server) is refused, since nothing would release it, as
  are an `up` with nothing held and a `move` or `up` after a failed call lost the held button
  (`click`, `down` or a drag first lets go of both buttons and homes). `stylus` on an iPad sends a touch whose finger is a stylus (the guest's `SimulatorHID` copies
  the transducer type into the `IOHIDEvent`), which apps see as `UITouch.type == .pencil` and
  draw with; one with pressure, tilt or hover comes from a virtual pencil digitizer instead
  ([ipad-pencil.md](research/ipad-pencil.md)). Checked on iPad Pro 13-inch (M5) clones on iOS 26.5 and 27.2 with a probe app that
  logs every touch and hover, and with the AutoMobile harness.
- **CarPlay**: `carplay on` writes the device's StarkConfig (`extended_display.plist`: 800×480 @2x,
  touch), sets the iPhone's TVOut screen to that mode with CarPlay properties (found through the
  framebuffer server's screen adapter; an already-on plain display is turned off first, or the
  guest keeps it as AirPlay), and creates the CarPlay HID service. Touches then go to HID target 1
  and screenshots come from the external framebuffer (`display: "carplay"`). iOS 27 runtimes
  work around an Apple bug, on by default: their TVOut takes 720×480, not 800×480, and their
  CarPlayApp crashes on every connect calling `-[CARSession appearancePreference]`, which their
  CarKit lacks. There `carplay on` attaches at 720×480 and injects a shim into CarPlayApp (the
  device launchd's `DYLD_INSERT_LIBRARIES`; a CarPlayApp running without it is stopped first) that adds the method only
  if the class lacks it; `carplay on` then checks that CarPlayApp is running (a refused kill or a CarPlayApp that never starts is an error); `carplay off` stops CarPlayApp and takes it out ([ios-versions.md](ios-versions.md#carplay-per-xcode-release),
  #831). `create --form-factor auto` on iOS says to do this instead, since CarPlay isn't a device
  type.

## Checked against real images

Each form factor's current SDK image was provisioned with `emu -provision`, given an AVD by
`emu -create-avd`, and compared offline with simee's board: `emu -avd NAME -dry-run` for what
simee would give it, `scripts/inspect-image.py` for what the image expects (its features, the
first-stage fstab and modules in every ramdisk archive, and the vendor partition's input
configuration, keylayouts and HALs). None of this boots the image.

| Image | What matched | What changed in simee |
| --- | --- | --- |
| `android-wear-signed` 36 r1 | fstab slots, modules, `.idc` names (the rotary is a `rotaryEncoder`), every `button` key in `qwerty2.kl` | `-provision` found it (it lives on the `android-wear` site) |
| `android-tv` 34 r3 | fstab slots, modules, `.idc` names, every `button` key in `qwerty.kl`; generic goldfish vendor, no TV-only HAL | no touch device (`hw.screen=no-touch`), no motion sensors; `system.img` 8.1 → 1.4 GB on disk |
| `android-automotive` 34-ext9 r5 | fstab slots, modules; `build.prop` beside the image (car detection); the VHAL opens `pipe:qemud:car`; every `vhal` property and gear/ignition value | `-provision 34` resolves to `34-ext9`; light-only sensors, 3686 MB |
| `google-xr` 34 r7 | fstab slots, modules, `.idc` names; `GuestAngle` and `VirtioDualModeMouse` | the dual-mode mouse follows `VirtioDualModeMouse` |
| `ai-glasses` 36 r6 | fstab slots, modules, `kernel_cmdline.txt` | the touchpad (`virtio_input_multi_touch_touchpad_0`), no dual-mode mouse |

Every fstab mounts system through `androidboot.boot_devices` (slot 27, `a003600`), userdata as
`vdc` and metadata at `a003c00`; every first-stage module list is virtio blk, console, mmio, rng
and vsock (plus PCI, unused). All five enable `VirtioSndCard`; Wear, TV and XR run the goldfish
audio HAL that phones boot without a card on.

## Known gaps

What is modeled and labeled but not (or not verifiably) working end to end:

| Kind | Gap |
| --- | --- |
| CarPlay | Renders on iOS 26.5 (auto-mobile-oss/simee#831; 2026-11-30, Xcode 27.2, iOS 26.5 23F77, iPhone 17): `carplay on` calls `-[SimDevice enableCarPlay:error:]` on the booted device, which starts `com.apple.CarPlayApp`, then sets the TVOut screen's CarPlay mode; the dashboard and wallpaper show at 800×480 and the guest tags the screen as a car display (CADisplay tag 0x20). Both halves are needed: without `enableCarPlay:` the screen is tagged Car but CarPlayApp never starts and the capture is black; without the StarkConfig the screen comes up as AirPlay (tag 0x6) and black. `enableCarPlay:` refuses a shut-down device, and calling it while the device is still booting starts CarPlayApp but leaves the screen black. Touches land (auto-mobile-oss/simee#1024; same host and runtime): taps on the dashboard's Settings and Calendar icons open them, the home button returns to the dashboard, and a drag turns a Settings switch off. The CarPlay HID service takes its display from backboardd's display list once, as it attaches, and the mode's completion handler answers about 10 ms before backboardd adds `PurpleTVOut`; created at once, the service had no display and backboardd dropped its touches ("ignoring digitizer event for display <main> from unsupported service"), so `carplay on` now waits 1 s after setting the mode before creating it. On iOS 27.2 (24B8117) it renders at 720×480 through a workaround for an Apple bug: the guest refuses 800×480 (`Unsupported Mode: 800x480@60hz`) and CarPlayApp crashes on `-[CARSession appearancePreference]` until simee's shim adds it (#831; there a tap on Settings opened it). `simctl io enumerate` labels the TVOut screen `TVOut` and the separate wireless screen `CarPlay`, so a tool that looks for a screen labeled CarPlay (auto-mobile's CarPlay observe, auto-mobile #18729) would find the wireless screen, not the car display. Only touch: the knob, back, home and Siri head-unit inputs aren't sent (auto-mobile #19059 is finding out whether SimulatorKit takes them). Mac check (auto-mobile-oss/simee#440; 2026-12-04, simee 4279b39a, Xcode 27.2, iOS 26.5 23F77, iPhone 17): `carplay on` printed 800×480, `screenshot --display carplay` is an 800×480 PNG of the CarPlay home screen (the TVOut surface is 1 540 096 bytes: 800×480×4, so 1x pixels, not @2x), `tap --display carplay` opened Settings, and `off`, `on`, `off`, `on` all succeeded; `simctl io enumerate` shows the TVOut port with no CarPlay label, so `devices` lists the screen from the phone's own external port (`displays`; `display: "car"` is an alias of `carplay`). No CarPlay-entitled fixture app was installed. The desktop doesn't show the CarPlay screen. |
| Android Auto on arm64 Linux | Google ships no Desktop Head Unit for it (`car_start` fails at provisioning, naming the hosts that have one). Owner decision (2026-12-11, #2244): simee builds its own head unit and explores the other options; it needs a certificate the phone's Android Auto app trusts, which simee doesn't ship, so the user supplies one (`SIMEE_CAR_CERT`, `SIMEE_CAR_KEY`). Built so far: the protocol's framing, handshake, discovery and control channel (`crates/sim-aap`), tested against a fake phone only; no video, input, sensors or audio, and `car_start` doesn't use it yet ([research/car-head-unit-protocol.md](research/car-head-unit-protocol.md)). |
| Wear OS 36 and adb | About one boot in eleven of `android-wear-signed` 36 (x86_64, simee's own board on KVM: 38 of 417 boots, 2026-12-26) ends with adb `offline`, and `adb reconnect offline` doesn't help: the guest's adbd is stopped. adb is off in that image's settings, so Android stops adbd as the boot completes and the image's own script starts it again; sometimes Android stops it once more after that. Only another boot brings adb back. QEMU's board does it too (1 of 60); the stock emulator didn't in 96 slower boots. Setting `adb_enabled` to 1 over adb during the boot doesn't prevent it: it reads 0 again after the boot (auto-mobile-oss/simee#5275). |
| Wear OS pairing | `simee link <phone> <watch>` (`adb-forward`, #445) is tested with a fake adb and fake guests only: the bridge, the companion handshake, the consent screen, the rebuild after an adb server restart and the tombstone at a stopped phone's next boot haven't run on a real phone and Wear OS image pair (Google Play images, API 30+ phone). On a phone with no Play Store, `link` pairs without a companion or an account (#1230: a private GMS Phenotype flag plus a server row in `connectionconfig.db`, as root, the watch dialing in through the bridge; [device-links.md](design/device-links.md#wear-os-through-emu-watch-phone-424-445)). It ran on a device in #424's research (android-36 `google_apis` phone, android-37.0 Wear watch) but simee's own `link` has only run against a fake adb. A Play Store phone without the companion takes the same path through one `emu -debug-boot` (#424: a debug ramdisk with the matching `google_apis` image's userdebug SELinux policy, `adb root` for that boot only, then a normal boot); simee's `link` paired an android-36 Play phone and an android-37.0 watch that way on a device, and the pair reconnected after a normal phone reboot. On the emulator the debug boot changes no attestation result, Play Protect status or check-in (measured: [device-links.md](design/device-links.md#play-store-phones-424)). Risks: the flag and schema are private and a GMS update or a flag sync can undo them, companion-only features such as notification bridging are probably absent, and no app message or RPC round trip has been sent over it yet. |
| Android Automotive | simee serves the vehicle HAL channel (`qemud:car`, driven by `vehicle` / console `car`) and the virtio-snd card the car audio HAL needs, and 34-ext9 boots to its launcher on them, with `rotary` and `vehicle` working ([android.md](android.md#automotive)); EVS and the cluster display aren't modeled. |
| Android TV | `android-tv` 36 boots on simee with the virtio-snd card, as stock gives it (its ranchu audio HAL plays the UI sounds through ALSA card 0, like the phone images; [android.md](android.md#automotive)); the rest of this row is unchecked on a running TV image. Checked offline against `android-tv` 34 r3 (`emu -avd TV34 -dry-run` plus its unpacked ramdisk and vendor partition): the first-stage fstab addresses the board's slots (system at `a003600`, userdata `vdc`, metadata at `a003c00`), its first-stage modules are simee's devices, the vendor partition is the generic goldfish one (no HDMI-CEC or TV-input HAL), the `.idc` files match simee's input names, and every `button` key maps to its Android key in the `qwerty.kl` the guest uses. Its AVDs say `hw.screen=no-touch` like stock's, and simee then attaches no touch device, as stock doesn't; `tap`, `swipe` and console `touch` say so. |
| Android foldable | Folded, a Pixel Fold's outer screen is the inner display forced to 1080×2092 and drawn at 949×1840 on the host (stock: a second 1080×2092 display, as on the device), so host frames of it are scaled by 0.88 and the image's own two-display layout (`display_layout_configuration.xml`, `REAR_DISPLAY_MODE`) isn't used. A dual-screen gets no device states (stock gives other foldables a lid-switch state machine and `wm folded-area` with a lid event; simee forces the size instead), and nothing masks its hinge. Jetpack WindowManager's `FoldingFeature` is configured as stock configures it (the overlays and settings above) but no app has read it on simee yet. The stock emulator itself wasn't run beside it: its behavior is from its binary's strings, the image's files and avdmanager's output. |
| Android XR | The `ai-glasses` 36 image boots on simee (2026-12-01, #435, #1455, #1519): it advertises over Bluetooth, bonds with a phone (`android-37.0` `google_apis` or the canary 16 KB `google_apis_ps16k` phone, which also boots with no emu change) and shows the phone's projected screen; its GPU and codec problems were fixed in #1476, #1506 and #1535 (docs/android.md "Device check (#435, #1455)"). The `google-xr` headset images boot in the smoke table but their XR behavior below isn't exercised. Checked offline against `google-xr` 34 r7: its fstab, modules and input `.idc` names match the board, and its features ask for what simee gives it (`GuestAngle`, `VirtioDualModeMouse`). It enables `VirtioSndCard`, so simee gives it the virtio-snd card as stock does; its ranchu audio HAL, the phones' one, plays through it (booted on phones, Wear and TV, not yet on XR). The room renders in the guest through gfxstream (simee already defaults to ANGLE), but stock's other XR feature flags (`XrModeUI`, `XrHandAndEyePointers`, `VirtioMouse`, `MultiDisplay`, `BluetoothEmulation`) have no simee equivalent yet. The dual-mode mouse matches stock's device (name, ids, event bits, axes); how the guest maps it to its hand ray and gaze pointers, and whether head pose, options, hand and eye events over `xr_service` take effect, is unverified. auto-mobile's `xrHeadsetInput` (auto-mobile #19076) sends hand and eye events over stock's gRPC `streamInputEvent`, which simee doesn't serve yet (its gRPC `EmulatorController` is on the roadmap); `xr hand`/`xr eye` put the same messages on the guest's pipe. The display glasses' temple touchpad (`hw.touchpad0`, 1542×297, which the `ai-glasses` image configures as `virtio_input_multi_touch_touchpad_0`) is attached and driven by `touchpad`, but how the guest's UI reacts to it is unverified. Only images that enable `VirtioDualModeMouse` (the headsets, not the glasses) get the dual-mode mouse, as on stock. The desktop's Android XR view has Interact (a click is the hand's pinch) and Navigate (a drag turns the head, held W A S D walk it, scroll moves forward, `xr move` and `xr rotate` on the console; docs/desktop.md); the guest's response to them is unverified until an XR image is booted. |
| Apple Watch, Apple TV | The crown, gestures, Siri Remote buttons and touch surface use the messages Simulator.app sends (confirmed live by other projects on watchOS/tvOS 26.5 and 27); simee has run the crown press, taps, swipes and the remote's arrows, select and menu on watchOS 27.2 and tvOS 27.0, not the crown's turn, gestures or the touch surface. The crown's units per tick are a calibration. From Xcode 27 the guest can switch input to `dtuhidd` (once `com.apple.coredevice.dtuhidd.active` is set, e.g. by Device Hub), after which legacy HID touches and keys are dropped. simee then sends a watch's touches and crown press and a TV's keys and remote arrows through `dtuhidd`, keeps the remote's other buttons on their own service, and refuses the crown's turn, watch gestures and the touch surface with an error naming `dtuhidd`; `repair_input` brings the legacy path back (the dtuhidd routing measured on watchOS 27.2 and tvOS 27.0, `repair_input` on an iPhone only; [ios-versions.md](ios-versions.md#dtuhidd-input-switch-xcode-27)). |
| Vision Pro | `vision` sends gaze, pinch and the camera with the messages Xcode's visionOS UI plugin sends Simulator.app (checked on visionOS 27.2: a pinch opens an app, a held pinch drags a window, turns compose). The messages aren't public, so a release that changes them breaks it without notice. The head is held by the process that runs the calls, so a CLI call without a server starts from recentered, and a held pinch needs `simee serve` or `simee mcp`. The desktop moves the head with Look around (a drag, W A S D, E and Q, the arrows) or ⌘ and the mouse, and the gaze follows its pointer (docs/desktop.md). auto-mobile can't script visionOS input yet (auto-mobile #19055). |
| iPad stylus (Apple Pencil) | The barrel's double tap and squeeze aren't sent: they come from the Pencil's own accessory, which no HID message models. Pressure, tilt and hover go through simee's own digitizer service in the simulator, checked on iOS 27.2 and refused elsewhere, where only plain touches (no force, upright) work: the simulator's input channel makes every touch with `IOHIDEventCreateDigitizerFingerEvent`, so it carries none of them ([ipad-pencil.md](research/ipad-pencil.md)). The simulator runtimes ship no Notes app, so drawing was checked in a probe app. |
| iPad pointer | Positions are open loop (the guest takes relative motion only): exact on iOS 26.5 and 27.2, but a future release that moves the pointer differently again would put them off without simee noticing (simee doesn't read back where the pointer is). Pointer coordinates assume portrait. `scroll` scrolls through the pointer service as a trackpad does (#1243, iOS 26.5 and 27.2): a phased scroll `IOHIDEvent` sent as SimulatorKit's `IndigoHIDMessageForScrollEventFromHIDEventRef` builds it (a pointer event with the scroll as its child) scrolls what is under the pointer, one point per point of delta and half of one event more (iOS 27.2; `scroll` allows for it, and a busy host can still add a few points); it must rest before it ends or the content flings. An iPhone takes the same message and scrolls nothing, so `scroll` drags there. No other trackpad gestures yet (the guest also takes dock-swipe events). |
| Android rotation | API 29 and 30 aren't followed: their logcat filter goes through `qemu.cmdline` (91 bytes), which emu leaves as the user's, so a rotated guest's frames, `screen` and taps stay as the panel lies while `adb screencap` and uiautomator turn, and the console's `rotation` says `unknown`. On API 31 and later the turn is read from the guest's log, a few milliseconds after the guest relayouts: a tap sent in that window maps with the old turn (read `rotation` until it changes). On API 31 under simee the guest has no touch screen at all (its 5.10 kernel fails to probe `virtio_input_multi_touch_1`, error -12), so taps there were not checked. |
| Android tablet pointer | No mouse or trackpad is attached (stock attaches none to google_apis tablets either); hover and right-click aren't available except as the stylus's hover and barrel button. |
| iOS rotation | Runtimes that report device motion can ignore the orientation event (idb switches to a vendor-defined HID message through `dtuhidd` there); not handled. |
| Every Apple form factor | Needs a Mac with the runtime installed; none could be booted in the environment the combined project was built in. |
