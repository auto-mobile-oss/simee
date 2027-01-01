# crates/sim-recording: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

- `lib.rs` (the module list; recordings and their playback, moved out of `sim-core` in #2639 so the emulator side doesn't build them)
- `avcc_stream.rs` (the browser stream's envelopes, #1175: length, tag, an `avcC` config before each IDR whose parameter sets changed, length-prefixed key and delta samples, the end; `Framer` waits for an IDR first and after a loss; `Reader` parses them back)
- `demux.rs` (the video's encoded frames for a player that fetches bytes itself, #6293: which bytes a time needs, `Need`, then where each frame lies in them, by a WebM's Cues or `video/index.jsonl`; `Config` is what a decoder is set up with; a list of segments that has grown adds to it; reads, waits and decodes nothing)
- `examples/make_corpus.rs` (makes the synthetic recordings in `testdata/recordings/v1/` with ffmpeg, which `tests/corpus.rs` reads: three of a foldable here, and with `--long` a 30-minute one for speed tests, #6295; the small ones, a state or a form of docs/recording-format.md each, in `examples/make_corpus/small.rs`, #6294)
- `fmp4.rs` (a fragmented-MP4 muxer for live H.264: `init` and per-segment `moof`/`mdat`, Annex B in, length-prefixed samples out, a new init when the SPS/PPS change, and `sps_size`: the picture size an SPS says; #1037)
- `fmp4_read.rs` (reads what `fmp4.rs` writes: an init's SPS/PPS, a segment's samples and times, a sample back as Annex B; #1050)
- `mp4.rs` (the header of one progressive MP4 from those segments, the sample tables in front of the data, no re-encode; #4771)
- `playback.rs` (the player's transport keys and commands, the speed ladder, a recording's frame index from its segments (`tfdt - video.tfdt_base_ns`) or WebM (`pts + video.offset_ns`), and the decoded GOP cache's plan: copy, carry on, or decode from the keyframe; #1054; how the device was held, from its device-state track, #6295).
  No FFI. `playback/pictures.rs` (#6295): which screen and size each part of the video shows (`video.pictures`), from the segments' sizes, the device's screens and its device-state track, a screen named only when that is certain; the picture of a frame, and the last frame each screen of a foldable had at a time.
- `recording/` (recordings on disk, #1035: `listing.rs`: a `recordings` answer as the Recordings pane lists it, #1065: order (running first, then newest), titles (a `label` before the device's name), lengths, sizes, ages, video state words, search and totals
  - `attach.rs` (what `recording_attach` and the perf window decide: an attachment's kind and checked name, a perf record's range on the recording clock, filling a sample gap from the store, #1045);
  - `client.rs` (tracks a client adds, #6296: the row kinds, `check` with its limits and the secrets taken out before anything is written, live order and open spans in `Ledger`, `arrange` for an import, `Batches` for a repeated call, `join` for a reader, `overlapping` for a cut to a range; no file I/O);
  - `device_state.rs` (the device-state track, #6295: hinge angle, posture, lit screen, rotation; `Coalescer` makes rows of a source's readings, `DeviceStates::at` says how the device was at a time, with the angle drawn between rows while the hinge moves);
  - `queue.rs` (the host's transcode queue as the directories, `transcode.lock`, the quota and backlog limits and their refusals, #1064, and what of it only holds keep, #6298)
  - and `feed.rs` (the bounded drop-oldest queue behind `record_feed`);
  - `files.rs` (which files of a recording a client may copy, #6298: the journal `files.jsonl`, what each listed file promises, and `settle`, which seals what a finished or crashed recording has left; tests in `files/tests.rs`);
  - `har.rs` (a recording's flows as HAR 1.2, #1069: wall times through the clock snapshots, `range` clipping; redaction is the caller's);
  - `hold.rs` (a client's hold on a recording it copies, #6298: `hold.json`, its length and label, what it stops, the removal under `manifest.lock` of what a WebM replaced, and the sweep after an ended hold or a crash; tests in `hold/tests.rs`);
  - `host_text.rs` (another program's words as a manifest may hold them, #6294: `mask` takes out host paths, home folders and the user's name, and names a recording's own files from its directory);
  - the versioned manifest and `RecordingStore` over `recordings/<device>/<id>/`;
  - every rewrite of an existing manifest goes through `update` under `manifest.lock` (`create` and `recover` write under it too, `delete` and `prune` re-check under it);
  - `track.rs`: track files and their 16-byte seek index, `TrackWriter`/`TrackReader`, `TrackIndex` for a reader that fetches the bytes itself (#6293), cursors, `TrackSink` with `DiskSink` and the ring's `RingSink`, #1036;
  - `touch.rs`: touch indicators from the input track (#3006): `gestures` reads taps, long presses and swipes (`Touches` from events one by one), `marks` says what ring and trail is on screen at a time, `Style` is the script's size, color and fade;
  - `events.rs`: the typed lines `Event`, `LogLine`, `Flow`, `Sample`;
  - `ring.rs`: the always-on ring's `Ring` (#1049: segments and track lines in memory, evicted by window and byte budget, never mid-GOP; `rebase_line` for a save);
  - `perfetto_export.rs`: a recording as a Perfetto trace, a hand-written protobuf writer (`recording_export {format: "perfetto"}`, #1068);
  - with `perf/`, the modules that do file I/O),
- `order.rs` (sorting by time, compiled once for every type of row: the web player's page loads this code)
- `rows.rs` (the tracks for a player that fetches bytes itself, #6293: `Loader` takes the files in pieces and becomes `Rows`: the timeline's lanes and every row behind them by lane and number, `detail` for the one that is shown, `spot` for its place in the lane, and `Kept` to read a recording that has grown again)
- `timeline.rs` (a recording's shared cursor: seek, anchors for rows sharing a time, follow, play and step; `timeline/lanes.rs`, #1066: the timeline's render model, time to x, zoom, per-column lanes, hit testing, the ruler; `timeline/client.rs`, #6296: a lane for each track of the program that drove the device, its rows joined, nested, redacted and placed; `timeline/list.rs`, #6293: the ruler and the lanes as shapes with a place and a role, which the desktop and the web player paint, and the playhead, the range and the pointer as a list of their own)
- `untrusted.rs` (a recording from somebody else, #6293: the limits of the readers that take fetched bytes, their errors by kind, and the manifest read within them)
- `webm.rs` (the recording's WebM reader: EBML header, Info, Tracks, Cues, per-frame presentation times over `Read + Seek`, `check`'s first/last-frame and duration gate, `time_of`'s offset arithmetic, `video_blocks`: where each frame's bytes are, for the player's decoder; truncated or malformed input is an error or `truncated`, never a panic; `index`, `blocks_in` and `cluster_time` read a file by its parts, #6293; #1046)
