# ondevice: module map

<!-- One bullet per entry, sorted by name. The on-device parts: what runs inside the device (an APK, an XCTest bundle) rather than on the host. Everything here is MIT, like the rest of simee (#2453). -->

- `android/`: the Gradle build (`settings.gradle.kts`, the `gradle/libs.versions.toml` catalog, the wrapper). One module per directory, named in `settings.gradle.kts`; `placeholder/` (`dev.simee.ondevice.placeholder`) is an app with no code that builds an empty debug APK, until control-proxy and protocol (#2454), the prototype renderers, the SDK parts, junit-runner and the fixtures are added as modules.
- `ios/`: the xcodegen `project.yml` (`xcodegen generate` writes `OnDevice.xcodeproj`, not tracked). `Placeholder/App` is a host app and `Placeholder/UITests` an empty XCTest UI-test bundle (`dev.simee.ondevice.placeholder`), built for the simulator with `build-for-testing`, until control-proxy, sdk-wire, the runner and the fixtures (#2455) are added as directories and targets.
- `out/` (not tracked): `scripts/ondevice-build.sh`'s default output directory.

Built by `scripts/ondevice-build.sh` and by `ci.yml` (`ondevice-android`, and a step of `lint-test`); prerequisites and commands in docs/development.md "On-device projects".
