<!-- Provenance: copied from auto-mobile-oss/auto-mobile test/fixtures/android-getevent/README.md at 9064fa8e98. -->
# Android getevent captures

`same-coordinate-taps-api36.txt` is captured output, not hand-written. Source:
issue #9143, filed 2026-10-03.

- Device: `am-api36-ga-arm64` emulator, API 36.
- Input node: `/dev/input/event1` (`virtio_input_multi_touch_1`).
- Main commit: `69ab972ef`.
- Taps were written with `sendevent` while `recordDeviceGestures` was running and
  observed with `adb shell getevent -lt /dev/input/event1`.
- Raw coordinates: (27852, 16165) = (0x6ccc, 0x3f25).
- The second contact deliberately has no ABS_MT_POSITION lines: Protocol B
  retains the slot's coordinates when they do not change.

`repeated-axes-no-position-api36.txt` is a byte-identical raw capture from issue
#9311, manual-test batch 16, main `9c8acdd13`.

- Device: `am-api36-ga-arm64` emulator, API 36.
- Input node: `/dev/input/event1` (`virtio_input_multi_touch_1`).
- Both taps repeated the slot's pre-recording raw (9300, 22560), so no
  ABS_MT_POSITION lines were sent. Trailing spaces are preserved from the capture.

The `getevent-lt-*-emulator-5600.txt` captures are described in `README-touch-node.md`. Every
capture file here is copied byte for byte from auto-mobile-oss/auto-mobile at `9064fa8e98`
(`test/fixtures/android-getevent/` and `test/fixtures/android-touch-node/`); they are the oracle of
`sim_core::getevent`'s tests.
