---
kind: changed
---
`scripts/ondevice-build.sh android` builds CtrlProxy and the fixture apps with Bazel alone (#4732): it needs `bazel` and no JDK, Android SDK or Gradle, and `--changed-since` is gone, since Bazel's cache picks what to test. The APKs have Bazel's debug key, the same on every machine: uninstall one an earlier Gradle build put on a device first, or Android refuses the update (`simee ctrlproxy <device> install` now says so, and to run `simee ctrlproxy <device> remove`). A configured release keystore still signs CtrlProxy and the playground. CI's APKs now have native code for all four ABIs, not the build machine's alone, and the prototype template app is no longer debuggable. `scripts/ondevice-bazel-pin.py GROUP:ARTIFACT:VERSION` bumps a dependency. docs/bazel.md.
