---
kind: added
---
`--avd-dir`, `--android-sdk-dir`, `--ios-device-set` and `--xcode-dir` (`SIMEE_AVD_DIR`, `SIMEE_ANDROID_SDK_DIR`, `SIMEE_IOS_DEVICE_SET`, `SIMEE_XCODE_DIR`, and the same keys in `host.toml`) say where Android devices, the SDK, simulators and Xcodes are. Tools simee runs get the platform's own variables for them, and `doctor` prints the `export` line for your shell.
