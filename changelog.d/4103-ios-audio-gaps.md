---
kind: fixed
---
iOS audio capture says what went wrong instead of returning silence (#4103). `audio_capture_start` and
`audio_capture_stop` answer `permission`, with a `warning` that names System Audio Recording and how to
allow it when a playing device sounds digitally silent (inferred: macOS has no public way to read that
permission), and `simee doctor` has a row for it. A capture's WAV runs from its start to its stop, with
silence where no audio came (`silence_ms`, `gaps`), and the old tap runs until the rebuilt one takes
over when the device's audio apps change. A rebuild that keeps failing stops after six tries and the
capture is reported as `degraded` from where the gap starts, and a reader that stalls loses buffers,
which are counted, instead of growing the helper without limit. Headless setup is in docs/ios.md.
