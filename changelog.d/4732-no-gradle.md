---
kind: changed
---
The on-device Android modules build with Bazel alone: `ondevice/android` has no Gradle build any more
(#4732). Android Studio can't open it as a project, and the Gradle-only release tasks (minified builds,
Maven publishing, detekt) went with it; docs/bazel.md "On-device Android" lists them.
