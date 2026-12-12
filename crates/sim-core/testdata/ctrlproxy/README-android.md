The `*-api30-*` and `*-api36-*` files are what `dumpsys package`, `dumpsys accessibility` and
`settings get secure enabled_accessibility_services` print for CtrlProxy on Android 11 and Android 16,
written to AOSP's dump layouts (`PackageManagerService`, `AccessibilityManagerService`). They are not
captures of a running device: the device check is #2456, and its output replaces them where they differ.

`accessibility-api27-bound.txt` and `accessibility-api27-unbound.txt` are real captures of
`dumpsys accessibility` from an Android API 27 emulator (google_apis arm64, 1 core, 1536 MB, phone),
taken 2026-11-23 for `test/ctrlProxy/CtrlProxyLegacyDumpsys.test.ts` (their provenance is in
`ondevice/test/fixtures/ctrlproxy/provenance.jsonc`). API 27 prints no `Bound services:` block; the bound
service appears by label in the user state's `services:{Service[label=AutoMobile CtrlProxy, ...]}`.
