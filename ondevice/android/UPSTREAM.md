# Imported from AutoMobile

These modules were imported from AutoMobile (`auto-mobile-oss/auto-mobile`) at commit
`c3d9a7e29f26e7e1395431c38a91af09bd82b7b8` (`main`, 2026-12-09), from its `android/` directory:

| Module | Role |
| --- | --- |
| `control-proxy` | CtrlProxy: the accessibility service, IME and device admin receiver (`dev.jasonpearson.automobile.ctrlproxy`) |
| `protocol` | the wire protocol shared by CtrlProxy, the SDK and the host |
| `prototype-compose`, `prototype-saved` | the prototype renderer and the saved-prototype store CtrlProxy links |
| `prototype-app-shell`, `protoviewer` | the template app prototypes are stamped into, and ProtoViewer, the standalone app that opens saved prototypes (#2527). `prototype-app-shell/map` is simee's own (#4684): the `map` template |
| `prototype-map-maplibre` | not imported: simee's own (#4098), the optional `map` node renderer on MapLibre Native; ProtoViewer links it, CtrlProxy never does |
| `prototype-video-media3` | not imported: simee's own (#4078), the `videoPlayer` node's player on Media3 ExoPlayer; CtrlProxy and the app shell link it, ProtoViewer never does |
| `prototype-recorder` | not imported: simee's own (#4055, #5704), the `audioRecorder` module and the media items its recordings become; CtrlProxy and the app shell link it, ProtoViewer never does |
| `auto-mobile-sdk` | the in-app SDK CtrlProxy links for navigation events |
| `junit-runner`, `test-plan-validation` | the JUnit runner CtrlProxy's tests use, and the plan validator under it |

The package names and the protocol are unchanged, so AutoMobile's existing client keeps working
during the switch (#2454). The sources are otherwise as imported.
Bazel builds them ([docs/bazel.md](../../docs/bazel.md) "On-device Android"): upstream's Gradle
build isn't here. The tree also carries what the builds and tests read from AutoMobile's repository root, with the same relative paths from a module (`../../`): `ondevice/schemas`,
`ondevice/test/fixtures` and `ondevice/benchmark/prototype-frame`.

## simee's own copy

This is a one-time import, not a mirror (owner decision, 2026-12-26). Fixes are made here and stay here:
they aren't sent to AutoMobile, and the tree isn't imported again. The differences below are kept as a
record of what simee changed.

## Licensing

AutoMobile is Apache-2.0 and has outside contributors, so the imported tree stays Apache-2.0:
`ondevice/android/LICENSE` is the license text and `ondevice/NOTICE` names AutoMobile. The imported
sources carry no per-file headers; the license covers `ondevice/android`, `ondevice/schemas`,
`ondevice/test` and `ondevice/benchmark`. The rest of simee, including `ondevice/ios`, is Apache-2.0 too (LICENSE).

## Changes from upstream

- The Gradle build is removed (owner decision, #4732), and with it what only it did: minified release
  builds and the check of what R8 keeps, ProtoViewer's Play bundle and `versionCode`, generated baseline
  profiles (`control-proxy-baselineprofile`), the stamp-template package, Maven publishing with
  `apiCheck`, detekt, and Android lint. Commit f6ba2c6eb is the last with them. The ProGuard and
  consumer rules, the `api/*.api` signatures and `baseline-prof.txt` stay.
- `junit-runner` leaves out its Koog AI recovery agent and plan generation (owner decision,
  #2490). `AutoMobileAgent` keeps the MCP client types the runner uses;
  `attemptAiRecovery` fails at once and recovery is always disabled. The tests that drove the Koog
  agent are not imported. The daemon package version its tests expect is in its `BUILD.bazel`,
  not `package.json`.
- `junit-runner` runs plans through simee (#2490): `AutoMobilePlan.execute` calls `plan_run` over the
  socket of `simee serve` (`SimeeClient`, `SimeePlanBackend`), on a named device or on one a
  `session_open` gives. `-Dautomobile.runner.backend=daemon` keeps AutoMobile's daemon client. Plans
  are read as streams, so one inside a jar works on both (auto-mobile#19141).
- ProtoViewer comes without its agent (owner decision, #2527:
  the Koog-based ProtoViewer agent is not ported). `OpenSourceLicensesTest` reads `../LICENSE`
  (`ondevice/android/LICENSE`) where upstream reads the repository root's.
- ProtoViewer asks for its terms of use before the first share, and a release build pins its web view (#4065),
  adapted from AutoMobile's open pull requests auto-mobile#19518 and #19515. Changed here: the terms are bundled
  (`res/raw/terms_of_use.txt`, the pull request's text) and shown in the app, because their page isn't published, and a
  tapped link on a pinned page opens in the browser.
- Trimming the SDK to its in-app features is #2478.
- #5363: a Compose `testTag` is asked for (`refreshWithExtraData`) on a node that offers one, so an app
  without `testTagsAsResourceId` has its tags (`TestTagReader`). The calls take at most 1 s of a snapshot.
- The Playground has an "Accessibility Fields" screen (`automobile://playground/demos/a11y/fields`):
  Compose test tags outside resource ids, and a container with a title (#4466).
- The Playground has a Notifications screen (`automobile://notifications`): a plain notification, conversations and a bubble (#2471).
- #4059: a secure storage key is read a second time before it is deleted as unrecoverable, and the spec
  validator refuses `lastGenerated` in a platform callback with no `generate` of its own.
- #4056: `PrototypeSpecModels.generated.kt` (and the iOS agent's `.swift`) is written by simee's
  `cargo xtask prototype-models`, a port of upstream's TypeScript generator.
- #4055: CtrlProxy keeps device media items a host puts there (`put_prototype_media_item`, `list_`, `read_` and
  `remove_prototype_media`; `item` on the upload's begin), answers a queued pick or capture with them, and
  image nodes resolve `{data}` bindings to them. The message types are simee's own; the iOS agent has them too.
  `audioRecorder` records a voice note into the same items: `PrototypeAudioRecorderModule`, in `prototype-recorder`.
  ProtoViewer has no recorder, as its privacy policy says.
- #5704: the app shell records too, and asks with Android's dialog (`AppShellMedia` keeps the recordings). A media
  player whose source is in `/data` loads again when a write there names another file (`PrototypeMediaSession.useData`).
- #4094: `auth.signIn` and `auth.signOut` run on a built-in fake identity provider: `PrototypeAuthModule` and `PrototypeSignInSheet`, registered in CtrlProxy and the app shell.
  `test/fixtures/prototype-auth/` is simee's, and the Kotlin and Swift rules both replay it.
- #4094: `commerce.purchase` and `commerce.restore` run on a built-in fake store: `PrototypeStoreSession`, `PrototypeCommerceModule` and `PrototypePurchaseSheet`, registered in CtrlProxy and the app shell.
  `test/fixtures/prototype-store/` is simee's, and the Kotlin and Swift rules both replay it. `PrototypeModuleStore` keeps what both fakes store.
- #4074: a scroll's `edgeEffect` is drawn as a gradient fade and `prototype_scroll_edge_effect_v1` is advertised.
