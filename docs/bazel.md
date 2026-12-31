# Bazel pilot

A pilot of a second build next to Cargo. It covers `simee`, `simee-api`, `simee-whep-tests` and
the workspace crates they build on for x86_64 Linux, and the emulator (`ROOTS` in `scripts/bazel-gen.py`): each
library's unit tests, and the binary tests of `simee` and `emu`. The question is whether Bazel and
[grotz](https://github.com/tinkworks/grotz) make simee's CI faster. grotz is a remote cache and
x86_64 Linux build machine on Fly.io. Cargo stays the build every check and release uses.

```bash
bazel test //crates/... //apps/... //xtask/...                 # the tests, on this machine
bazel test --config=rbe-rust //crates/... //apps/... //xtask/... # the same, compiled and run on grotz (Linux x86_64)
scripts/bazel-gen.py                               # rewrite the BUILD files after a Cargo change
```

`bazelisk`, or any `bazel` that reads `.bazelversion`, is the only thing to install. `--config=rbe-rust`
needs a Linux x86_64 client for all of it. From a Mac, the test that runs locally (below) can't use the Linux
tools that grotz built: leave it out, as `scripts/rust-grotz-test.sh` does.

## Using grotz

simee's tenant is the grotz app made by `tenant.sh create simee`. Its address and key go in
`user.bazelrc` at the repository root, which git ignores. Never commit either one: whoever knows the
address can wake the machine, and the key lets them build on it.

```
build:cache --remote_cache=grpcs://<app>.fly.dev
build:cache --remote_header=x-grotz-key=<key>
build:cache --remote_header=x-grotz-client=auto-mobile-oss/simee/<laptop|ci>
build:rbe --remote_executor=grpcs://<app>.fly.dev
```

`scripts/ondevice-build.sh` also reads these four lines from `~/.config/simee/grotz.bazelrc` (mode 600), so one
file serves every checkout and worktree on a machine. A `user.bazelrc` in the checkout comes first.

CI is `.github/workflows/bazel.yml`. It runs on main and on pull requests that touch the crates,
a file their tests read or the Bazel files, using the repository secrets `GROTZ_APP` and `GROTZ_KEY`. It isn't part
of `ci-ok`. Its summary gives Bazel's time. A push to main and a manual run (`workflow_dispatch`)
also run `cargo test` on the same crates and put Cargo's time beside Bazel's, so main keeps the
comparison; a pull request skips that step (it took 334 s after `bazel test`'s 222 s on 2026-12-20,
so the check finished 3 to 4 minutes after `ci-ok`). Nothing else reads the comparison on a pull
request. Without the secrets, for example on a fork's pull request, Bazel builds on the runner with
no cache.

Before its first test the job spent 65 of its 160 s fetching (2026-12-26, two pull requests). So main keeps in
GitHub's cache what Bazel fetches, unpacked (the rules, the crates' sources, the Rust toolchain, whose `sha256s` in
`MODULE.bazel` make that possible) with `MODULE.bazel.lock`, and pull requests start from it. The job also hides the
runner's Swift compiler, which rules_swift asks for its abilities for 23 s though nothing here uses it, and checks the
BUILD files beside `bazel test`, not before it. In tinkworks/rust-build the first two took the job from 84 s to 27 s.

### When grotz stops answering

On 2026-12-27, between 07:40 and 08:11 UTC, simee's grotz stopped answering three times, 8 to 10 minutes each, while
six or more `ondevice-android` jobs overlapped. Every job stopped in the same minutes ("18 actions, 0 running"), and
took 24 to 42 minutes instead of 2 to 15. The machine was idle: no CPU, disk or network traffic, and about 160 calls
open. It answered again when Bazel gave up on those calls, after the 10 minutes `.bazelrc` allowed. More or bigger
machines don't help with that. The known cause was fixed in grotz on 2026-12-28 (16:28 UTC).

Because of those stops `--config=cache` then allowed a cache call only 60 s, Bazel's default. That cut off downloads of large files on
slow lines: 16 reads on 2026-12-28, the slowest at 0.66 MB/s, where the largest files seen (about 360 MB) need about 9
minutes. It allows 10 minutes again. The trade-off: if grotz ever stops answering again, that can hold a build for up to 10
minutes. If you see it, note the time in UTC; it's a bug in grotz. The limit holds for `--config=rbe` too, and doesn't count
the time an action runs. Bazel fails a build whose first call, for the server's capabilities, is never answered.

When grotz itself fails a build (Bazel's exit codes 32, 34 and 39: a restart, a lost file, a broken connection), the `bazel`
check runs Bazel once more, which builds only what the first run didn't finish. A failed test or compile isn't repeated.

Builds that run steps on grotz (`--config=rbe`) wait out a restart of about a minute: `.bazelrc` gives them 12 retries, up to
20 s apart. When grotz is down for longer, such a build fails after about 105 s, and `scripts/ondevice-build.sh` then builds on
this machine. `SIMEE_GROTZ=off` skips the wait.

### Rust tests from a Mac

```bash
scripts/rust-grotz-test.sh                              # clippy and every test on grotz, or here with cargo when grotz fails
scripts/rust-grotz-test.sh -p simee-core -p simee-api   # only these packages
scripts/rust-grotz-test.sh --list                       # which packages it covers, and which not
```

This is the normal way to lint and test from a Mac that has grotz's address (`~/.config/simee/grotz.bazelrc`, or the checkout's
`user.bazelrc`). Compile with `cargo c` while you work, and run one test you are working on with `cargo t`. The script says at the end where the
tests ran and what it left out: the packages it doesn't test on grotz (`xtask`, the Windows ones and `simee-whep-tests`) and
all code for macOS, since grotz builds for Linux. A few tests of the packages it covers don't run there either (`SKIP`, `CURL` and
`INTEGRATION_SKIP` in `scripts/bazel-gen.py`, each with why). `SIMEE_GROTZ=off` runs the same packages here.

A remote action that is never answered would hold the run, and the next one in the same checkout, for good. So `scripts/grotz-watch.py`
ends a run in which nothing has finished for 20 minutes (`SIMEE_GROTZ_STILL`, in seconds), prints what still ran, and nothing counts as
judged: the packages run here, or the script exits with 90 under `--no-fallback`.

`scripts/check.sh` does it by itself on such a Mac: the tests and the Linux clippy run on grotz beside its other steps. Here it runs the Mac's own
clippy, and tests only what grotz can't stand for: of the packages the change edits, the tests that their macOS code can change
(`ci-scope.py mac-filter`), when it edits such code, `simee-whep-tests` when it edits that, and `xtask` when it reaches it. CI tests the rest on macOS after the merge. When
grotz can't run them, everything runs here as before, and `--all` always runs everything here.

clippy comes from rules_rust's aspect (`--config=clippy` in `.bazelrc`), with each crate's `[lints]` and `-D warnings`. It lints
the tests too, and unlike the Linux clippy that a Mac can cross-run, the default features (HTTPS inspection, TLS).

Measured on 2026-12-30 from a busy Mac, clippy and the tests of simee-core, simee-api, simee-android, simee-a11y and simee after an edit in
simee-core, three rounds each, one after the other:

| | grotz | `cargo` here, 6 or 7 cores |
| --- | --- | --- |
| Time | 177 to 242 s | 198 to 222 s |
| CPU time on this Mac | 4 to 21 s | 509 to 544 s |

So a run takes about as long, and leaves the Mac free. In the first round 20 of 22 test programs ran, in the others 1 (a new function that
nothing calls; the other results came from the cache). An edit inside a function that is used ran 21 of 22 in 226 s, measured once.

Tests only, measured on 2026-12-28 from a busy Mac, once each:

| Changed | grotz, tests included | `cargo` here, compiling only |
| --- | --- | --- |
| Shared code | 147 s | 19 to 46 s |
| Only the CLI | 32 to 36 s | 11 s |
| Everything | 308 s | 368 s on two cores |

The tests of the same packages then took `cargo` 1,071 to 1,285 s on one core; more cores weren't measured. Results are shared
with CI: a Mac's first run found 726 of its 730 steps in grotz's cache.

### Backtraces from grotz

`--config=rbe-rust` links programs without symbol names, because grotz's cache is full and they are much of it. A full
build stores 2.25 GB with it and 3.10 GB without, the programs 1.10 GB and 1.95 GB (2026-12-28, the same 1,537 files;
all 44 test targets pass both ways). A test that panics on grotz still prints its message with file and line, but its
backtrace has no function names. To see them, run the test here:

```bash
RUST_BACKTRACE=1 cargo test -p <crate> <test name>
```

## What it covers

- **BUILD files from Cargo.** `scripts/bazel-gen.py` writes every crate's `BUILD.bazel` and the
  root's from `cargo metadata`: the workspace crates each one depends on, the features Cargo
  resolves for the workspace on x86_64 Linux, and the files outside the crate that its sources
  name by path. CI checks they are current (`--check`). Each crate goes through `simee_library`
  or `simee_binary` (`bazel/crate.bzl`). Third-party crates come from `Cargo.toml` and
  `Cargo.lock` through crate_universe, and `MODULE.bazel` names the toolchain that
  `rust-toolchain.toml` pins. Bazel runs no build script of the workspace's: on Linux `simee-emu`'s and
  `simee-emu-vmm`'s only set cfgs, which `CFGS` in the generator repeats.
  Without `simee-emu-elfload`'s, Bazel's `simee` lacks the library that script puts in it for ART's process.
- **Same tests as Cargo, nearly.** CI runs `cargo test --lib --bins` on the same crates on main
  and on a manual run (`scripts/bazel-gen.py --packages`). Bazel skips some, listed with their reasons in
  `scripts/bazel-gen.py`: two read the whole source tree, three read paths relative to the working
  directory (Cargo runs tests in the crate's directory, Bazel in the runfiles root), one lists
  `demos/` by file type, which a local Bazel's symlinked runfiles fail, one checks that a closed
  port stays closed (another test thread can take it), and the tests that run
  `curl` (in 4 crates), which grotz's build machine image lacks.
- **Tests share a process, except on grotz.** A Bazel test target runs its crate's tests as `cargo test` does, on
  threads of one process; CI's `cargo nextest` gives each test a process. Tests that hold a file
  lock or a port while another test spawns a child can flake under threads
  (`pool_runner`'s busy pool, `launchd_env`'s lock), as they would under `cargo test`. With `--config=rbe-rust`,
  `bazel/one_process.sh` starts each test in a process of its own too. That costs nothing that shows: 9,286 tests of 7
  crates took 50 to 74 s together and 51 to 59 s apart (3 rounds each, 2026-12-29). It names the slowest tests at the end of
  a program's log: the whole target waits for them. Shards don't help then: 4 of them took simee-api's and simee-core's
  unit tests 48 to 56 s, against 48 to 53 s whole (3 rounds each, 2026-12-30).
- **Optimized dependencies.** `MODULE.bazel` optimizes those that Cargo.toml's `[profile.dev.package]` does. Add one to both.
- **Integration tests.** Each file of `tests/` is a target, `:test_<name>`, for the crates in `INTEGRATION` in
  `scripts/bazel-gen.py`, which also says what is left to Cargo and why. The check's `cargo test` runs none of them.
- **The codecs.** The features are those of CI's `linux` job, the codecs included (`CODECS` in the generator). Their crates
  are optional dependencies, which crate_universe leaves out, so they come from a manifest of their own,
  `bazel/codecs/Cargo.toml`, at `Cargo.lock`'s versions (`--check` says when they aren't, and what to run).
- **ffmpeg.** The crates in `FFMPEG` in the generator get ffmpeg and ffprobe on their tests' `PATH`, the build
  `scripts/ci/ffmpeg-fetch.sh` pins, and `SIMEE_REQUIRE_FFMPEG`, so that a test without them fails.
- **Tests that start a program.** `env!("CARGO_BIN_EXE_<name>")` is the program among the test's files, by way of
  `/proc/self/cwd`: a test that starts it in another directory canonicalizes the path first.
- **Tests that do nothing on grotz.** Some pass there without testing anything and say so in their output, for want of
  KVM (`simee-emu-x86diff`, 26), `e2fsck` (`simee-emu-ext4`, 7), `sqlite3` (`simee-api`'s `db::tests`, 6), a camera, clang with lld, or `javac`. CI's other jobs
  run those.
- **Crate names.** A crate's Bazel `crate_name` is the name the workspace uses for it (`sim_core`),
  not the package name (`simee_core`).
- **Features.** A library and its tests build with the features Cargo turns on for the whole
  workspace (`simee-emu-proto`'s `testing`, `simee-api`'s `inspect`), so a library and everything
  linking it agree.
- **`CARGO_MANIFEST_DIR`** is `/proc/self/cwd/<crate>` on Linux: absolute, as some tests need, and
  the same on every machine, so a build machine's work directory never ends up in a library.
- **Files a test reads.** A crate's targets see every file of the crate but its Rust sources. A
  crate's `test_data` adds other crates' `:testdata` and a root filegroup for the files above
  `crates/` (docs, demos, ondevice fixtures) that its sources name.
- **Nothing climbs above `crates/` at compile time.** grotz's buildfarm workers link each
  top-level input directory into the work tree, so an `include_str!("../../../docs/api.md")`
  leaves the input tree there: `crates/..` is the link's parent, not the work tree. Tests read such
  files at run time instead (`CARGO_MANIFEST_DIR` joined, which `scripts/ci-scope.py` follows), where the
  whole runfiles tree is one directory. The one exception, `simee-whep-tests` (its `#[path]` module
  from `simee-rtc` includes `tests/mediamtx/mediamtx.yml`), is tagged `no-remote-exec` and builds
  on the client.
- **rules_rust is patched** (`bazel/rules_rust-build-script-data.patch`, by `single_version_override`
  in `MODULE.bazel`). crate_universe gives each third-party build script its crate's whole tree as
  `data`, and rules_rust 0.75 added every transitive dependency's build script data to every rustc
  action. `simee-api`'s compile had 5,695 inputs, 4,361 of them other crates' files (tests,
  READMEs, licenses); with the patch it has 1,383. A crate's own build script data and every
  dependency's `OUT_DIR` are still inputs. grotz materializes every input of every action
  (tinkworks/grotz#33), so this is most of its input setup time for simee.
- **Not the same as Cargo's profile.** Cargo's `[profile.dev]` settings (16 codegen units, line
  tables, opt-level 2 or 3 for a few hot dependencies) aren't carried over: Bazel builds
  `fastbuild` with rules_rust's defaults. Crates whose tests need optimized code are in `OPTIMIZED` in
  `scripts/bazel-gen.py` (the x86 translator's: unoptimized, the generator's sweeps ran past Bazel's 300 s on grotz, and guests
  past their tests' time limit); they keep debug assertions and overflow checks.

Not covered: the other crates (the two that only build for Windows, desktop, website), tests that need a GPU, macOS-only code, the
integration tests that need Chromium or a Mac, examples (`simee-encode`'s `hub_bench` has two tests), features other than the workspace's resolution, and doctests (off in the workspace).

## On-device iOS

Bazel builds `ondevice/ios` too: CtrlProxy's XCTest runner in its four variants, the placeholder
fixture, AutoMobile's five fixture apps (`ondevice/ios/FIXTURES.md`), and the SwiftPM packages' unit tests. CI's on-device iOS step (a step of `lint-test`) runs
it through `scripts/ondevice-build.sh --bazel --test ios` on the self-hosted Mac, with its output base in
`$RUNNER_WORKSPACE/simee-ci.noindex/bazel` beside the runner's Cargo state, so it outlives a run and
counts toward the same cap (the job's `HOME` is emptied after every job). xcodegen and `xcodebuild` stay: they make the `.xctestrun` that `ctrlproxy` reads,
a GitHub-hosted Mac (which starts cold) and `post-merge-mac.yml` still build that way, and a build
with no `--bazel` is unchanged.

The step's time, measured 2026-12-18 on the self-hosted Mac (Apple silicon, Xcode 27.2, a load
average of 13 to 21 from other work), each the whole `--test ios` run:

| Build | Time |
| --- | --- |
| xcodegen and `xcodebuild`, cold DerivedData (CI's step before; median 72 s over 25 PR runs) | 78 s |
| Bazel, new output base | 144 s |
| Bazel, nothing changed | under 1 s |
| Bazel, one line added to a CtrlProxy source | 4 s |

```bash
scripts/ondevice-build.sh --bazel --test ios       # every app, UI-test bundle and Mac test
scripts/ondevice-build.sh ios:fixtures            # the fixture apps, copied to ondevice/out/ios/fixtures
bazel build //ondevice/ios/control-proxy:CtrlProxyUITests   # one variant: the iPhone runner and its host
bazel test --test_tag_filters=-simulator //ondevice/ios/...  # the SwiftPM tests on the Mac
```

- **Rules.** `ondevice/ios/apple.MODULE.bazel`, which the root `MODULE.bazel` includes, takes
  rules_apple 5.5.0, rules_swift 4.5.0 and apple_support 2.14.0. rules_swift's `system_sdk`
  extension is configured for every SDK the runners build for (iOS, tvOS, visionOS, watchOS and
  macOS), so it precompiles each SDK's modules once per Xcode.
- **The Xcode.** `DEVELOPER_DIR`, else `xcode-select`'s; the script picks it as it does for
  `xcodebuild` and passes its version as `--xcode_version`. Nothing downloads a toolchain.
- **Swift workers.** `SwiftCompile` runs in persistent workers, up to one per core
  (`.bazelrc`'s "On-device iOS" section). A worker compiles incrementally: after an edit, swiftc
  recompiles only the files the edit affects, and `swift.incremental_file_hashing` keeps a fresh
  checkout's timestamps from invalidating that state. Bundles are directories
  (`apple.experimental.tree_artifact_outputs`), with no zip step.
- **One BUILD file per project.** `ondevice/ios/control-proxy/BUILD.bazel` mirrors both
  `Package.swift` (the libraries, `AXBridge`, and one `swift_test` per test target) and
  `project.yml` (each variant's host app and UI-test bundle, with the same bundle IDs, deployment
  targets and source lists). `sdk-wire/BUILD.bazel` and `ondevice/ios/BUILD.bazel` (the placeholder)
  do the same for theirs, and `prototype-agent/BUILD.bazel` for the prototype agent's core and its tests. A runner's sources build only inside its bundle, which sets the platform
  (`target_compatible_with`), so `bazel build //ondevice/ios/...` skips them on the Mac.
- **Mac tests as SwiftPM runs them.** `mac_swift_test` (`ondevice/ios/bazel/swift.bzl`) defines
  `SWIFT_PACKAGE`, gives a test the files it reads at the paths its `#filePath` expects (the
  shared `ondevice/test/fixtures` through `//:ondevice_test_data`, fixtures, sources), and adds run
  paths to the build's Xcode: rules_swift finds XCTest through `xcode-select`, which names the
  Command Line Tools on simee's self-hosted Mac. `CtrlProxyTests` gets the `Bundle.module` SwiftPM
  generates from `ondevice/ios/bazel/CtrlProxyTestsBundle.swift`.
- **The fixture apps build only here** (#2488): no xcodegen project, so a GitHub-hosted Mac and
  `post-merge-mac.yml` skip them. The default compilation mode defines `DEBUG`, which the playground's
  storage fixtures need. The playground compiles a Metal shader, so its Xcode needs the Metal Toolchain
  (`xcodebuild -downloadComponent metalToolchain`).
- **UI tests build, never run here.** The UI-test targets carry the `simulator` tag, and the script
  passes `--test_tag_filters=-simulator`: they need a booted simulator and simee's harness, as with
  `build-for-testing`.
- **rules_apple is patched** (`bazel/rules_apple-visionos-ui-test-constraints.patch`): 5.5.0's
  visionOS UI-test bundle rule lacks the platform constraint attributes its unit-test rule has, so
  analysis fails before it can tell its CPU.

Not covered by Bazel: the prototype agent's dylib (`ios:prototype-agent` builds it with `swiftc` and the
Metal toolchain as before) and the `.xctestrun` files.
## On-device Android

Bazel builds `ondevice/android`: CtrlProxy, the SDK and the fixture apps. `scripts/ondevice-build.sh`
and CI's `ondevice-android` job use nothing else. There is no Gradle build: #4732 removed it
("What went with Gradle" below).

```bash
bazel build --config=android //ondevice/android:apks             # the 11 debug APKs CI uploads
bazel test --config=android //ondevice/android/protocol:tests    # one module's unit tests
scripts/ondevice-build.sh --test android             # CI's job: the APKs, copied to ondevice/out/android, and the tests
scripts/ondevice-bazel-pin.py com.squareup.okhttp3:okhttp:5.5.1   # bump (or add) a Maven artifact and re-pin
scripts/ondevice-bazel-pin.py --check                # the pins, their lock and the BUILD files agree
python3 bazel/android/robolectric_sdks.py --check    # each module's Robolectric SDKs match its tests
```

It needs no Android SDK installed: `@androidsdk` downloads platform 37.1 and build-tools 37.0.0
from Google, each checked against a pinned sha256 (`bazel/android/sdk.bzl`, #4430), on macOS and
Linux. `ANDROID_HOME` is not read, so every machine, and a remote executor, runs the same actions on
the same SDK. Bazel also brings its own JDK 21, Kotlin and Maven artifacts. `--config=android`
turns the SDK on and picks platform 37.1, the compileSdk; without it `@androidsdk` is empty,
so a build of the Rust targets doesn't download it. To bump a package, change its url and sha256 in
`bazel/android/sdk.bzl` (its docstring says where they come from).

- **Rules.** `ondevice/android/android.MODULE.bazel`, which the root `MODULE.bazel` includes:
  rules_android 0.8.3, rules_jvm_external 7.3, rules_robolectric 4.18.1 and rules_kotlin 2.5.0
  with Kotlin 2.5.0 (language and API 2.3, JVM target 21). rules_kotlin's
  release has the Build Tools API but not incremental compilation in its worker, so the module
  pins rules_kotlin's 2.5.0 line at a commit that adds it (`archive_override`).
  Lambdas compile to `invokedynamic`, kotlinc's own default, where rules_kotlin's is a class each;
  D8 turns them into classes again, so an APK's size barely changes (at most 0.07% over the ten here).
- **Workers.** `.bazelrc` runs Kotlin and Java compiles in multiplexed persistent workers, as many
  as the host has cores, with the Build Tools API and incremental compilation on, and Android's
  resource and dex tools in multiplexed workers too. A local rebuild after an edit recompiles
  only what Kotlin's incremental compiler says changed.
- **On grotz, from Linux or a Mac** (#4431, #4433). With grotz's address on the machine ("Using grotz"),
  `scripts/ondevice-build.sh android` compiles and tests there with `--config=rbe-android`; only Bazel's own server
  runs here. That config makes every tool Linux's: the platform tools run on (`--host_platform`), the JDK and the
  Android build tools (`SIMEE_ANDROID_SDK_TOOLS=linux`, `bazel/android/sdk.bzl`). `SIMEE_GROTZ=off` builds here, a
  `--config=cache` or `rbe` in `BAZEL_FLAGS` replaces the choice, and when grotz fails or can't be reached the script builds here by itself. The
  release key's signing always runs here. By hand: `bazel --bazelrc=$HOME/.config/simee/grotz.bazelrc build --config=android --config=rbe-android //ondevice/android:apks`.
  Every APK and all tests with nothing cached took 703 s from a Mac (2026-12-28, once). From CI, see "grotz or the runner" below.
  Of the outputs, only the signed APKs and the tests' `test.xml` come to this machine (`--remote_download_regex` in `.bazelrc`); the rest stays
  on grotz. To read another one, such as a deploy jar or a ProGuard map, add `--remote_download_outputs=toplevel`. That was the setting before: every
  output of the targets is 1.9 GB, and a build with every result cached took 248 to 271 s from a Mac, against 37 and 46 s now (2026-12-29).
- **Maven versions.** `ondevice/android/maven.MODULE.bazel` is where they are: every artifact the
  BUILD files name and every one those need, each at one version for the whole build.
  `maven_install.json` is its lock. To bump one, or every one a BOM names, run
  `scripts/ondevice-bazel-pin.py GROUP:ARTIFACT:VERSION...` (`androidx.compose:compose-bom:VERSION`).
  It reads the artifacts' own module files and POMs, raises each artifact to the
  highest version anything asks for, as Gradle does, adds what a new version needs, drops what
  nothing reaches, says who asked for each change, and has Bazel write the lock (about 7 minutes:
  Coursier is slow on a graph this size). To add an artifact, name it in the BUILD file and in
  the command. A version edited by hand misses what the new version needs. Kotlin Multiplatform
  roots point at their `-android` variant (their `-jvm` one for test libraries such as MockK), since
  Bazel reads POMs. `--check` is offline and part of CI's script tests
  (`scripts/test-ondevice-bazel-pin.sh`): it fails when the lock or a BUILD file disagrees with the list.
  Checked against Gradle's own resolution before that build went (2026-12-23), for today's versions and for a trial bump of
  Coil and the Compose BOM (85 artifacts changed): every version equal but two. AndroidX's constraints
  ask for `lifecycle-service` 2.11.0 and `viewpager2` 1.1.0-beta02 beside the versions Bazel has of
  their siblings; Gradle resolved each module alone, where they don't meet, at 2.6.2 and 1.0.0.
- **License notices.** ProtoViewer's licenses screen lists every Maven artifact the app packages, and the
  templates of stamped apps carry the same list with the license texts as `assets/licenses.txt` (#5713).
  Bazel collects them from the app's dependencies (`third_party_notices`, `bazel/android/notices.bzl`),
  and each app's `notices.json` says what each one's POM does: name, owner, license. The pin script writes
  those files when it re-pins. An app's build fails when its file isn't exactly what the app packages,
  when an artifact declares no license, or when a license isn't in `protoviewer/license-config/licenses/`:
  read a new license first, then add its full text there and its pattern to `bazel/android/notices.py`'s
  `SPDX`. A POM doesn't say what a native library was built from, or that a project's own files name
  another license: `WITHIN` in the same file lists those for an artifact and the version they were read
  at, and the build fails when the version moves, until they are read again. The format is AboutLibraries', whose Gradle plugin made the list before (#4732).
- **BUILD files.** Each module's `BUILD.bazel` calls one macro of `bazel/android/defs.bzl`:
  `android_jvm_module` (the `kotlin("jvm")` modules), `android_lib_module` or `android_app_module`.
  An APK's `versionName` is simee's
  version from `Cargo.toml`.
- **Tests.** `:tests` runs a module's unit tests from the module's directory, as Gradle does,
  since they read files beside it by relative path. One runner on the JUnit Platform runs them all
  (`bazel/android/testing/ModuleTestRunner.kt`), Android modules under Robolectric on the SDKs
  their tests ask for; `--test_filter` is a regular expression over `package.Class#method`. `simee
  host-test` runs the same targets ([host-test.md](host-test.md) "Bazel, and Robolectric"). Ten modules' tests run in CI (`scripts/ondevice-build.sh`); the others' `:tests` are
  `manual`. The runner's own test, `//bazel/android/testing:runner_test`, runs with them. `bazel/android/testing/in_module_dir.sh` changes to the module's directory, gives the
  test a short temporary directory (a Unix socket path must fit in 104 bytes) and, for Robolectric,
  rewrites its `test_config.properties` to absolute paths. Plain unit tests run against a mockable
  `android.jar` made as the Android Gradle plugin makes it (`bazel/android/testing/MockableJar.java`:
  methods throw, or return defaults where the module sets `unitTests.isReturnDefaultValues`). An
  app module's tests use the app's manifest, as Gradle's do.
- **Tests as dex.** `:tests_dex` (`manual`) is the same tests for host ART, which `simee host-test` builds
  (#4732): `host_art_dex.bzl` splits the runtime classpath of the module's JVM test into the test classes,
  the workspace's own code and the libraries, and `HostArtDexer.kt` dexes each in an action of its own with the R8 rules_android
  pins, the names a dex can't hold changed first (`DexNames.kt`, with ASM). It leaves out and lists the classes D8 still refuses. Its test, `//bazel/android/testing:host_art_dexer_test`,
  runs with the runner's.
- **Matching Gradle's APKs.** Libraries' `uses-permission` merge into an app's manifest
  (`--@rules_android//flags:merge_android_manifest_permissions`), an app's manifest carries its
  namespace as `package` so its relative class names resolve despite an `applicationIdSuffix`, and
  ProtoViewer's pseudolocales (`bazel/android/pseudolocalize.py`, en-XA and ar-XB as aapt2 writes
  them) are generated as Gradle's plugins do. An APK has its libraries' native code for all four ABIs (`//bazel/android`'s
  platforms, with the compiler-less C++ toolchains of `bazel/android/cc`: nothing here compiles C++ for
  Android), and an app that says it isn't debuggable stays so.
- **Compared with Gradle's.** The 10 debug APKs both ways on 2026-12-23: the same application IDs,
  versions, SDK levels, permissions, components and manifest but for one attribute, and the same assets
  and native libraries. What differs, none of it changing what an app does: `extractNativeLibs` isn't set, so
  Android unpacks the native libraries as it installs; Kotlin is 2.5.0, not 2.4.21; one version of each
  library serves every app, so a fixture can have a newer one than Gradle gave it alone; Java's desugared
  library is in the dex; AndroidX's `META-INF/*.version` files are left out; the template app
  has no baseline profile. **The debug key is Bazel's, the same on every machine**, where Gradle's was each
  machine's `~/.android/debug.keystore`: uninstall an APK Gradle built before installing one of these.
- **Release key.** With a whole release keystore configured, as Gradle read it (`RELEASE_KEYSTORE_PATH`,
  `RELEASE_KEYSTORE_PASSWORD`, `RELEASE_KEY_ALIAS` and `RELEASE_KEY_PASSWORD`, in the environment or a
  `gradle.properties`), `scripts/ondevice-build.sh` signs CtrlProxy and the playground with it after the
  build. The key never enters a Bazel action or cache; a plain `bazel build` has the debug key.
- **Patches.** `bazel/rules_android-debuggable-manifest-value.patch` keeps an app whose
  `debuggable` is false that way (rules_android made every `fastbuild` app debuggable);
  `bazel/rules_android-no-desugar-deps-check.patch` drops rules_android's deploy-jar
  check for classes a `compileOnly` dependency provides (auto-mobile-sdk's Circuit adapter, which
  Gradle allows); `bazel/rules_android-r8-memory.patch` gives R8 a 2 GB heap, not 8, and tells
  Bazel what it takes ("Memory on a 16 GB machine" below); `bazel/rules_kotlin-associates-across-modules.patch` lets one test target use
  friend paths into two modules, as control-proxy's tests do.
- **Dependency boundaries.** `//ondevice/android:dependency_boundaries` (CI runs it) fails when the
  prototype renderer, the saved-prototype store, the template apps, ProtoViewer or CtrlProxy packages a
  module or a library it must not, however deep: ProtoViewer must stay free of CtrlProxy's accessibility and
  input code and of Media3 (#4078), and CtrlProxy of MapLibre (#4098), for three. Each module's `dependency_boundary` lists what it may have (`bazel/android/boundary.bzl`); the `map` template's names the HTTP artifacts it may package because MapLibre is built on them (#4684), and fails too when one of them is no longer there.
- **Switches for the tests.** `--test_arg=--jvm_flag=-Dname=value` sets a system property in the test's JVM
  and `--test_env=NAME=value` an environment variable. A test that writes to the checkout also needs
  `--strategy=TestRunner=local` (outside Bazel's sandbox) and an absolute path.
- **What went with Gradle** (#4732). Nothing in simee used these, and Bazel doesn't do them: minified
  (R8) release builds and the check of what R8 keeps, ProtoViewer's Play bundle, generated baseline
  profiles, the package that stamps a prototype into the template app, Maven publishing and its API check
  (`apiCheck`, for #2490), detekt and Android lint. The ProGuard rules, the `api/*.api` files and
  `baseline-prof.txt` are kept for a port; commit f6ba2c6eb is the last with the Gradle side.
- **Android Studio** can't open `ondevice/android` as a project any more. Google's Bazel plugin for it is
  untried here.
- **CI.** The job builds and tests on grotz (`--config=rbe-android`), and on the runner when grotz fails or the
  pull request comes from a fork, with no Actions cache for what Bazel
  downloads ([build.md](build.md#the-on-device-repository-cache-2026-12-23)):
  grotz caches every action, so a pull request recompiles and retests only the modules its change
  reaches. A warm run is about 5,600 cache lookups, so the
  job runs with `--jobs=64`: the lookups wait on the network, not the runner's 4 cores. The job first frees disk (.NET, Haskell, CodeQL): without
  that the runner ran out of space.
- **grotz or the runner.** CI builds on grotz because it was faster with nothing cached and no slower otherwise. The time of
  `scripts/ondevice-build.sh --test android` (every APK, all 27 test targets) on fresh `ubuntu-latest` runners, `--jobs=64`, 2026-12-30:

  | | on grotz | on the runner, grotz as a cache only |
  |---|---|---|
  | Nothing cached | 966 s (one run) | 1,773 s (1,763 to 2,846) |
  | Everything cached | 91 s (86 to 100) | 110 s (102 to 111) |
  | A function added to control-proxy | 314 s (298 to 319) | 319 s (312 to 389) |

  Medians of three runs, but for the one marked. All in run 52685905338, on one commit of main; "nothing cached" is Bazel's
  `--noremote_accept_cached`, and the runner stored nothing. One changed module gains nothing: 31 steps ran, and most of the
  time was one chain of them (223 to 242 s on grotz, 249 to 313 s on the runner).
- **mek reads what grotz built.** A cached result is found only by a build whose actions are the same to the letter: platform, CPU name in
  output paths, shell. `--config=grotz-keys` sets those without sending any work to grotz; `rbe-android` includes it, and mek's
  `ondevice-android` builds with it on its own machines. Without it mek found only what builds from before `rbe-android` had left there, and built
  about 540 steps in workers itself. With it, a client that built nothing on grotz got 7,368 results from the cache and missed only 28 C++ tools, which
  a Mac can't compile (2026-12-28, once, on a Mac).
- **Memory on a 16 GB machine.** Bazel starts as many local actions as fit two thirds of the machine's memory, by what each says it
  takes. rules_android starts R8 with an 8 GB heap and says nothing (Bazel then counts 250 MB), and a test that says nothing
  counts 100 MB. So the kernel killed R8 on mek's machines. A patch (`bazel/rules_android-r8-memory.patch`) now gives R8 a 2 GB heap and counts 2.5 GB;
  each Android test process counts 2 GB (`resources:memory` in `bazel/android/defs.bzl`; they took 1.1 to 2.2 GB). R8 on the bigger
  template app, 8 processors, 2026-12-28, once each: 3.7 GB at its peak with an 8 GB heap, 2.2 GB with 2 GB, 1.5 GB with 1 GB, the same
  `classes.dex` every time, in 50 to 69 s.
  Bazel's server and its persistent workers aren't counted at all. In a clean build and test of everything `ondevice-android` covers
  (8 jobs, 2026-12-28, once, on a Mac) the workers together reached 31 GB: desugaring 14.7, dexing 5.4, Kotlin 5.0, resources 6.8 and Java
  1.7 at their peaks. So `--config=ci` plans with half of the machine, closes the largest workers above 5 GB together
  (`--experimental_total_worker_memory_limit_mb`); a local build keeps Bazel's defaults. `bazel/rules_android-tool-heaps.patch` lowers the heaps
  everywhere: 1.5 GB for desugar (it started with 8) and the dex builder (it had no limit), 2 GB for D8 (8). In a build of the playground app the largest
  desugar process went from 3.0 to 1.2 GB and the largest dex builder from 4.1 to 1.3 GB (2026-12-28, once each). A worker's heap can't be set with
  `--worker_extra_flag`: the launcher passes `--jvm_flag` on to the program when it follows `--persistent_worker`.
- **Places on grotz.** A grotz machine runs 16 actions at once and shares its 16 cores among them, however many
  threads each has. An Android module's tests ask for two of those places (`min-cores` in `bazel/android/defs.bzl`): each
  JVM kept 1.0 to 2.0 cores busy (nine test processes one at a time on a Mac, 2026-12-28, once each). Set only `min-cores`: `max-cores` needs
  cgroups v2, which grotz's machines lack. grotz honors it: 24 actions that sleep 10 s took 23 s, and 71 s
  with `min-cores` 8 (2026-12-28, once each).
