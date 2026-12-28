---
kind: added
---
`host_test` runs a module's Robolectric tests through the project's Bazel build (#4692), with no Gradle: `simee host-test --project ondevice/android --module :protoviewer` runs `bazel test` on the module's `:tests` target, on a plain JVM with the classpath, SDK jars and JDK Bazel gives it, on macOS and Linux. It answers as host ART's runs do, the test that hung or ended the JVM named, and `filter`, `timeout_s`, `jobs` and a cancel work the same. `backend: auto` picks it when the tests selected use Robolectric; the answer's `bazel` says what ran. A Ctrl-C of `simee host-test` ends the tests it started. Gradle stays for a module with no Bazel `tests` target. docs/host-test.md.
