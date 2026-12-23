# crates/emu-hostart: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Android's runtime (ART) on a plain Linux host, no emulator and no KVM, safe Rust (the launcher behind `host_test`, #4486, docs/host-test.md; `emu-sdk` fetches the pinned runtime and `sim-api` joins the two; the command line and the result formats are `sim_core::host_art` and `sim_core::host_test`):

- `framework.rs` (an API 35 system image's boot jars as a `sim_core::host_art::Framework`: `/system/framework` and each APEX's `javalib` read in process through `emu-ext4`, the boot classpath from the `bootclasspath.pb` files, each APEX named by its manifest, the `@CriticalNative` rewrite of `sim_core::dex_critical` on every jar, and layoutlib's native library, ICU data, keyboard layout and fonts; kept per image build and reused while complete)
- `inputs.rs` (the input files of a run checked before a process starts: a dex file, or a jar or APK with `classes.dex`; a zip of class files is refused with the D8 command; and what they say of tests that can't run: the classes Robolectric runs, read from the dex through `sim_core::dex_classes`, and the ones D8 refused, which `test-dex.py` lists in the tests jar)
- `launch.rs` (one process: `supervise` starts a command in its own process group with its PID reported, a deadline and a cancel that kill the group and nothing else, what the command left behind killed with it unless it is a build tool with a daemon, Bazel's client asked to end first so its server ends the tests, and output kept as its last bytes; `run` is the host ART process over it, with the runner dex written beside and the results file read after)
- `lock.rs` (a lock file calls of one or several processes take in turn, waited for under a deadline and a cancel)
- `prepare.rs` (a Gradle module's unit tests as dex: runs `prepare/test-dex.py`, which the binary carries, with `python3` under a deadline; Gradle builds the classes and prints the classpath, D8 dexes them, the libraries' dex kept by content)
- `run.rs` (a test run: inputs checked, with several jobs one short process lists the classes, `sim_core::host_test::shard` splits them, the shards run side by side in their own scratch directories and their results merge; tests in `run/tests.rs` over a fake `dalvikvm64`)
- `runner.rs` (the JUnit runner as a checked-in dex, `runner/SimeeRunner.dex`, built from `runner/SimeeRunner.java` by `runner/build.sh` (javac and D8, both pinned); a test fails while the source's SHA-256 differs from the recorded one)
- `runtime.rs` (an installed runtime directory opened only when every file a run loads is there)
