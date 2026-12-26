# crates/sim-bundle: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

portable device bundles: manifest, LZ4 chunks, directory or tar (`lib.rs`), the iOS data directory (`ios.rs`), and one app's bundle (#174).

- `app.rs` (one app's bundle (#174): what `include` takes, the manifest's `app`, the platform and API checks)
- `app_ios.rs` (an iOS app's containers found by their metadata, replaced on import; the host's plist reads, installs and launches behind `Host`)
- `app_ios_tests.rs` (tests of `app_ios.rs` against a fake `Host`)
- `apptar.rs` (the filter every Android app tar passes both ways: no escaping paths or links, owner and mode kept)
- `beneath.rs` (writing under a destination directory without following any symlink below it (`O_NOFOLLOW` per component))
- `ios.rs` (iOS simulators as portable bundles (#421): a shut-down simulator's data directory less what the system regenerates, its device type and runtime by identifier and build, the service behind `Service`)
- `ios_tests.rs` (tests of `ios.rs` against a fake `Service`)
- `manifest.rs` (`manifest.json`: what a bundle holds and how to put it back together)
- `store.rs` (the content-addressed chunk store (`chunks/<aa>/<blake3>`, one LZ4 block each), deltas against a base disk and hole detection (#171))
- `tar.rs` (the single-file form: a plain ustar archive of the bundle directory, read and written entry by entry)
- `tests.rs` (tests of the bundle's export and import over a directory and a tar)
- `threads.rs` (work on disks spread over threads: pieces in any order, results in file order, and one BLAKE3 of a file from its pieces)
