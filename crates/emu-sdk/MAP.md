# crates/emu-sdk: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Java-free provisioning: repository manifests, verified downloads, the on-demand gfxstream renderer

- `adb.rs` (`adb` and `fastboot` for arm64 Linux, built by simee from AOSP sources where Google ships none: pinned in `adb-pin.txt` by size and SHA-256, installed as `platform-tools` through the usual stage and rollback, #2238)
- `archive.rs` (the SDK's zip archives read in-process with the `zip` crate, one code path on every host, Windows included, #3671: member listing that refuses names leaving the directory, extraction with Unix modes and links (a copy of the target on Windows), the sparse stream for disk images, `unzip`-style wildcards for the renderer's members)
- `fork.rs` (the gfxstream renderer from simee's fork, auto-mobile-oss/gfxstream: `renderer-pin.txt` pins one release tag with a size and SHA-256 per host; installed through the verified download as an overlay of Google's `lib64` under `simee/renderer-fork/<tag>`; `Preference` picks it or Google's prebuilt, Google's by default and the fork on arm64 Linux, #3098)
- `local.rs` (an installed package's revision and who installed it)
- `pinned.rs` (one file pinned by size and SHA-256 fetched with the resumable download and moved into place only once verified (`Sdk::fetch_pinned`), and the size-then-hash check `tracing.rs` shares; a speech model's files for `audio_transcribe`, #2952)
- `stage.rs` (stage, then apply: `staged/` with `staged.json`, one rollback copy per package in `simee/previous/` kept until the next apply or 7 days, `rollback`, `prune` (also of interrupted runs' leftovers), `history.jsonl`, a per-package `File::lock` held across stage and apply). No hypervisor crate: `sim-api` can link it.
- `tracing.rs` (`libtracing_perfetto.so` from Google's Maven on `emu -provision-tracing`: pinned size and SHA-256 per version, #730)
