# Reading the accessibility tree from the host (#671)

Decision (2026-12-04): no agent in the device or the app on either platform.

| Platform | Source | Cost per call | Notes |
| --- | --- | --- | --- |
| iOS 27.2 simulator | `AXPTranslator` (AccessibilityPlatformTranslation) driven through `-[SimDevice sendAccessibilityRequestAsync:completionQueue:completionHandler:]` by a bridge-token delegate | first call in a process 3.3 s (framework and service load), then 8-10 ms for a 9-node tree | `sim-coresim`'s `ax.rs`; frames are points, scaled to screen pixels |
| Android API 36 `google_apis` AVD (4 vCPU) | `uiautomator dump --compressed` over `adb exec-out` | 1.93-2.06 s, five calls, 12-node tree, an animation running (none failed) | the time is the JVM start, not the tree size |

Numbers are smoke numbers from one host (the research comment on #671, simee 4279b39a, 2026-12-04),
not a benchmark-protocol run; they are not in `docs/benchmarks.md`.

## Why uiautomator first

About 2 s per call is too slow for the inspector's pick mode and for per-step agent use, and the dump
lacks the heading flag, state description, pane title and accessibility focus. It is enough for one-shot
`a11y_tree` and for the audit (#672). The follow-up decision stands: a small accessibility service that
simee installs and talks to over adb is the real fix for speed and for those fields. Until then the
fields are null and `docs/api.md` says so.

## TalkBack

A running TalkBack stays enabled across a dump, but its focus ring resets to the first element. This
matters for screen-reader navigation (#673).

## What was not verified in this change

The iOS reader was written against the probe's description and type-checked and linted for
`aarch64-apple-darwin` from a Linux host; it has not run against a simulator. Settle that with the issue's
device check (Settings and a test app's form on both platforms) before relying on it. Hit-testing uses the
tree (`sim_core::a11y::hit`), not `objectAtPoint:displayId:bridgeDelegateToken:`. The uiautomator fixtures
in `crates/sim-core/testdata/` are written to the dump's format, and the iOS fixture is rebuilt from the
probe's printed output, not recorded files.
