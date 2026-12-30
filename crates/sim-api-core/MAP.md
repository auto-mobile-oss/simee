# crates/sim-api-core: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

- `backend.rs` (runs a method's native or stock path once its declaration is known (#2428); `simee-api`'s `backend.rs` holds the declarations and calls it)
- `bounded.rs` (child processes with a time limit: `passes` (exit status) and `stdout`, killed at the limit; `doctor`'s probes and the Xcode checks in `simee-api-tooling` use them; tests inline)
- `browser.rs` (an installed Chromium, headless, found (`CHROME_BIN`, `PATH`, the usual places; none says how to install one), started in its own group and stopped by that PID, a tab's `eval` and screenshot (#4061); `browser/cdp.rs` is the DevTools protocol client, over the debugging pipe on Unix and a WebSocket on Windows; `prototype_run` and `simee-whep-tests` use it)
- `launchd_env.rs` (the one way simee edits a simulator launchd's `DYLD_INSERT_LIBRARIES` (#1060): the device's lock, insert and remove of one library, staging a shim; the camera, CarPlay, icon drag and the shaper share it, so it sits below them; tests inline, `testing::Launchd` is the fake device `simee-api`'s tests use)
- `lib.rs` (the crate's seam, #3380: `Methods`, the method table as a method below `simee-api` sees it (`call` and `resolve`), which `simee-api`'s `Session` implements; the modules below, re-exported by `simee-api`)
- `owner_files.rs` (files only their owner can read, written beside their place and moved there whole: HAR exports, mock rules, recording exports)
- `params.rs` (argument helpers every method reads its parameters with: typed getters, devices, points, gestures, keys, shapes, vehicle properties; tests inline)
- `perf_store.rs` (where this process's performance store is: `host_store`, and `use_perf_dir`, which sets it once)
- `process.rs` (`alive`: whether a process exists, signal 0; the inspect records and the storage cleanup use it)
- `procgroup.rs` (a child started in its own process group (a Job Object on Windows) so a deadline or shutdown kills it and everything it started)
- `progress.rs` (call hooks: steps, notes and cancelation of a call in flight, relayed across threads, and `interruptible`'s job on a thread of its own)
- `shutdown.rs` (SIGINT and SIGTERM, #388: the first signal cancels calls and drains, a second exits at once, sockets removed on the way out; `on_hard_exit` is the seam for the setup step `simee-api` stops; its end-to-end tests are `simee-api`'s `shutdown_tests.rs`)
- `transport.rs` (the `Stream` and `Listener` the server and client use: a Unix socket, or a named pipe only its owner can open on Windows, whose server a client checks; docs/api.md "Transport")
