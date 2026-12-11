# Audio interruptions, focus and headset routes

Where simee can send the events `audio_event` names
([#2953](https://github.com/auto-mobile-oss/simee/issues/2953)), so an app under test reacts as it
would on a phone, and what was measured to decide each one.

- Measured 2026-12-10 on an Apple silicon Mac, an AVD of `system-images;android-36;google_apis;arm64-v8a`
  booted under simee's emu, with the sample app in [audio-events/](audio-events/).

## Verdict

| Kind | Android | iOS |
| --- | --- | --- |
| `focus_loss`, `focus_loss_transient`, `focus_gain` | **Shipped.** simee's guest agent asks AudioService for focus as shell and holds it | Waits for the in-process audio shim (#2948) |
| `interruption_begin`, `interruption_end` | **Shipped.** The focus a voice call takes: `AUDIOFOCUS_GAIN_TRANSIENT`, `USAGE_VOICE_COMMUNICATION` | Waits for #2948 |
| `headset_connect`, `headset_disconnect` | Needs a decision: the image's audio policy declares no wired headset | Waits for #2948 |
| `bluetooth_connect`, `bluetooth_disconnect` | Waits for emu's Bluetooth controller (#2960) | Waits for #2948 |

## Android

**Focus.** No shell command takes audio focus: `cmd audio` (volumes, ringer mode, surround,
sound dose) and `cmd media_session` (media keys, volume) have none. `IAudioService.requestAudioFocus`
works from an app_process as shell, with the calling package `com.android.shell`, a binder the
caller keeps and no focus dispatcher: the app holding focus logs `focus loss_transient` and, after
`abandonAudioFocus`, `focus gain`. AudioService abandons a dead client's request, so the holder has
to keep running: the settings agent, which already runs per device, holds it (`audio_focus` op).
A permanent loss takes the app out of the focus stack, so a later abandon sends it nothing.

**Wired headset.** `/vendor/etc/primary_audio_policy_configuration.xml` declares only `Speaker`,
`Telephony Tx`, `Built-In Mic`, `Telephony Rx` and `FM Tuner`. `IAudioService.setWiredDeviceConnectionState`
(shell holds `MODIFY_AUDIO_ROUTING`) reaches the policy manager, which answers "could not find HW
module for device type AUDIO_DEVICE_OUT_WIRED_HEADSET", and AudioService logs "APM failed to make
available device 0x4": no route, no `AudioDeviceCallback`, no broadcast. A jack on emu's virtio-snd
(which answers `R_JACK_INFO` with none) would end in the same policy manager. `setTestDeviceConnectionState`
sends `ACTION_HEADSET_PLUG` for a disconnect only; its connect throws in `SoundDoseHelper` as shell
(a `PendingIntent` as package `android`), and it never changes the routes either. A real headset
route needs the guest's audio policy to declare one: an overlay of the vendor policy file, or a
policy emu serves. That is the decision #2953 leaves open.

## Sample app

[audio-events/android/](audio-events/android/): one activity that requests media focus on start
and logs, under the tag `SimeeAudio`, each focus change, each output device added or removed
(`AudioDeviceCallback`), `ACTION_HEADSET_PLUG` and `ACTION_AUDIO_BECOMING_NOISY`. Built with javac,
d8 and aapt2, no Gradle.

## Reproduce

```bash
docs/research/audio-events/android/build.sh /tmp/audioevents     # prints the APK
adb -s emulator-5554 install -r /tmp/audioevents/audioevents.apk
adb -s emulator-5554 shell am start -W -n dev.simee.audioevents/.MainActivity
simee call audio_event '{"device":"<avd>","kind":"interruption_begin"}'
simee call audio_event '{"device":"<avd>","kind":"interruption_end"}'
adb -s emulator-5554 logcat -d -s SimeeAudio   # focus loss_transient, focus gain
```
