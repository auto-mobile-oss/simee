# Differential testing across OS versions and platforms

Research and design, 2026-12-08. Status: proposal, nothing here is built. The concept: run one plan
(or a recording turned into a plan) for one app on many devices (Android API 29 through 37, several
form factors, several iOS runtimes), then diff what happened on each: observe trees, screenshots by
perceptual diff, the app's network traffic, permission prompts and system dialogs, logs and crashes,
and timing. The output is a report a person can act on, such as "the Checkout screen differs on API
34" or "the request to `192.168.1.20:8080` fails when the app targets Android 17".

The motivating case: Android 17 blocks local network access by default for apps that target it
([`ACCESS_LOCAL_NETWORK`](https://developer.android.com/privacy-and-security/local-network-permission)).
An app that talks to a LAN device, a casting receiver or a developer's local backend works on API 36
and silently times out once it bumps `targetSdkVersion` to 37. simee already sees an app's traffic,
so it can flag that before the bump ships.

## Who it serves

- **An app team before a `targetSdkVersion` bump.** Today they read the behavior-change pages and
  test by hand. simee can run their existing plans with each target-gated change forced on (the
  `app_compat` mode below) and name the steps whose outcome changed.
- **An app team before a new OS ships.** Changes that affect all apps (Android's "all apps" list,
  iOS's runtime-wide changes) show up as a diff between the newest image or runtime and the one
  before it.
- **AutoMobile.** It moves its plans into simee (#2467, #2468, owner decision recorded in
  `docs/design/session-broker.md`); a diff run is a plan run repeated over a matrix, so AutoMobile
  gets it as a client with no code of its own.
- **simee itself.** The same machinery compares simee's emu against stock (`docs/research/emu-vs-stock.md`)
  and the native path against the stock path of one method (#2428's parity harness), with the
  device held fixed and the backend varied.

## What simee already has

| Piece | Where | Use here |
| --- | --- | --- |
| Observe frames, one format on both platforms, a byte-defined hash and window diffs | `docs/observe.md`, `crates/sim-core/src/a11y/wire.rs` (`Frame::diff`), `a11y/ios_wire.rs` (#2113, #2180) | The tree each step is judged on. `Frame::diff` diffs two reads of one device; across devices node `key`s don't match (below) |
| Screenshots, raw or PNG, color-blindness simulation | `screenshot` in `docs/api.md` (`format: raw`, #121) | The pixels for the perceptual diff |
| Plans: parse, validate, map steps to methods; run them under a lease | #2467 (`sim_core::plan`), #2468 (`plan_run`), `docs/design/session-broker.md` "Plans" | The input. A plan run already keeps per-step timing and failure artifacts |
| Recording export as a plan | #2500 (`recording_export {format: "plan"}`) | A person records once on one device; the export is the plan the matrix runs |
| Sessions, leases, requirements, pools, reset, journal | #2465, #2461, #2466, #2464, #2462; `docs/design/session-broker.md` | One session per matrix cell; reset between cells; every setting the run changes reverts |
| Golden clones | `docs/farm.md` "Goldens", `docs/farm-android.md` "Golden user data per system image", #1100 | Every cell starts from a byte-identical settled device of its image or runtime |
| Per-process traffic on iOS | boot-injected shaper `crates/sim-netshape/native/netshape.c`, `docs/research/network-shaping.md` | Sees every socket of every process, LAN addresses included, with hostnames learned from DNS |
| Proxy flows, HAR, mocks | `network_flows`, `network_har`, `network_mock`, `network_inspect` (`docs/api.md`); `crates/sim-netshape/src/mock.rs` (#708), `sim_recording::recording::har` (#1069) | Per-request outcomes to diff, and fixed responses so servers aren't a source of noise |
| Per-uid byte counts on Android | `traffic` (`docs/api.md`) | Bytes per app, not per destination |
| Crashes, ANRs, logs | `crash_reports`, `logs` (`docs/api.md`); `sim_core::logline` (#1042) | New crash or new error-level tag in one cell |
| Startup and frame timing | `startup_time` (#166), `frame_stats` (`docs/api.md`) | The timing engine |
| Determinism controls | guest clock freeze/step (#187, `sim_core::guest_time`), `status_bar` (demo mode), `appearance`, `locale` (#164), animation scales and clock (#2446) | Normalization at the source |
| System alerts | #2449 (`system_alert`), #2403 (System UI ANR at first boot) | The dialog engine reads them |

Two gaps matter. First, Android's observe never emits window `kind: alert` (`docs/observe.md` "Gaps
in the first cut", item 1), so a permission dialog is a `system` window until #2449's matcher names
it. Second, `network_flows` attributes a flow to a process only on iOS (`docs/api.md`); on Android a
flow through the proxy has no uid, and `traffic` has uids but no destinations.

## Prior art

**Screenshot testing on the JVM.** [Paparazzi](https://github.com/cashapp/paparazzi) renders Android
views with Android Studio's layoutlib, no device; [Roborazzi](https://github.com/takahirom/roborazzi)
captures under Robolectric. Both compare against recorded goldens and are fast, but neither runs the
real framework of each API level, so they cannot show a behavior change of the OS.
[Shot](https://github.com/pedrovgs/Shot) captures on a device or emulator and compares on the host,
which is the shape this design takes. All three use golden files per test, not one device against
another.

**Hosted visual review.** [Percy](https://www.browserstack.com/percy) and
[Applitools](https://applitools.com/) diff snapshots against an approved baseline and put the result
in a review UI with approve and ignore-region controls. Applitools' selling point is a "visual AI"
match level that tolerates rendering noise. The lesson for simee: the human step is approving a
baseline and marking regions to ignore, so the report must make both cheap.

**Pixel and perceptual metrics.**
- [pixelmatch](https://github.com/mapbox/pixelmatch) compares in YIQ color space with a threshold and
  detects anti-aliased pixels so they don't count as differences. Small, deterministic, easy to port.
- SSIM ([Wang et al., 2004](https://ece.uwaterloo.ca/~z70wang/research/ssim/)) compares local
  luminance, contrast and structure; [dssim](https://github.com/kornelski/dssim) is a multi-scale SSIM
  in a perceptual color space.
- [Butteraugli](https://github.com/google/butteraugli) models human vision more closely and is slower;
  it was built to judge image compression, where differences are small and spread out. UI diffs are
  usually the opposite: a moved button or a missing row, local and large. A YIQ per-pixel test plus
  region grouping catches those; SSIM adds a score that tolerates font hinting and GPU rounding.

**Cross-version matrices.** [Firebase Test Lab](https://firebase.google.com/docs/test-lab/android/command-line)
runs one test across a matrix of device model, API level, locale and orientation and reports pass or
fail per cell. It does not diff cells against each other. The Android
[compatibility framework](https://developer.android.com/guide/app-compatibility/test-debug) lets a
tester toggle one behavior change at a time per package: `adb shell am compat enable|disable|reset
<CHANGE_ID|CHANGE_NAME> <package>`, and `adb shell dumpsys platform_compat` lists every change with its
`enableAfterTargetSdk` gate and package overrides. Toggling kills the app. On a public user build only
target-gated changes of a debuggable app can be toggled; on preview builds, any change of a
debuggable app. The framework also logs `CompatibilityChangeReporter: Compat change id reported:
<id>; UID <uid>; state: ENABLED` once per process the first time an app hits a change, which tells a
tester which changes the run actually touched.

**Tree diffing.** General ordered-tree edit distance (Zhang and Shasha's algorithm) is cubic-ish and
returns edit scripts that are hard to read. [GumTree](https://github.com/GumTreeDiff/gumtree) (Falleri
et al., ASE 2014) matches nodes top-down by identical subtrees, then bottom-up by shared descendants,
and only then computes moves and updates; its output reads as "this moved, this changed". UI trees
from two OS versions differ in wrapper nodes (an extra `FrameLayout`, a Compose semantics merge), so
matching on what a person sees (role, label, identifier, resource id) beats matching on structure.

**Flake control.** Android's testing guide tells testers to
[turn off the three animation scales](https://developer.android.com/training/testing/espresso/setup#set-up-environment);
[Android Test Orchestrator](https://developer.android.com/training/testing/instrumented-tests/androidx-test-libraries/runner)
clears package data between tests. Screenshot tools fix the clock, locale, font scale and status bar
(Paparazzi renders with a fixed device config by construction). Seeded data and recorded network
responses remove the server as a variable.

## Behavior changes simee could detect mechanically

From Android 17's lists for [apps that target it](https://developer.android.com/about/versions/17/behavior-changes-17)
and for [all apps](https://developer.android.com/about/versions/17/behavior-changes-all). "Signal" is
what simee already reads; none of these detectors has been built or run.

| Change (Android 17) | Who | Signal simee reads |
| --- | --- | --- |
| Local network blocked without `ACCESS_LOCAL_NETWORK`; TCP times out, UDP gets `EPERM`; `.local` resolution needs it too | target 37 | Per-app flows to private, link-local and multicast addresses (iOS shaper today; Android needs attribution, below); a step that passed now fails; a new `NEARBY_DEVICES` prompt in the tree |
| Certificate transparency on by default | target 37 | TLS failures in flows where the run before had none. To check: whether simee's own CA in the system store (`network_inspect`) passes CT for an app targeting 37, which would otherwise break inspection itself |
| Encrypted Client Hello used where the library and server support it | target 37 | A flow whose hostname is known only from SNI loses it; the iOS shaper learns names from DNS first (`docs/research/network-shaping.md`) |
| `static final` fields unmodifiable by reflection; JNI writes crash | target 37 | New crash with `IllegalAccessException` in `crash_reports` or `logs` |
| Native libraries loaded with `System.load()` must be read-only | target 37 | `UnsatisfiedLinkError` in logs |
| Widget `RemoteViews` bitmap memory cap throws | target 37 | `IllegalArgumentException` text quoted on the page, or the `Slog.w` warning below 37 |
| Large screens ignore orientation and aspect-ratio limits, no opt-out | target 37 | Tree and screenshot diff on a tablet or foldable form factor |
| Background audio hardening | all; stricter at 37 | `AUDIOFOCUS_REQUEST_FAILED` in logs; silence in `audio tee` where the run before played |
| App memory limits by device RAM | all | A process exit with `MemoryLimiter:AnonSwap` in its description (37.0, 37.1) |
| IME visibility not restored after an unhandled rotation | all | Tree diff after a `rotate` step: the IME window is gone |
| Cross-profile loopback blocked | all | Failed loopback flow in a work-profile run |

**iOS.** The closest equivalent, local network privacy (`NSLocalNetworkUsageDescription`, since iOS
14), is not enforced in the Simulator: Apple's own
[Local Network Privacy FAQ](https://developer.apple.com/forums/thread/663828) says to test it on a
device, and [TN3179](https://developer.apple.com/documentation/technotes/tn3179-understanding-local-network-privacy)
replaces that FAQ. simee can still flag it statically plus dynamically: the boot-injected shaper sees
the app's process connect to a LAN address or browse Bonjour, and the installed bundle's `Info.plist`
either has a usage string (and the `NSBonjourServices` types it browses) or doesn't. The finding is
"this would prompt on a device" or "this would fail on a device: no usage string", not a diff.

SDK-gated iOS changes are the analog of `targetSdkVersion`, decided by the SDK an app links against
rather than a manifest field. Apple's answers on the developer forums say
[`UIDesignRequiresCompatibility`](https://developer.apple.com/forums/thread/820475) (the opt-out from
the iOS 26 design) is ignored for apps built with the iOS 27 SDK, and that UIKit asserts UIScene
adoption for apps built with the SDK after iOS 26
([TN3187](https://developer.apple.com/documentation/technotes/tn3187-migrating-to-the-uikit-scene-based-life-cycle)).
simee can't toggle these per app; a matrix of the same app built against two SDKs, diffed, is the
only route, and a launch crash is the signal for the second.

## Design

### The matrix spec

A diff run names one app, one plan and a list of cells. A cell is a broker requirement (#2465:
platform, form factor, image or runtime) plus the variables the run holds per cell:

```yaml
app: { android: app-debug.apk, ios: App.app }
plan: checkout.yaml            # or recording: <id>, exported through #2500
baseline: api36-phone          # the cell every other cell is diffed against
cells:
  - id: api36-phone   { platform: android, form_factor: phone, image: android-36/google_apis }
  - id: api37-phone   { platform: android, form_factor: phone, image: android-37/google_apis }
  - id: api37-target  { platform: android, form_factor: phone, image: android-37/google_apis,
                        compat: { enable: target_sdk:37 } }
  - id: api37-tablet  { platform: android, form_factor: tablet, image: android-37/google_apis }
  - id: ios27         { platform: ios, form_factor: phone, runtime: iOS-27-0 }
hold: { locale: en-US, time_zone: UTC, appearance: light, animations: off, clock: freeze,
        status_bar: fixed, network: { mock: mocks.json } }
repeat: 2                      # runs per cell; also sets the noise floor (below)
engines: [tree, pixels, traffic, dialogs, logs, timing]
```

The spec is parsed and validated in `sim-core` (pure, unit tested, as AGENTS.md asks), with
line-precise errors the way #2467 reports plan errors. Cross-platform cells diff against a baseline
of their own platform by default; Android against iOS is offered for trees only, where both speak
wire format v1.

### Running through the broker

`diff_run` (a task in `tools::LONG_RUNNING`, an API method in `sim-api`'s `METHODS` first, so the CLI
and MCP tool come from the table) opens one session per cell through `session_open`, holding the
`hold` settings with journaled setters (#2462) so the release reverts them, then calls `plan_run`
(#2468) with screenshots and observe frames at every step, not only on failure. Between repeats the
cell's device goes through `reset {to: clean_apps}` or `baseline` (#2464). Cells run in parallel up to
the broker's admission (`docs/design/session-broker.md` "Admission and the host verdict"); a host
verdict of `hold` delays cells rather than running them under load, since load changes timing.

Every step's artifacts land beside the plan run's (`<state dir>/broker/plans/<run>/`), keyed
`<cell>/<repeat>/<step>`: the observe frame, a raw screenshot, the flows since the step began, alert
reads, log lines in the step's window, and timing. The diff runs afterward over stored artifacts, so
a person can re-diff with new masks or thresholds without touching a device.

### Normalization

Noise is removed at the source first, then in the data.

At the source: animation scales 0 (#2446), the guest clock frozen or stepped (#187) and the iOS
status bar overridden (`status_bar`), fixed locale and time zone (#164), fixed appearance, mocked
network responses (`network_mock`), a golden clone per cell so first-run state is identical, and a
`settle` before each capture (`sim_core::settle`). iOS apps read the host clock directly
(`docs/research/record-playback.md` 3.3), so on iOS time stays a masking problem.

In the data, as pure functions in `sim-core`:
- **Trees:** drop Android's runtime `key`s and `id`/`order` (`docs/observe.md` "Keys": the source node
  id is assigned at runtime); drop `native.drawing-order`; round bounds to the density-independent
  grid of each cell's density; collapse single-child wrapper groups with no label, identifier or
  actions; map text through a mask list (times, dates, counters, the user's own masks by regex).
- **Pixels:** crop the status bar and navigation bar by the observe frame's `system` windows; blank
  the rectangles of nodes masked in the tree; blank a text field's cursor; compare at a common scale
  when cells differ in density (the tree's bounds give the scale).
- **Traffic:** strip query values that change per run (timestamps, nonces) by rule; key a request by
  method, host and path template.
- **Logs:** keep error level and above, strip pids, tids, timestamps and hex addresses.

### The diff engines

All engines take normalized artifacts of two cells (or two repeats of one) and return findings with
a severity, the step, and the evidence paths. Each is pure Rust in `sim-core` with unit tests on
fixtures; the API method only loads files and calls them.

- **Tree** (`sim_core::diff::tree`): match nodes across devices GumTree-style. Anchor first on exact
  `identifier` / `resource-id` matches, then on (role, label) pairs that are unique in the window,
  then propagate to parents and children. Report unmatched nodes as added or missing, matched nodes
  whose label, value, enabled, checked or role changed as changed, and matched nodes whose normalized
  bounds moved past a tolerance as moved. Window level: an extra or missing window (a dialog, an IME),
  a different focus. `wire::Frame::diff` stays the within-device diff it is.
- **Pixels** (`sim_core::diff::pixels`): a pixelmatch-style YIQ test with anti-alias detection over
  RGBA (the `Frame` type already in `sim-core`), grouped into connected regions, each region mapped
  to the deepest tree node whose bounds contain it, so a report says "the Total row" rather than
  "pixels at 412,1880". An SSIM score per region decides "rendering noise" against "content". No
  dependency is needed; if one is, it goes in the root `[workspace.dependencies]` with
  `default-features = false`.
- **Traffic** (`sim_core::diff::traffic`): per step, the set of (method, host, path template,
  outcome class) per app. Findings: a request that succeeded in the baseline and failed or never
  completed in the cell; a request present in one cell only; any flow from the app to a private,
  link-local, unique-local or multicast address, or a `.local` name, labeled "local network" with
  the Android 17 and iOS consequences above.
- **Dialogs** (`sim_core::diff::dialogs`): the sequence of system alerts per step as #2449 reads them
  (kind, title, buttons), diffed as sequences. A permission prompt that appears only on one cell is a
  finding; the plan's own answers to prompts are part of the plan.
- **Logs and crashes**: a crash, ANR or tombstone in one cell and not the baseline; a normalized
  error-level line new to the cell; a `CompatibilityChangeReporter` line naming which compat changes
  the app touched (Android).
- **Timing**: per step, the median over repeats of step duration, plus `startup_time` and
  `frame_stats` when the plan asks. A timing difference is reported only when it exceeds both cells'
  repeat-to-repeat spread; timings from cells that ran on a host under a non-`admit` verdict are
  marked and never compared.

### The report

One JSON document (the API answer and a file), and a Markdown or HTML rendering of it:

```json
{"run": "diff-3f2a…", "baseline": "api36-phone", "outcome": "differs",
 "cells": [{"id": "api37-target", "baseline": "api36-phone", "status": "differs", "findings": [
   {"engine": "traffic", "severity": "break", "step": 7,
    "summary": "POST 192.168.1.20:8080/pair failed (timeout); passed on api36-phone",
    "place": "POST 192.168.1.20:8080/pair",
    "label": "local_network", "evidence": ["api37-target/0/7/flows.json"]},
   {"engine": "dialogs", "severity": "change", "step": 3,
    "summary": "Nearby devices permission prompt appears; absent on api36-phone"}]}],
 "noise": {"api37-target": {"by_engine": {"tree": 1},
   "places": [{"engine": "tree", "step": 4, "place": "id/clock"}]}},
 "unmeasured": ["timing: host verdict hold during api37-tablet"]}
```

`baseline` at the top is the run's primary baseline; each cell names the one it was diffed against
(its own platform's, `Spec::baseline_for`), and a baseline names none. `noise` lists only flaky
cells, with every unstable place (engine, step, place), so a reader and the "mask this node" action
see what was unstable. `outcome` is `same`, `differs`, `inconclusive` (more flaky cells than
`max_flaky_cells`) or `incomplete` (a cell did not run: nothing is claimed about it, and a run
with a missing cell never reads `same`).

Severity has three levels: `break` (a step failed, a crash, a request failed), `change` (a
difference a person must look at), `noise` (within the A/A floor, listed but collapsed). The
rendering shows, per finding, the two screenshots side by side with the region outlined, the tree
nodes involved, and a one-click "accept as baseline" and "mask this node" that write to the spec.

### `app compat` mode (Android)

`app_compat {device, bundle_id, list | enable | disable | reset, change?}` reads
`dumpsys platform_compat` (parsed in `sim-core`: id, name, `enableAfterTargetSdk`, overrides) and sets
overrides with `am compat`. `enable: target_sdk:37` expands to every change whose
`enableAfterTargetSdk` is 36, so a cell can preview "this app targeting 37" without rebuilding it.
Each override is a journal entry of kind `compat:<package>:<change>` (#2462), reverted on release;
toggling kills the app, which the setter reports. The stock path is `adb shell am compat`; the native
path sends the same command (`cmd activity compat`, which `am compat` runs) through simee's own adb wire client
(`sim_core::adb_wire`, #2237), with no adb binary, per #2428. iOS has no per-app equivalent, which
`help` says.

What to check on a device before relying on it: whether emu's `google_apis` images (userdebug) let a
non-debuggable app's changes be toggled (the documented table covers user and preview builds only);
what the local network change is named in API 37's `platform_compat` (Android 16 named it
`RESTRICT_LOCAL_NETWORK`); and whether a target-gated change toggled on gives the same behavior as a
real target bump. The last needs one fixture app built at both targets.

## Determinism and flake budget

A difference is only a finding if it exceeds what the same cell shows against itself. So every run
measures its own noise: with `repeat: 2` or more, each cell is diffed against its own repeats first
(an A/A diff), and that floor is subtracted from the cell-against-baseline diff. A cell whose A/A
diff is not empty is reported as flaky with the unstable nodes, regions and requests named, and its
findings in those places drop to `noise`.

The budget is per run: a spec may set `max_flaky_cells`, and a run over it ends `inconclusive`
rather than `differs`. No default number is proposed until phase 1 has measured A/A noise across
the matrix. Sources of noise this design does not remove: app-side randomness and time read on iOS,
WebView and video content (mask them), live servers outside the mocks, and GPU rounding between
renderers (`docs/research/renderers.md`), which the SSIM grouping is meant to absorb.

## Phased plan

1. **Pure engines on fixtures.** Tree matching and pixel diff in `sim-core` with unit tests on
   observe frames and screenshots captured from API 36 and 37 and an iOS runtime. Measure A/A noise
   on idle Settings screens per image. No API.
2. **`diff_run` over the broker**, trees and pixels only, Android cells, after #2468 and #2464 land.
   The report JSON and Markdown rendering. Record the run's wall time per cell in
   `docs/benchmarks.md` with the bench protocol.
3. **Traffic and local network.** iOS from the boot-injected shaper; Android attribution added. The
   `local_network` label and the Info.plist check on iOS.
4. **`app_compat`** and the `target_sdk:N` expansion; a fixture app built at targets 36 and 37 to
   confirm toggling matches a real bump.
5. **Dialogs, logs and timing engines**, after #2449; the desktop's side-by-side viewer.

## Not yet measured

- A/A noise of trees, pixels and traffic on any image or runtime.
- Wall time of a diff run per cell, and how it compares to running the plan once.
- Whether forced compat toggles reproduce a real `targetSdkVersion` bump.
- Whether API 37's local network block covers emu's guest subnet (`10.0.2.0/24`, with the host at
  `10.0.2.2`). If it does, every debug build that reaches a developer's local backend through
  `10.0.2.2` breaks at target 37, which would be the most common hit of this change on emulators.
- Whether Android 17's CT default breaks `network_inspect` for apps targeting 37.

## Proposed issues

1. **sim-core: match and diff observe trees across devices.** Add `sim_core::diff::tree`, which
   matches two observe frames' nodes by identifier, resource id and unique (role, label) pairs, then
   by parents and children, and reports added, missing, changed and moved nodes and window-level
   differences. Android's runtime keys are not used. Unit tests on frames from API 36, API 37 and an
   iOS runtime. Related #2113, #2180.
2. **sim-core: perceptual screenshot diff with regions mapped to tree nodes.** Add
   `sim_core::diff::pixels`: a YIQ per-pixel test with anti-alias detection, connected regions, an
   SSIM score per region, masks from system windows and masked nodes, and each region named by the
   deepest node that contains it. Pure Rust over `Frame`, unit tested on captured screenshots.
3. **sim-core: differential run spec, normalization rules and the report model.** Parse and
   validate the matrix spec (cells as broker requirements, held settings, repeats, engines, masks)
   with line-precise errors, and define the report JSON with severities and the A/A noise floor.
   Blocked by #2467; related #2465.
4. **api: diff_run, one plan across a matrix of devices with a diff report.** A long-running method
   that opens one session per cell, holds settings through journaled setters, runs the plan with
   per-step observe frames and screenshots, resets between repeats, and writes the report; CLI and
   MCP come from the method table. Blocked by #2468, #2465, #2464 and #2462; related #2500, #164 and
   #2446.
5. **api: app_compat, list and toggle Android compat changes per app.** Read `dumpsys
   platform_compat`, enable, disable and reset changes per package, and expand `target_sdk:N` to the
   changes a target bump turns on; each override is a journal entry reverted on release. Stock path
   through adb, native path through simee's own adb wire client. Blocked by #2428 and #2462; related
   #2237.
6. **netshape: per-app local network findings on iOS and Android.** Label flows from an app to
   private, link-local, unique-local or multicast addresses and `.local` names; on iOS from the
   boot-injected shaper with the bundle's `NSLocalNetworkUsageDescription` and `NSBonjourServices`
   checked, on Android by joining emu's NAT flows to guest socket uids. Check on an API 37 image
   whether `10.0.2.2` counts as local network.
7. **api: dialog, crash and log engines for differential runs.** Diff the sequence of system alerts
   per step as `system_alert` reads them, new crashes and ANRs, normalized error-level log lines, and
   `CompatibilityChangeReporter` lines between cells. Blocked by #2449; related #2403.
