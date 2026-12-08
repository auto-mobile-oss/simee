# Android fixture apps

AutoMobile's Android fixture apps, imported source-only (#2487): deterministic apps whose screens
AutoMobile's tools and plans are checked against. Package names, application ids and behavior are
unchanged, so AutoMobile's plans and its harness (`scripts/automobile-harness-android.sh`) find them
as before. No built binaries are tracked: `scripts/ondevice-build.sh android` builds the APKs.

## Origin and license

All seven come from AutoMobile (`android/<directory>` in github.com/kaeawc/auto-mobile, commit
`c3d9a7e29f26e7e1395431c38a91af09bd82b7b8`, 2026-12-08) under the **Apache License 2.0**
([LICENSE-Apache-2.0](LICENSE-Apache-2.0)), copyright 2025 Zillow, Inc. and 2025-2026 Jason Pearson.
Simee's own code is MIT; these directories are not relicensed, because the copyright is not
simee's alone. The license applies to every file under the directories below.

| Directory | Application id | What it is | Builds now |
| --- | --- | --- | --- |
| `playground/` (14 modules, `playground/app` is the app) | `dev.jasonpearson.automobile.playground` | The general-purpose demo app: login, home, discover, settings, media player, slides, onboarding, demos | needs the SDK |
| `automotive-fixture/` | `dev.jasonpearson.automobile.automotivefixture` | Android Automotive OS: media browse tree, Car App Library templates | needs the SDK (debug source set) |
| `glasses-fixture/` | `dev.jasonpearson.automobile.glassesfixture` | Android XR glasses input | yes |
| `killprofile-fixture/` | `dev.jasonpearson.automobile.killprofilefixture` | Background-survival checks (WorkManager) | yes |
| `leanback-fixture/` | `dev.jasonpearson.automobile.leanbackfixture` | Android TV, Leanback `BrowseSupportFragment` | needs the SDK |
| `tv-fixture/` | `dev.jasonpearson.automobile.tvfixture` | Android TV, Compose for TV | needs the SDK |
| `wear-fixture/` | `dev.jasonpearson.automobile.wearfixture` | Wear OS: list, crown picker, tile, complication, ongoing activity | yes |

Third-party assets inside `playground/`: `design/assets` carries the Shantell Sans font
(`shantell_sans.ttf`; upstream's license is the SIL Open Font License 1.1, and AutoMobile ships no
separate notice for it). The two `.webm` clips, the QR code, the launcher art and `art/` (the playground README's screenshots) are AutoMobile's.

## What changed from upstream

- Build files name the shared Android defaults through `ondevice/android/build.gradle.kts` instead
  of AutoMobile's `automobile.*` convention plugins; the `robolectric-sdk-pin` and signing
  conventions are dropped (debug builds only, no release signing). Versions come from this tree's
  `gradle/libs.versions.toml`.
- Nothing else: sources, resources, manifests and unit tests are as upstream.

## The SDK dependency

`automotive-fixture`, `leanback-fixture`, `tv-fixture` and every `playground` module depend on
AutoMobile's SDK (`:auto-mobile-sdk`, which needs `:protocol`), and `playground` also on
`:junit-runner` and `:prototype-compose`. Those modules are imported by other issues (#2454, #2490,
#2527), not this one. `settings.gradle.kts` includes the dependent fixtures only when
`ondevice/android/auto-mobile-sdk/` exists, so they start building the moment the SDK lands; until
then they are source in the tree that CI does not compile. A change to them is not checked until that
happens.

## Building

```bash
scripts/ondevice-build.sh android            # every module's debug APK into ondevice/out/android
(cd ondevice/android && ./gradlew :wear-fixture:assembleDebug)
```

The APK file names are the module path with `/` as `-`: `wear-fixture-debug.apk`,
`playground-app-debug.apk`.
