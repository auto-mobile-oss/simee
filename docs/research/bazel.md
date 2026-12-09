# Bazel for simee: what it would give, what it would cost, and when

Should simee build with Bazel, the way `kaeawc/android-build` now does? This covers what
android-build's Bazel build does and measured, how each part of simee would fit Bazel, simee's
cargo baselines on one Mac, a two-crate rules_rust proof, and a recommendation in phases. The
owner asked for it on 2026-12-08, after asking that CI, local builds and the pre-push check waste
no compute.

- Written 2026-12-08 from simee's `origin/main` at `64f684b0`, android-build's `origin/main` and
  its pull requests #453 to #462, CI timing data for simee's last 40 pull request runs and 20 main
  runs of `ci.yml` (pulled 2026-12-08), and the Actions cache listing from
  `scripts/ci/cache-usage.sh` the same day.
- **[measured]** marks a number read on this host for this doc: an Apple M3 Max, 16 CPUs, 128 GB,
  macOS 26, rustc 1.99.1, Bazel 9.3.3 through Bazelisk 1.31.0. The host was shared with other
  builds, at a load average of 20 to 75 during the runs (16 CPUs), and each number is one run.
  These are a development log, not results for `docs/benchmarks.md`: no quiet-host gate, no
  three rounds. **[sourced]** marks a number quoted from android-build's pull requests or docs,
  with the source. **[proposal]** marks a choice not made yet.

## Summary

- **Recommendation: not now.** Keep cargo for every Rust workspace. Import AutoMobile's Kotlin
  into `ondevice/android` with Gradle (#2454), measure it, and move that one project to Bazel
  only if its CI job or local edit loop crosses the thresholds in section 6. Revisit the Rust
  workspace only on the Phase 2 conditions. Five owner questions close the doc.
- **android-build** builds with Bazel 9.3.3 and an unreleased rules_kotlin fork whose persistent
  worker compiles Kotlin incrementally through the Build Tools API: a one-file edit recompiled
  2 of 8 sources in 2.0-2.5 s instead of 14.0 s [sourced: PR #453]. Its CI went from 15-17 minute
  cold jobs to about 2 minutes warm, once main kept a pruned Bazel disk cache in the Actions
  cache [sourced: PRs #455, #456]. It took five follow-up PRs and two startup crashes found only
  on devices to get there.
- **simee's cargo baselines** on a loaded M3 Max [measured]: cold `cargo check` 34.3 s, cold
  `cargo build` 109.1 s, a leaf edit 3.1 s / 5.7 s, a sim-core edit 5.0 s / 10.8 s (18 units),
  and an mtime-only sim-core change costs the same 18 units, because cargo has no early cutoff.
- **The rules_rust proof** (sim-core and sim-audio) built in 69.0 s cold after a 120 s, 1.9 GB
  fetch. An mtime-only change rebuilt nothing (0.8 s against cargo's 17.9 s), and a comment edit
  stopped at sim-core. But a real sim-core edit took 22.7 s against cargo's 12.4 s, because
  rules_rust compiles without rustc's incremental mode, and 7 of sim-core's tests that read
  fixtures at run time failed until declared.
- **Cache budget:** simee's Actions cache is at 9.13 of 10 GB. A Bazel cache in CI needs a home
  outside it: `bazel-remote` on the Mac behind a tunnel, or a hosted service.

## 1. android-build's Bazel build

### What it is

android-build is a 28-module Android app (Kotlin, Compose, Metro DI) used as a build-tooling
template. Since late November 2026 Bazel is its primary build and Gradle stays only for Android Studio
sync and a few Gradle-only jobs (`docs/bazel.md` on its main; PRs #453 and #454):

- Bazel 9.3.3 (bzlmod only), rules_android 0.8.1, rules_jvm_external 7.2, rules_java 9.9.0, and
  rules_kotlin built from an unreleased fork (below). Kotlin 2.4.21; a hermetic Temurin JDK 27
  through its own module extension, because rules_java's remote JDKs stop at 25; Java 25
  bytecode, the most rules_android's dexer (R8 9.3) accepts.
- `bazel/defs.bzl` macros (`kt_jvm_module`, `kt_android_module`, `kt_android_application`)
  replace the Gradle convention plugins. One short `BUILD.bazel` per module mirrors its
  `build.gradle.kts`; both builds read the same source tree.
- Bazel visibility per layer replaces the Gradle module-graph assertion plugin: analysis fails on
  a dependency the architecture forbids, on every build.
- `bazel/scripts/repin.py` makes rules_jvm_external resolve the versions Gradle resolves. Without
  it the Bazel APK crashed at startup twice: rules_jvm_external picks the nearest transitive
  version where Gradle picks the highest (`androidx.collection` 1.4.3 instead of 1.7.0:
  `ClassNotFoundException`), and Bazel merges duplicate classes first-wins with no error, so
  `okhttp-jvm` beside `okhttp-android` gave a `NoSuchMethodError` (PR #454, commits `da97237` and
  `1bbd9bb`). Both were found by device tests, not by the build. Every library version is now kept
  in two files, `MODULE.bazel` and `gradle/libs.versions.toml`, and a CI job checks they agree.
- Not on Bazel: Android Lint (replaced by Krit, PR #455), the AutoMobile device tests (Gradle's
  test runner against the Bazel APK) and Android Studio.

### Kotlin incremental compilation through the Build Tools API

Bazel compiles a target as one action; stock rules_kotlin recompiles every source of a target on
any edit. The fork runs kotlinc in a persistent worker through Kotlin's Build Tools API (BTA),
which keeps each target's incremental state (classpath snapshots, per-source dependencies) in the
worker under `bazel-out/_kotlin_ic` and recompiles only the sources an edit affects. Two flags turn
it on (android-build's `.bazelrc`):

```
build --@rules_kotlin//kotlin/settings:experimental_build_tools_api=true
build --worker_extra_flag=KotlinCompile=--experimental_incremental_compilation
```

Worker flags are not part of action keys, so incremental and clean compilations share cache
entries. The flip side, from the fork's own description: a machine that compiles incrementally
should not upload to a shared cache (`--noremote_upload_local_results`), since its outputs came from
state the cache key doesn't capture. The first compilation of a target is a full one, the second
sets up the state, and later ones are incremental; CI, which compiles each target once, never
uses it.

Maturity: it is not released. android-build pins `0xLucasMarcal/rules_kotlin` at `de1b304` with an
`archive_override`. That fork's PR #1 ("Experimental incremental compilation through the Build
Tools API") was still open on 2026-12-04; upstream, bazel-contrib/rules_kotlin #1316 and #1586
(two other BTA incremental compilation attempts) are open, and two prerequisite pieces (#1799,
#1804) are merged. Upgrading Kotlin or rules_kotlin means rebasing onto or waiting for that fork.

### What it measured

All **[sourced]** from android-build's pull requests; GitHub-hosted runners, not quiet hosts.

| Measure | Number | Source |
|---|---|---|
| Kotlin IC, one file of `//data/articles` edited three times (local) | 1st: full, 8/8 sources, 14.0 s; 2nd: 2/8 sources, 2.5 s; 3rd: 2/8 sources, 2.0 s | PR #453 |
| `bazel build //app` after an edit in `feature/talks`, warm worker, with real Kotlin ABI jars (local) | 17-20 s (a body edit was 21-30 s before ABI jars, because the "ABI jar" was the full class jar and every dependent recompiled) | PR #461 |
| CI Unit Tests, cold vs warm disk cache | 17 min cold; about 2 min warm (1 min cache restore, 1 min Bazel, 6,542/6,542 disk cache hits) | PR #455 |
| CI Unit Tests and APK builds after the cache fix | Unit Tests 9:48 to 2:17; Build APK + Test APK 15:00 + 14:56 to 1:50 for both (3,611/3,611 actions from disk cache) | PR #456 |
| Cold build cost of protoc | about 9 of a 22-minute cold build compiled protoc and abseil from C++ (1,134 `CppCompile` actions); fixed with a prebuilt protoc | PR #455 |
| rules_swift toolchain probing in an Android-only build | 28 s of analysis per Bazel job, removed with a patch | PR #461 |
| Actions cache | 10.4 GB in 43 entries before, 1.97 GB in 19 after; steady state about 1 GB disk cache plus 1.3 GB repository cache | PR #456 |
| Repository cache restore vs download, fresh output base | no cache 65 s; downloads plus extracted contents 40 s (2.2 GB cached); downloads only 47 s (1.3 GB) | PR #456 |
| Maven Central | three jobs fetching from an empty repository cache got `429 Too Many Requests`; fixed with a mirror | PR #456 |

What these show: Bazel's warm CI is fast only when the shared cache is warm, and android-build
spent five pull requests (#455, #456, #459, #461, #462) getting there. Cold runs were 15-22
minutes. No remote cache was set up; the "cache" is the Bazel disk cache saved in the Actions
cache from main, the same mechanism and 10 GB limit simee has.

## 2. simee's parts under Bazel

What Bazel offers every part, in principle: actions keyed by content hashes, so an unchanged
input never rebuilds anything and an output that comes out identical stops the rebuild there
(cargo rebuilds every dependent of a recompiled crate, even when the crate's output is the same:
see section 3); one cache, local or remote, shared by every worktree, lane and CI job; tests
selected from the build graph (`bazel test //...` runs only tests whose inputs changed, and
caches passing results); and toolchains pinned by hash. What it costs everywhere: a second build
description beside the native one (Cargo.toml, Gradle, Xcode) that has to agree with it, rules
whose release cadence is not the language's, and contributors who must learn it.

### Rust workspace (30 crates, 361 locked packages)

- **Rules.** rules_rust 0.75.0 (on the Bazel Central Registry on 2026-12-08) with crate_universe,
  which reads the root `Cargo.toml`, every member's manifest and `Cargo.lock`, runs cargo to
  resolve, and generates a `BUILD` file per external crate. Workspace crates still need a
  hand-written or generated `BUILD.bazel` each; `crate_universe`'s `all_crate_deps()` fills the
  external dependencies from the manifests, so the cargo manifests stay the source of truth for
  versions and features.
- **Gains.** Early cutoff and content hashing (an mtime-only change or a comment edit that leaves
  the `rmeta` unchanged stops at the edited crate; measured in section 4). A test cache keyed by
  inputs, which replaces most of what `scripts/ci-scope.py`'s `tests=` output computes by hand
  (1,237 lines, plus `.config/macos-tests.txt`); on today's main, a `sim-core` change makes
  ci-scope answer "the 19 crates that depend on it", and so would Bazel, but Bazel would also skip
  re-running those crates' unchanged tests on the next push. Remote caching across lanes.
- **Costs.**
  - **nextest.** No rules_rust integration. `rust_test` runs each test binary as one Bazel test
    (the libtest harness, threads in one process); nextest's process-per-test isolation, retries,
    `.config/nextest.toml` groups and JUnit output are lost or rebuilt by hand. simee's tests rely
    on that isolation in places (8 MiB stacks set in `.cargo/config.toml`'s `[env]`, which
    `rust_test` would need as `env` on every target).
  - **clippy, rustfmt, rustdoc.** rules_rust has a `rust_clippy` aspect and a rustfmt aspect;
    they work but read lint levels from Bazel flags, not `[workspace.lints]` (simee's
    `unsafe_code = "forbid"` per crate and the `allow` list for the FFI crates would move into
    BUILD attributes).
  - **cargo-xwin and the Windows build.** Cross-compiling to `x86_64-pc-windows-msvc` from macOS
    or Linux under Bazel needs an MSVC sysroot as a hermetic toolchain; cargo-xwin downloads and
    wires that up today. There is no maintained Bazel equivalent; this would be custom toolchain
    work, or Windows stays on cargo.
  - **llvm-cov.** `bazel coverage` with rules_rust produces LCOV through its own instrumentation
    path; the CI coverage floor, `coverage-prune.sh` and the report would be rebuilt around it.
  - **Build scripts.** Five workspace `build.rs` files (`apps/emu`, `apps/simee`, `emu-vmm`,
    `emu-gfxstream`, `sim-encode`) emit link args, rpaths, `rustc-cfg`s and an Info.plist, and
    read `ANDROID_HOME` and `nasm` from the host. `cargo_build_script` runs them, but host reads
    break hermeticity (the result is cached under a key that doesn't include the SDK path), and
    `emu`'s entitlement signing through `scripts/sign-run.sh` (a cargo `runner`) has no Bazel
    counterpart; it becomes a `run_binary` or a wrapper rule.
  - **rust-analyzer.** Works through rules_rust's `gen_rust_project` (a `rust-project.json`), which
    has to be regenerated when targets change; contributors who open the repository in an editor
    lose the zero-setup cargo experience.
  - **Toolchain.** `rust-toolchain.toml` pins 1.99.1; rules_rust pins its own toolchain in
    `MODULE.bazel` (`rust.toolchain(versions = ["1.99.1"])`). Two pins to keep equal, and rules_rust
    needs a release that knows a new rustc's hashes or a manual sha list.
  - **Two descriptions.** Every new crate, module file glob, feature or `include_str!` fixture
    needs its BUILD entry. simee adds crates and moves modules often (`scripts/check-map.py` exists
    because of it); a generator (Gazelle has a Rust extension, `gazelle_rust`, community-maintained)
    or a CI check that BUILD matches Cargo.toml would be required.
- **What it would not fix.** simee's Rust compile is not the long pole. A clean
  `cargo build --workspace` is about 10 s on a quiet host ([build.md](../build.md)) and 109 s on
  this loaded one (section 3); in CI's `linux` job about 210 s builds and links test binaries,
  about 190 s runs tests and about 160 s merges coverage ([build.md](../build.md) "Where a Linux
  run's time goes"). A cache does nothing for running tests or merging coverage, which is most of
  the job.

### desktop/ and website/ (separate workspaces, Rune from git)

`desktop/` locks 629 packages, `website/` 488, both with Rune pinned by git `rev` and six
`[patch.crates-io]` entries pointing into the Rune repository. crate_universe supports git
dependencies and `[patch]`, so they would resolve. The cost is that Rune's build (wgpu, naga,
winit, a GPU stack with platform `build.rs` scripts, 38 s of the desktop's 86 s clean build per
[build.md](../build.md)) has no Bazel build that this research found, and every Rune bump would also
be a crate_universe repin. The desktop's Actions cache entries are the largest simee has (2,295 MB
on Windows, 1,162 MB on macOS, 1,056 and 1,051 MB on the two Linux arches, 5.5 of 9.13 GB on
2026-12-08), so this is where a shared cache would save the most bytes, and also where getting
Bazel to build at all is the most work.

### Windows cross builds

`cargo xwin clippy --target x86_64-pc-windows-msvc` from macOS or Linux is a step of
`scripts/check.sh`, and the `windows` and `desktop-windows` jobs build natively on Windows runners.
Bazel on Windows works but is the least-used host, and `desktop-windows` alone is a 2.3 GB cache
entry. No gain is visible here that justifies the toolchain work.

### wasm (sim-core for the website)

rules_rust builds `wasm32-unknown-unknown` through a platform transition, and
`rules_rust_wasm_bindgen` runs wasm-bindgen. The website pins the wasm-bindgen CLI to the
lockfile's version (`website.yml`); rules_rust_wasm_bindgen pins its own. Feasible, small gain:
the step is one `cargo check -p simee-core --target wasm32-unknown-unknown`.

### macOS FFI (Objective-C, Swift, IOSurface)

The FFI crates call Objective-C at runtime through `objc2` (selectors looked up at runtime), so
there is little Objective-C to compile; the `.m` files under `crates/sim-coresim/native/` and
`crates/sim-audio/native/simaudio.swift` are embedded as text (`include_str!`) and compiled on the
device or host at run time. Under Bazel they become `compile_data`. The link side (frameworks,
`-weak_framework`, rpaths) moves from `build.rs` into `rustc_flags`/`linkopts` per platform.
android-build found that merely depending on rules_apple pulls in rules_swift's toolchain
autoconfiguration (28 s of analysis per job until patched, PR #461); simee would hit the same.

### ondevice/android (Gradle; AutoMobile's Kotlin coming in #2454)

Today it is one placeholder module and the `ondevice-android` job takes 0.8 minutes (median of
the two PR runs that ran it). After #2454 it holds control-proxy (229 Kotlin source files) and
protocol, and later the SDK parts, renderers and junit-runner from AutoMobile's `android/` tree
(38 Gradle modules and 2,786 Kotlin files there today, though simee imports only part of it).
This is where android-build's work transfers directly: the same rules, macros, Kotlin version,
JDK extension, `repin.py` and CI cache design. Gains: Kotlin IC locally (2-2.5 s instead of 14 s
for a one-file edit in android-build's measurement), a disk or remote cache, and one graph that
can say "the APK changed, so the Rust tests that install it must rerun" if simee ever embeds or
ships the APK from a Rust target. Costs: everything android-build hit (two version lists, the
nearest-vs-highest resolution difference, first-wins class merging, an unreleased rules_kotlin),
Android Studio still needs Gradle, and the import itself is easier to review as an unchanged
Gradle move from AutoMobile (#2454 says "unchanged in behavior").

### ondevice/ios (XcodeGen; XCTest runner coming in #2455)

rules_apple and rules_swift build iOS apps and `ios_ui_test` bundles, and `bazel test` can run
XCTest on a simulator. simee builds the runner for iOS, tvOS, visionOS and watchOS (#2455), with
private-framework links and Xcode-version-specific behavior (`docs/ios-versions.md`). rules_apple
trails new Xcode releases, and simee tracks the newest Xcode (27.2 here). The gain is caching
`build-for-testing`; the cost is maintaining rules_apple against Xcode betas. Not worth it before
the runner exists and its build time is known.

### scripts

`scripts/check.sh`, `scripts/lint.sh` (shellcheck, shfmt, lychee, typos, actionlint, yamllint)
and the bench scripts run tools on files, not builds. Bazel could wrap them as `sh_test`s with
cached results, which would make a docs-only push nearly free; today the script already skips
everything but the linters for docs-only changes, so the gain is small.

## 3. simee's cargo baselines [measured]

`cargo check` and `cargo build` (dev profile) of `--workspace --exclude xtask` (main's xtask
didn't compile at `64f684b0`; PR #2549 fixes it), in a fresh `CARGO_TARGET_DIR`, one run each,
through `gate-slot.sh`. "Leaf" appends a comment to `apps/simee/src/main.rs` (nothing depends on
it); "sim-core" appends one to `crates/sim-core/src/lib.rs`; "sim-core, mtime only" copies the
original file back, which changes only its modification time. Units are cargo's `Checking` or
`Compiling` lines. Host load average during the runs: 34 to 75 on 16 CPUs.

| Step | `cargo check` | `cargo build` |
|---|---|---|
| Cold (empty target dir; dependencies from the registry cache) | 34.3 s, 209 units | 109.1 s, 186 units (after the check, so build scripts and proc macros were reused) |
| No-op | 0.9 s | 1.7 s |
| Leaf edit | 3.1 s, 1 unit | 5.7 s, 1 unit |
| sim-core edit | 5.0 s, 18 units | 10.8 s, 18 units |
| sim-core, mtime only (content unchanged) | 4.5 s, 18 units | 12.0 s, 18 units |

The target directory was 4.3 GB after these runs. The earlier measurement in
[build.md](../build.md) (2026-11-27, medians of 3, a smaller workspace of 124 units, a different
mix of load) had a clean build at 10.4 s and a sim-core edit at 1.3 s. Neither day was a quiet
host, so compare rows within one table only.

Two facts matter for Bazel. First, a leaf edit is already cheap: cargo's incremental compilation
rebuilds one crate. Second, cargo has no early cutoff: an mtime-only change to sim-core redoes
all 18 units, the same work as a real edit, because cargo rebuilds every dependent of a crate it
recompiled, whether or not that crate's output changed. Bazel's content hashing skips the first
case outright (section 4). Cargo's own answer to the mtime case, `-Z checksum-freshness`, is
nightly-only. In a lane-heavy workflow (worktrees seeded by APFS clone, `git
checkout`s and rebases that rewrite mtimes) that difference shows up as rebuilds nobody asked for.

## 4. A rules_rust proof [measured]

A throwaway Bazel workspace (deleted afterwards, not committed) built `sim-core` and one crate
that depends on it, `sim-audio`, each with its unit tests, under Bazel 9.3.3 and rules_rust 0.75.0
with crate_universe's `crate.from_cargo` reading a two-member copy of the root `Cargo.toml` (the
same `[workspace.dependencies]` lines), the members' own manifests and a copy of `Cargo.lock`
(trimmed by cargo to 51 packages). The toolchain was `rust.toolchain(versions = ["1.99.1"],
edition = "2024")`. BUILD files were hand-written: `rust_library` plus `rust_test` per crate,
`all_crate_deps()` for external crates, `crate_name = "sim_core"` to match the package rename in
the root manifest, and `compile_data` for the fixtures the tests `include_str!`. No disk or remote
cache (`--disk_cache=`), so "cold" means outputs and action cache cleared with `bazel clean` while
the fetched repositories stayed. Cargo ran the same two crates in its own target directory with
`--all-targets` (library and test binaries) for the comparison.

Setting it up took about 20 minutes, and the build caught one thing cargo never does: the first
build failed because `crates/sim-core/src/app_usage.rs` `include_bytes!`s a fixture from another
crate (`../../sim-debug/fixtures/ios27.2-springboard-injected.procargs`). Bazel's sandbox only
shows a compile the files it declares, so that cross-crate read had to become a `filegroup` in a
`crates/sim-debug/BUILD.bazel` and a `compile_data` entry. This is the hermeticity Bazel promises,
and also the kind of hand maintenance every such `include_str!` would need (in sim-core two such paths leave the crate, that fixture and `docs/development.md`; the rest
read the crate's own `testdata/`, which one glob covers).

| Step | Bazel | cargo |
|---|---|---|
| First fetch: Bazel 9.3.3 already downloaded; rustc 1.99.1 toolchain, crate_universe resolution, 51 crates | 120 s; 1.9 GB output root | none (registry cache warm) |
| Cold build, both crates and their test binaries | 69.0 s, 465 actions (of which rules_rust compiled its own process wrapper and `[for tool]` crates such as `serde_derive`, `syn` and `toml_edit` for the exec platform) | 42.4 s, 49 packages |
| No-op | 0.5 s | 0.8 s |
| Leaf edit (comment appended to `sim-audio`'s `lib.rs`) | 0.9 s | 1.5 s |
| sim-core edit, comment appended | 22.7 s: `sim-core` and its test binary recompiled; `sim-audio` was an action cache hit, because sim-core's metadata came out identical (early cutoff) | 12.4 s: both crates, libraries and test binaries |
| sim-core, mtime only | 0.8 s, nothing rebuilt | 17.9 s (load 88): both crates again; the content-identical revert of the edit took 16.5 s |
| sim-core, new public function | 21.1 s: `sim-core`, its test binary and `sim-audio` recompiled | not run |
| Reverting the comment edit | 21.1 s: a rebuild, because with no disk cache Bazel keeps only the latest outputs; with `--disk_cache` a revert (or a branch switch back) is a cache hit | not run |
| Run both crates' tests (after a rebuild) | 53.9 s; sim-core's tests ran in 30.4 s: 2,349 passed, 10 failed | 82.1 s at load 134; sim-core's tests ran in 81.1 s: 2,356 passed, 3 failed |
| Bazel server resident memory | 1.1 GB | none |

Readings:

- **Early cutoff and content hashing work as advertised**: an mtime-only change costs nothing,
  and an edit that doesn't change sim-core's metadata stops at sim-core. In the full workspace
  that is the difference between rebuilding 18 units and rebuilding 2.
- **rules_rust compiles without rustc's incremental compilation** (I found no setting for it in 0.75.0's rules),
  so every rebuild of sim-core's 269-file test binary is a full 21 s compile. cargo reuses
  incremental state for the same edit: 12.4 s for both crates against Bazel's 22.7 s for sim-core alone. For a developer's edit-compile loop in one crate,
  cargo is faster; Bazel wins only when the work can be skipped or shared.
- **The first build pays for rules_rust's own tools**, and the repository fetch is 120 s and
  1.9 GB before compiling anything: CI needs both cached, which is the Actions-cache problem in
  section 5.
- **Tests that read files at run time break under Bazel until each is declared.** The 3 failures
  both tools share are the proof's own doing (`mark::assets` reads `assets/brand/` at the
  repository root, which wasn't copied). The 7 more under Bazel read fixtures through
  `env!("CARGO_MANIFEST_DIR")` at run time (`art_trace`, `compose_trace`, the Perfetto golden
  trace, the scene reference render): in the sandbox that path is not where the runfiles are.
  Each needs `data` plus a runfiles lookup, or a rewrite to `include_bytes!`, across a workspace
  whose tests do this in many crates.
- The test run times can't be compared: cargo's ran at a load average of 134 against Bazel's 45.

## 5. Remote cache

simee's Actions cache held 9.13 GB in 17 entries on 2026-12-08 (`scripts/ci/cache-usage.sh`; it
warns at 8 GB and fails at 9.5). The four desktop entries are 5.5 GB of it; the `linux` entry 569
MB, `windows` 435 MB, `macos` 328 MB, `ondevice-gradle` 328 MB, an Android golden image 554 MB.
There is no room for a second build system's cache in the same 10 GB. The options:

| Option | Setup | Effect on the Actions cache | Risks |
|---|---|---|---|
| Bazel disk cache saved to the Actions cache from main (android-build's design) | none beyond workflow steps; android-build's prune-by-mtime and delete-superseded scripts port directly | adds an entry per Bazel job family; android-build's steady state was about 1 GB of disk cache plus 1.3 GB of repository cache for a 28-module app. simee was then 0.37 GB under a 9.5 GB fail line (since 2026-12-08 `cache-usage` only warns, past 8 GB) | evicts rust-cache entries, which makes Rust PRs cold (#1768) |
| `bazel-remote` on the self-hosted Mac | a LaunchAgent with a size cap on local disk; reachable from GitHub-hosted runners only through a tunnel (Tailscale's GitHub Action or a Cloudflare tunnel) with an auth token as a secret | removes Bazel entirely from the Actions cache, and could later carry sccache's Rust entries too, freeing rust-cache space | the Mac's uplink and uptime become CI dependencies (Bazel falls back to building locally with `--remote_local_fallback`, so an asleep Mac costs time, not failures); a port on the owner's machine reachable from the internet, even behind a tunnel, is a new exposure on a machine that also runs other projects' runners |
| A hosted cache (BuildBuddy, or another REAPI service) | an API key as a repository secret; nothing to run | none | a third party holds build outputs (simee is MIT and public, so the source is not secret, but signing material must never enter an action); free tiers' limits change, so check current terms before relying on one; fork PRs get no secrets and build cold |
| Local only: `--disk_cache` shared by every worktree on the Mac | one line in a git-ignored `user.bazelrc` | none | none for CI; this is the lane win (below) |

Rules for any shared cache, from android-build's experience and the fork's own note: only main
writes (PRs read), machines that compile Kotlin incrementally never upload
(`--noremote_upload_local_results`), and the cache key includes the toolchain so a Kotlin or rustc
bump doesn't serve stale outputs.

For local lanes the comparison with today is concrete. This worktree's seeded `target/` is 31 GB
(an APFS clone of a warm main, so it shares blocks until written); each lane's `target/` diverges
from there, and cargo can't reuse another worktree's outputs. A Bazel disk cache is one directory
for all worktrees, keyed by content. The cost per worktree is a Bazel server: 1.1 GB resident for
the two-crate proof below [measured], which for 16 lanes is real memory on a machine the farm
also needs. The cargo-native way to get most of the sharing without Bazel is a local sccache
shared by the lanes (`RUSTC_WRAPPER=sccache`, one cache directory); [build.md](../build.md)
declined sccache for CI because of the Actions cache, not for local use.

## 6. Recommendation

**Not now for Rust, desktop, website, Windows or iOS. Keep `ondevice/android` on Gradle through
the #2454 import, measure it, and move it to Bazel only if the numbers below say so.**

Why:

- simee's Rust build is not where CI time goes. In the `linux` job about 210 s compiles and links,
  about 350 s runs tests and merges coverage ([build.md](../build.md)); rust-cache already serves
  dependencies, and a leaf edit already rebuilds one crate locally. Bazel would cut some of the
  210 s and the mtime-only rebuilds, and give up nextest, cargo-xwin, llvm-cov's current flow,
  zero-setup rust-analyzer and the single Cargo.toml description, for a 30-crate workspace whose
  crates and modules change often (`scripts/check-map.py` exists to keep up with them).
- Kotlin IC is not a Bazel advantage over Gradle: Gradle's Kotlin plugin compiles incrementally
  already. android-build's fork brings Bazel up to Gradle's level on that. Bazel's Kotlin gains
  are the shared cache, the graph-enforced module rules and one hermetic JDK, and they grow with
  module count. `ondevice/android` has one placeholder module today.
- The cache simee would need has no room in the Actions cache (9.13 of 10 GB), so Bazel in CI is
  also an infrastructure decision (section 5).
- android-build's path cost five follow-up pull requests and two startup crashes found only by
  device tests before its warm CI number held, on an unreleased rules_kotlin.

### Phases

**Phase 0, now (no Bazel).**
- Import control-proxy and protocol with Gradle as #2454 says (unchanged behavior is easier to
  review as a move). Turn on Gradle's configuration cache and build cache in `ondevice/android`
  if the import doesn't bring them.
- Record, per the bench protocol, the `ondevice-android` job's median on PRs that touch it (cold
  and warm Gradle cache), and a local one-file edit to rebuilt APK, after the import. Today: 0.8
  minutes on CI with one placeholder module.
- For local lanes, try a shared sccache across worktrees (one `SCCACHE_DIR`, `RUSTC_WRAPPER` in
  the lanes' environment, not in `.cargo/config.toml`), and measure a fresh lane's first
  `cargo build` with and without it. That is the cargo-native version of Bazel's shared cache.
- Exit: those numbers exist in `docs/build.md`.

**Phase 1, conditional: Bazel for `ondevice/android` only.** Start it when any of these hold after
the imports: the `ondevice-android` job's warm median passes 5 minutes; a one-file Kotlin edit to
rebuilt APK passes 30 s locally on Gradle; or simee's Rust tests start consuming the APK, so one
graph across Kotlin and Rust would select tests correctly. Then copy android-build's setup
(MODULE.bazel, `bazel/defs.bzl`, the JDK extension, `repin.py`, the cache prune scripts, the
rules_swift patch), keep Gradle for Android Studio, and pick a cache location from section 5
before the first CI run. Exit criteria:
- every class in Gradle's debug APK is in Bazel's (android-build's check), `repin.py --check`
  green, and the control-proxy APK answers `request_hierarchy` on an emu AVD;
- the Actions cache total does not grow (the cache is off the Actions cache, or replaces the
  `ondevice-gradle` entry within its 328 MB);
- warm `ondevice-android` CI time and the local edit loop beat Phase 0's Gradle numbers on the
  same host and day.

**Phase 2, revisit the Rust workspace** only when at least two hold: Rust compile time (not test
or coverage time) is over half of the `linux` job; the workspace passes about 60 crates or a quiet
clean build passes 2 minutes; rules_rust has a nextest-style per-test runner or the owner accepts
libtest's in-process model; a maintained generator keeps BUILD files in step with Cargo.toml
(gazelle_rust or crate_universe's own). Then pilot one leaf group (`emu-*` with its KVM and HVF
seams is the best test of `cfg` and build scripts) behind a non-required CI job before anything
else.

**Not planned:** `desktop/` and `website/` (simee would be the first to build Rune's GPU stack under Bazel as far as this research found, and
every Rune `rev` bump would also be a crate_universe repin), Windows (no hermetic MSVC toolchain equivalent to cargo-xwin), `ondevice/ios`
(rules_apple trails Xcode; revisit after #2455 if `build-for-testing` dominates `lint-test`).

## Owner decisions

1. Is the Phase 0 plan acceptable: import #2454 and #2455 with Gradle and XcodeGen, and decide on
   Bazel for `ondevice/android` from measured numbers afterwards, with the thresholds in Phase 1?
   Or do you want Bazel for `ondevice/android` from the first import regardless, to match
   android-build?
2. If Bazel comes in, may simee pin an unreleased rules_kotlin fork (`0xLucasMarcal/rules_kotlin`,
   as android-build does), or should it wait for an upstream rules_kotlin release with BTA
   incremental compilation? Without IC, Bazel's local Kotlin edit loop is slower than Gradle's.
3. Where may a shared build cache live: the Actions cache (which means removing something, such as
   the four desktop entries' 5.5 GB being trimmed), `bazel-remote` on your Mac behind a tunnel
   (Tailscale or Cloudflare; a port on your machine reachable from GitHub's runners), or a hosted
   service such as BuildBuddy (a third party holding build outputs, a secret in the repository)?
4. Should local lanes try a shared sccache now (Phase 0), independent of Bazel?
5. Do you accept losing nextest's per-test processes and cargo-xwin if Rust ever moves (Phase 2),
   or are those hard requirements that keep Rust on cargo for good?
