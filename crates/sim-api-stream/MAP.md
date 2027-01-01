# crates/sim-api-stream: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

- `lib.rs` (`stream_start`, `stream_status`, `stream_stop` and `streams`, #1656: a device's screen as H.264 over WHIP, one worker thread per stream in a process-wide registry with a lease, on traits for the encoder (`Media`), the publisher (`Whip`), the device's input and the clock so the tests run on fakes; `Ctx` is what `simee-api` fills in; tests inline, and the Linux media path against a fake emulator display behind `openh264`)
- `runs.rs` (this process's `host_app` runs whose frames others can have, #6477: each a device `host-app-<name>` while it lasts)
- `testing.rs` (behind the `testing` feature, unix: this process's streams on a WHIP fake that appends its DELETE to a file, for `simee-api`'s shutdown tests in a child process)
