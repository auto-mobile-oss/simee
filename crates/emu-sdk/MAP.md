# crates/emu-sdk: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Java-free provisioning: repository manifests, verified downloads, the on-demand gfxstream renderer

- `local.rs` (an installed package's revision and who installed it)
- `stage.rs` (stage, then apply: `staged/` with `staged.json`, one rollback copy per package in `simee/previous/` kept until the next apply or 7 days, `rollback`, `prune` (also of interrupted runs' leftovers), `history.jsonl`, a per-package `File::lock` held across stage and apply). No hypervisor crate: `sim-api` can link it.
- `tracing.rs` (`libtracing_perfetto.so` from Google's Maven on `emu -provision-tracing`: pinned size and SHA-256 per version, #730)
