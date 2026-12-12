# devicectl fixtures

`xcrun devicectl ... --json-output` documents, copied unchanged from AutoMobile's
`test/fixtures/ios-devicectl/` (Apache-2.0, the same license as simee). AutoMobile captured them
on a macOS host (Xcode 26.6, CoreDevice 651.13.4) and with Xcode 27.1 beta's devicectl; see
`provenance.jsonc` and `manifest.json` for each file's capture. `src/devicectl.rs` parses them.

- `list-devices-simulators-only*.json`: two booted and six shut-down simulators, no physical device.
- `info-displays-*.json`: one phone, and the Duo's two panels with the cover or the inner one active.
- `info-lockstate-*`, `info-files-*`, `motion-hinge-angle-*`: failure envelopes. A simulator answers
  CoreDevice error 1001 (capability not supported). The two lockState files differ only in the
  `--json-output` name they record.

No physical device was captured. TODO(#2505): add a physical `list devices`, a lockState success and
a `files` success, and pin the physical fields (`developerModeStatus`, wired and network transport)
on them.
