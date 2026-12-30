# AutoMobile session broker host configs

Inputs to `sim_core::broker::from_automobile_host_config`. These are documentation examples from
AutoMobile (`kaeawc/auto-mobile` at `70ee1eb20e`), copied verbatim, not captures from a running
host.

| File | Source |
| --- | --- |
| `full-ios.json` | `docs/how-it-works/session-broker-experiment-operations.md:7-32`, a full config |
| `reuse-ios-keep-booted-limits.json` | `docs/how-it-works/session-broker-device-reuse.md:46-56`, a fragment |
| `reuse-ios-minimal.json` | `docs/how-it-works/session-broker-device-reuse.md:85`, a fragment |
| `android-snapshot.json` | `docs/how-it-works/session-broker-device-reuse.md:135-142`, a fragment |
| `android-keep-booted.json` | `docs/how-it-works/session-broker-device-reuse.md:144-152`, a fragment |
| `ios-keep-booted-reset.json` | `docs/how-it-works/ios-keep-booted-reset.md:6-12`, a fragment |
| `android-defaults.json` | Not documentation: `test/devices/sessionRequirements/fixtures.ts:195-211` (`androidDefaults()`), because no document shows a `defaults.android` block |

A fragment is merged over the full config's `contractVersion`, `limits` and `defaults` as the
documents say (the Android fragments also take `android-defaults.json` as `defaults.android`); the
tests do that merge.
