# Which iOS screen is showing, in any language (#4086)

AutoMobile's navigation graph needs a key per screen that stays the same when the device
language changes, plus a readable name. The spike for #4038 (a `viewDidAppear:` hook that logged
titles, plus a Swift `Mirror` walk and a hook in Swift's throw path) showed that the signals exist.
It also had four rough edges:

- It crashed an app.
- It reported one tab switch twice.
- It keyed screens by localized titles.
- It took the executable name (`Preferences`) for Settings' module.

This note records what each candidate signal gives, what it costs, which ones won, and what was
built: `launch {nav_reader: true}` and `sim_core::ios_screen`.

Measured 2026-12-13 on a Mac15,9 (M3 Max, 16 cores, macOS 26.6.2) with Xcode 27.2. Simulators
were iPhone devices on iOS 27.2 and iOS 18.6, created for this note. The language was changed with
`simctl spawn <udid> defaults write -g AppleLanguages -array <lang>` (and `AppleLocale`), then the
app was relaunched. The host was loaded (load average 60 to 200 from other lanes), so treat the
times below as upper bounds.

## The apps

- **Playground** (`dev.jasonpearson.automobile.Playground`): SwiftUI with a `TabView`. Each tab
  holds a `NavigationStack`, demos are pushed, and it shows alerts and a sheet.
- **Settings** (`com.apple.Preferences`), the UIKit system app. On 18.6 it is a SwiftUI
  `NavigationSplitView` around UIKit `PSListController` panes. On 27.2 more of its panes are
  SwiftUI.
- **Two fixture apps** in `docs/research/ios-screen-identity/` (`build.sh` builds them with
  `swiftc` alone):
  - `ScreenIdSwiftUI` (tabs, a typed `NavigationPath` of `Route` values, the same view pushed with
    different data, an untitled screen, a sheet and a full-screen cover);
  - `ScreenIdUIKit` (tab bar, the same controller pushed twice, a plain `UIViewController` known
    only by its restoration identifier, a page sheet, a full-screen modal and an alert).

  `SCREENID_SCRIPT=1` makes each one walk its own flow. iOS 27 refuses an app without the scene
  lifecycle, so the UIKit fixture has a scene delegate.

Each run's report is checked in under `crates/sim-core/testdata/ios-screen/` (app, runtime,
language). `sim_core::ios_screen`'s tests read those reports back.

## Signals

| Signal | Gives | Cost | iOS 18.6 / 27.2 | Verdict |
|---|---|---|---|---|
| Controller class (`object_getClass`, Swift names demangled with `swift_demangle`) | `PSGAboutController`, `ScreenIdUIKit.DetailViewController`; KVO's `NSKVONotifying_` subclass is stripped | one call; demangled names cached per class | same | **Key** for UIKit screens |
| Hosting controller's generic argument (from its class name) | `UIHostingController<ModifiedContent<LazyView<…Playground.ContentView…>>>` | free with the class | 27.2 keeps the type; 18.6 erases the root to `AnyView` | **Key** when the argument names an app type |
| `_rootView` ivar's `AnyView` storage class | `AnyViewStorage<…Playground.ErrorTrackingDemo…>` for a pushed SwiftUI screen | one ivar read, only when the class shape guarantees an `AnyView` | same; the 18.6 root needs it | **Key** for pushed SwiftUI screens |
| `View.Body`'s associated type witness (`swift_getAssociatedTypeWitness`) of the root view | the `TabView`'s tab content types, in order: `DiscoverTab`, `DemosTab`, … | 1 to 25 ms once per root type (type lookups are cached) | same | **Key** for a SwiftUI tab, which UIKit only knows as a `TabHostingController` |
| `navigationDestination(for:)` value (`ParameterizedLazyView<Route, …>`, the value's enum case via `swift_EnumCaseName`) | `Route.item`, `Route.untitled` | one call | same | **Key** for value-pushed destinations; arguments are not read yet |
| Tab index and count (`selectedIndex`, `viewControllers` or `tabs`) | position, `count` 4 | free | SwiftUI on 18+ fills `tabs`, not `viewControllers` | Context, not a key |
| Navigation stack (`viewControllers` of each `UINavigationController`) | depth and each entry's identity | free | same | Context; tells two pushes of one screen apart |
| Presentation (`presentedViewController`, `modalPresentationStyle`) | the sheet's or alert's own key, the screen under it, and `form_sheet`, `page_sheet`, `full_screen`, `over_full_screen`, `alert` | free | same | **Kept** |
| Nib name, storyboard name, restoration identifier | `UIViewController#plain-about`; nib and storyboard follow the same rule but no fixture exercises them yet | free | same | **Key suffix** for a bare UIKit class |
| Titles (`title`, `navigationItem.title`, `tabBarItem.title`) | `Allgemein`, `一般`, `General` | free | same | **Name only**; a key only as the last fallback, marked `stable: false` |
| The app's own Swift modules (`__swift5_types` of the bundle's images, each descriptor walked to its module) | `SettingsApp` (18.6 adds `AsyncAlgorithmsVendoredSettingsApp`), not the executable `Preferences` | once at load | same | **Kept**: it tells app types from framework types |
| `Mirror` walk of a view's body (the spike) | everything, slowly | 1 to 30 ms per read, allocations on the main thread | | **Dropped** |
| Hook in Swift's throw path (the spike) | thrown errors | crashed Playground in `ErrorTrackingDemo`: the hook allocated and cast a box it didn't own | | **Dropped**; errors are #4042's |
| UITab identifiers, SwiftUI state restoration, `userActivity` | view-list ids (8 to 11), nothing, nothing | | | Not useful |

## Before and after

- **Crash**: with the spike, pushing Playground's Error Tracking demo killed the app. With
  `launch --nav-reader` the app stays up: the screenshot shows Error Tracking open, and the report
  reads `Playground.ErrorTrackingDemo`.
- **Double report**:
  - Before: a tab switch made three `viewDidAppear:` calls, and the spike reported two of them.
  - After: every appearance and disappearance only schedules one read on the main queue (an
    atomic flag, with no allocation and no block). A read equal to the last one writes nothing.
  - Every scripted step was one state line: Playground has 13 steps and 13 states in each
    language, and the fixtures' steps map to their states one for one.
- **Language**:
  - Before, keys were titles.
  - Now every key in Playground (en, de, ja on 27.2) and in Settings (en, de, ja on 18.6 and 27.2)
    is the same in each language. The tests assert this.
  - Titles change (`Einstellungen` and `設定`, `Info` and `情報`, `Bedienungshilfen`); the keys
    (`PSGAboutController`, `AccessibilitySettingsController`, `PSGGeneralController` on 18.6) do
    not.
- **Module**: Settings' executable is `Preferences`, and its types are `SettingsApp.*`. The
  report's `modules` comes from the bundle's own Swift type descriptors, so it is correct.

## Cost

These are main-thread times for each read (`read_us` in the report, from the checked-in captures).

| App | First read | Median | Worst after the first |
|---|---|---|---|
| Playground, 27.2 | 1.0 to 1.2 ms | 50 µs | 172 µs |
| ScreenIdSwiftUI, 27.2 / 18.6 | 2.6 / 1.8 ms | 150 / 84 µs | 13.7 / 3.1 ms (first sheet: new types looked up once) |
| ScreenIdUIKit, 27.2 / 18.6 | 90 / 58 µs | 87 / 83 µs | 211 / 301 µs |
| Settings, 27.2 | 1.7 to 24.7 ms | 70 µs | 2.5 ms |
| Settings, 18.6 | 18 to 19 ms | 85 µs | 3.7 ms |

The first read pays for the `View.Body` witness and the type lookups. A missed lookup costs
milliseconds on 18.6, so misses are cached too.

## What wins: the key, in order

1. A container (navigation, tab bar, split, page controller) is never a screen.
2. An alert or action sheet is `<screen under it>>alert`.
3. A value-pushed SwiftUI destination is the value's type and case: `ScreenIdSwiftUI.Route.item`.
4. A SwiftUI hosting controller's first app type, from its generic argument or its `AnyView`
   storage: `Playground.ErrorTrackingDemo`.
5. A SwiftUI tab is its type in the root's `TabView`: `Playground.DemosTab`. A stack's root takes
   its tab's key.
6. A SwiftUI screen with no app type: the screen that holds it plus its title, with
   `stable: false`. Settings 27.2's General pane is the one case seen.
7. UIKit:
   - the class, with the KVO prefix stripped;
   - a private class (`(… in _…)`) is not a screen;
   - a bare `UI*` class gets `@nib`, `@storyboard` and `#restoration_id` appended.

The name is the screen's title (navigation title first). The reading carries the stack, the tab
and the presentation beside the key. `Reading::to_navigation` turns it into the SDK channel's
`Navigation` event, so `sim_core::nav_graph` builds the same graph it builds from Android.

## Limits

- Settings 27.2's General pane is pure SwiftUI with no app type anywhere in its hosting
  controller, so it keys by title. Its identity is in the app's state
  (`SettingsNavigationEventRecord`, its URL), which this reader doesn't read.
- Pushed values give their enum case, not their arguments: `Route.item` pushed with 1 and with 2
  is one key at two stack depths.
- Nib and storyboard suffixes follow the rule above, but neither fixture app uses a nib or a
  storyboard yet.
- The reader is iOS simulator only. It is inserted with `DYLD_INSERT_LIBRARIES`, like
  `ui_trace`. `devicectl` has no way to insert a library into a physical device's app.
- No method reads the report yet. `launch` returns its path (`nav_report`). The API shape
  (`app_nav`, a cursor form) is #4036's to settle, and the reader methods are #4038's.
