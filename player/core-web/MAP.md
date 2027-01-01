# player/core-web: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The web player's core wasm module (#6293): `simee-recording`'s readers, timeline and playhead for JavaScript, without 3D. The page fetches and decodes; this says what to fetch and what it means. `lib.rs` has the version, what the numbers stand for (`names`) and the time a number from JavaScript is.

- `bindings.rs`: what JavaScript calls, on wasm alone: `Recording`, `Video` and `Timeline` with their answers as numbers, typed arrays and JSON, errors with a `code` and a `file`, and the size of what a page passes in, checked before it is copied
- `budget.rs`: the memory that all recordings of a page may have together, and each one's share of it
- `fault.rs`: why something can't be read: a kind, the file and the reason
- `pack.rs`: a display list as one array of numbers, eight to a shape, and the number of each role, the clients' lanes by theirs (#6296)
- `recording.rs`: a recording without its video: its files as they are fetched, one that is still growing too, rows, lanes, device state, pictures, and the playhead with its keys; tests in `recording/tests.rs`
- `timeline.rs`: the span on screen, the lanes, what to paint (what lies still and what moves apart) and what is under the pointer; tests in `timeline/tests.rs`
- `video.rs`: where the video's encoded frames are, and what finding them still needs; tests in `video/tests.rs`
- `tests/corpus.rs`: the committed recordings against the readers of files, damaged ones, and `player/test/corpus.json`, which the wasm module is compared with (`SIMEE_UPDATE_GOLDEN=1` writes it)
