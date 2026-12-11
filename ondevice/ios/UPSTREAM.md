# Imported from AutoMobile

CtrlProxy's iOS XCTest runner and the package it builds on were imported from AutoMobile
(`auto-mobile-oss/auto-mobile`) at commit `c3d9a7e29f26e7e1395431c38a91af09bd82b7b8`, the commit
`ondevice/android` came from (`ios/control-proxy` and `ios/sdk-wire` are unchanged at upstream's
`main` of 2026-12-11), from its `ios/` directory (#2455):

| Directory | Role |
| --- | --- |
| `control-proxy` | the runner: the xcodegen `project.yml` with four variants (below), its SwiftPM `Package.swift` (the implementation as a library, `AXBridge`, and the unit tests), `Sources/`, `Tests/`, the host apps and `Configurations/` |
| `sdk-wire` | `AutoMobileSdkWire`, the wire models the runner and the in-app SDK share; a local package `control-proxy` depends on as `../sdk-wire` |
| `sdk-port-contract.json` | the SDK's simulator port contract, which `sdk-wire`'s `SdkSimulatorPort` and its test read from `../sdk-port-contract.json` |

The variants, each a host app and a UI-test bundle built with `build-for-testing` for its simulator
(`scripts/ondevice-build.sh ios`):

| Variant | Scheme | UI-test bundle | Bundle id |
| --- | --- | --- | --- |
| iPhone | `AutoMobileTest` | `CtrlProxyUITests` (the whole implementation, `Sources/CtrlProxy`) | `dev.jasonpearson.automobile.ctrlproxy` |
| tvOS | `AutoMobileTVTest` | `CtrlProxyTVUITests` (the transport and a model subset) | `dev.jasonpearson.automobile.ctrlproxy.tv` |
| visionOS | `AutoMobileVisionTest` | `CtrlProxyVisionUITests` (the same subset) | `dev.jasonpearson.automobile.ctrlproxy.vision` |
| watchOS | `CtrlProxyWatch` | `CtrlProxyWatchUITests` (`Sources/CtrlProxyWatch`) | `dev.jasonpearson.automobile.ctrlproxy.watch` |

The target names, bundle ids, the runner app (`CtrlProxyUITests-Runner.app`) and the test
identifier `CtrlProxyUITests/CtrlProxyUITests/testRunService` are unchanged, so AutoMobile's
existing client keeps working during the switch. The unit tests read their shared fixtures from
`ondevice/test/fixtures` (five directories up from a test file, as upstream reads the repository
root): `ios-ctrlproxy-request-snapshots.json`, `ios/` (the captured hierarchies, keyboard modes and
merger pairs), `ios-contract/` (`runner-responses.json`, `sdk-multi-scene-http.json`),
`observe-output/ios-prototype-sheet/` and `watchos-xcuitest/`. Only the fixtures the tests read are
here.

## Licensing

As for `ondevice/android` (its `UPSTREAM.md`): AutoMobile is Apache-2.0 and has outside
contributors, so the imported tree stays Apache-2.0 under `ondevice/android/LICENSE`, and
`ondevice/NOTICE` names AutoMobile. The imported sources carry no per-file license headers.

## Changes from upstream

- `CtrlProxy.xcodeproj` is not imported: `xcodegen generate` writes it from `project.yml` (upstream
  tracks the generated project). Everything else in the two directories is as imported.
- AutoMobile's other iOS projects (`XCTestRunner`, the in-app SDK, the playground and the fixture
  apps) are not part of this import; the runner does not depend on them.
- The build is `scripts/ondevice-build.sh`, unsigned (`CODE_SIGNING_ALLOWED=NO`) like upstream's
  simulator builds, with the Xcode versions it is checked with pinned there (`XCODE_SUPPORTED`).
