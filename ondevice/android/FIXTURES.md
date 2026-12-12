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

Third-party assets inside `playground/`: `design/assets` carries the Shantell Sans font
(`shantell_sans.ttf`; upstream's license is the SIL Open Font License 1.1, and AutoMobile ships no
separate notice for it). The two `.webm` clips, the QR code, the launcher art and `art/` (the
playground README's screenshots) are AutoMobile's.

## What changed from upstream

Nothing in the sources, resources, manifests, unit tests or Gradle files: the modules use the same
`build-logic` convention plugins as the others and are all included in `settings.gradle.kts`. The
playground's `demos` module also compiles AutoMobile's prototype-embedding sample (Android half only,
at `ondevice/samples/prototype-embedding/`, the path upstream's build file reaches from the module).
`scripts/ondevice-build.sh` names a nested module's APK for its path (`playground-app-debug.apk`),
because `app-debug.apk` would collide.

## Building

```bash
scripts/ondevice-build.sh android            # every module's debug APK into ondevice/out/android
(cd ondevice/android && ./gradlew :wear-fixture:assembleDebug)
```

CI builds and uploads every APK (`ondevice-android-apks`). The fixtures' own unit tests
(Robolectric) are not part of `scripts/ondevice-build.sh --test`.
