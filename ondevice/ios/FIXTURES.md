# iOS fixture apps

AutoMobile's iOS fixture apps, imported with the rest of `ondevice/ios` (#2488): small apps whose
screens and files AutoMobile's tools and simee's plans are checked against. Bundle ids and behavior are
unchanged. No built binaries are tracked.

All five come from AutoMobile (`ios/<directory>`, commit `c3d9a7e29f26e7e1395431c38a91af09bd82b7b8`, the
same commit as the rest of this tree, `UPSTREAM.md`) under the Apache License 2.0.

| Directory | Bundle id | What it is |
| --- | --- | --- |
| `Playground/` | `dev.jasonpearson.automobile.Playground` | The general-purpose demo app: a searchable list, gesture, form, alert, accessibility and StoreKit demos, a Files picker, settings, and a share extension (`.ShareSink`). Links the in-app SDK |
| `CarPlayFixture/` | `dev.jasonpearson.automobile.CarPlayFixture` | A CarPlay charging app with list and grid tabs. Links the in-app SDK |
| `FilesFixture/` | `dev.jasonpearson.automobile.FilesFixture` | Owns a Documents folder the Files app shows |
| `UserDefaultsProbe/` | `com.automobile.userdefaults.probe` | Writes the preferences the app process reads to `Documents/observed.json` |
| `CameraPosterInjection/` | `dev.jasonpearson.automobile.camerafixture` (`CameraFixture.app`) | Reports what an app sees of the camera. With it, the two simulator libraries that feed an app a still picture: the poster and the gate that loads it |

What the Playground and the CarPlay fixture link is here too: `auto-mobile-sdk` (the in-app SDK),
`highlight-core` (the highlight's geometry), `sdk-wire`, and for the Playground's Embedded Prototype
screen the renderer in `prototype-agent` and the sample in `ondevice/samples/prototype-embedding/ios`.

`Playground/Sources/Resources/Fonts/ShantellSans.ttf` is the Shantell Sans font, under the SIL Open Font
License 1.1 (`Playground/licenses/ShantellSans-OFL.txt`).

## Building

Only Bazel builds them (docs/bazel.md "On-device iOS"), for the simulator:

```bash
scripts/ondevice-build.sh ios:fixtures            # the five apps into ondevice/out/ios/fixtures
bazel build //ondevice/ios/Playground             # one of them
```

`scripts/automobile-harness.sh <udid>` installs the built apps before it drives the device.

## Plans

`Playground/test-plans/` has a plan that searches the Playground's list and opens what it finds, and a
control that must fail at its second step (docs/development.md "On-device projects").
