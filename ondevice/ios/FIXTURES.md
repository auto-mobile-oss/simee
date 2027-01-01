# iOS fixture apps

AutoMobile's iOS fixture apps, imported with the rest of `ondevice/ios` (#2488): small apps whose
screens and files AutoMobile's tools and simee's plans are checked against. Bundle ids and behavior are
unchanged. No built binaries are tracked.

All but `ExternalDisplayFixture`, which is simee's own (#6423), come from AutoMobile (`ios/<directory>`, commit `c3d9a7e29f26e7e1395431c38a91af09bd82b7b8`, the
same commit as the rest of this tree, `UPSTREAM.md`) under the Apache License 2.0.

| Directory | Bundle id | What it is |
| --- | --- | --- |
| `Playground/` | `dev.jasonpearson.automobile.Playground` | The general-purpose demo app: a searchable list, gesture, form, alert, accessibility and StoreKit demos, a Files picker, settings, and a share extension (`.ShareSink`). Links the in-app SDK |
| `CarPlayFixture/` | `dev.jasonpearson.automobile.CarPlayFixture` | A CarPlay charging app with list and grid tabs. Links the in-app SDK |
| `ExternalDisplayFixture/` | `dev.simee.externaldisplayfixture` | One scene on the device (teal) and one on an external display (orange), each naming its size; `external_display` is checked with it |
| `FilesFixture/` | `dev.jasonpearson.automobile.FilesFixture` | Owns a Documents folder the Files app shows |
| `UserDefaultsProbe/` | `com.automobile.userdefaults.probe` | Writes the preferences the app process reads to `Documents/observed.json` |
| `CameraPosterInjection/` | `dev.jasonpearson.automobile.camerafixture` (`CameraFixture.app`) | Reports what an app sees of the camera. With it, the two simulator libraries that feed an app a still picture: the poster and the gate that loads it |

What the Playground and the CarPlay fixture link is here too: `auto-mobile-sdk` (the in-app SDK),
`highlight-core` (the highlight's geometry) and `sdk-wire`. The Playground's Embedded Prototype screen is
left out (`UPSTREAM.md`).

`Playground/Sources/Resources/Fonts/ShantellSans.ttf` is the Shantell Sans font, under the SIL Open Font
License 1.1 (`Playground/licenses/ShantellSans-OFL.txt`).

## Building

Only Bazel builds them (docs/bazel.md "On-device iOS"), for the simulator:

```bash
scripts/ondevice-build.sh ios:fixtures            # the six apps into ondevice/out/ios/fixtures
bazel build //ondevice/ios/Playground             # one of them
```

`scripts/automobile-harness.sh <udid>` installs the built apps before it drives the device.

## Notifications

The Playground's Notifications screen (`NotificationsDemo.swift`, Demos > Notifications) is simee's own (#2471). Open it with
`automobile://playground/demos/notifications`, or launch the app with `PLAYGROUND_INITIAL_TAB=demos` and
`PLAYGROUND_DEEP_LINK=notifications` in its environment. The first post asks for the notification permission.

| Id | What it does or shows |
| --- | --- |
| `notifications_post_plain` | Posts `Build finished`, `All checks passed` |
| `notifications_post_message` | Posts `Ada`, `Lunch at noon?` as a communication notification: an incoming `INSendMessageIntent` with a sender and an avatar, donated and put on the content with `updating(from:)`, with a Reply action |
| `notifications_clear` | Takes both back and forgets what came of them |
| `notifications_posted` | `Posted: plain`, `message`, `not allowed`, or `failed: <domain> <code>` |
| `notifications_reply` | `Reply: <the last text a Reply sent>` |
| `notifications_opened` | `Opened: <the last one tapped>` |

Apple gives an app communication notifications by the Communication Notifications capability, the
`com.apple.developer.usernotifications.communication` entitlement, and `INSendMessageIntent` in `NSUserActivityTypes`. The
Playground has both. A simulator build is ad-hoc signed with the entitlement in it, as the CarPlay fixture's is; a build for a
phone needs a profile with the capability. Whether the simulator then draws the avatar is for a person to look at: Ada's is a
white A on orange, in place of the app's icon.

`playground_notifications_are_found_opened_answered_and_cleared` in `apps/simee/tests/e2e.rs` drives it.

## Fold

A page for `fold_stress` (#6421) that fits a foldable's screen, or breaks as it folds. Open it with `automobile://playground/demos/fold?mode=good`:

| Mode | What it does |
| --- | --- |
| `good` | Fills the screen in use, a button in its bottom corner |
| `crash` | Ends when the screens swap twice within 2.5 s, which a whole close and open at the check's pace can do |
| `stale` | Keeps the size of the screen it was opened on |

## Plans

`Playground/test-plans/` has a plan that searches the Playground's list and opens what it finds, and a
control that must fail at its second step (docs/development.md "On-device projects").

## Motion

A list over a text field for `recording_motion` (#6418). Open it with `automobile://playground/demos/motion?mode=good`:

| Mode | What it does |
| --- | --- |
| `good` | The list goes with the finger, and the page with the keyboard |
| `lag` | The list goes where the finger took it, 180 ms later |
| `jump` | The page is at its new place at once when the keyboard comes, instead of moving with it |
