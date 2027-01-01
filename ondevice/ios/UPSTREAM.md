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

## The prototype agent

`prototype-agent` is AutoMobile's injectable simulator prototype agent (#2528), imported from
`ios/prototype-agent` at the same commit, `c3d9a7e29f26e7e1395431c38a91af09bd82b7b8` (unchanged at
upstream's `main` of 2026-12-11). What the dylib is built from is here, unchanged except for the fixes
under "Changes from upstream", with simee's own unit tests:

| Path | Role |
| --- | --- |
| `Sources/AutoMobilePrototypeAgent` | the UIKit and SwiftUI half and `Loader.c`, the load-time constructor that starts the agent |
| `Sources/AutoMobilePrototypeAgentCore` | the UIKit-free core: spec decoding, conditions, the session, the wire protocol and its handshake |
| `Sources/PrivacyInfo.xcprivacy` | the privacy manifest |
| `contract-swift.sh` | simee's (#4056): writes `PrototypeContractData.swift`, the contract as text, before each build. Upstream commits two such files |
| `Package.swift`, `BUILD.bazel`, `Tests/` | simee's: the core as a library and its unit tests on the Mac (#4059), run with the runner's |
| `Viewer/` | the app that shows one prototype (#4052), imported from the same commit; `scripts/ondevice-build.sh ios:prototype-viewer` builds it, and `icons.py`, its plain icons, is simee's |
| `ProtoViewer/` | the library app for saved prototypes (#4052), imported from the same commit, with its unit tests in `Tests/`; `scripts/ondevice-build.sh ios:protoviewer` builds it |
| `Shaders/PrototypeEffects.metal` | the effect presets, compiled to a metallib and embedded in the dylib as base64 |

`scripts/ondevice-build.sh ios:prototype-agent` builds it as upstream's
`scripts/ios/prototype-agent-build.sh` and `prototype-effects-metallib.sh` do: one Swift module for
this host's architecture and the iOS 17 simulator, `-warnings-as-errors`, ad-hoc signed, at
`ondevice/out/ios/prototype-agent/AutoMobilePrototypeAgent.dylib`. `prototype_launch`
(`crates/sim-api-engine/src/ios/prototype.rs`) inserts it with `DYLD_INSERT_LIBRARIES` and hands it
`AUTOMOBILE_PROTOTYPE_PORT` and `AUTOMOBILE_PROTOTYPE_TOKEN`, as AutoMobile's
`prototypeAgentInjection.ts` does through `SIMCTL_CHILD_` variables.

Not imported: upstream's `Package.swift` and `Tests/` (they read fixtures from AutoMobile's repository
root, not all of which are here),
`Goldens/`, `Sources/AutoMobilePrototypeSPM`, `Fixtures/`,
`api/` and `ICON-SYMBOLS.md`.

### ProtoViewer

`ProtoViewer/` is compiled with the agent's and the core's Swift sources, but without `Loader.c`,
`PrototypeAgent.swift`, `PrototypeServer.swift` and the core's `PrototypeViewerHost.swift`: it starts no
agent, listens on no port and writes no token file, and the build fails if the loader, the server or the
token file's writer is linked into it. Its Info.plist has no App
Transport Security exception, and `PROTOVIEWER_ALLOW_CLEARTEXT` (upstream's default for its development
build) is never defined. A build is a simulator app, ad-hoc signed, for this host's architecture; nothing
is signed for distribution.

It has no media, capture or recording until its privacy text is decided (#4052): it registers no `media`,
`camera`, `mediaLibrary`, `audioRecorder` or `realtime` module, and, unlike upstream, its Info.plist has no
camera, microphone, photo library or photo-add usage string, so those permissions report unavailable.
Face ID, contacts, calendar, location and local network are as upstream.

Changes: the share sheet is `LibraryShareSheet` (the core has a `PrototypeShareSheet` protocol); the
security policy link is simee's; the licenses list's header no longer names upstream's generator; an iPad
icon is declared; the icons are plain ones (`Viewer/icons.py`) in place of upstream's store art, which its
build renders with Bun. The unit tests read the corpora of `ondevice/test/fixtures`, where a large bundle
case is a recipe rather than bytes. Not imported: `third-party-licenses/` (empty upstream) and the store
listing, release and smoke scripts. The host side of AutoMobile's ProtoViewer (pushing a bundle and
opening it, its MCP inbox) isn't in simee yet, and nothing here adds terms of use before a share or a
pinned web view, which Android's ProtoViewer has.

## The fixture apps

`Playground`, `CarPlayFixture`, `FilesFixture`, `UserDefaultsProbe` and `CameraPosterInjection` are
AutoMobile's iOS fixture apps (#2488), imported from `ios/` at the same commit,
`c3d9a7e29f26e7e1395431c38a91af09bd82b7b8` (unchanged at upstream's `main` of 2026-12-24).
[FIXTURES.md](FIXTURES.md) says what each is. With them came what they compile:

| Directory | What is here |
| --- | --- |
| `auto-mobile-sdk` | `Sources/AutoMobileSDK`, the in-app SDK |
| `highlight-core` | `Sources/AutoMobileHighlightCore` |

The sources, resources and Info.plist files are unchanged, but for the Playground's Embedded Prototype
screen: `EmbeddedPrototypeDemo.swift` and its row in `DemosTab.swift` are left out. It links the whole
prototype renderer, one Swift module that took 65 s of the 74 s the fixtures added to a build with
nothing cached (2026-12-24), and simee builds the renderer through `prototype-agent`. simee added the
Playground's Device Events screen (`DeviceEventsDemo.swift`), with its row, the `automobile` URL scheme
and the Face ID usage text (#4207), and its
Notifications screen (`NotificationsDemo.swift`), with its row, `NSUserActivityTypes` and `Playground.entitlements` (#2471).

Not imported: the Xcode projects, `project.yml`, `Configurations/` and `CameraPosterInjection/build.sh`, whose settings are in the `BUILD.bazel` files (no
signing identity or team: a simulator build is ad-hoc signed); the SDK's and `highlight-core`'s
`Package.swift`, tests, API listing and DocC catalog; `Playground/Tests` (unit tests that need a booted
simulator, and the Files picker's UI test); and `CameraPosterInjection/fixtures`, AutoMobile's recorded
reports. The CarPlay fixture's README has simee's build commands.

## simee's own copy

This is a one-time import, not a mirror (owner decision, 2026-12-26). Fixes are made here and stay here:
they aren't sent to AutoMobile, and the tree isn't imported again. The differences below are kept as a
record of what simee changed.

## Licensing

As for `ondevice/android` (its `UPSTREAM.md`): AutoMobile is Apache-2.0 and has outside
contributors, so the imported tree stays Apache-2.0 under `ondevice/android/LICENSE`, and
`ondevice/NOTICE` names AutoMobile. The imported sources carry no per-file license headers.

## Changes from upstream

- `CtrlProxy.xcodeproj` is not imported: `xcodegen generate` writes it from `project.yml` (upstream
  tracks the generated project). Everything else in the two directories is as imported, except
  the fixes below.
- #4104 (AutoMobile #18957, #19065, #18941, #19218): a keyboard chord releases every key it pressed
  when an event fails or its wait is cancelled, and Escape goes through the same simulator HID
  route; StoreKit's SKServiceErrorDomain 2 names the runner's missing target app instead of the
  rebuild advice meant for SKInternalErrorDomain 3; a foldable panel rotate reports the axis it
  verified, not the exact direction asked for; the watch runner puts system alerts after the
  app's views and marks the app nodes an alert covers occluded. A watch swipe with a partial `distance`
  stays upstream's slow drag (0.3 s, then held), which scrolls without a fling.
- #4059, the prototype agent: a map fits the shorter way around the antimeridian; a repeated map's marker
  taps and web view's navigation handlers bind their row; effects that sample pixels are left out over a
  map or web view; storage errors are logged by domain and code, never with a stored value; every battery
  source shares one hold on battery monitoring; upload bodies resolve generated values; a validator refuses
  `lastGenerated` in a platform callback with no `generate` of its own; a `setState` read of the notification
  authorization needs only the permissions capability; `notifications.dismissed` and
  `notifications.scheduledFired` are sent; a completion event counts the calls its follow-ups start; a
  channel effect applies whole or not at all, and its headers are text; and the first permissions pass
  reports a change since the baseline.
- #4074, the prototype agent: under `theme.design: platform` a switch, a segmented button and a select are UIKit's
  controls, and a checkbox and a radio group follow iOS's checkmarks (`PrototypePlatformInputs.swift`).
- #4052: the viewer opens the prototype in its own bundle (`prototype/`, written by `prototype_stamp`) when none is saved in its container,
  and gets links from SwiftUI's `onOpenURL` too.
  A tap on a notification no longer ends an app that was in the background: its answer reaches UIKit on the main thread (`UNUserNotificationCenterClient`).
- AutoMobile's other iOS projects (`XCTestRunner`, the network shaper, the CarPlay and HID helpers)
  are not part of this import; the runner does not depend on them.
- The build is `scripts/ondevice-build.sh`, unsigned (`CODE_SIGNING_ALLOWED=NO`) like upstream's
  simulator builds, with the Xcode versions it is checked with pinned there (`XCODE_SUPPORTED`).
- #4055, the prototype agent: `audioRecorder` records a voice note into a device media item (`PrototypeAudioRecorderModule`,
  `AVAudioPrototypeRecorder`), in an app whose Info.plist has `NSMicrophoneUsageDescription`; the viewers don't have it.
- #4094: `auth.signIn` and `auth.signOut` run on a built-in fake identity provider: `PrototypeAuthModule` and `PrototypeSignInSheet`, registered in the prototype agent where the app has a Keychain.
  `test/fixtures/prototype-auth/` is simee's, and the Kotlin and Swift rules both replay it.
- #4094: `commerce.purchase` and `commerce.restore` run on a built-in fake store: `PrototypeStoreSession`, `PrototypeCommerceModule` and `PrototypePurchaseSheet`, registered in the prototype agent where the app has a Keychain.
  `test/fixtures/prototype-store/` is simee's, and the Kotlin and Swift rules both replay it. `PrototypeModuleStore` keeps what both fakes store.
