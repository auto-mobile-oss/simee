---
kind: changed
---
`host_test` on host ART makes a module's dex in the project's Bazel build (#4732), and no Gradle starts: `simee host-test --backend native --project ondevice/android --module :protocol` builds the module's `:tests_dex` target, so a run needs no python3, JDK or SDK build tools, an unchanged module takes no dexing and an edited test dexes the test classes alone. A class D8 refuses is still an error that names it, and a build that fails is an error, never a try with Gradle. The answer's `prepared_with` says `bazel` or `gradle`; Gradle stays for a module with no Bazel `tests` target. docs/host-test.md.
