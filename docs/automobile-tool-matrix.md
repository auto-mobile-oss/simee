# auto-mobile tool matrix on a simee-booted device

## Harness score

The one place the AutoMobile harness score is kept: README, [android.md](android.md),
[comparison.md](comparison.md) and [form-factors.md](form-factors.md) link here. Run on 2026-12-23 with
AutoMobile 0.0.97 from source (commit 963ff67910) on an Apple silicon Mac:

| | Android | iOS |
| --- | --- | --- |
| Device | phone AVD, API 36 `google_apis` arm64-v8a (BE2A.250530.026.F3), simee's emu | iPhone 17, iOS 27.2 (24B8117), booted by simee |
| Command | `scripts/automobile-harness-android.sh <serial>` | `scripts/automobile-harness.sh <udid>` |
| **Gate off** | **44 of 45 calls pass** | **51 of 52 calls pass** |
| **Gate on** (`--gate`) | **0 of 45: none ran** | **0 of 52: none ran** |
| Behind the gate, `--gate-record`: calls that succeeded but used adb or an Apple tool | 40 | 38 |
| ... that made none themselves, on a session acquired through them | 4 | 13 |
| **simee, called directly**, no AutoMobile: distinct calls whose effect was read back ([below](#simee-called-directly)) | **40 of 40** | **45 of 46** |

A row in the harness's list is one call; a tool can have several. The last row counts each distinct call once.

**With the gate off**, two calls failed:

- Android `deviceSnapshot`: a VM snapshot, which emu doesn't have
  ([#173](https://github.com/auto-mobile-oss/simee/issues/173)).
- iOS `homeScreen` right after `recentApps`: "Home press did not bring SpringBoard to the foreground".
  It failed in 5 of 6 tries on the simee-booted device that day, and in 1 of 2 on the same device
  booted with `xcrun simctl boot`, so it doesn't take simee to fail. AutoMobile's runner stays busy for about
  17 s afterwards and refuses the next calls, which is why the pair is last in the list.

**With the gate on**, AutoMobile can't acquire a device on either platform, so no tool runs:
`getAndroid` stops at `adb devices -l` and `getApple` at `xcrun simctl list devices --json`. The gate
(`scripts/automobile-gate.sh`, [#2489](https://github.com/auto-mobile-oss/simee/issues/2489)) refuses
adb, simctl, devicectl, xctrace and xcodebuild's test actions to AutoMobile's process; simee's own
stock path keeps them. simee's nine method steps on Android, which call simee directly, all pass
under it. They don't count as AutoMobile tools.

**What has no route to simee today is every call.** AutoMobile's source at that commit never mentions
simee, and it has no setting that replaces its adb, simctl or CtrlProxy client. Four things are left:

1. Device discovery and acquisition go through `adb devices` and `simctl list`. simee's `devices`
   covers both, and `device_lease` or `session_open` the ownership.
2. CtrlProxy is always installed and started by AutoMobile (`adb` install and `adb forward` on Android,
   `xcodebuild test-without-building` on iOS). No setting stops it. simee runs its own CtrlProxy
   (`ctrlproxy`), which AutoMobile can't be pointed at.
3. The CLI always goes through AutoMobile's daemon, so the gate records the daemon as an escape too.
   AutoMobile's MCP server can run without one (`--direct`); the harness doesn't use it, and it was not tried.
4. Each tool then makes its own calls, below. AutoMobile's daemon also polls in the background with no
   tool running (`adb devices`, `adb forward --list`, `adb emu avd name`, `simctl list`), for both
   platforms whichever one is held.

In the tables, "Calls it made itself" is from the `--gate-record` run and leaves out that polling; "none"
means the call went through AutoMobile's CtrlProxy or the emulator's console port, or made only a call
the polling makes too. "simee, called directly" is from the run below, and "simee method" the method that run called.

### simee, called directly

`scripts/automobile-direct.py <serial or udid>` makes the same calls with no AutoMobile
([#4749](https://github.com/auto-mobile-oss/simee/issues/4749)): each row is the simee method that does the
job, called with `backend: native`, and then its effect read back by something that isn't simee (the real adb
or simctl, what a page saw in the device's browser, the text in a simctl screenshot, ffprobe, the captured
WAV). It runs simee's own server under the gate (`scripts/automobile-gate.sh run --simee`), so a row in which
simee starts adb or an Apple tool fails whatever it did. Only a row that is read back passes. On 2026-12-23,
on the same AVD type and simulator type as above:

| | Android | iOS |
| --- | --- | --- |
| Pass | 40 of 40 | 45 of 46 (the two clipboard rows from a later run of those rows alone, the same day; the keyboard row failed in the full run, on a simulator made that day: no keyboard drawn within 5 s. It passed in both reruns) |
| Fail | 0 | 0 |
| Not read back | 0 | 1: a Face ID match, which nothing on a fresh simulator asks for |
| Time | under 1 minute | about 2 and a half minutes, most of it Settings and Safari starting |

On other Android versions, the same rows on 2026-12-25 (M3 Max, Google APIs phone images):

| | API 30 | API 35 |
| --- | --- | --- |
| Pass | 40 of 40, in 2 of 2 runs | 40 of 40, in 2 of 2 runs |
| Time | about 1 minute | about 1 minute |

One tool call of simee's server isn't counted: it lists the installed simulator runtimes in the background
(`simctl runtime list`) for its storage figures, whichever device is in use. A pass says that simee does the
job of the call as the harness makes it, not that every option of AutoMobile's tool has a counterpart.

### Android, API 36

| Tool | Gate off | Gate on | Calls it made itself | simee, called directly | simee method |
| --- | --- | --- | --- | --- | --- |
| `observe` | pass (2 calls) | not run | `dumpsys activity`, `dumpsys window`, `dumpsys SurfaceFlinger`, `content call` and 6 more | pass | `observe` |
| `listDevices` | pass | not run | `devicectl list devices`, `dumpsys display`, `dumpsys SurfaceFlinger`, `cmd device_state` | pass | `devices` |
| `pressButton --button home` | pass (3 calls) | not run | `dumpsys activity`, `dumpsys window`, `getprop`, `screencap` and 7 more | pass | `button` |
| `swipeOn --direction up` | pass (3 calls) | not run | `dumpsys activity`, `dumpsys window`, `dumpsys gfxinfo`, `screencap` and 5 more | pass | `swipe` (`direction`) |
| `tapAt --x 540 --y 1200` | pass | not run | `dumpsys activity`, `dumpsys window`, `dumpsys gfxinfo` | pass | `tap` |
| `launchApp --appId com.android.settings` | pass | not run | `dumpsys activity`, `dumpsys gfxinfo`, `date`, `dumpsys window` and 8 more | pass | `launch` |
| `rotate --orientation landscape --lockOrientation true` | pass | not run | `dumpsys window`, `dumpsys activity`, `settings put`, `cmd device_state` and 5 more | pass | `rotate` |
| `rotate --orientation portrait` | pass | not run | `dumpsys window`, `dumpsys activity`, `settings put`, `screencap` and 3 more | pass | `rotate` |
| `pressButton --button back` | pass | not run | `dumpsys activity`, `dumpsys window`, `dumpsys gfxinfo`, `screencap` and 2 more | pass | `button` |
| `recentApps` | pass | not run | `dumpsys activity`, `dumpsys window`, `screencap`, `dumpsys SurfaceFlinger` and 5 more | pass | `button` (`recents`) |
| `homeScreen` | pass | not run | `dumpsys activity`, `dumpsys window`, `getprop`, `screencap` and 3 more | pass | `button` (`home`) |
| `listApps` | pass | not run | `getprop`, `pm has-feature`, `dumpsys user`, `dumpsys display` and 3 more | pass | `apps` |
| `getDeviceState` | pass | not run | `sh` | pass | `info` |
| `setSensor --sensor light --value [123]` | pass | not run | `adb emu sensor` | pass | `sensor` |
| `setSensor --sensor acceleration --value [0,9.8,0]` | pass | not run | `adb emu sensor` | pass | `sensor` |
| `setSensor --sensor light --reset true` | pass | not run | `adb emu sensor` | pass | `sensor` (`reset`) |
| `shake --duration 500` | pass | not run | `dumpsys window`, `dumpsys activity`, `adb emu sensor`, `getprop` and 1 more | pass | `shake` |
| `clipboard --action copy --text simee` | pass | not run | none | pass | `clipboard_set` |
| `biometricAuth --action match --modality fingerprint` | pass | not run | `dumpsys window`, `dumpsys activity`, `adb emu finger`, `settings get` and 7 more | pass | `biometric` |
| `sendSms --phoneNumber 5551234 --message hello` | pass | not run | none | pass | `sms` |
| `phoneCall --action call --phoneNumber 5551234` | pass | not run | none | pass | `phone_call` |
| `phoneCall --action cancel --phoneNumber 5551234` | pass | not run | none | pass | `phone_call` |
| `statusBar --action get` | pass | not run | `settings get` | pass | `status_bar` (`read`) |
| `wakeAndUnlock` | pass | not run | `simctl io`, `dumpsys window`, `dumpsys power` | pass | `wake_and_unlock` |
| `setDeviceState --location {"mode":"static","latitude":37.422,"longitude":-122.084}` | pass | not run | none | pass | `location` |
| `setDeviceState --networkCondition {"profile":"3g"}` | pass | not run | `adb emu network`, `svc wifi`, `adb emu gsm` | pass | `network_shape` |
| `setDeviceState --networkCondition {"reset":true}` | pass | not run | `adb emu network`, `svc wifi`, `adb emu gsm` | pass | `network_clear` |
| `displayConfig --theme dark` | pass | not run | `cmd uimode`, `wm density`, `settings get` | pass | `appearance` |
| `displayConfig --theme light` | pass | not run | `cmd uimode`, `wm density`, `settings get` | pass | `appearance` |
| `getLogs --since sessionStart --minPriority E` | pass | not run | `adb version`, `logcat` | pass | `logs` |
| `systemTray --action open` | pass | not run | `dumpsys activity`, `dumpsys window`, `screencap`, `dumpsys SurfaceFlinger` and 7 more | pass | `global_action` (`notifications`) |
| `systemTray --action close` | pass | not run | `dumpsys activity`, `dumpsys window`, `date`, `screencap` and 4 more | pass | `global_action` (`back`) |
| `openLink --url https://example.com` | pass | not run | `dumpsys activity`, `dumpsys window`, `sh`, `screencap` and 6 more | pass | `open_url` |
| `multiTouch --action tap --x 540 --y 1200` | pass | not run | `dumpsys activity`, `dumpsys window`, `settings get`, `dumpsys gfxinfo` | pass | `multi_touch` |
| `pinchOn --direction in` | pass | not run | `dumpsys activity`, `dumpsys window`, `dumpsys gfxinfo` | pass | `pinch` |
| `videoRecording --action start` | pass | not run | `trap` | pass | `record_start` |
| `videoRecording --action stop` | pass | not run | `stat`, `cat`, `rm`, `kill` and 1 more | pass | `record_stop` |
| `captureAudio --seconds 1` | pass | not run | none | pass | `audio_capture_start`, `audio_capture_stop` |
| `injectAudioInput --tone {"frequencyHz":440,"durationMs":500}` | pass | not run | `am broadcast`, `getprop`, `adb version`, `pm has-feature` and 1 more | pass | `mic_source` |
| `deviceSnapshot --action capture --snapshotName simee-harness` | fail | not run | `am broadcast` | pass | `device_snapshot`: apps and settings; the whole machine only on a stock emulator ([#173](https://github.com/auto-mobile-oss/simee/issues/173)) |

### iOS 27.2

| Tool | Gate off | Gate on | Calls it made itself | simee, called directly | simee method |
| --- | --- | --- | --- | --- | --- |
| `observe` | pass (3 calls) | not run | `simctl spawn notifyutil`, `simctl io` | pass | `observe` |
| `listDevices` | pass | not run | `devicectl list devices`, `dumpsys display`, `dumpsys SurfaceFlinger`, `cmd device_state` | pass | `devices` |
| `listDeviceImages --platform ios` | pass | not run | none | pass | `runtimes`, `device_types` |
| `pressButton --button home` | pass (2 calls) | not run | `simctl spawn notifyutil`, `simctl listapps` | pass | `button` |
| `launchApp --appId com.apple.Preferences` | pass | not run | `simctl listapps`, `simctl spawn notifyutil`, `simctl launch`, `simctl get_app_container` | pass | `launch` |
| `hitTest --x 200 --y 300` | pass | not run | none | pass | `hit_test` |
| `tapOn --selector {"text":"General"}` | pass | not run | none | pass | `tap` (`selector`) |
| `launchApp --appId com.apple.Preferences --coldBoot true` | pass (2 calls) | not run | `simctl listapps`, `simctl terminate`, `simctl launch`, `simctl get_app_container` and 1 more | pass | `launch` (`restart`) |
| `swipeOn --direction up` | pass (2 calls) | not run | `simctl spawn notifyutil` | pass | `swipe` (`direction`) |
| `swipeAt --from {"x":200,"y":300} --to {"x":200,"y":600}` | pass | not run | none | pass | `swipe` |
| `tapAt --x 50 --y 50 --coordinateSpace percent` | pass | not run | `simctl spawn notifyutil` | pass | `tap` |
| `pinchOn --direction out` | pass | not run | none | pass | `pinch` |
| `multiTouch --action tap --fingers 2 --x 50 --y 50 --coordinateSpace percent` | pass | not run | none | pass | `multi_touch` |
| `dragPath --points [{"x":30,"y":60},{"x":50,"y":50},{"x":70,"y":60}] --coordinateSpace percent --holdMs 200` | pass | not run | `simctl spawn notifyutil` | pass | `drag_path` |
| `snapshotOf --rectangle {"left":16,"top":100,"right":386,"bottom":300}` | pass | not run | none | pass | `screenshot`, cropped by the caller |
| `keyboard --action detect` | pass | not run | none | pass | `keyboard` |
| `terminateApp --appId com.apple.Preferences` | pass | not run | `simctl terminate`, `simctl listapps` | pass | `terminate` |
| `homeScreen` | 1 of 2 pass | not run | none | pass | `button` (`home`) |
| `listApps` | pass | not run | `simctl listapps`, `devicectl list devices` | pass | `apps` |
| `getDeviceState` | pass | not run | none | pass | `info` |
| `getDeepLinks --appId com.apple.mobilesafari` | pass | not run | `simctl get_app_container` | pass | `app_info` |
| `getAppPermissions --appId com.apple.mobilesafari` | pass | not run | none | pass | `privacy` (`read`) |
| `shake` | pass | not run | `simctl spawn notifyutil` | pass | `shake` |
| `clipboard --action copy --text simee` | pass | not run | none | pass | `clipboard_set` |
| `clipboard --action get` | pass | not run | none | pass | `clipboard_get` |
| `biometricAuth --action enroll --modality face` | pass | not run | `simctl spawn notifyutil` | pass | `biometric` (`enroll`) |
| `biometricAuth --action match --modality face` | pass | not run | `simctl spawn notifyutil` | not read back (nothing on a fresh simulator asks for a face) | `biometric` (`match`) |
| `statusBar --action override --time 9:41 --batteryLevel 100` | pass | not run | `simctl status_bar` | pass | `status_bar` |
| `statusBar --action clear` | pass | not run | `simctl status_bar` | pass | `clear_status_bar` |
| `wakeAndUnlock` | pass | not run | `simctl spawn notifyutil` | pass | `wake_and_unlock` |
| `setDeviceState --location {"mode":"static","latitude":37.422,"longitude":-122.084}` | pass | not run | `simctl location` | pass | `location` |
| `displayConfig --theme dark` | pass | not run | `simctl ui` | pass | `appearance` |
| `displayConfig --theme light` | pass | not run | `simctl ui` | pass | `appearance` |
| `accessibility` | pass | not run | none | pass | `accessibility` (`voiceover`) |
| `systemAlerts --action get` | pass | not run | none | pass | `system_alert` |
| `getLogs --appId com.apple.Preferences --maxLines 20` | pass | not run | `simctl spawn log`, `simctl listapps` | pass | `logs` |
| `systemTray --action open` | pass | not run | `simctl spawn notifyutil` | pass | `global_action` (`notifications`) |
| `systemTray --action close` | pass | not run | `simctl spawn notifyutil` | pass | `global_action` (`home`) |
| `openLink --url https://example.com` | pass | not run | `simctl spawn notifyutil`, `simctl openurl` | pass | `open_url` |
| `rotate --orientation landscape` | pass | not run | `simctl io` | pass | `rotate` |
| `rotate --orientation portrait` | pass | not run | `simctl io` | pass | `rotate` |
| `videoRecording --action start` | pass | not run | `simctl io`, `simctl` | pass | `record_start` |
| `videoRecording --action stop` | pass | not run | none | pass | `record_stop` |
| `captureAudio --seconds 1` | pass | not run | none | pass | `audio_capture_start`, `audio_capture_stop` |
| `deviceSnapshot --action capture --snapshotName simee-harness --includeAppData false` | pass | not run | `simctl ui`, `simctl spawn defaults` | pass | `device_snapshot` |
| `recentApps` | pass | not run | `simctl spawn notifyutil` | pass | `global_action` (`recents`) |

### On emu's x86 board, by form factor

`x86-images.yml`'s `harness` job runs the Android harness every week on emu's own x86 board on KVM (#4823), one hosted
runner a form factor, with the same AutoMobile commit as above. The harness is told the form factor
(`HARNESS_FORM_FACTOR`), so taps land on the screen and the Settings steps open that device's Settings app; a foldable
gets seven more steps. The job fails on a failure that `scripts/ci/x86-harness-expected.tsv` doesn't expect; that file has the
reason for each one. 2026-12-25, 2 vCPUs and 2 GB, gate off:

| Form factor | Image | Steps | Pass | Expected failures |
| --- | --- | --- | --- | --- |
| Phone | API 36 `google_apis` | 54 | 53 | `deviceSnapshot` ([#173](https://github.com/auto-mobile-oss/simee/issues/173)), which fails on every form factor |
| Tablet | the same | 54 | 53 | none other |
| Foldable | the same, as a Pixel Fold | 61 | 60 | none other, since emu folds on x86 (#5274, [its run](https://github.com/auto-mobile-oss/simee/actions/runs/51860907916)) |
| TV | API 36 `android-tv` | 54 | 45 | rotation (2), `recentApps`, `phoneCall` (2), `openLink` and the lock screen, which a TV doesn't have; `systemTray` opens the panel and AutoMobile doesn't see it |
| Watch | API 36 `android-wear-signed` | 54 | 48 | rotation (2), `recentApps` and `openLink`, which a watch doesn't have; `systemTray`: AutoMobile takes the watch face for an app |
| Car | API 36.1 `android-automotive` | 54 | 49 | rotation (2); `recentApps` and `systemTray` open and AutoMobile doesn't see it |

A step is one of the 45 AutoMobile calls or 9 method steps of the harness.
([Run](https://github.com/auto-mobile-oss/simee/actions/runs/51861738075).) On QEMU's board (`board: qemu`) the same steps
fail, and `captureAudio` and `injectAudioInput` too, since emu has no gRPC service there
([run](https://github.com/auto-mobile-oss/simee/actions/runs/51854348415)); a foldable's tap also timed out once.

### Older runs

These used other AutoMobile versions and shorter or longer tool lists, so their totals don't compare
with the ones above: 38 of 41 (2026-11-24), 38 of 44 on API 37 (November), 40 of 41 on a folded
Pixel Fold AVD without the audio tools, and 41 of 44 on a Linux host in software mode, in QEMU (2026-11-26, 0.0.96). On an arm64
host, tablet, foldable, watch, TV, car, XR and glasses images have not been rerun
([#3275](https://github.com/auto-mobile-oss/simee/issues/3275)).

## Every simee method, by hand

Run on 2026-12-23 and 24, at main 8d1a3044d, 6affd34c0 and 29817bbb1: every method in simee's table, called
through `simee mcp` with a normal case and a bad input, on the `native` and the `stock` path where there are
two, and its effect looked for on the device. This isn't the AutoMobile harness score, which stays
[above](#harness-score).

| Where | What ran |
| --- | --- |
| Android phone, API 36 `google_apis`, simee's emulator | every Android method |
| Android phones, API 30, 35 and 36 Play Store, simee's emulator | a sweep of about 90 calls each |
| Android phone, API 35, stock emulator 37.2.13 | the same sweep |
| Pixel Fold, API 36 | postures, and the prototype and gesture methods |
| Wear OS watch, API 37 | `rotary`, `wear` ambient mode and the core methods |
| iPhone 17, iOS 27.2 | every iOS method |
| iPad, Apple TV (tvOS 26.5), Apple Watch, Vision Pro | the methods that depend on the device |

A method not named below passed on each platform it names.

**Problems were found**, and fixed on 2026-12-24. The issues have the calls and the evidence:
[#4752](https://github.com/auto-mobile-oss/simee/issues/4752), [#4844](https://github.com/auto-mobile-oss/simee/issues/4844), [#4845](https://github.com/auto-mobile-oss/simee/issues/4845), [#4846](https://github.com/auto-mobile-oss/simee/issues/4846), [#4849](https://github.com/auto-mobile-oss/simee/issues/4849), [#4850](https://github.com/auto-mobile-oss/simee/issues/4850), [#4851](https://github.com/auto-mobile-oss/simee/issues/4851), [#4852](https://github.com/auto-mobile-oss/simee/issues/4852), [#4853](https://github.com/auto-mobile-oss/simee/issues/4853), [#4854](https://github.com/auto-mobile-oss/simee/issues/4854), [#4855](https://github.com/auto-mobile-oss/simee/issues/4855), [#4856](https://github.com/auto-mobile-oss/simee/issues/4856), [#4857](https://github.com/auto-mobile-oss/simee/issues/4857), [#4858](https://github.com/auto-mobile-oss/simee/issues/4858), [#4864](https://github.com/auto-mobile-oss/simee/issues/4864), [#4865](https://github.com/auto-mobile-oss/simee/issues/4865), [#4866](https://github.com/auto-mobile-oss/simee/issues/4866), [#4867](https://github.com/auto-mobile-oss/simee/issues/4867), [#4868](https://github.com/auto-mobile-oss/simee/issues/4868), [#4874](https://github.com/auto-mobile-oss/simee/issues/4874).

`button apple-pay` on an iPhone 17 (iOS 27.2) answers ok and changes nothing, also while an app shows a payment sheet and
with Face ID enrolled: a simulator's sheet offers only "Pay with Passcode". Tap that button, and the app gets its payment.

**Not run, or only refused:**

| Method | Why |
| --- | --- |
| `tooling_stage`, `tooling_apply`, `tooling_setup`, `tooling_rollback` | they change the host's SDK or Xcode setup |
| `audio_synthesize`, `audio_transcribe` | no speech engine in this build ([#2950](https://github.com/auto-mobile-oss/simee/issues/2950)) |
| `stream_start`, `stream_status`, `stream_stop` | no WHIP server; only the refusals |
| `sdk_capabilities`, `sdk_request` on Android | no app with the SDK armed; only the refusals |
| `prototype_launch` | the iOS agent wasn't built |
| `fold` on iOS | CoreSimulator 27.2 refused the iPhone Duo |
| `vehicle`, `car_prepare`, `car_start`, `car_stop`, `xr`, `touchpad` | no Automotive, Android Auto or XR image here; only the refusals |
| `host_app` | experimental; needs Linux x86_64 or an Apple silicon Mac |
| `host_test` | its native path needs Linux x86_64 or an Apple silicon Mac |
| `push` on Android | no app with a Firebase receiver; only the refusal |
| `demo_render`, `devtools` | need a clip without a device on another host, and a desktop devtools build |

**Beside AutoMobile** (its commit 963ff67910, the same API 36 phone), 22 more steps that its harness doesn't run, bad
input included, were run with both tools and read back with adb: startup time, permissions, jobs, signing, time
zone, app language, font scale, crash, background, port reverse and others. simee did every valid step. One bad input
was handled worse: a `tap` off the screen, which AutoMobile refuses
([#4868](https://github.com/auto-mobile-oss/simee/issues/4868)). simee's `observe {view: automobile}` had the same
number of nodes as CtrlProxy's tree on three screens
([#4462](https://github.com/auto-mobile-oss/simee/issues/4462)).

Not covered at all: iOS before 27.2 (no longer tested, [ios-versions.md](ios-versions.md)), physical devices, and images below API 29, which
simee's emulator refuses.

## The full tool sweep, iOS 26.5

A record of that day: iOS 26.5 is no longer tested. Date: 2026-11-22. Device: `simee-harness` (D678D16A-EEDB-4AC6-BD22-FEE35C863FC8), iPhone 17, iOS 26.5,
booted headless by simee. auto-mobile 0.0.95+g9064fa8e989a run from source (`bun src/index.ts --cli`)
through one private daemon (its own socket, PID, lock, token, data, log and DB paths, same setup as
`scripts/automobile-harness.sh`), with Xcode 26.6. The host load average ran from 470 to 730 during the sweep.

Target app: auto-mobile's `ios/Playground`, built Debug for the simulator into a scratch DerivedData
folder, installed with `simee install`, launched with `simee launch` and `launchApp`. The build used
`xcodebuild` directly, with the same flags as `scripts/ios/xcode-build.sh` (generic iOS Simulator
destination, `CODE_SIGNING_ALLOWED=NO`, `ARCHS=arm64`, `ONLY_ACTIVE_ARCH=YES`,
`COMPILER_INDEX_STORE_ENABLE=NO`). The script itself was not run because it regenerates every tracked
`ios/*/project.pbxproj` with xcodegen.

Comparison: a temporary `simee-compare` device (iPhone 17, iOS 26.5) booted with `xcrun simctl boot`,
with Playground installed by `simctl install` and acquired in the same private daemon. Every failure
that could plausibly depend on how the device was booted was re-run there. The device was deleted afterwards.

## Summary

109 tools listed by `--cli help`. 85 were run against the device and 24 skipped.

| Result | Count |
| --- | --- |
| pass | 67 |
| partial (some actions pass, the rest fail for reasons unrelated to simee) | 1 |
| refused on iOS by design (platform or form factor) | 6 |
| fail (host setup, the target app, CLI limits or auto-mobile; none caused by simee) | 11 |
| skipped (Android-only, or would create or delete devices) | 24 |

**No failure was caused by the device being booted or driven by simee.** Every failure that was
re-run on the simctl-booted device failed the same way, with the same error text.

## Matrix

"Same on simctl" means the tool was re-run on `simee-compare` with the same result.

### Observation and inspection

| Tool | Params | Result | Notes / cause |
| --- | --- | --- | --- |
| getApple | `--udid <harness>` | pass | `automationReady` (bootCompleted, runnerReady, sessionBound) in 36 s on first acquire, 34 s after a fresh `simee boot`. The simctl device took 13 s (host load varies; not attributed). |
| observe | default; `--waitFor {"for":"appear","text":"Biometrics"}`; `--layer prototype` | pass | Screen 402x874 pt, SDK safe-area insets (top 62, bottom 34), `screenIdentity` from the SDK. |
| hitTest | `--x 200 --y 300` | pass | First candidate: `Preferences` UITableViewCell. |
| listApps | default | pass | 38 apps, Playground included. |
| listDevices | (no session) | pass | |
| listDeviceImages | `--platform ios` | pass | Result was 91 KB and went to an artifact file. Without `--platform`, the CLI rejects the call (required param). |
| getDeviceState | default | pass | DND and connectivity reported unsupported on iOS, as documented. |
| getIosSimulatorCapabilities | iPhone-17 / iOS-26-5 ids | pass | |
| inspectPackageSigning | `--appId Playground` | pass | adHoc, cdHash reported. |
| getDeepLinks | Playground; `com.apple.mobilesafari` | pass | Playground has no URL schemes. Safari lists http/https/etc. |
| getAppPermissions | Playground; `["photos"]` | pass | |
| getNotificationPolicy | Playground | pass | Warns that the app never requested authorization. |
| getLogs | `--maxLines 20`; `--buffers ["crash"] --since {"seconds":1800}` | pass | `--since sessionStart` timed out twice when the session was about 50 min old: `Unified log collection timed out after 20000ms`. On the simctl device, with a 63 s old session, it passed. Cause: log window size plus host load, not simee. |
| compareScreenshot | `record`, then `compare` baseline `simrs-home` | pass | 1206x2622, diffRatio 0. |
| snapshotOf | `--rectangle {16,100,386,300}` | pass | 1110x600 PNG. |
| accessibility | read; `--voiceover true`; `--voiceover false` | pass | VoiceOver turned on and then off; read back as `voiceover` / `unknown`. |
| accessibilityAudit | `--appId Playground --maxIssues 5` | pass | engine xcuitest, 2 issues. `--failOn` is rejected for this engine (usage error). |
| doctor | `--ios true` | pass | The harness CtrlProxy runner is `compatible`. Warnings concern only the developer account and host fleet pressure. |
| getSessionRequirementCapability | ios requirement | fail | `This daemon is not running the session broker; start it in session-broker mode.` Daemon configuration, not simee. |

### Gestures and input

| Tool | Params | Result | Notes / cause |
| --- | --- | --- | --- |
| tapOn | `--selector {"text":"Demos"}`, "Forms & Input", "Biometrics", "Settings" | pass | A flat `--text` is rejected; it must go under `selector`. |
| tapAt | `--x 50 --y 50 --coordinateSpace percent` | pass | |
| tapAny | `--action tap` | pass (retry) | First call: `request_tap_coordinates exceeded execution bound 4495ms in phase xcuitestGesture`. Passed on retry. Host load. |
| swipeOn | `--direction up`; `--lookFor {"text":"Forms & Input"}` | pass | |
| swipeAt | `{200,700}` to `{200,300}` | pass | |
| dragPath | 3-point polyline | pass | |
| dragAndDrop | "SDK Status" to "Biometrics" | pass | The gesture was dispatched. Playground has no drop target, so only dispatch was checked, not the drop itself. |
| pinchOn | `--direction out` | pass | |
| multiTouch | 2-finger tap at 50%/50% | pass | |
| shake | default | pass | |
| rotate | landscape, then portrait | pass | "Successfully rotated from portrait to landscape" and back. |
| sendKeys | type `Héllo simee 123` into Name; clear + type + tab | pass | Unicode typed and read back (`verified: true`). |
| selectAllText | focused Name field | pass | |
| keyboard | `detect`, `close`, `listProfiles` | pass | detect and close pass. listProfiles is Android-only, by design. |
| clipboard | `copy`, `get`, `clear` | pass | `get` returned "simrs clip". |
| pressButton | home, back, volume_up, volume_down, power, action, camera | pass (partial) | home/back/volume/power pass. home failed once right after recentApps (foreground verification looked for the App Switcher) and passed on retry. **action**: `Button press outcome is indeterminate ... (Press button timed out after 5000ms)`. **camera**: `camera button requires a device with Camera Control`. Both are the same on simctl, so this is auto-mobile/runner behavior, not simee. |
| wakeAndUnlock | default | pass | "no swipe was needed". |
| homeScreen | default | pass | |
| recentApps | default | pass | Passed twice on the simee device. **Failed twice on the simctl device** (`iOS App Switcher was not detected after the gesture`). An auto-mobile flake, not a simee gap. |
| highlight | `--text Discover` | fail | `Expected one visible Simulator or Device Hub window named simee-harness, found 0.` Same on simctl (`... named simee-compare, found 0`). Needs a visible Simulator.app window. See gaps. |
| systemAlerts | `get`, `setPolicy allow`, `clear` | pass | |
| siri | `--phrase "What time is it"` | pass | |

### App lifecycle and install

| Tool | Params | Result | Notes / cause |
| --- | --- | --- | --- |
| openLink | `--url https://example.com` | pass | Safari came to the foreground on the URL. |
| launchApp | Playground; `--coldBoot true`; `--prototype true` | pass | |
| terminateApp | Playground | pass | |
| appLifecycle | `background`, then `killBackgrounded` | pass | |
| crashApp | Playground | pass | "via ios_simulator_sigabrt (OS crash confirmed)". |
| uninstallApp | Playground | pass | `simee apps` confirmed it was gone. |
| installApp | Playground.app from DerivedData | pass | `simee apps` confirmed it was back. |
| putAppFile | app_containers/documents `simrs/a.log` | pass | |
| resetAppLogs | documents `["simrs/a.log"]` | pass | |
| executePlan | `--platform ios`, 3 steps (launchApp, tapOn Settings, tapOn Discover) | pass | 3/3 steps. `platform` is required on the CLI. |
| recordToolCalls | `begin` | fail | `A one-shot CLI call cannot hold a recording because its MCP connection closes after the call.` CLI limit. simee's `record_calls` holds one in `simee serve` or `simee mcp` (#4783). |
| exportPlan | `--planName simrs` | fail | `No active recording on this MCP connection.` Follows from the recordToolCalls failure; CLI limit. |
| recordDeviceGestures | default | refused | `only supported on Android right now (got ios)`. |

### Device settings and state

| Tool | Params | Result | Notes / cause |
| --- | --- | --- | --- |
| setDeviceState | location static 37.3349,-122.009; biometrics enrolled; cameraPoster qr / clear; networkCondition offline per app / reset; clock advance | pass | All pass except clock: `Real clock control/read-back is unsupported on iOS simulators`, by design. The network-extension filter acknowledged the per-app offline rule (network filter works). |
| setDeviceResources | liveActivities disabled, then enabled | pass | Slow: about 135 s each (host load). |
| reconcileDeviceResources | `{"widgets":"enabled"}` | pass | No drift, `verification: current_boot`. |
| displayConfig | read; theme dark/light; contentSize extra-large/large | pass | Reverted afterwards. |
| changeLocalization | fr_FR + Europe/Paris, then en_US + America/Los_Angeles | pass | `--appId` is Android-only, by design. |
| statusBar | override 9:41 / battery 100; get; clear | pass | |
| setAppPermissions | grant `["photos"]` | pass | "not verified: effective full read/write Photos access could not be verified" (TCC limit). `notificationsEnabled` is unsupported on iOS. |
| getPreference | userDefaults `simrsTest` | pass | The first call failed while Safari was in front: `requires ... to be the foreground app` (by design). It passed with Playground in front. |
| setPreference | userDefaults `simrsTest` string | pass | Container-plist route (app not in front) passes and reads back. With Playground in front, the SDK route fails: `iOS UserDefaults SDK write failed: in a DEBUG build, configure StorageInspectionConfiguration(allowMutations: true)...`. That is the app's configuration. |
| resetKeychain | `--confirm true` | pass | Device-wide reset. Without confirm it refuses, by design. |
| deviceSnapshot | capture `simrs1` (app data + settings), restore, delete | pass | Restore brought `simrsTest` back to its captured value. |
| setNotificationPolicy | `--policyAccess true` | refused | `iOS does not expose app notification policy access`. |
| setPosture | `--posture closed` | refused | "This iOS simulator is not a foldable device." |
| setActiveDevice | `--deviceId <harness> --platform ios` | pass | |
| setToolEnabled | `--toolName highlight --enabled true` | pass | |
| killDevice | `{"name":"simee-harness",...}` | pass | Shut the device down. `simee boot` brought it back in 10 s. getApple, launchApp, tapOn, observe and `simee screenshot` all worked afterwards. |

### Notifications, biometrics, telephony, audio, performance, recording, prototypes

| Tool | Params | Result | Notes / cause |
| --- | --- | --- | --- |
| biometricAuth | `match --modality face`; `match`, then the app's "Consume Override" | pass | End to end: the Playground Biometrics demo showed "Consumed: success". |
| postNotification | title/body, `--appId Playground` | fail | `The app has not been granted notification authorization on this simulator`. Playground never calls `requestAuthorization`. Same on simctl. Target app. |
| systemTray | `open`, `close`, `find`, `list`, `clearAll` | partial | open and close pass. find found nothing, because nothing could be posted (see postNotification) and Notification Center over an app hides its content. list is Android-only. clearAll requires `notification.appId`. |
| phoneCall | `call 5551234` | fail | `phoneCall on iOS failed in the app's AutoMobile SDK: callkit_timeout.` Same on simctl. Target app / SDK. |
| sendSms | `5551234 "hi"` | fail | `sendSms on iOS failed in the app's AutoMobile SDK: notification_timeout.` Same on simctl. Target app (no notification authorization). |
| injectAudioInput | 440 Hz tone, 3 s | fail | `The host default input 'MacBook Pro Microphone' is not a loopback device`. Host setup. |
| stopAudioInput | (no injection id) | fail | Nothing to stop, because injectAudioInput failed. |
| captureAudio | `--seconds 2` | fail | `The host default output 'MacBook Pro Speakers' is not a loopback device`. Host setup. |
| performanceTrace | `start --template hitches` | fail | `xctrace with Xcode 26.6 never finishes saving a trace on an iOS 26.5 simulator ... Run AutoMobile with Xcode 27.x`. Host toolchain; auto-mobile gates it on the version. |
| performanceAudit | `--appId Playground` | refused | `On-demand audits run on Android only.` |
| videoRecording | start (maxDuration 30), drive with `simee swipe` and `simee tap`, stop | pass | MP4 1206x2622, 200 frames, 2.7 MB. simee input during recording was captured. |
| prototype | `show` text spec, `status`, `dismiss` | pass | Required `launchApp --prototype true`. `observe --layer prototype` saw "Hello simee". |
| exportPrototypeWeb | `--id simrs` | pass | 26 KB HTML. |
| focusNavigate | `--until {"text":"Biometrics"}` | refused | Android and tvOS only. simee: `focus_navigate` (#2522), on both. |
| rotateCrown | `--delta 0.25` | refused | watchOS only. simee: `rotary` (in the crown's own units, not turns). |

### Skipped (24)

| Tools | Why |
| --- | --- |
| hoverAt, sendBroadcast, backgroundWork, measureStartup, captureTrace, heapDump, mediaSession, windowMode, portReverse, killProfile, setSensor, seedContent, displayProfile, manufacturerProfile, setAppLinks, accessibilityAction, blePeripheral | Android-only, according to each tool's description |
| rotaryScroll, ambient, wearSurface, glassesInput | Wear OS / Android XR only |
| getAndroid | Android acquisition |
| provisionDevice | Creates devices; out of scope (would add to the shared device inventory) |
| deleteDevice | Permanently deletes a device; not run on the harness device, which other simee work expects to exist |

## simee cross-check

After the auto-mobile sweep, every simee command still worked on the device: `terminate`, `launch`
(printed a pid), `tap` (the Files tab opened), `screenshot`, `type`, `button home`, `appearance`,
`location`, `open-url`, `privacy grant camera`, `memory-warning`. `simee install` was the only install
path for the first Playground install, and `simee boot` re-booted the device after `killDevice`.
auto-mobile then acquired and drove the freshly simee-booted device without problems. Inputs sent with
simee during an auto-mobile `videoRecording` showed up in the recording.

## simee gaps found

No auto-mobile capability failed on the simee-booted device and passed on the simctl-booted one.
`getApple` returned the same capability inventory for both devices. After the daemon had seen
both, it also returned the same enabled and gated tool lists; the difference on first acquire came
from daemon state, and re-acquiring the harness gave the same lists as the compare device.

Differences worth tracking:

1. **No Simulator-window equivalent for `highlight`.** auto-mobile draws highlights over a visible
   Simulator.app (or Device Hub) window that has the device's name. A headless simee device has none:
   `Expected one visible Simulator or Device Hub window named simee-harness, found 0.` A headless
   simctl-booted device fails the same way, so this is not specific to simee. But if simee is meant to
   replace Simulator.app, then the simee desktop window, or a headless overlay hook, would need to be
   something auto-mobile can find. Not tested with the simee desktop window open.
2. **Acquisition time (unconfirmed).** `getApple` reached `automationReady` in 36 s and 34 s on the
   simee device and 13 s on the simctl device. The host load average was 470 to 730 and changed
   minute to minute, and the CtrlProxy runner state differed. One sample each, so this is not
   attributed to simee. Worth re-measuring on a quiet host.

Things that worked the same on both, or that simee did better:
- Observe insets: the simee device reported SDK safe-area insets (top 62, bottom 34). The simctl device, right after `simctl install` + `launchApp`, reported `insets.available: false` (heuristic, all zero) on two reads. This is probably SDK connection timing on the new device, not a simee effect.
- `recentApps` passed on simee and failed twice on simctl (auto-mobile flake).

## Reproducing

The private-daemon environment matches `scripts/automobile-harness.sh`; the sweep also set
`AUTOMOBILE_CLI_SESSION_IDLE_TIMEOUT_MS=3600000` so the session survived between calls. Raw per-call
outputs went to the session scratchpad and were not kept.

## Porting map: AutoMobile's platform calls to simee methods

Which simee method replaces each platform call AutoMobile makes, read statically from AutoMobile
commit `db8e959e07` (nothing was run for this section; the sweep above is the
run one). Rows are call families, not every call site. Status: `covered` means the simee method and
parameters exist (checked against `crates/sim-api/src/methods.rs` and [api.md](api.md)); `partial` says what is
missing; `gap` has no simee method yet; `unverified` means the mapping was not confirmed. The methods that
take `backend` in [api.md](api.md) have two paths; for the others `covered` means the native path, and the stock-tool path is
[#2451](https://github.com/auto-mobile-oss/simee/issues/2451) (iOS) and [#2452](https://github.com/auto-mobile-oss/simee/issues/2452) (Android).
The daemon's settings are mapped in [farm.md](farm.md#mapping-automobiles-daemon-settings).
Rows with a simee method added since were corrected on 2026-12-24. Refreshed 2026-12-10 against `db8e959e07` (no source change since the first pass) and `main` of that day; every request type in
CtrlProxy's `RequestType.swift` and `WebSocketRequest.kt` is named below. `scripts/check-porting-map.py` (CI's `checks` job)
fails when a method in a "simee method" column is not in `METHODS`; the status and issue columns are still hand-kept
(generating them from `METHODS` is [#1764](https://github.com/auto-mobile-oss/simee/issues/1764)).

### adb (Android)

| AutoMobile call family (file:line of one example) | AutoMobile tool/purpose | simee method | Status | Issue |
| --- | --- | --- | --- | --- |
| `adb devices -l` (utils/android-cmdline-tools/AdbDeviceDiscovery.ts:109) | device discovery | `devices` | covered | |
| `adb devices` on physical phones, USB and Wi-Fi transport (AdbDeviceDiscovery.ts:161) | physical Android discovery | `devices` | covered | |
| `adb kill-server`, `wait-for-device` (utils/android-cmdline-tools/AdbServerLifecycle.ts:41) | adb server recovery | `none` (needed: the native path is simee's own adb client, with no adb server) | covered | #2237 |
| `adb root` (utils/android-cmdline-tools/ensureAndroidRoot.ts:12) | root for emulator-only tools | `exec {root: true}` (adbd's root, else `su 0`), `root?` on file methods | partial: stock only (adb), no `adb root` call (it restarts adbd) | #2474 |
| `adb reverse tcp:D tcp:H`, `--list`, `--remove` (utils/android-cmdline-tools/adbReverse.ts:185) | portReverse | `port_reverse` | covered | |
| `adb forward` to the CtrlProxy socket (ctrlProxy/foreignForwardError.ts:15) | CtrlProxy transport | `ctrlproxy` | covered | #2457 |
| `adb emu <console command>` (daemon/sessionBroker/androidDeviceStateRevert.ts:287: network delay, speed, gsm data) | emulator console from the daemon | `console` | covered | |
| `adb emu kill` (server/deviceToolsShutdown.ts:74) | killDevice | `shutdown` | covered | |
| `adb install -r`, `-d` (features/prototype/disposableApp/android/AndroidDisposableAppInstaller.ts:106) | installApp | `install` (Android: `downgrade?`, `grant_all?`, `test?`, `user?`, `signing_sha256?`, `allow_destructive_recovery?`, `backend?`) | covered |  |
| `adb install-multiple -r` and bundletool .aab (features/androidAuto/AndroidAutoPhone.ts:98; server/appToolsSchemas.ts:212) | installApp with split APKs | `install` (`paths?` or a directory for split APKs, `.aab` and `.apks` through bundletool with `bundle?`, `existing`) | covered |  |
| `pm uninstall` (ctrlProxy/AndroidCtrlProxyApkInstaller.ts:281) | uninstallApp | `uninstall` (`user?`, `keep_data?`, `signing_sha256?`) | covered | #4780 |
| `pm list packages [--user N] [-3 or -s]` (features/action/InstallApp.ts:605) | listApps, installed checks | `apps` (`type?`, `search?`: names, type, launchable, version) | covered | |
| `pm path <pkg>` (ctrlProxy/AndroidCtrlProxyApkInstaller.ts:713) and `adb pull` of an APK (utils/AndroidApkContentHasher.ts:125) | APK location, content hash | `pull_file` (`apks?`: an installed app's APKs, then hashable on the host) | covered |  |
| `adb push` to shared storage, then media scan (server/sharedStorageService.ts:345; server/AndroidAppFileProvider.ts:422) | putAppFile, seedContent, shared storage | `push_file` (any device path, shared storage), `write` (app container), `add_media` (media) | covered |  |
| `adb pull` for recordings and traces (daemon/videoRecordingManager.ts:1230) | fetch files off the device | `pull_file` (`device_path?`, `bundle_id?`), `read` (container files) | covered |  |
| `run-as <pkg>` file ops: ls, cat, rm, mkdir, mv, tar (server/AndroidAppFileProvider.ts:165) | app file read, write, list, delete | `ls`, `read`, `write`, `rm`, `du`, `clear_container` | covered | |
| `pm clear [--user N]` (daemon/sessionBroker/androidDeviceMutationResetPort.ts:650) | clearAppData | `clear_container` (Android: `pm_clear?`) | covered | |
| `pm grant`, `pm revoke` (ctrlProxy/grantRecordAudioPermission.ts:44) | setAppPermissions | `privacy` | covered | |
| `dumpsys package <pkg>` permission and app state read (server/deviceMutationPermissionPriorReader.ts:137) | getAppPermissions | `privacy` (`action: read`, and each change's read-back per permission) | covered | #2470 |
| `dumpsys package <pkg>` and `pm dump` for version, SDK, debuggable, signing, activities (features/observe/GetAppMetadata.ts:119; features/action/AndroidLaunchActivity.ts:179) | getAppInfo, inspectPackageSigning | `app_info` (version, SDK, debuggable or entitlements, signing, activities; native and stock) | covered |  |
| `pm get-app-links`, `set-app-links`, `set-app-links-user-selection`, `verify-app-links`, `reset-app-links` (features/utility/appLinks/AdbAppLinksDevice.ts:25) | getAppLinks, setAppLinks, deep links | `app_links` | done: stock and native (get and set to verified; a user's selection, verify and reset are `pm`'s alone), e2e case and parity check | #2617 |
| `pm disable-user`, `pm enable`, `pm hide` (features/deviceCondition/packageFaultInjectors.ts:33) | package fault injection | `fault` (`package_disable`, `package_hide`) | covered | #2514 |
| `pm list users`, `am get-current-user`, `am switch-user` (ctrlProxy/setupUser.ts:26) | user targeting, automotive driver user | `users`; `user` on `settings`, `content`, `ime`, `intent`, `app_links`, `install` | partial: listed by stock and native (guest agent, API 30+), e2e case and parity check; no `switch-user`, no `user` on `terminate` or `privacy` | #2474 |
| `pm has-feature` (utils/android-cmdline-tools/touchscreenFeature.ts:27) | touchscreen, form factor detection | `devices` (carries `form_factor`, `sub_platform`) | unverified | |
| `am start -n` with component, action, data, extras, flags, `--user` (features/action/AndroidLaunchActivity.ts:149; features/action/androidLaunchIntent.ts:14) | launchApp | `launch` (`activity?`, `extras?`, `flags?`, `user?`, `wait_foreground?`, `backend?`), `intent` (`kind: start` with `component`, `extras`, `flags`, `user`) | covered: `launch` and `intent` both take a component, extras, flags and a user, native and stock | #2439 |
| `am start -a VIEW -d <url>` (features/action/OpenURL.ts:353) | openLink | `open_url` (`bundle_id` for `chooserAppPackage`, `accept_prompt` for `acceptOpenAlert`) | covered | |
| `am start -W` and `-S` timing (features/performance/AndroidStartupMeasurement.ts:341) | measureStartup | `startup_time` | covered | |
| `cmd package compile -m` (server/measureStartupTools.ts:52) | measureStartup with recompile | `startup_time` (`compilation`) | covered | |
| `am start` / `am broadcast` with typed extras (features/intent/androidIntent.ts:86; daemon/sessionBroker/mutations/postedNotification.ts:93) | sendBroadcast, intents | `intent` (`kind`, `action`, `data`, `type`, `categories`, `component`, `extras`, `flags`, `user`, `wait`), `notify` | done: stock and native (API 30+), e2e case and parity check | #2617 |
| `monkey` launch fallback (features/action/AndroidLaunchActivity.ts:340) | launchApp fallback | `launch` | covered | |
| `cmd package resolve-activity`, `query-activities`, `query-services` (features/observe/androidLauncherPackages.ts:48; server/appResourcesQuery.ts:193) | launcher and intent-handler resolution | `launch`, `apps`, `locale` (the launcher), `wear` (tile and complication providers) resolve these themselves | covered | |
| `am force-stop [--user]` (daemon/sessionBroker/androidDeviceMutationResetPort.ts:716) | terminateApp | `terminate` | covered | |
| `am kill`, `kill -N`, `pidof`, `ps` (features/deviceCondition/processFaultInjectors.ts:36; server/AndroidSessionLogProvider.ts:98) | process kill, pid lookup | `kill`, `processes` | covered | |
| `am send-trim-memory` (features/deviceCondition/memoryPressureInjector.ts:23) | memory warning, trim | `memory_warning`, `fault` (kind `trim_memory`) | covered | |
| `am crash`, crash and background app lifecycle (features/action/CrashApp.ts:73) | crashApp, appLifecycle | `crash_app`, `background_app`, `app_state`, `wait_for_app_state` | covered |  |
| `am set-standby-bucket`, `am set-inactive`, `dumpsys deviceidle force-idle`, `dumpsys battery`, `cmd thermalservice`, `cmd netpolicy`, `settings put global low_power` (daemon/sessionBroker/androidDeviceStateRevert.ts:93, :123) | power and background-restriction faults | `fault` | covered | |
| `dumpsys battery set`, `unplug`, `reset` (daemon/sessionBroker/androidDeviceStateRevert.ts:58) | battery state | `battery` | covered | |
| `cmd app_hibernation`, `appops` kill profiles (features/utility/ApplyKillProfile.ts:150) | killProfile | `fault` (`hibernate`, `kill_profile`), `app_ops` | matches (its measured survival scores need its fixture app and are left out) | #2514 |
| `cmd appops set` / `get` (features/utility/ApplyKillProfile.ts:120) | app ops | `app_ops` (any op: read, set and read back; native agent from API 30, or stock `appops`) | covered | |
| `cmd notification set_dnd`, `allow_dnd`; notification policy access (daemon/sessionBroker/androidDeviceMutationResetPort.ts:534) | DND, notification policy | `notification_policy` (`dnd_access`, `listener_access`), `system` (`dnd`: off, priority, alarms, none) | covered: `system` by both paths (native: the guest agent, #2661) |  |
| `cmd notification` / `appops` enable or disable an app's notifications (features/action/SetAndroidNotificationsEnabled.ts:245) | setNotificationPolicy | `notification_policy` (`enabled`: `pm grant\|revoke` POST_NOTIFICATIONS from API 33, the POST_NOTIFICATION op below, where `enabled: true` sets `default`; native agent from API 30, or stock) | covered | |
| `dumpsys notification --noredact`, `cmd statusbar expand-notifications`, swipe shade (features/systemTray/systemTrayNotificationList.ts:352; features/systemTray/AndroidNotificationUIDetector.ts:96) | systemTray, postNotification | `notification` (find, tap, an action button, reply, dismiss, clear all, waiting for a match), `notifications` (the list, iOS's Notification Center too), `notification_post` (`cmd notification post` with a picture, or simee's guest agent with a channel, importance and action buttons, read back; on iOS a push), `global_action` (action `notifications`: opens the shade) | partial: a watch's stream isn't driven | #2471 |
| `settings get/put/delete <ns> <key> [--user]` (daemon/sessionBroker/androidDeviceStateRevert.ts:116; daemon/sessionBroker/androidDeviceMutationResetPort.ts:693) | setDeviceState, displayConfig and arbitrary settings | `settings`; fixed keys through `accessibility`, `content_size` | covered | #2444 |
| `settings put system font_scale` (features/utility/DisplayConfig.ts:883) | displayConfig font scale | `content_size`, `accessibility` | covered | |
| `cmd uimode night yes/no/auto` (features/utility/DisplayConfig.ts:885) | displayConfig theme | `appearance` | covered | |
| `wm size`, `wm density` (features/utility/DisplayProfile.ts:44; daemon/sessionBroker/androidMutationBaseline.ts:195) | displayProfile, displayConfig | `display_density` | covered | |
| `cmd overlay enable-exclusive`, `wm overscan`, rotation lock, OEM display profile (features/utility/DisplayProfile.ts:28) | displayProfile, manufacturerProfile | `display_profile`, `manufacturer_profile`, `rotate` (`lock`, `user_rotation`) | partial: no screen size or posture facets, no OEM Build props (AutoMobile's descriptors are data only too) | #2484 |
| `settings put system user_rotation`, `wm user-rotation`, accelerometer_rotation (utils/android-cmdline-tools/readWindowManagerRotation.ts:11 reads it) | rotate | `rotate` | covered | |
| `settings` animation scales, brightness, screen_off_timeout (utils/KeepScreenAwakeManager.ts:38) | keep-awake, animation scales, brightness | `screen_awake`; `system` (`animation_scale`, `brightness`, `screen_timeout_ms`), `accessibility` (`reduce_motion`) | covered |  |
| `svc wifi`, `svc data`, `svc bluetooth`, `cmd connectivity airplane-mode`, `cmd location set-location-enabled` (daemon/sessionBroker/androidDeviceStateRevert.ts:40) | setDeviceState connectivity | `connectivity` | covered | |
| `date -u @N`, `settings put global auto_time`, `cmd alarm set-timezone` (daemon/sessionBroker/androidDeviceStateRevert.ts:314; features/utility/AndroidDeviceClockAdapter.ts:14) | clock, time zone | `clock` (`time_s?`, `offset_s?`, `host?`), `locale` (`time_zone`) | covered: `clock` by both paths (native: the guest agent, #2661) |  |
| `cmd locale set-app-locales`, `get-app-locales`, language, RTL (server/utilityTools.ts:627) | changeLocalization | `locale` | covered | |
| `locksettings set-pin`, `clear`, `get-disabled`, `wm dismiss-keyguard` (features/utility/screenLock/AndroidLockSettings.ts:17; features/androidAuto/AndroidAutoPhone.ts:114) | screen lock credential | `screen_lock` (`pin?`, `password?`, `pattern?`, `none?`, `old?`) | partial: set and clear a credential, natively over simee's adb client or on the stock path; no read-only `get-disabled` query | #2473 |
| `input keyevent KEYCODE_WAKEUP`, `wm dismiss-keyguard`, credential keys (utils/android-cmdline-tools/AndroidWakeAndUnlock.ts:55, :115) | wakeAndUnlock | `wake_and_unlock` (`pin?`, `timeout_s?`) | covered |  |
| `dumpsys fingerprint`, enroll through settings UI (features/deviceCondition/fingerprintSettingsEnrollment.ts:178) | biometricAuth enroll | `biometric` (console `finger`) | partial: `enroll` walks Settings' UI (English Settings only, PIN screen locks only, verified on API 36; Home on every exit); the harness, API 30/35 runs, a native LockSettings path and a parity check are not done | #2473 |
| `input tap X Y` (features/navigation/DefaultUIStateSetup.ts:759) | tapAt fallback | `tap` | covered | |
| `input swipe X1 Y1 X2 Y2 ms` (features/prototype/pinConfirmation.ts:147) | swipeAt fallback | `swipe` | covered | |
| `input keyevent KEYCODE_*` and `keycombination` (features/action/InputKey.ts:419; features/action/ClearText.ts:471) | pressButton, sendKeys | `button`, `key` (HID usage), `type` (`clear?`), `select` | partial: raw Android keycodes, combinations and long press are in (`key {android_keycode, modifiers, long_press, hold_ms}`, native and stock); the e2e test and parity check are not done | #2437 |
| `input text` and asciiKeyEvents (utils/android-cmdline-tools/AndroidInputText.ts:38; utils/android-cmdline-tools/asciiKeyEvents.ts) | sendKeys eventAll, eventLast | `type` (`mode: keys\|paste\|auto`) | covered | |
| `ime list -s`, `ime enable`, `ime set`, `ime disable` (features/action/sendkeys/ImeRestore.ts:217) | AutoMobile IME install and restore | `ime` (`action: list|enable|disable|set|current|reset`) | covered (native and stock) |  |
| IME commit through CtrlProxy input connection, keyboard profiles (features/action/InstalledImeKeySession.ts:83) | sendKeys, keyboard | `type` (`mode: ime` and `ime_keys`), `keyboard_profiles`, `ime_action`, `keyboard` (`hide?`) | covered | #2516 |
| `input rotaryencoder scroll`, `input roll` (server/rotaryScrollTool.ts:135) | rotaryScroll | `rotary` | covered | |
| `input keyevent` for XR glasses and Wear keys (features/xr/GlassesInput.ts:60) | glassesInput, ambient | `xr`, `wear`, `button` | partial: `car_templates` not yet; `wear` has no native path | #2523 |
| `cmd clipboard get / set / clear` (features/action/Clipboard.ts:477) | clipboard | `clipboard_get`, `clipboard_set` | covered | |
| `screencap -p` (features/observe/TakeScreenshot.ts:869; features/observe/android/AndroidScreenshotCapture.ts:209) | screenshot, snapshotOf | `screenshot` (`backend?(auto\|native\|stock)`) | covered | |
| `screencap -d <display id>`, `cmd display get-displays`, `dumpsys SurfaceFlinger --display-id` (features/observe/android/AndroidPhysicalDisplayId.ts:17) | per-display capture | `screenshot` (`display?(main\|outer\|inner\|carplay\|car)`) | partial: stock path is the main display only | #2452 |
| `screenrecord`, `exec-out screenrecord -` to ffmpeg, then `pull` (features/video/PlatformVideoCaptureBackend.ts:885; features/video/FfmpegVideoProcessingBackend.ts:430) | videoRecording | `record_start`, `record_stop`, `record_save`, `recording_export` | covered | |
| `uiautomator dump` (features/accessibility/TalkBackToggle.ts:645; features/androidAuto/AdbAndroidAutoScreenDriver.ts:105) | observe fallback, hierarchy | `observe` (`backend: stock` is `uiautomator dump`), `a11y_tree` | covered | #2432 |
| `dumpsys window`, `dumpsys window windows`, `displays` (features/observe/Window.ts:249, :367; features/observe/collectors/DeviceStateCollector.ts:221) | window list, focus, display state | `observe`, `watch` | covered | |
| `dumpsys window policy` lock state; `dumpsys power` wakefulness (utils/android-cmdline-tools/AdbDeviceReadings.ts:133; daemon/sessionBroker/androidDeviceMutationResetPort.ts:258) | lock and screen state | `foreground` (resumed app, lock and screen state, wakefulness) | covered | #2447 |
| `dumpsys activity activities` resumed activity, back stack (features/observe/GetBackStack.ts:570) | getBackStack, foreground app | `foreground` (resumed activity), `tasks` (task list and back stack; native from API 30) | covered | #2447 |
| `dumpsys activity processes`, `dumpsys activity services` (features/observe/android/CachedPackageLiveness.ts:42; features/observe/android/CarAppTemplateReader.ts:338) | app liveness, car-app templates | `processes` (liveness), `none` (templates) | partial: Android Auto car-app templates missing | #2523 |
| `am task resize`, `cmd activity`, freeform and split settings (features/windowing/windowModeCommands.ts:45; features/windowing/FreeformSettings.ts) | windowMode | `window_mode` (`mode: fullscreen|freeform|pip|split`, `bounds?`, `side?`), `tasks` | partial: stock path only on Android | #2483 |
| `cmd device_state state`, `print-states` (features/observe/ObservationDisplay.ts:137; features/utility/SetPostureControl.ts:27) | setPosture | `fold` | covered | |
| `dumpsys gfxinfo <pkg>`, `reset` (features/observe/AwaitIdle.ts:130, :400; features/performance/PerformanceAudit.ts:308) | frame jank, idle wait | `frame_stats` | covered | |
| idle wait on the Android UI and frames (features/observe/AwaitIdle.ts) | awaitIdle | `wait_idle` (Android: emu's frame count, or `dumpsys gfxinfo` with `backend: stock`) | covered | #2448 |
| `dumpsys meminfo [--unreachable] <pkg>` (features/memory/MemoryMetricsCollector.ts:17) | memory metrics | `mem_meminfo`, `mem_leaks` | covered | |
| `am dumpheap` to an hprof file (features/profiling/AndroidHeapDump.ts:59) | heapDump | `mem_heap` (an hprof kept as a record, classes, retained sizes, leaks), `mem_artifacts` | covered | #669 |
| `perfetto --background`, trace files in /data/misc/perfetto-traces, `adb pull` (features/performanceTrace/perfettoDevice.ts:52) | performanceTrace, captureTrace | `trace_start`, `trace_stop`, `traces` | covered | #668 |
| `logcat -d -v brief --pid`, `-b crash`, `-b all -t`, `logcat -c` (server/AndroidSessionLogProvider.ts:113; features/action/CrashApp.ts:73; features/memory/MemoryMetricsCollector.ts:553) | getLogs | `logs` (Android: `lines?`, `bundle_id?`, `tag?`, `min_level?`, `buffer?`, `clear?`, `since?`, `regex?`, `backend?`) | covered: native (guest agent on logd's sockets, API 30+) and stock (`logcat -d -b`, `-c`) | #2477 |
| `dumpsys dropbox --print <tag>` (features/crashReports/AndroidDropboxCrashReportFinder.ts:39) | crash reports, ANRs | `crash_reports` | covered | |
| `getevent` touch track (features/record/android/DualTrackRecorder.ts:187) | recordDeviceGestures | `record_calls` (`touches`) | covered | #2521 |
| `input tap` then `dumpsys gfxinfo` timing (features/performance/TouchLatencyTracker.ts:211) | touch-to-pixel latency | `touch_latency` | covered | #2521 |
| `getprop`, `setprop` (ctrlProxy/AndroidInstallSettleGate.ts:49; features/deviceCondition/integritySignals.ts:104) | boot state, API level, integrity signals | `getprop`, `setprop` (stock and native: simee's own adb client), `integrity` (the 11 signals) | covered | |
| `adb shell <argv>` arbitrary command, with timeout (features/deviceCondition/injectorSupport.ts:13) | any in-device program | `exec` | covered | |
| `su`, `setenforce`, planted files for root-state faults (features/deviceCondition/rootStateInjector.ts:25) | rootState fault | `integrity` (planted `su` and `Superuser.apk` as apps see them), `fault` (`selinux_permissive`) | partial: build tags and bootloader state are the image's own | #2514 |
| `content query --uri` MediaStore (server/sharedStorageService.ts:939) | media index checks | `add_media` (reads MediaStore back), `content` | covered (native and stock) | #2476, #2775 |
| `content call --uri ... --method` (features/database/DatabaseInspector.ts:198; features/observe/android/CarAppTemplateReader.ts:520) | database inspector, SDK calls | `db_list`, `db_query`, `db_exec`, `content` | covered (native and stock) | #2476, #2775 |
| `content insert`, `cmd role add-role-holder`, contacts, calendar, call log seeding (features/contentSeed/SeedContent.ts:452) | seedContent | `seed` (contacts, calendar, call log, SMS), `content` (any row) | covered | #2512 |
| `sqlite3` on device for app databases (features/database/DatabaseInspector.ts) | database inspection | `db_query`, `db_exec` | covered | |
| `cmd jobscheduler run`, `dumpsys jobscheduler`, `dumpsys alarm` (features/backgroundWork/BackgroundWork.ts:95, :113, :157) | backgroundWork | `jobs` (`workers`, `run`, `run_worker`), `alarms` | covered | stock path (adb); the native path is open on #2513 |
| `dumpsys media_session`, `cmd media_session volume`, `input keyevent` media keys (features/media/MediaSessionController.ts) | mediaSession | `media_session`, `audio_volume` (`stream?`), `audio_state` | covered | #2520 |
| `dumpsys wear_service`, tiles, watch faces, complications (server/wearSurfaceTool.ts:158) | wearSurface | `wear` | covered: tiles, faces and complications set, removed and listed (stock path) | #2523 |
| `cmd car_service inject-vhal-event` (features/deviceCondition/vehicleProperties.ts:8) | vehicle state | `vehicle` | covered | |
| `am start -a ANDROID_AUTO_SETTINGS`, `svc power stayon`, `install-multiple` Android Auto APKs (features/androidAuto/AndroidAutoPhone.ts:143) | Android Auto phone setup | `car_prepare`, `car_start`, `car_stop` | covered | #2523 |
| `dumpsys accessibility`, `settings get secure enabled_accessibility_services`, `dumpsys package` for TalkBack (ctrlProxy/accessibility/AccessibilityDetector.ts:218; features/accessibility/TalkBackToggle.ts:319) | accessibility toggles, TalkBack | `accessibility` (`talkback` sets and reads; its prompt is `blocking_prompt`) | covered | none |
| `dumpsys user`, `settings` for CtrlProxy accessibility service enable (ctrlProxy/AndroidCtrlProxyAccessibility.ts:83) | install and enable CtrlProxy | `ctrlproxy` | covered | #2456 |
| `am instrument` for pointer dispatch (features/action/pointer/instrumentationDispatch.ts:15) | pointer and hover input | `pointer`, `touch` | covered | |
| `ps`, `top` host processes; `ps -axo` (daemon/processTable.ts:26) | daemon process table (host, not adb) | `processes` (device), `devices_usage` (host) | unverified | |
| `emulator -avd <name>` and flags (utils/android-cmdline-tools/EmulatorLauncher.ts:128) | provision and boot emulators | `boot` (`cold`, `wipe_data`, `gpu`, `memory_mb`, `cores`), `create` (`lcd`, `disk_mb`, `ram_mb`, `heap_mb`) | covered | #2515 |
| `avdmanager create avd`, `list avd` (utils/android-cmdline-tools/AvdManagerClient.ts:148) | provisionDevice, listDeviceImages | `create`, `devices`, `runtimes`, `device_types` | covered | |
| `sdkmanager --install` (utils/android-cmdline-tools/SdkManagerClient.ts:134) | system image provisioning | `tooling_check`, `tooling_stage`, `tooling_apply` | unverified | |
| emulator snapshots, `avd snapshot` (utils/android-cmdline-tools/AvdSnapshotService.ts:57) | boot from snapshot, deviceSnapshot | `device_snapshot` (apps, data and settings on both platforms; the whole machine through a stock emulator's `avd snapshot`), `clone`, `export`, `import` (a shut-down device) | partial: no whole-machine snapshot in simee's emu | #173 |

### simctl, devicectl and other host Apple tools (iOS)

| AutoMobile call (subcommand + flags, example source) | purpose | simee method | Status | Issue |
| --- | --- | --- | --- | --- |
| `simctl list devices --json` (`utils/ios-cmdline-tools/SimCtlClient.ts:524`) | device inventory, state, tvOS/watchOS/visionOS kinds | `devices` | covered | #2451 (stock path) |
| `simctl list runtimes [iOS] --json` (`utils/ios-cmdline-tools/SimCtlInventory.ts:992`) | installed runtimes | `runtimes` | covered | #2451 |
| `simctl list devicetypes --json` (`utils/ios-cmdline-tools/SimCtlInventory.ts:964`) | device types for create | `device_types` | covered | #2451 |
| `simctl create <name> <type> <runtime>` (`utils/ios-cmdline-tools/SimCtlCreation.ts:41`) | create simulator (incl. Apple TV/Watch/Vision provisioners) | `create` | covered | #2451 |
| `simctl clone <udid> <name>` (`utils/ios-cmdline-tools/SimCtlCreation.ts:17`) | clone from template | `clone` | covered | #2536 (e2e verify) |
| `simctl boot <udid>` (`features/utility/ios/IosSimulatorNetworkShaper.ts:508`; boot core in `utils/ios-cmdline-tools/SimCtlBoot.ts`) | boot | `boot` | covered | #2451 |
| `simctl bootstatus <udid> -b` (`utils/ios-cmdline-tools/SimCtlBoot.ts:508`) | wait for boot completion | `boot` (`ready: ui`, `timeout_s?`, `settle?`) | covered | #2485 |
| `simctl shutdown <udid>` (`utils/ios-cmdline-tools/SimCtlShutdown.ts:127`) | shut down | `shutdown` | covered | #2451 |
| `simctl erase <udid>` (`utils/ios-cmdline-tools/SimCtlShutdown.ts:392`) | factory reset | `erase` | covered | #2451 |
| `simctl delete <udid>` (`utils/ios-cmdline-tools/SimCtlShutdown.ts:425`) | delete simulator | `delete` | covered | #2451 |
| `simctl pair` / `pair_activate` / `unpair` / `list pairs` (`utils/ios-cmdline-tools/SimulatorPairs.ts:129`) | phone-watch pairs | `link`, `unlink`, `links` (docs say delete removes "CoreSimulator's pair"; params not checked) | unverified | #429, #540 |
| `simctl --set <path> ...` (`utils/ios-cmdline-tools/simctlArgs.ts:25`) | isolated device set | `set?` param on iOS methods | covered | none |
| `open -a Simulator` (`utils/ios-cmdline-tools/SimCtlClient.ts:1004`) | show Simulator.app | none needed: `boot` drives the simulator service with no Simulator.app (AGENTS.md); desktop shows the screen | covered | none |
| `xcrun --find simctl`, `xcrun --sdk iphonesimulator --show-sdk-version`, `launchctl managername` (`utils/ios-cmdline-tools/SimCtlClient.ts:481`, `SimCtlInventory.ts:352`, `SimCtlClient.ts:1066`) | tool and session probes | `tooling_check`, `tooling_xcode` | covered; the session probe decides whether to open Simulator.app, which simee never needs | |
| `simctl install <udid> <app>` (`utils/ios-cmdline-tools/SimCtlClient.ts:870`) | install .app | `install` | covered | #2451 |
| `simctl uninstall <udid> <bundle>` (`utils/ios-cmdline-tools/SimCtlClient.ts:884`) | uninstall | `uninstall` | covered | #2451 |
| `simctl launch <udid> <bundle>` (+ `SIMCTL_CHILD_` env, `--terminate-running-process`; `utils/ios-cmdline-tools/IosForegroundRestorer.ts:49`, env `SimCtlSupport.ts:164`) | launch or foreground app | `launch` (`restart?`, `args?`, `env?`) | covered | #2451 |
| `simctl terminate <udid> <bundle>` (`utils/ios-cmdline-tools/SimCtlClient.ts:852`) | terminate app | `terminate` | covered | #2451 |
| `simctl openurl <udid> <url>` (`utils/ios-cmdline-tools/SimulatorIosOpenUrlBackend.ts:17`) | open URL / deep link | `open_url` | covered | #2451 |
| `simctl listapps <udid>` (`utils/ios-cmdline-tools/SimCtlClient.ts:760`) | installed apps with type, paths, labels | `apps` (`type`: ids, labels, type, version, build), `app_info` (signing, entitlements, URL schemes) | covered | |
| `simctl get_app_container <udid> <bundle> app\|data` (`utils/ios-cmdline-tools/DeviceAppManager.ts:946`) | app bundle and data paths | `containers` (`sizes?`) | covered | none |
| `simctl io <udid> screenshot [--display=] <file>` (`utils/ios-cmdline-tools/SimCtlScreenshot.ts:207`) | screenshot | `screenshot` (`backend: auto\|native\|stock`; stock is `simctl io screenshot`) | partial: stock path shows the main display only; per-display `--display=` not shown in docs/api.md | #2544 |
| `simctl io <udid> enumerate` (`utils/ios-cmdline-tools/SimCtlClient.ts:922`) | list displays/screens, for the screen size | `observe` (`displays`: size, scale and rotation of each) | covered | |
| `simctl io <udid> recordVideo [--display=] <file>` (`features/video/FfmpegVideoProcessingBackend.ts:632`) | screen recording to file | `record_start`, `record_stop`, `recording_export` | covered: `recording_export {format: mp4}` writes one MP4, with sound when `record_start` had `audio` | #161, #2536 |
| `simctl ui <udid> appearance [light\|dark]` (`utils/ios-cmdline-tools/SimCtlClient.ts:931`) | set and read appearance | `appearance` (no `mode` reads) | covered |  |
| `simctl ui <udid> content_size [cat]` (`utils/ios-cmdline-tools/iosSettings.ts:54`) | Dynamic Type read/set | `content_size` (without `size`: a read) | covered | |
| `simctl ui <udid> increase_contrast [on\|off]` (`features/utility/AccessibilityDisplayPreferences.ts:394`) | increase contrast read/set | `increase_contrast`, `accessibility` (reads every field back) | covered | none |
| `simctl privacy <udid> grant\|revoke <service> <bundle>` (`features/deviceCondition/iosSimulatorConditionInjectors.ts:251`) | permissions | `privacy` (`action(grant\|revoke)`, `service`, `bundle_id`) | covered | #2451 |
| `simctl privacy <udid> reset all` (`daemon/sessionBroker/iosMinimalReset.ts:152`) | reset all permissions | `privacy {action: reset, service: all}` | covered | #2470 |
| `sqlite3 -readonly <TCC.db>` (`utils/ios-cmdline-tools/SimulatorTccSqliteClient.ts:501`) | read permission state | `privacy {action: read}` (TCC.db and locationd's clients.plist read in process) | covered | #2470 |
| `simctl push <udid> <bundle> <file>` (`utils/ios-cmdline-tools/SimCtlClient.ts:969`) | push notification payload | `push` | covered | #2451 |
| `simctl status_bar <udid> override --time ...` (`features/utility/SimctlStatusBarController.ts:23`) | override status bar | `status_bar` | covered | #2451 |
| `simctl status_bar <udid> clear` (`features/utility/SimctlStatusBarController.ts:60`) | clear overrides | `clear_status_bar` | covered | #2451 |
| `simctl status_bar <udid> list` (`features/utility/SimctlStatusBarController.ts:69`) | read current overrides | `status_bar` (`read`) | covered | #2536 |
| `simctl location <udid> set <lat>,<lon>` (`features/utility/device-state/LocationOperations.ts:318`) | set location | `location`, `location_route` | covered | #2451 |
| `simctl location <udid> clear` (`features/utility/MockLocationClear.ts:199`) | clear simulated location | `location {clear: true}` | covered | #2536 |
| `simctl addmedia <udid> <paths>` (`server/iosSimulatorMediaClient.ts:17`) | import photos/videos | `add_media` | covered (native and stock) | - |
| `simctl pbcopy <udid>` (`daemon/sessionBroker/iosResetNativePorts.ts:60`); pbpaste only in comments | clipboard set/clear | `clipboard_set`, `clipboard_get` | covered (native and stock) | - |
| `simctl keychain <udid> reset` (`utils/ios-cmdline-tools/IosSimulatorControlBackend.ts:31`) | clear keychain | `reset_keychain` | covered | |
| `simctl spawn <udid> log show ...` (`server/IosSimulatorSessionLogProvider.ts:166`) | unified log window, app logs | `logs` (`last?`, `since?`, `predicate?`, `regex?`, `stream?`, `backend?`) | covered: `since` is `log show --start` through CoreSimulator (native) or `simctl spawn` (stock) | #2477, #2536, #139 |
| `simctl spawn <udid> launchctl list` (`utils/ios-cmdline-tools/IosCrashBackend.ts:45`) | find app pid, running state | `app_state`, `wait_for_app_state`, `processes` | covered |  |
| `simctl spawn <udid> launchctl kill SIGKILL` / crash app (`features/action/IosAppLifecycle.ts:69`) | crash or kill app | `crash_app`, `background_app` (`kill?`), `kill` (iOS: pid) | covered |  |
| `simctl spawn <udid> defaults read\|write\|delete\|export` (`utils/ios-cmdline-tools/iosSettings.ts:112`, `deviceMutationKeyboardPriorReader.ts:77`) | preferences, keyboard prior state | `prefs_read`, `prefs_write`, `prefs_delete`, `prefs_batch` (`defaults_read/write` for device-wide domains) | covered | none |
| `simctl spawn <udid> notifyutil -p <name>` (`features/action/BiometricAuth.ts:485`) | Darwin notification, biometric match | `notify` (`name`, `state?`), `biometric` | covered | none |
| `simctl spawn <udid> <program> ...` (`utils/ios/carPlayProjection.ts:72`) | run program in device | `exec` (`program`, `args?`, `env?`) | covered | none |
| `simctl spawn ... launchctl` for VoiceOver and camera poster (`features/accessibility/VoiceOverToggle.ts:173`) | VoiceOver toggle, camera poster | `accessibility` (`voiceover`); `camera_link` for camera | covered: VoiceOver; the camera poster is unverified |  |
| `xcrun xctrace record --template ... --attach` (`features/performanceTrace/XctraceRecorder.ts:155`) | on-demand Instruments trace | `trace_start`, `trace_stop` | covered | #668 |
| `xcrun xctrace list templates` / `export --xpath` (`features/performanceTrace/XctraceRecorder.ts:232`, `:463`) | template check, trace summary | `trace_stop` (its summary), `perf_record_query` | covered | #668 |
| `xcrun devicectl list devices --json-output` (`utils/ios-cmdline-tools/DevicectlDeviceLister.ts:572`) | physical device discovery | `devices` | covered | #2505 |
| `devicectl device info details\|displays` (`utils/ios-cmdline-tools/DeviceAppManager.ts:904`, `DevicectlDisplayInfo.ts`) | device identity, display info | none | gap | #2505 |
| `devicectl device install app` / `uninstall app` (`utils/ios-cmdline-tools/DeviceAppManager.ts:503`, `:482`) | physical install/uninstall | `install`, `uninstall` | covered | #2506 |
| `devicectl device process launch [--terminate-existing]` / `terminate --pid` / `signal` (`utils/ios-cmdline-tools/DeviceAppManager.ts:559`, `:639`, `:828`) | physical launch, terminate, signal | `launch`, `terminate`, `kill` | covered | #2506 |
| `devicectl device info apps` / `info processes` (`utils/ios-cmdline-tools/DeviceAppManager.ts:401`, `:872`) | physical app and process lists | `apps`, `processes` | covered | #2506 |
| `devicectl device copy from` (`utils/ios-cmdline-tools/DeviceAppManager.ts:428`) | physical app files, crash logs | `crash_reports` | partial: no app files from a phone (`pull_file` is a simulator's) | #2509 |
| `devicectl device capture screenshot --destination` (`utils/ios-cmdline-tools/DevicectlDisplayScreenshot.ts:40`) | physical screenshot per display | `screenshot` | partial: the main display only | #2508 |
| `idevice_id`, `ideviceinstaller`, `iproxy` (`ctrlProxy/ios/IosDeviceDetector.ts:146`, `IosCtrlProxySetup.ts:258`, `IosTunnelClient.ts:198`) | physical discovery, runner install, port tunnel | none | gap | #2505, #2506, #2507 |
| `xcodebuild test-without-building` (`ctrlProxy/ios/IosCtrlProxyLaunch.ts:309`) | start the XCTest runner (CtrlProxy) | `ctrlproxy` | covered | #2455, #2458 |
| `plutil` (`utils/ios-cmdline-tools/PlistClient.ts:61`) | read Info.plist, entitlements | `app_info` (Info.plist version, name, URL schemes, entitlements) | covered: AutoMobile reads the plists of the app it installs and of its own agents; `prefs_read` reads the preference ones | |
| `codesign --verify\|--force --sign -` (`server/IosFilesFixtureInstaller.ts:143`, `features/networkFilter/NetworkFilterCodeSignVerifier.ts:51`) | signing check, ad-hoc sign fixture | `app_info` (signing) | covered: signing is read; the ad-hoc signing is of AutoMobile's own Files fixture app | |
| `xcode-select -p`, `ps`, `pgrep`, `lsof -iTCP` (`doctor/checks/ios.ts:177`, `ctrlProxy/ios/IosCtrlProxyProcessClient.ts:185`) | doctor, runner process discovery | `tooling_xcode`, `tooling_check` for Xcode; runner discovery needs `simee` ctrlproxy | unverified | #2458 |

### CtrlProxy requests (both platforms)

| CtrlProxy request type (platform, source file:line of its definition) | purpose | simee method | Status | Issue |
|---|---|---|---|---|
| `request_hierarchy` (Android WebSocketRequest.kt:24; iOS RequestType.swift:7) | Full accessibility view hierarchy | `observe` | covered | - |
| `request_hierarchy_if_stale` (Android WebSocketRequest.kt:34; iOS RequestType.swift:8) | Hierarchy only if changed since the client's last read | `watch` | covered | - |
| `set_hierarchy_interval` (Android WebSocketRequest.kt:42) | Set the Android hierarchy push interval | `watch` | not needed: `watch` debounces and pushes diffs itself; no interval knob | - |
| `set_hierarchy_poll_interval` (iOS RequestType.swift:9) | Set the iOS runner's hierarchy poll interval | `watch` | not needed: `watch` is triggered by AX notifications and simee's own input (#2119), not polled | - |
| `request_screenshot` (Android WebSocketRequest.kt:53; iOS RequestType.swift:10) | Screenshot | `screenshot` | covered | - |
| `request_tap_coordinates` (Android WebSocketRequest.kt:77; iOS RequestType.swift:13) | Tap at x,y | `tap` | covered | - |
| `request_swipe` (Android WebSocketRequest.kt:89; iOS RequestType.swift:14) | Swipe between two points | `swipe` | covered | - |
| `request_two_finger_swipe` (Android WebSocketRequest.kt:102; iOS RequestType.swift:15) | Two-finger swipe | `multi_touch` (`action: swipe`, two `fingers`) | covered | #1176 |
| `request_multi_finger_swipe` (iOS RequestType.swift:16) | Swipe with N fingers | `multi_touch` (`action: swipe`, 2 to 5 `fingers`) | covered | #1176 |
| `request_drag` (Android WebSocketRequest.kt:121; iOS RequestType.swift:17) | Press, hold, drag, release | `drag_and_drop` | covered | - |
| `request_pinch` (Android WebSocketRequest.kt:147; iOS RequestType.swift:18) | Pinch in or out | `pinch` | covered | - |
| `request_path_gesture` (iOS RequestType.swift:19) | Touch along a multi-point path | `drag_path` | covered | - |
| `request_gesture_start / request_gesture_move / request_gesture_end` (Android WebSocketRequest.kt:178) | Android: raw touch stream (down, move, up) for custom gestures | `touch` | covered | - |
| `request_set_text` (Android WebSocketRequest.kt:213; iOS RequestType.swift:22) | Replace a field's text | `act` (`set_text` on Android and iOS) | covered |  |
| `request_append_text` (iOS RequestType.swift:23) | Append text to a field | `act` (`append_text`, iOS) | covered |  |
| `request_clear_text` (iOS RequestType.swift:24) | Clear a field | `act` (`clear_text` on Android and iOS), `type` (`clear?`) | covered |  |
| `request_insert_text_state / request_insert_text / request_commit_text / request_cancel_ime_commit` (Android WebSocketRequest.kt:231) | Android IME: commit text grapheme by grapheme through the input connection, report and cancel pending commits | `type` (`mode: ime`) | covered | #2516 |
| `request_set_keyboard_profile / request_list_keyboard_profiles` (Android WebSocketRequest.kt:263) | Android IME keyboard profiles | `keyboard_profiles` | covered | #2516 |
| `request_ime_action` (Android WebSocketRequest.kt:277; iOS RequestType.swift:25) | Send the IME action (done, next, search, ...) | `ime_action` | covered |  |
| `request_select_all` (Android WebSocketRequest.kt:285; iOS RequestType.swift:26) | Select all text in the focused field | `select` (`extent: all`; Android and iOS) | covered |  |
| `request_keyboard` (iOS RequestType.swift:28) | iOS keyboard detect and close | `keyboard` (`hide?`: detect and close) | covered |  |
| `request_press_key` (iOS RequestType.swift:27) | Press one key | `key` | covered | - |
| `request_press_button` (iOS RequestType.swift:29) | Press a hardware button (home, volume, power, action, camera) | `button` | partial: `button` lists no `camera` for iPhone; other buttons verified in the method table only | unverified |
| `request_press_home` (iOS RequestType.swift:30) | Home button | `button` (button `home`) | covered | - |
| `request_press_back` (iOS RequestType.swift:31) | Back navigation on iOS | `button` | partial: `button` `back` is Android only; what the runner does for iOS back is not checked here | unverified |
| `request_shake` (iOS RequestType.swift:32) | Shake gesture on iOS | `shake` (iOS: UIKit's shake notification, native or stock) | covered | - |
| `request_recent_apps` (iOS RequestType.swift:33) | Open the iOS app switcher | `global_action` (`recents`) | covered | #2429 |
| `request_action` (Android WebSocketRequest.kt:311; iOS RequestType.swift:36) | Accessibility action on a node (click, long click, scroll, focus, custom, ...) | `act` (Android actions; iOS click, increment, scroll, custom, long press) | covered |  |
| `request_activate_accessibility_link` (Android WebSocketRequest.kt:340; iOS RequestType.swift:37) | Activate a link inside an accessibility element | `act` (`activate_link {text?, occurrence?}` on iOS) | partial: iOS only | #2429 |
| `request_click_focused_input` (Android WebSocketRequest.kt:307) | Click the focused input node | `act` with the key of observe's `focus` | partial: composed from `observe` and `act`; no single method | unverified |
| `request_hit_test` (Android WebSocketRequest.kt:349) | Node at a screen point | `hit_test` | covered | - |
| `request_launch_app` (iOS RequestType.swift:38) | Launch an app by bundle id | `launch` | covered | - |
| `request_reset_permissions` (iOS RequestType.swift:41) | Reset an app's privacy permissions | `privacy {action: reset}` | covered | #2470 |
| `request_rotate` (iOS RequestType.swift:44) | Rotate the device | `rotate` | covered | - |
| `request_location` (iOS RequestType.swift:45) | Set the simulated location | `location` | covered | - |
| `set_hinge_angle` (iOS RequestType.swift:46) | Set a foldable's hinge angle | `fold` | covered | - |
| `refresh_geometry` (iOS RequestType.swift:47) | Refresh the runner's cached screen geometry | none | not needed: the runner's own cache; `screen`, `safe_area` and `observe` read geometry live | - |
| `request_appearance` (iOS RequestType.swift:48) | Light or dark appearance | `appearance` | covered | - |
| `request_siri` (iOS RequestType.swift:49) | Send a Siri phrase | `siri` (iOS: the typed request XCUISiriService sends, from an in-device tool; no stock path) | covered | #2486 |
| `request_clipboard` (Android WebSocketRequest.kt:361; iOS RequestType.swift:52) | Clipboard copy, get, clear | `clipboard_get`, `clipboard_set` (clear is set with empty text) | covered | - |
| `request_device_info` (Android WebSocketRequest.kt:804) | Device model, screen and OS facts | `info`, `screen` | covered | - |
| `request_global_action` (Android WebSocketRequest.kt:782) | Back, home, recents, notifications and other global actions | `global_action` | covered | - |
| `request_installed_packages` (Android WebSocketRequest.kt:867) | List installed packages | `apps` | covered | - |
| `request_package_info` (Android WebSocketRequest.kt:875) | One package's version, SDK, activities, signing | `app_info` | covered |  |
| `request_launch_intent` (Android WebSocketRequest.kt:883) | Launch an app or intent | `launch` (`activity?`, `extras?`, `flags?`, `user?`), `intent` (`kind: start`) | covered: as the `am start -n` row | #2439 |
| `request_settings_get / request_settings_put / request_settings_list` (Android WebSocketRequest.kt:373) | Read, write and list Android settings by namespace | `settings` | covered | #2444 |
| `install_ca_cert / install_ca_cert_from_path / remove_ca_cert` (Android WebSocketRequest.kt:402) | Install and remove a user or system CA certificate | `cert_install`, `cert_remove`, `certs` | covered | - |
| `get_device_owner_status` (Android WebSocketRequest.kt:428) | Whether CtrlProxy is device owner (for CA install) | none | not needed: it gates CtrlProxy's device-admin cert install; `cert_install` writes the system store as root | - |
| `get_permission` (Android WebSocketRequest.kt:432) | Read (or request) one runtime permission's state | `privacy {action: read}` | covered (read; requesting is the app's) | #2470 |
| `get_current_focus` (Android WebSocketRequest.kt:444; iOS RequestType.swift:55) | Current accessibility focus | `observe` (frame `focus`) | covered | - |
| `get_traversal_order` (Android WebSocketRequest.kt:448; iOS RequestType.swift:56) | Accessibility traversal order | `observe` (node `order`) | covered | - |
| `add_highlight` (Android WebSocketRequest.kt:456; iOS RequestType.swift:57) | Draw a highlight over the screen | `highlight` (host-drawn shapes: `rect`, `circle`, `hand_drawn_circle`, `label`) | covered: screenshots, Linux streams and the desktop draw it; macOS streams and recordings don't yet | #2525 |
| `request_accessibility_focus / request_magic_tap / get_voiceover_state / set_voiceover_state` (iOS RequestType.swift:58) | iOS VoiceOver focus, magic tap and VoiceOver on/off state | `accessibility` (`voiceover` sets and reads), `screen_reader_nav` | partial: the focus moves by VoiceOver's gestures and is read back, not set on an element by name; no magic tap | #673 |
| `request_accessibility_audit` (iOS RequestType.swift:68) | XCUITest accessibility audit | `a11y_audit`, `contrast_check` | partial: simee's own rules, not Apple's audit | #672 |
| `request_sdk_trigger / request_sdk_observation / request_sdk_action / request_sdk_web_snapshot / request_sdk_web_action / get_sdk_capabilities` (Android WebSocketRequest.kt:688; iOS RequestType.swift:60) | In-app AutoMobile SDK relay: triggers, observations, actions, WebView snapshot and actions, capabilities | `sdk_request`, `sdk_capabilities`, `sdk_events` | covered | #2478, #2482 |
| `request_storekit` (iOS RequestType.swift:66) | StoreKit test session control | none | gap | #2510 |
| `list_preference_files` (Android WebSocketRequest.kt:645; iOS RequestType.swift:71) | List preference stores of an app | `prefs_stores` | covered | - |
| `get_preferences / get_preference` (Android WebSocketRequest.kt:652; iOS RequestType.swift:72) | Read all keys or one key of a store | `prefs_read` | covered | - |
| `set_preference` (Android WebSocketRequest.kt:750; iOS RequestType.swift:74) | Write one key | `prefs_write` | covered | - |
| `remove_preference` (Android WebSocketRequest.kt:761; iOS RequestType.swift:75) | Delete one key | `prefs_delete` | covered | - |
| `clear_preferences` (Android WebSocketRequest.kt:770; iOS RequestType.swift:76) | Clear a store | `prefs_batch` (delete ops) or `prefs_delete` | partial: no clear-whole-store call; delete each key in one `prefs_batch` | unverified |
| `list_data_stores / get_data_store` (Android WebSocketRequest.kt:701) | Android DataStore list and read | `prefs_stores`, `prefs_read` | covered | - |
| `subscribe_storage / unsubscribe_storage` (Android WebSocketRequest.kt:719) | Push on storage changes | `prefs_watch` | covered | - |
| `delete_keychain_item` (iOS RequestType.swift:77) | Delete one keychain item | `keychain_items` (`delete` by class, service, account and group) | covered | #2518 |
| `set_network_mock_rules` (Android WebSocketRequest.kt:829; iOS RequestType.swift:80) | Mock responses by rule | `network_mock` | covered | - |
| `set_network_error_simulation` (Android WebSocketRequest.kt:850; iOS RequestType.swift:82) | Simulate network errors | `network_mock`, `network_shape` | covered: HTTP errors, timeouts and TLS failures by mock rule, refused connections and DNS failures by `network_shape`'s `fail`, for a count or a time | - |
| `set_network_fault_rules` (iOS RequestType.swift:81) | Per-rule network faults | `network_mock` | partial: responses, delays, timeouts and TLS failures by rule, with `limit` and `duration_s`; no per-rule bandwidth, dropped bytes or closed connection | #4769 |
| `query_core_data` (iOS RequestType.swift:86) | Query Core Data entities | `db_query` with `core_data: true` (SQL over the entities) | covered | #2518 |
| `execute_sql` (iOS RequestType.swift:87) | Run SQL on an app database | `db_query` (read), `db_exec` (write) | covered | - |
| `list_databases` (iOS RequestType.swift:88) | List an app's databases | `db_list` | covered | - |
| `storage_capabilities` (iOS RequestType.swift:89) | Which storage kinds the app exposes | `db_list`, `prefs_stores` | not needed: the two list methods answer what exists | - |
| `list_tables / get_table_structure` (iOS RequestType.swift:90) | Tables and their columns | `db_tables` | covered | - |
| `get_table_data` (iOS RequestType.swift:91) | Rows of a table | `db_query` | covered | - |
| `start_recording / stop_recording` (Android WebSocketRequest.kt:894) | Screen recording | `record_start`, `record_stop` | covered | - |
| `set_recomposition_tracking` (Android WebSocketRequest.kt:812) | Count Compose recompositions | `ui_updates` | covered | - |
| `set_accessibility_flags` (Android WebSocketRequest.kt:819) | Set CtrlProxy accessibility-service flags (not-important views, view ids, windows) | none | not needed: simee's reader sets its own UiAutomation flags | - |
| `validate_frame_context` (Android WebSocketRequest.kt:793) | Validate a WebView frame context token | none | unverified | unverified |
| `reset_keystore / export_attestation / discover_keystore` (Android WebSocketRequest.kt:661) | Android keystore reset, attestation export, key discovery | `keystore` (`list`, `reset`, `attestation`), `sdk_request` (`keystore.reset`, by declared scope) | covered: `keystore` lists and deletes any alias from the host, with no provider in the app; only the app's own code knows its declared scopes | - |
| `show_prototype / dismiss_prototype / inspect_prototypes / patch_prototype` (Android WebSocketRequest.kt:485) | Prototype window: show, dismiss, inspect, patch | `prototype` | covered | #2529 |
| `save_prototype / pin_saved_prototype / list_saved_prototypes / delete_saved_prototype / clear_prototype_storage` (Android WebSocketRequest.kt:537) | Saved prototypes | `prototype` | covered | #2530 |
| `put_prototype_asset / put_prototype_asset_begin / put_prototype_asset_chunk / put_prototype_asset_commit / put_prototype_asset_abort / remove_prototype_asset` (Android WebSocketRequest.kt:578) | Prototype assets, whole or chunked | `prototype` | covered | #2530 |
| `put_prototype_media_item / list_prototype_media / read_prototype_media / remove_prototype_media` (simee's own, Android WebSocketRequest.kt) | Device media items: put, list, read, remove | `prototype` (`media`, and `simulate` of a pick or a capture) | covered | #4055 |
| `advance_prototype_clock` (Android WebSocketRequest.kt:902) | Advance a prototype's clock | `prototype` | covered | #2530 |
| `simulate_prototype_platform / queue_prototype_call_outcome` (Android WebSocketRequest.kt:911) | Prototype test-session platform and call-outcome control | `prototype` | covered | #2531 |

### Gaps without an issue

The gaps in AutoMobile's tools, options and resources have issues, in build order, in
[#4786](https://github.com/auto-mobile-oss/simee/issues/4786) (2026-12-23). What follows is the smaller rest,
which needs an issue before it is worked.

- adb: the unverified `pm has-feature` mapping.
- CtrlProxy: single-key preference clear, `validate_frame_context`.
- Daemon settings ([farm.md](farm.md#mapping-automobiles-daemon-settings)): a derived isolation suffix, PID and lock file
  paths, an HTTP port scan, log directory, format and level, the orphan watchdog and harness-private variables, the
  shared-namespace guard, device recovery on loss, a tool outputs directory, per-tool enable and disable lists, and the
  managed adb server flag.
