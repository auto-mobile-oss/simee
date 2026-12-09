# ondevice: module map

<!-- One bullet per entry, sorted by name. The on-device parts: what runs inside the device (an APK, an XCTest bundle) rather than on the host. Everything here is Apache-2.0 like the rest of simee; `android/` is imported from AutoMobile (NOTICE). -->

- `android/`: the Gradle build (`settings.gradle.kts`, the `gradle/libs.versions.toml` catalog, the wrapper). One module per directory, named in `settings.gradle.kts`: `control-proxy` (CtrlProxy, `dev.jasonpearson.automobile.ctrlproxy`) and what it builds on, imported from AutoMobile (`protocol`, `prototype-compose`, `prototype-saved`, `prototype-app-shell` (the template app a stamped prototype is baked into, `dev.jasonpearson.automobile.app.template`), `protoviewer` (ProtoViewer, the standalone app that opens saved prototypes, `dev.jasonpearson.automobile.protoviewer`; its agent is not imported), `auto-mobile-sdk`, `control-proxy-baselineprofile`, `junit-runner`, `test-plan-validation`, and the `build-logic` convention plugins); `UPSTREAM.md` records the source commit and the changes (#2454). The fixtures and the plan runners are added as modules later.
- `benchmark/`, `schemas/`, `test/fixtures/`: what the Android modules' builds and tests read, at the paths AutoMobile's modules expect (`../../` from a module). Only what the imported modules read is here.
- `ios/`: the xcodegen `project.yml` (`xcodegen generate` writes `OnDevice.xcodeproj`, not tracked). `Placeholder/App` is a host app and `Placeholder/UITests` an empty XCTest UI-test bundle (`dev.simee.ondevice.placeholder`), built for the simulator with `build-for-testing`, until control-proxy, sdk-wire, the runner and the fixtures (#2455) are added as directories and targets.
- `out/` (not tracked): `scripts/ondevice-build.sh`'s default output directory.

Built by `scripts/ondevice-build.sh` and by `ci.yml` (`ondevice-android`, and a step of `lint-test`); prerequisites and commands in docs/development.md "On-device projects".
