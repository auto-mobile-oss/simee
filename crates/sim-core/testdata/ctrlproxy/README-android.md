The `*-api30-*` and `*-api36-*` files are what `dumpsys package`, `dumpsys accessibility` and
`settings get secure enabled_accessibility_services` print for CtrlProxy on Android 11 and Android 16,
written to AOSP's dump layouts (`PackageManagerService`, `AccessibilityManagerService`). They are not
captures of a running device: the device check is #2456, and its output replaces them where they differ.
