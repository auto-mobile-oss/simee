# crates/sim-api-camera: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

- `device.rs` (`device:` camera sources, #325: another device's live screen read here in the server and never in emu, an Android AVD through emu's display socket and an iOS simulator through its framebuffer; `describe` resolves the source for `camera_link`; tests inline)
- `lib.rs` (`camera_sources`, `camera_link`, `camera_unlink` and `camera_links`, #323: the host's cameras and permission, each device camera's saved link, the feeds this process serves, the iOS shim's injection and the hand-off to another simee server; `Ctx`, `Process` and `IosHost` are what `simee-api` fills in)
- `testing.rs` (the fakes the tests and `simee-api`'s own camera tests build on, behind the `testing` feature: a host with cameras, an Android device, a simulator with its launchd and feeds, and `TestCtx`, a session to call the methods through without the table)
- `tests.rs` (the methods' tests through `TestCtx`: links on both platforms, feeds, the shim, hand-offs between two servers and two real processes)
