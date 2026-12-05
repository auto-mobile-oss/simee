# crates/sim-audio: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

driverless per-device audio: `native/simaudio.swift` (process-tap helper, built on demand), capture/mute sessions, route and volume via the device's `audiosettings.plist`.


