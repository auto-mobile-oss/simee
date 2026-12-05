# crates/sim-bundle: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

portable device bundles: manifest, LZ4 chunks, directory or tar (`lib.rs`, `manifest.rs`), the iOS data directory (`ios.rs`), and one app's bundle (#174): `app.rs` (what `include` takes, the manifest's `app`, the platform and API checks)

- `apptar.rs` (the filter every Android app tar passes both ways: no escaping paths or links, owner and mode kept) and `app_ios.rs` (an iOS app's containers found by their metadata, replaced on import; the host's plist reads, installs and launches behind `Host`).
