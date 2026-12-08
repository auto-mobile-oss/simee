# ondevice: module map

<!-- One bullet per entry, sorted by name. The on-device parts: what runs inside the device (an APK, an XCTest bundle) rather than on the host. Simee's own code here is MIT, like the rest of simee (#2453); the imported AutoMobile fixtures stay Apache-2.0 (android/FIXTURES.md). -->

- `android/`: the Gradle build (`settings.gradle.kts`, the `gradle/libs.versions.toml` catalog, the wrapper). One module per directory, named in `settings.gradle.kts`; `placeholder/` (`dev.simee.ondevice.placeholder`) is an app with no code that builds an empty debug APK, until control-proxy and protocol (#2454), the prototype renderers, the SDK parts and junit-runner are added as modules. `glasses-fixture`, `killprofile-fixture` and `wear-fixture` build; `automotive-fixture`, `leanback-fixture`, `tv-fixture` and the 14 `playground` modules are imported and join the build when `auto-mobile-sdk/` exists (#2487; [android/FIXTURES.md](android/FIXTURES.md), which also records their origin and Apache-2.0 license).
- `ios/`: the xcodegen `project.yml` (`xcodegen generate` writes `OnDevice.xcodeproj`, not tracked). `Placeholder/App` is a host app and `Placeholder/UITests` an empty XCTest UI-test bundle (`dev.simee.ondevice.placeholder`), built for the simulator with `build-for-testing`, until control-proxy, sdk-wire, the runner and the fixtures (#2455) are added as directories and targets.
- `out/` (not tracked): `scripts/ondevice-build.sh`'s default output directory.

Built by `scripts/ondevice-build.sh` and by `ci.yml` (`ondevice-android`, and a step of `lint-test`); prerequisites and commands in docs/development.md "On-device projects".
