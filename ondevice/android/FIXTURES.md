# Android fixture apps

AutoMobile's Android fixture apps, imported with the rest of `ondevice/android` (#2487): deterministic
apps whose screens AutoMobile's tools and plans are checked against. Package names, application ids
and behavior are unchanged, so AutoMobile's plans and its harness (`scripts/automobile-harness-android.sh`)
find them as before. No built binaries are tracked: `scripts/ondevice-build.sh android` builds the APKs.

## Origin and license

All seven come from AutoMobile (`android/<directory>`, commit `c3d9a7e29f26e7e1395431c38a91af09bd82b7b8`,
the same commit as the rest of this tree, `UPSTREAM.md`) under the Apache License 2.0
(`ondevice/android/LICENSE`), like the rest of simee.

| Directory | Application id | What it is |
| --- | --- | --- |
| `playground/` (14 modules, `playground/app` is the app) | `dev.jasonpearson.automobile.playground` | The general-purpose demo app: login, home, discover, settings, media player, slides, onboarding, demos |
| `automotive-fixture/` | `dev.jasonpearson.automobile.automotivefixture` | Android Automotive OS: media browse tree, Car App Library templates |
| `glasses-fixture/` | `dev.jasonpearson.automobile.glassesfixture` | Android XR glasses input |
| `killprofile-fixture/` | `dev.jasonpearson.automobile.killprofilefixture` | Background-survival checks (WorkManager) |
| `leanback-fixture/` | `dev.jasonpearson.automobile.leanbackfixture` | Android TV, Leanback `BrowseSupportFragment` |
| `tv-fixture/` | `dev.jasonpearson.automobile.tvfixture` | Android TV, Compose for TV |
| `wear-fixture/` | `dev.jasonpearson.automobile.wearfixture` | Wear OS: list, crown picker, tile, complication, ongoing activity |

`android-test-fixture/` is simee's own (`dev.jasonpearson.automobile.androidtestfixture`): an androidTest suite, whose test APK
is `suite/`, with a crash and a hang in it for `android_test` (#5475, `scripts/android-test-check.sh`).

Third-party assets inside `playground/`: `design/assets` carries the Shantell Sans font
(`shantell_sans.ttf`; upstream's license is the SIL Open Font License 1.1, and AutoMobile ships no
separate notice for it). The two `.webm` clips, the QR code, the launcher art and `art/` (the
playground README's screenshots) are AutoMobile's.

## What changed from upstream

Nothing in the sources, resources, manifests, or unit tests but the screens below; Bazel builds them in place of
upstream's Gradle files (#4732). The
playground's `demos` module also compiles AutoMobile's prototype-embedding sample (Android half only,
at `ondevice/samples/prototype-embedding/`, the path upstream's build file reads).
`scripts/ondevice-build.sh` names a nested module's APK for its path (`playground-app-debug.apk`),
because `app-debug.apk` would collide.

simee added the Playground's Accessibility Fields screen (#4466) and its Notifications screen (#2471).

## Notifications

The Playground's Notifications screen (`NotificationsActivity`) opens with `automobile://notifications`, with no login: a host of
its own, since every `automobile://playground` link is `MainActivity`'s. The first post asks for the notification permission
(API 33 and later). Its ids are the app's (`dev.jasonpearson.automobile.playground:id/...`):

| Id | What it does or shows |
| --- | --- |
| `notifications_post_plain` | Posts `Build finished`, `All checks passed` |
| `notifications_post_message` | Posts a conversation from `Ada`, `Lunch at noon?`: `MessagingStyle`, a long-lived shortcut, an avatar and a Reply action |
| `notifications_post_group` | Posts a group conversation titled `Lunch club`, whose last message is Grace's `Booked a table`. Android lists its title as `Lunch club: Grace`; its row in the shade says `Lunch club` |
| `notifications_post_bubble` | Posts a conversation from `Grace`, `Pop this open`, with a bubble |
| `notifications_clear` | Takes them all back, their shortcuts too, and forgets what came of them |
| `notifications_posted` | `Posted: plain`, `message`, `group`, `bubble` or `not allowed` |
| `notifications_reply` | `Reply: <the last text a Reply sent>` |
| `notifications_opened` | `Opened: <the last one tapped>` |

A bubble floats only where bubbles are allowed for the app: `adb shell cmd notification set_bubbles
dev.jasonpearson.automobile.playground 1`, and `0` to put it back. That the conversations are in the shade's Conversations
section (Android 11 and later) and that the bubble floats is for a person to look at.

`playground_notifications_are_found_opened_answered_and_cleared` and `a_playground_conversation_is_answered_through_stock` in
`apps/simee/tests/e2e_android.rs` drive it.

## Fold

A page for `fold_stress` (#6421) that fits a foldable's screen, or breaks as it folds. Open it with `automobile://fold?mode=good`:

| Mode | What it does |
| --- | --- |
| `good` | Fills the screen in use, a button in its bottom corner |
| `crash` | Ends when a fold is turned around midway: two swaps of the screens within 0.9 s |
| `stale` | Keeps the size of the screen it was opened on |

## On a device, every week

`x86-images.yml`'s `fixtures` job (#4108) installs `wear-fixture`, `automotive-fixture` and `glasses-fixture` from main's newest
build on a new watch, car and XR headset on emu's x86 board on KVM, and uses them with simee's own commands
(`scripts/ci/x86-fixture-smoke.sh`): the watch's list, crown, tile and ambient mode, the car's list and its blocked screen while
driving, and the headset's launch and picture. The texts it looks for are in each app's catalog, so a change there goes with a change to the script.

## Building

```bash
scripts/ondevice-build.sh android            # every module's debug APK into ondevice/out/android
bazel build --config=android //ondevice/android/wear-fixture
```

CI builds and uploads every APK (`ondevice-android-apks`). The fixtures' own unit tests
(Robolectric) are not part of `scripts/ondevice-build.sh --test`.

## Motion

A list over a text field for `recording_motion` (#6418). Open it with `automobile://motion?mode=good`:

| Mode | What it does |
| --- | --- |
| `good` | The list goes with the finger, and the page with the keyboard |
| `lag` | The list goes where the finger took it, 180 ms later |
| `jump` | The page is at its new place at once when the keyboard comes, instead of moving with it |
