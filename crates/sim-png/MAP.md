# crates/sim-png: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Screenshots as PNGs in strips: each strip of rows filters, compresses and reads back alone, so several threads share one picture. The files are ordinary PNGs. Safe Rust, no FFI, one thread where there are no others (wasm).

- `decode.rs`: `decode`, a PNG `encode` wrote back to RGBA, a strip per thread; `None` for any other file, which the caller hands to the `png` crate.
- `encode.rs`: `encode` and `encode_on`: filters, fdeflate per strip, joining the strips into one deflate stream, the chunks and checksums.
- `strips.rs`: how many rows a strip has (from the picture's size alone, so the bytes are the same on every host), how many threads, and running them; other encoders cut pictures with it too.
- `tests.rs`: round trips through both readers, and damaged and hostile files.
