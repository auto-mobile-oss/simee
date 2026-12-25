# Imported from AutoMobile

These modules were imported from AutoMobile (`auto-mobile-oss/auto-mobile`) at commit
`c3d9a7e29f26e7e1395431c38a91af09bd82b7b8` (`main`, 2026-12-09), from its `android/` directory:

| Module | Role |
| --- | --- |
| `control-proxy` | CtrlProxy: the accessibility service, IME and device admin receiver (`dev.jasonpearson.automobile.ctrlproxy`) |
| `protocol` | the wire protocol shared by CtrlProxy, the SDK and the host |
| `prototype-compose`, `prototype-saved` | the prototype renderer and the saved-prototype store CtrlProxy links |
| `prototype-app-shell`, `protoviewer` | the template app prototypes are stamped into, and ProtoViewer, the standalone app that opens saved prototypes (#2527) |
| `auto-mobile-sdk` | the in-app SDK CtrlProxy links for navigation events |
| `control-proxy-baselineprofile` | the baseline profile generator CtrlProxy packages (never runs in CI) |
| `junit-runner`, `test-plan-validation` | the JUnit runner CtrlProxy's tests use, and the plan validator under it |
| `build-logic` | the convention plugins every module applies |

The package names and the protocol are unchanged, so AutoMobile's existing client keeps working
during the switch (#2454). The Gradle files, the `libs.versions.toml` catalog and the sources are
otherwise as imported. The tree also carries what the builds and tests read from AutoMobile's
repository root, with the same relative paths from a module (`../../`): `ondevice/schemas`,
`ondevice/test/fixtures` and `ondevice/benchmark/prototype-frame`.

## Licensing

AutoMobile is Apache-2.0 and has outside contributors, so the imported tree stays Apache-2.0:
`ondevice/android/LICENSE` is the license text and `ondevice/NOTICE` names AutoMobile. The imported
sources carry no per-file headers; the license covers `ondevice/android`, `ondevice/schemas`,
`ondevice/test` and `ondevice/benchmark`. The rest of simee, including `ondevice/ios`, is Apache-2.0 too (LICENSE).

## Changes from upstream

- `settings.gradle.kts` includes only the modules above, without the Foojay toolchain resolver
  (a Gradle build uses the JDK 21 on the path); the root `build.gradle.kts` drops
  the desktop plugins. `gradle-daemon-jvm.properties` is not imported.
- `junit-runner` leaves out its Koog AI recovery agent and plan generation, and the Koog catalog
  entry (owner decision, #2490). `AutoMobileAgent` keeps the MCP client types the runner uses;
  `attemptAiRecovery` fails at once and recovery is always disabled. The tests that drove the Koog
  agent are not imported. Its jar and daemon package versions come from `VERSION_NAME`, not
  `package.json`.
- `junit-runner` runs plans through simee (#2490): `AutoMobilePlan.execute` calls `plan_run` over the
  socket of `simee serve` (`SimeeClient`, `SimeePlanBackend`), on a named device or on one a
  `session_open` gives. `-Dautomobile.runner.backend=daemon` keeps AutoMobile's daemon client. Plans
  are read as streams, so one inside a jar works on both (auto-mobile#19141).
- ProtoViewer comes with its release build logic (`automobile.protoviewer-play-release`, its tests and
  `ondevice/test/fixtures/protoviewer-version-codes.txt`) but without its agent (owner decision, #2527:
  the Koog-based ProtoViewer agent is not ported). `OpenSourceLicensesTest` reads `../LICENSE`
  (`ondevice/android/LICENSE`) where upstream reads the repository root's. The Maven publishing plugins stay,
  because `protocol`, `junit-runner` and `test-plan-validation` apply `automobile.published-library`;
  the POM metadata names simee and Apache-2.0.
- Trimming the SDK to its in-app features is #2478.
- #4059: a secure storage key is read a second time before it is deleted as unrecoverable, and the spec
  validator refuses `lastGenerated` in a platform callback with no `generate` of its own.
