# crates/emu-proto: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

- `adb_wire.rs` (the adb wire protocol's host side, #2237: messages and checksums, the `CNXN`/`AUTH` handshake, one stream's `OPEN`/`OKAY`/`WRTE`/`CLSE`, `shell,v2` packets, `sync:` requests and replies, and the `adbkey.pub` public key structure; tests in `adb_wire_tests.rs`)
- `disk_wait.rs` (emu's `disk status` line: a disk whose guest writes wait because the host's is full, #5615)
- `frame_trace.rs` (the frame trace: a fixed ring of per-frame stage times in host mono ns, off by default (`SIMEE_FRAME_TRACE=<prefix>`), `mark` one load when off; JSONL files per process and `analyze`, the per-stage percentiles, deadline misses and the frames reaching each stage; `Presenter`, which window frame put which device frame on the display, for the desktop's `presented` stamp (#3858); `examples/frame_trace.rs`; docs/android.md "Performance notes")
- `grpc/` (what a gRPC server speaks: HTTP/2 frames, HPACK with Huffman, length-prefixed messages and status trailers, the stock emulator's audio messages, and the controller messages and dispatcher AndroidEnv calls)
- `guest_time.rs` (the guest clock's model, #187: guest time as a function of host time under freeze, step and rate, the offset each transition programs, never backwards; step sub-steps over vtimer deadlines; rates, durations, the `clock` status line)
- `lib.rs` (the module list; `simee-core` re-exports each module under its old path)
- `memory.rs` (an Android device's memory as emu sees it, #776: the emu process's resident memory, the balloon's size and target and the guest's statistics, and the console's `memory` line)
- `report_console.rs` (`-report-console <socket>`, #3594: parsing stock's `tcp:`/`unix:` values and options, the report (the bare decimal port) and stock's error texts word for word)
- `script.rs` (unix, tests and the `testing` feature: `write_script`, the one way a test writes a fake `/bin/sh` executable; `sim_core::script` re-exports it)
- `segment.rs` (`net-segment`, #539: planning one L2 segment between linked Android devices: the link subnet, a NIC's MAC and addresses per member)
- `vhal.rs` (the vehicle HAL's `EmulatorMessage` codec, property names and values)
