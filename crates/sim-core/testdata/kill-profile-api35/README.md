# kill-profile-api35

Captured read-backs from an Android API 35 phone emulator (google_apis arm64, fresh AVD, 2026-11-05).
Copied unchanged from `ondevice/test/fixtures/killProfile/api35/` (provenance in
`ondevice/test/fixtures/killProfile/provenance.jsonc`: PR #17230, PR #17342).

- `api35-{deskclock,calendar}-standby-after-restricted.txt`: `am get-standby-bucket` after `set-standby-bucket ... restricted` prints `20` (working_set): the framework kept the system app out of `restricted`.
- `api35-maps-standby-after-restricted.txt`: the same read for Maps prints `45` (restricted).
- `api35-deskclock-standby-before.txt`: the bucket before the set, `10` (active).
- `api35-deskclock-hibernation-{before,after-true}.txt`: `cmd app_hibernation get-state` before and after `set-state true`.

Used by `crates/sim-api/src/android_fault.rs`'s tests.
