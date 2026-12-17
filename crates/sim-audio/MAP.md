# crates/sim-audio: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

driverless per-device audio: `native/simaudio.swift` (process-tap helper, built on demand), capture/mute sessions, route and volume via the device's `audiosettings.plist`.

- `mic.rs` (driverless microphone input on iOS, #2948: a `mic_source`'s source, the text file sim-api's in-app shim reads, a WAV brought to mono float32 at 48 kHz, and the launch environment that points the shim at a device's sources)
- `stream.rs` (the tap helper's stream mode (`simaudio tap --stream`, #1057): every buffer of a device's audio with the host time of its first sample, for a recording)
