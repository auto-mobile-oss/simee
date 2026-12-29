# Testing real push notifications

A push test can mean two different things, and simee has separate tools for them:

| Question | Use |
| --- | --- |
| Does the app handle this payload? | `push`, `notification_post`: simee hands the payload to the device itself |
| Does the backend send the right push, and does it arrive? | The real path: backend, then FCM or APNs, then the device. `push_readiness` says whether the device can receive it |

`push` and `notification_post` are injection. No server is involved, so they can't show what a server sent, what content
it chose, or that it sent nothing. A test of the backend needs the real path below.

## Is the device ready? (`push_readiness`)

When a real push doesn't arrive, "no notification" looks the same whether the backend, the device or the app is at fault. Ask
the device first:

```bash
simee push-readiness Pixel com.example.app
```

The answer is `{platform, bundle_id, ready, failing, unknown, checks}`. Each check is `{name, ok, value, hint}`, and the hint of a
failing check says what to do about it. The call only reads: it needs no root, changes nothing and sends nothing.

- `ok: null` means the check couldn't be read, and the hint says why. One failed read never fails the call.
- `ready` is true only when every check is `ok: true`. An unknown check makes it false, as a failing one does: simee doesn't call
  a device ready on a guess. `failing` and `unknown` name the two kinds, so a test can stop on the first and log the second.
- `ready: true` is about the device and the app. It says nothing about the backend's credentials or the token it sends to.

## Android: FCM

1. **Image.** Use a `google_apis` or `google_apis_playstore` system image. Google asks for an emulator image with Google APIs
   ([Set up a Firebase Cloud Messaging client app on Android](https://firebase.google.com/docs/cloud-messaging/android/client)). A `default` image has no
   Google Play services, so FCM can't reach it. No root is needed for the real path, so a Play Store image, which has none, works. (`push`,
   the injection, does need root, and so a `google_apis` image.)
2. **App.** The app registers with FCM through the Firebase SDK and gives its registration token to your backend, as it does on a phone.
   From Android 13 it also needs the user's `POST_NOTIFICATIONS` permission to show anything (the same page).
3. **Backend.** It sends to that token through FCM. simee has no part in this and never reads the token out.
4. **Check.** `push_readiness`, then send, then wait for the notification with `notification {action: wait}` (take the `cursor` from
   `notifications_watch` before you send).

| Check | Passes when | If it fails |
| --- | --- | --- |
| `play_services` | Google Play services is installed and enabled; the value has its version | Use a `google_apis*` image, or `pm enable com.google.android.gms` |
| `push_connection` | Play services says it is connected to Google's push service. The value says how long it has been, and when its next heartbeat is due (it doesn't print the last one's time) | Give the device network access and wait: it connects by itself |
| `app_installed` | The app is installed | Install it |
| `app_can_receive` | The app is neither stopped nor disabled. Android delivers nothing to an app that was force-stopped, or not launched since it was installed | Launch it, or `pm enable` it |
| `fcm_receiver` | The app has a receiver for `com.google.android.c2dm.intent.RECEIVE`, which the Firebase SDK adds | Add the Firebase Messaging SDK |
| `fcm_registration` | The Firebase SDK stored a token in the app's own files (below) | Launch the app so that it asks for a token |
| `notification_permission` | `POST_NOTIFICATIONS` is granted, or the device is older than API 33 | Allow the app's request, or `notification_policy` with `enabled: true` |
| `notifications_enabled` | The app's notifications are on | As above |
| `notification_channels` | None of the app's channels is blocked; the value lists each with its importance | Turn the channel on in the app's notification settings |

Play services lists no registered apps in its dumps (25.26.35, API 36), so `fcm_registration` counts the tokens in the Firebase SDK's store
in the app
([`Store.java`](https://github.com/firebase/firebase-android-sdk/blob/main/firebase-messaging/src/main/java/com/google/firebase/messaging/Store.java)).
It counts on the device, so no token leaves it. Without root only a debuggable build's files can be read (`run-as`): for a release build the
check is unknown and `ready` is false. There, check that your backend got the app's token, and that `fcm_registration` is all that `unknown` names.

To look at Play services' connection by hand:

```bash
adb -s emulator-5554 shell dumpsys activity service com.google.android.gms/.gcm.GcmService
```

That dump can hold identifiers of the device: don't paste it into a public issue.

## iOS: APNs in the simulator

Xcode 14 added remote notifications to the simulator
([Xcode 14 release notes](https://developer.apple.com/documentation/xcode-release-notes/xcode-14-release-notes)).

1. **Host and runtime.** macOS 13 or later on a Mac with Apple silicon or a T2 chip, Xcode 14 or later, and an iOS 16 or later simulator (the same
   notes). simee can't tell whether an Intel Mac has a T2 chip, so there the `host` check is unknown.
2. **App.** Its build needs the
   [`aps-environment` entitlement](https://developer.apple.com/documentation/bundleresources/entitlements/aps-environment) with the value `development`:
   Xcode adds it with the Push Notifications capability. The app calls `registerForRemoteNotifications` and gives the token it gets to your backend.
   Each simulator gets a token of its own, and it may be longer than a phone's (the release notes): don't assume a length.
3. **Backend.** It sends to Apple's sandbox gateway, `api.sandbox.push.apple.com`
   ([Sending notification requests to APNs](https://developer.apple.com/documentation/usernotifications/sending-notification-requests-to-apns)). The
   simulator works with the sandbox, not with the production gateway.
4. **Check.** `push_readiness`, then send, then `notification {action: wait}`.

| Check | Passes when | If it fails |
| --- | --- | --- |
| `host` | The Mac has Apple silicon (also when simee itself runs under Rosetta), macOS 13+ and Xcode 14+ | Update, or run on an Apple silicon Mac |
| `runtime` | The simulator runs iOS 16 or later. Unknown for tvOS, watchOS and visionOS, which the notes don't mention | Use a newer runtime |
| `app_installed` | The app is installed | Install it |
| `aps_environment` | The installed executable's entitlement is `development` (read from a simulator build's `__entitlements` section, else its signature) | Add the Push Notifications capability and rebuild |
| `apns_registration` | The simulator keeps a device token for the app (`token`). It fails with `asked` while Apple's push service hasn't answered and with `never` when iOS has no request from the app since it was installed, or the app asked without the entitlement; uninstalling the app removes the registration. The token itself is never read out | `asked`: see below. `never`: launch the app so that it calls `registerForRemoteNotifications` |
| `notification_authorization` | The app may show notifications: `granted`, `ephemeral` (an App Clip's) or `provisional`, which iOS delivers quietly, to Notification Center alone. It fails for `denied` and `not_determined` (the app never asked) | `simee privacy <device> grant notifications <app>`, or accept the app's request |
| `notification_settings` | Alerts are on, and shown in at least one place: as a banner, on the lock screen or in Notification Center. The value has these, the badge and the sound | Turn them on in Settings > Notifications on the device; an app that never asked for alerts has to ask |

The first token of a new simulator can take a while. On iPhone 17 simulators with iOS 26.5 it came within 16 seconds (three simulators). With iOS 27.2 one
new simulator had it within 30 seconds and two had none after 3 minutes; one of those two was rebooted, and had it within 5 seconds of the next launch
(2026-12-29; why is not known). So when `apns_registration` stays at `asked`, reboot the simulator and launch the app again. `token` says that Apple gave
the app an address, not that a push arrived: send one to be sure.

A check is unknown only where its read fails, and `host` on an Intel Mac.
simee reads the registration and the notification settings on iPhone and iPad simulators only (`privacy` with `read` shows the same settings).

`push_readiness` refuses a physical iPhone: the entitlements, the registration and the settings it reads are files of the simulator on the host.

## Ask for a device that can

A session's or a pool's `requirements` take `capabilities: ["real_push"]`
([session-broker.md](design/session-broker.md#requirement)):

```json
{"requirements": {"platform": "android", "form_factor": "phone", "capabilities": ["real_push"]}}
```

On Android only devices of a `google_apis*` image match, and a new one is made from such an image. On iOS the host has to be an Apple silicon Mac with
macOS 13 or later and the runtime iOS 16 or later. A physical Android phone never matches, though it may well get pushes: it has no system image
to go by. `push_readiness` does answer for one. Images for watches, TVs, cars and headsets don't match, even where they have Play services, because simee goes by the image's tag. Without
the capability nothing about the choice of a device changes.
