# Local build time (#206)

Status: these numbers are a development log, not published results. They were taken at host load
110-120, before the quiet-host protocol ([research/bench-protocol.md](research/bench-protocol.md)),
so [benchmarks.md](benchmarks.md#build-times-local) does not quote them; they are listed under
[Not yet measured](benchmarks-pending.md) until a quiet-host run replaces them. Reproduce the
incremental and check rows, with the quiet gate and a host record:
`scripts/bench/build-times.sh --only "leaf core check" --rounds 3` (the script changes a comment
in `apps/simee/src/main.rs` or `crates/sim-core/src/lib.rs` and puts the file back).

Measured 2026-11-27 on an M-series Mac (16 CPUs, rustc 1.99.1, macOS 26, ld-prime `ld-1267`)
shared with other builds: host load ran 110-120 (as `spectra load` reports it) for every row, so
absolute times are pessimistic; the comparisons are interleaved on the same host. Every row is a
separate `CARGO_TARGET_DIR`, `cargo build --workspace` (dev profile), one-line change made by
appending a comment to `apps/simee/src/main.rs` (leaf) or `crates/sim-core/src/lib.rs`, medians
of 3 (spread in brackets). Incremental rows follow an uncounted warm-up.

| Measurement | Before | After | Change |
|---|---|---|---|
| Clean `cargo build --workspace` | 10.4 s [10.2-12.4] | 10.7 s [10.6-11.4] | none (within spread) |
| Incremental, leaf change (`simee`) | 0.6 s [0.6] | 0.6 s [0.6] | none |
| Incremental, `sim-core` change | 2.2 s [1.8-2.5] | 1.3 s [1.3-1.4] | -40% |
| `cargo test --workspace --no-run`, clean | 12.3 s [11.8-12.3] | 12.0 s | none |
| `cargo test --workspace --no-run`, `sim-core` change | 2.9 s [2.6-3.1] | 1.9 s [1.9] | -35% |
| `scripts/check.sh` (warm; fmt, 2x clippy, tests) | 28.5 s [28.5-28.5] | 30.1 s [28.8-31.4] | none |
| `desktop/` clean `cargo build` (own workspace, not changed) | 86 s, 103 s (2 runs) | n/a | n/a |
| `desktop/` incremental, `main.rs` change | 0.9 s [0.8-0.9] | n/a | n/a |

"Before" is `main` at ad19556, which already carries a tuned dev profile: `debug =
"line-tables-only"`, dependencies at `debug = false`, `opt-level = 0` for build scripts and proc
macros, and hand-picked optimized hot-path crates. `scripts/check.sh` is dominated by running the
tests (27-35 s of 28-48 s; cold, the two clippy passes add 11 s), not by compiling.

## What won

`[profile.dev] codegen-units = 16` (dev default is 256, with incremental on). Rebuilding after a
`sim-core` change recompiles every crate that depends on it, and with 256 units each the
incremental session has far more units to hash, reuse and link (I did not profile which part
dominates). Sweep on the `sim-core` change, then `test --no-run`: 4 units 1.2 s / 1.6 s,
16 units 1.3 s / 1.6 s, 64 units 1.5 s / 1.9 s, 256 (default) 2.2 s / 2.9 s. 16 was kept: 4 slows
the clean build (11.3 s), 16 and 64 do not. It changes no generated behavior at `opt-level = 0`;
the few `opt-level = 1-3` crates get slightly better inlining. `profile.test` and `profile.ci`
inherit it.

## What did not help (all against the same baseline, medians of 3)

- Linker: the default is ld-prime (`cc -Wl,-v` reports `ld-1267`). Rust's bundled `ld64.lld`
  (`-C link-arg=-fuse-ld=<sysroot>/lib/rustlib/aarch64-apple-darwin/bin/gcc-ld/ld64.lld`) gave
  clean 10.2 s, leaf 0.7 s, `sim-core` 1.9 s, test 2.8 s: no win, and it would be one more thing
  to install on CI. No `.cargo/config.toml` change. (The only other `lld` on the host is the
  Android SDK's, a generic multi-flavor binary; not tried.)
- `split-debuginfo = "unpacked"`: clean 10.4 s, leaf 0.6 s, `sim-core` 2.0 s, test 2.9 s. The
  dev profile already emits only line tables, so there is almost no debuginfo to split.
- `debug = 0` for dev (drops line tables too): clean 9.6 s (-7%, within the host's spread) and
  `sim-core` 1.9-2.0 s. Not kept: it loses file and line numbers in backtraces for no measured gain.
- Dependency opt-levels: the existing overrides are documented in `Cargo.toml` (about 40% of a
  clean build's CPU at opt-level 2 for everything); I did not re-tune them.
- Dependency feature trimming: workspace dependencies are already `default-features = false`
  with explicit feature lists, and the workspace builds in 124 units, so I found nothing worth
  trimming and did not try it. No Cargo.lock change.
- sccache: not installed for this change (#2595 later measured a shared local cache: [development.md](development.md#shared-sccache)). With a 10 s clean build there is
  little for a shared compiler cache to save across worktrees; `desktop/` (86-103 s, 300+ units,
  Rune's GPU stack) is where it would matter.

## Which crates dominate (`cargo build --timings`, clean, 124 units, 55 s of CPU in a 10 s build)

Longest units: `zlib-rs` 3.9 s (opt-level 3, on the critical path at the start), `emu-vmm` 3.6 s
(opt-level 1), `serde_core` 1.9, `syn` 1.9, `sim-api` 1.8, `miniz_oxide` 1.7, `cc` 1.5,
`clap_builder` 1.5, `sim-core` 1.5. The wall time is a chain: `zlib-rs` or `serde_core`, then
`sim-core`, `sim-api`, `emu-vmm`, linking; no one crate is worth splitting.

`desktop/` (clean 86 s, 305 units): `rune` 38 s (starts at 45 s, so it is the tail), `syn`
14 s, `naga` 13 s, `read-fonts` 11 s, `rune-text` 10 s, `moxcms` 9 s, `serde_derive` 9 s.

# CI build time (#1656)

## Where a Linux run's time goes

Main's CI on 2026-12-05 (four green pushes, 47538627056 to 47547821933; GitHub runners, not a
quiet host): `linux` took 619-753 s and is the longest Linux job (the macOS ones, `lint-intel`
and `lint-test`, are longer). `desktop-linux` took 257-336 s, `kvm-arm64-smoke` 150-231 s,
`mediamtx` 139-166 s. In `linux` (run 47547821933, a warm rust-cache entry):

| Step | Wall | Compile (cargo's `Finished`) |
|---|---|---|
| clippy, then rustdoc | 47 s, 22 s | 46 s, 22 s |
| clippy with the off-by-default features | 28 s | 28 s |
| nextest, feature crates (2456 tests) | 113 s | 64 s |
| nextest, `tls`/`inspect` off (1774 tests) | 92 s | 58 s |
| `llvm-cov nextest`, whole workspace (6480 tests, 69 binaries) | 202 s | 89 s |
| `coverage-prune.sh`, then the coverage report | 97 s, 60 s | none |

So about 210 s of the job builds and links test binaries, about 190 s runs tests and about 160 s
merges coverage. In `desktop-linux`, `cargo test` was 217 s, 55 s of it building and linking.

## `kvm-arm64-smoke`: clippy, QEMU and the smoke run side by side (#3309, 2026-12-20)

The job ran its steps one after the other: apt (QEMU and the cross linker), clippy for
`aarch64-unknown-linux-gnu`, then `scripts/kvm-smoke.sh` (a release build of `boot_kernel`, then two
nested boots under QEMU TCG). Measured on hosted runners (`ubuntu-24.04`, 4 vCPUs), dispatched with
`ci-dispatch.yml` and `jobs=kvm-arm64-smoke`; job and step seconds from
`gh api repos/auto-mobile-oss/simee/actions/runs/<id>/jobs`:

| Variant | Runs | Job | Step: clippy | Step: smoke (build + boot) |
|---|---|---|---|---|
| Before (main) | 50620654447, 50620656898, 50620659352 | 257, 255, 253 s | 70, 62, 71 s | 140, 133, 138 s |
| Clippy and smoke at once, shared `target`, release build | 50621045247, 50621048161, 50621050551 | 202, 229, 246 s | one step: 168, 193, 204 s | |
| Same, `boot_kernel` in the `ci` profile | 50621563333, 50621567934, 50621567170 | 224, 171, 186 s | one step: 180, 133, 141 s | |
| Smoke build in `target/kvm-smoke`, warmed | 50628889150, 50628895780, 50628901994 | 245, 269, 198 s | one step: 149, 167, 100 s | |
| Final structure (QEMU installed beside the build), deps cold | 50629847742, 50629854041, 50629859543 | 205, 209, 233 s | one step: 173, 185, 207 s | |

What the numbers showed:

- **One target directory is one build lock.** With both cargos in `target`, the smoke build logged
  "Blocking waiting for file lock on build directory" for 56 s (run 50628136820): the first
  "side by side" runs were sequential. The smoke build now has its own `CARGO_TARGET_DIR`,
  `target/kvm-smoke`, which the cache saves with `target` and the Trim step prunes.
- **The release build was the slowest part of the smoke step**: 90 s of 133-140 s hosted (the
  Namespace run 50619757090: 37 s of 61 s). `boot_kernel` runs inside an emulated machine where the
  VMM's own speed hardly matters, so it is built in the `ci` profile (about 50 s uncontended and cold, run
  50622034091's warm-up step). The guest booted in 15-17 s of guest uptime in both profiles.
- **Quiet kernels were not adopted**: guest uptime was 15.3 s without `quiet` (run 50621567934) and 16.5-17.4 s
  with it (50628136820, 50628148711); no difference beyond the runner noise, and a boot log is what
  diagnoses a hang.
- The apt index is stale on both runner kinds, so the first install attempt always failed and updated it
  (12 s hosted). It is refreshed in the background during the cache restore; the cross packages
  install first, and QEMU installs while the build runs (the smoke run waits for it).
- Hosted runners vary by 1.5x between runs of the same commit (clippy 60-119 s), which is larger than most
  of the differences above.

Not measured: a Namespace run of the new structure (the pool routes by load and no run of this branch
landed there; before: 117-140 s), a run whose `ci`-profile dependencies come from main's cache (the cache
saves only on main, and only when the key changes), and the Trim step's smoke prune on main. The 150 s
(hosted) and 90 s (Namespace) targets are therefore not shown to be met: the best hosted run was 198 s.
The work left is `sim-core` (104k lines), which clippy and the build each compile once.

## Splitting `linux` (2026-12-08)

`linux` was the job every change waited for: 689-781 s on main's three green pushes before this
change (runs 48019618245, 48023394385, 48034375095), each step after the last. Its steps, on
48034375095: clippy 45 s, rustdoc 22 s, feature clippy 30 s, the two feature test runs 111 s and
90 s, the instrumented run 211 s, `coverage-prune.sh` 129 s, the two coverage reports 91 s.

- **Two jobs.** `linux` keeps the lints and the feature test runs (about 300 s of steps);
  `linux-coverage` runs the instrumented tests, the prune and the report (about the same) on
  another runner at the same time. The instrumented build is its own target directory
  (`target/llvm-cov-target`), so the split recompiles nothing twice; `linux-coverage` saves its own
  rust-cache entry.
- **`coverage-prune.sh` in parallel.** It ran `llvm-profdata show` on each of 7423 profiles one
  at a time; it now runs one batch per CPU through `xargs -P`.
- **One coverage report.** Each `cargo llvm-cov report` merges every profile again: the summary
  table and the `--fail-under-lines` floor now come from one call. The `lcov.info` artifact the
  second call wrote had no reader and is gone.

Result, GitHub runner, not quiet-host, compared as "Comparing a CI change" below says. Before:
main's three green pushes 48019618245, 48023394385 and 48034375095. After: the first three green
pushes after 48105080958 (#2558's merge, which saved `linux-coverage`'s first entry):
48109700072, 48113677466 and 48116972237. Medians, with the three runs in brackets.

| Job or step | Before | After |
|---|---|---|
| The longest of `linux` and `linux-coverage` (what a change waits for) | 704 s [689-781] | 376 s [361-519] (-47%) |
| `linux` | 704 s [689-781] | 376 s [320-519] |
| `linux-coverage` | (in `linux`) | 353 s [346-361] |
| `coverage-prune.sh` | 118 s [107-129] (two runs) | 40 s [38-41] |
| The coverage report | 83 s [75-91] (two runs) | 48 s [48-55] |

The slowest `linux` (519 s, run 48116972237) spent 124 s in `apt-install.sh` on a slow mirror
against 18-19 s in the other two, which #2631 takes off the path. `desktop-linux` (395-425 s on
`ubuntu-latest`) is now the longest Linux job for a change that reaches the desktop.

## Lints and tests in separate jobs; coverage shards that did not pay (#4291)

`linux` ran clippy (68-78 s), rustdoc (55-58 s), clippy with the off-by-default features (64-73 s)
and the feature test run (157-175 s) one after another on one 4-CPU runner: 5.6 min median, the
longest job of most pull requests. The nextest, cargo-llvm-cov and `ci-setup` documentation all
describe the same two levers (nexte.st "Archiving and reusing builds" and "Partitioning test
runs", the `--partition` option of `cargo llvm-cov nextest`): run independent work in parallel
jobs, and split one test run with `--partition hash:k/N`.

- **Kept: `linux-lint`.** clippy, rustdoc and the feature clippy are their own job, with its own
  `ci-setup` entry (`-lint-`: clippy's check metadata shares only build scripts and proc macros
  with a test build). `linux` keeps its id, its entry and the feature test run, so `linux-tls-off`,
  the scope table and the dispatch ids need no rename; `ci-ok` needs both, and the Windows jobs
  wait for both, as they waited for the lints before. No required check changes name: the ruleset
  requires `ci-ok` only.
- **Tried and undone: three coverage shards on pull requests.** Pull requests run the instrumented
  tests with no report, so three jobs with `--partition hash:k/3` had nothing to merge. Run
  50123491791 (the shards beside the split): the `cargo llvm-cov nextest` step took 309 s, 297 s
  and 187 s against 5.8 min median for the one job over the 10 runs below; the longest shard job
  was 5.9 min and the runner-minutes were 15.0 against 5.8 for one job. Each shard builds the
  whole instrumented workspace, which is the larger part of the step, and hash partitioning left
  the shards uneven. It saved under the 60 s the issue asks for, so it is gone. Sharding the
  tests of `linux` (an archive built once, `--archive-file` in N jobs) was not tried: `linux` is now
  3.1 min, below coverage's 5.8, so it would not move the longest job.

Before (the 10 latest successful pull-request runs of `ci.yml` on 2026-12-17,
`python3 -I scripts/ci/pr-wall-time.py --runs 10`; GitHub runners, not quiet-host): median wall
time to `ci-ok` 7m20s (p90 7m49s); `linux` 5m46s median, `linux-coverage` 5m50s. Runner-minutes
per run (the sum of every job's `completedAt - startedAt` from `gh run view <id> --json jobs`,
the nine runs that were not the Windows-gated one): median 29.8 [27.6-33.1].

| Run | Wall | Last job |
|---|---|---|
| 50117588659 | 7m28s | linux |
| 50116149660 | 7m22s | linux |
| 50115828184 | 20m31s | windows |
| 50112578921 | 6m21s | kvm-arm64-smoke |
| 50112171273 | 7m49s | linux |
| 50108813091 | 7m36s | linux-coverage |
| 50108471903 | 7m18s | linux-coverage |
| 50107025126 | 7m01s | kvm-arm64-smoke |
| 50106287738 | 6m20s | linux |
| 50104873834 | 6m22s | linux-coverage |

After, this pull request's run 50129178342 (one run, and a change to `ci.yml` reaches every job, so
it is not a typical pull request; ten typical ones are below): `linux` 3.1 min, `linux-lint` 4.0 min, `linux-coverage` 5.8 min, so
`linux` is no longer the last Linux job and coverage is. Wall time to `ci-ok` was 15m54s, set by
`windows` (11.3 min, starting after `linux-lint` and `linux`); the one comparable earlier run that
reached Windows, 50115828184, took 20m31s. Runner-minutes without the two Windows jobs: 35.1
against a median of 29.8 before, about 5 more, the lint job's checkout, toolchain restore and
cold dependency build (its cache entry is first saved by main). The floor is now `linux-coverage`, whose time is the
instrumented build, and sharding it did not help (follow-up: a faster coverage build).

Ten typical runs since (#4342; the latest ten successful ones on 2026-12-24 up to 23:10Z, 51670684851 to 51676617391, two of which reached
Windows or the Mac's tests): median wall time 5m04s against 7m20s, and 22.3 runner-minutes against 29.8. That is every change since, not
this split alone.

## Install, a third Linux job and hosted macOS threads (2026-12-08)

- **ffmpeg** (#2631): `apt-get install ffmpeg` was 88 packages, 40-48 s per Linux job, of which
  3 s was the download; the rest was unpacking, triggers and a 9 s needrestart scan. The Linux jobs
  now fetch a pinned static build (`scripts/ci/ffmpeg-fetch.sh`, BtbN's GPL 8.1, checked against
  its SHA-256 and for the `libvpx-vp9`, `libopus` and `libx264` encoders) and fall back to the package. Every
  other `apt-install.sh` install skips dpkg's fsyncs, needrestart and man-db's trigger.
- **`linux-tls-off`** (#2630): `linux`'s second test run (`tls` and `inspect` off; 56 s of
  compile, 88 s in all) is its own job, restoring `linux`'s cache entry without saving one.
- **Hosted macOS** (#2628): `lint-test` runs 8 tests at once on a hosted runner (3 CPUs), as the
  Linux jobs do; its tests took 481 s at nextest's default of one per CPU.

## Cranelift trial

`.github/workflows/cranelift-trial.yml` builds the workspace's tests cold and runs them twice for a pull request that
touches Rust code, once on LLVM and once with [brrrlift](https://github.com/tinkworks/brrrlift)'s Cranelift backend
(tinkworks/brrrlift#6). Each half writes its build and test times to the run's summary. Nothing requires it: the
`linux` job stays on LLVM and a red trial blocks no merge.

It is there to answer one question: does the Cranelift half finish soon enough before the LLVM one, and before
`ci-ok`, to change what anyone does? When the owner has decided, delete the workflow and this section, or keep the
half that is worth keeping.

## CI linker

The `linux`, `mediamtx` and `desktop-linux` jobs link with mold (`.github/actions/mold`). Rust
already links `x86_64-unknown-linux-gnu` with its bundled rust-lld (the default since 1.90), so
`-fuse-ld=lld` would change nothing; mold is the one faster linker left, and test binaries and
build scripts are most of what these jobs link. Ubuntu's signed package installs it on each job's
`scripts/ci/apt-install.sh` line (no third-party action to pin), and the action fails unless a
probe binary's `.comment` names mold. It is CI only: `.cargo/config.toml` doesn't name it, so a
Linux contributor without mold builds as before. `kvm-arm64-smoke` (an aarch64 cross build) and
the macOS jobs are unchanged; on macOS, `ld64.lld` lost to ld-prime above. Windows' `windows` job
can link with the toolchain's rust-lld (lld-link) as a trial: `windows.yml`'s `lld` dispatch input
sets `CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER=rust-lld` for that job only, after rust-cache
restores main's entry. It is off for pull requests until dispatched runs show it faster; the
`from-source` job, release.yml and the desktop workflows keep MSVC's link.exe either way.

The action sets `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER` to `scripts/ci/mold-cc.sh`, a `cc`
that ends its arguments with `-fuse-ld=mold` (the last `-fuse-ld` wins over rustc's lld one). It
does not use RUSTFLAGS: those reach every `--target`, and `device_stacks.rs` runs
`cargo tree --target aarch64-apple-darwin`, where `-C linker-features=-lld` is unstable. A
target's linker touches that target only, and cargo-llvm-cov, which replaces RUSTFLAGS with its
instrumentation flags, leaves it alone.

The linker's path is part of rust-cache's key (it hashes `CARGO*` variables), so the first main
run after the change saves new entries (`cache-prune.sh` deletes the old ones in the same run; the
total doesn't grow), and a pull request that changes it builds cold: its own runs show that the
linker works and what a cold build costs, not the warm saving. `linux` and `mediamtx` share an
entry, so both set the same value. Cloud and Hive workers link with mold too:
`scripts/cloud-env-setup.sh` installs it and names a wrapper as the host target's linker in
`$CARGO_HOME/config.toml`, outside the checkout, so the Hive snapshot keeps it.

sccache was not added. With rust-cache warm, a run recompiles only the workspace's crates, which
a pull request changes and sccache would miss on too; it would help only on a key change (a
lockfile or toolchain bump), and its GitHub Actions backend stores each compiled unit as its own
entry in the same 10 GB cache that rust-cache keeps near 8 GB (#1977), evicting rust-cache's
entries. The coverage merge (about 160 s) is a larger target than either; the prune that ran before it
now runs only after a failed report (#3233, 48-76 s a run).

## Caching the workspace crates (#2629)

rust-cache restored the dependencies but not the workspace's own crates, so every Linux run
compiled all of them again: about 60% of a test build's CPU (272 of 455 CPU-s in a local
`cargo test --workspace --no-run --profile ci --timings`, 2026-12-08) and about 210 s of `linux`
and 128 s of `linux-coverage` (run 48105080958). `linux` now saves them too
(rust-cache's `cache-workspace-crates`), and every job restoring its entry runs
`scripts/ci/cache-mtimes.sh` right after rust-cache. `linux-coverage` doesn't: its instrumented
build would take the repository's caches past GitHub's 10 GB cap and evict others.

Cargo calls a path dependency fresh when none of its sources is newer than its artifact, and
`actions/checkout` dates every file at checkout time, so a restored workspace crate always looked
dirty. One old date for every file (or each file's commit date) would be wrong the other way: a
pull request's changed file could be older than main's artifact, and cargo would reuse a stale
build. So each entry records the commit it was built from, in `$RUNNER_TEMP/simee-cache-stamp/sha`
(rust-cache's `cache-directories`: a file inside `target/` would not survive rust-cache's
cleaning, and every job restoring the `linux` entry names the same paths, which are part of its
version), and after checkout:

- **Saving** (main, when rust-cache will save: its restore was not an exact key hit, the only case
  it saves in): the workspace crates' artifacts are deleted (`cargo clean -p` for each member),
  every tracked file is dated 2000-01-01 as a restore dates unchanged files, and HEAD's sha
  recorded, so an entry holds only what one run built from that commit. Artifacts left
  from an older entry that the run doesn't build again (another feature set's unit, a removed test
  target) would otherwise be saved under the newer sha and later taken as fresh.
- **Otherwise**: the cached commit is fetched (`--depth 1`, the repository is public), every
  tracked file is dated 2000-01-01 and the files `git diff --no-renames <sha> HEAD` names get the
  current time. A crate rebuilds exactly when a file it reads changed since the artifacts were
  built: its `include_str!`/`include_bytes!` inputs are tracked files (checked 2026-12-08: none
  goes through `concat!`/`env!`), the build scripts' only `rerun-if-changed` is `build.rs` (the
  others read no file and watch only environment variables or cargo's default, their package's
  files: emu-vmm's, emu-gfxstream's and simee's on Linux, which is why the saving run dates its
  files the same way), and generated files live in OUT_DIR inside the cached target.
- **Fallback** to the old full workspace build (the artifacts deleted, not just every file
  touched): no stamp, a commit that can't be fetched or diffed, or a change since it to a
  manifest, `Cargo.lock`, `.cargo/` or `rust-toolchain.toml` (which can rename units and leave the
  old ones behind), or a removed or renamed target root (`lib.rs`, `main.rs`, `build.rs`,
  `src/bin/`, `tests/`, `examples/`, `benches/`), whose stale binary `cargo llvm-cov report` would
  still read as an object. `desktop/`, `website/` and `tear/` changes don't count.

Limits (until 2026-12-23, see the next section): rust-cache saves only when its key (toolchain, `CARGO_*` variables, the members'
manifests, `Cargo.lock`) changes, about 38 of main's 630 commits in the week to 2026-12-08, so the
recorded commit is a few hours behind main and a pull request also rebuilds what changed on main
since. A root `Cargo.toml` change that leaves the key alone (one that week) keeps every run on the
fallback until the key next changes. `cargo doc` still documents every crate: cargo checks that its
HTML exists. rust-cache deleted it when it saved; `ci-setup` saves all of `target`, so the doc
directory comes back on every restore, which costs minutes (next section, #3309).

## Wall time before and after (2026-12-24)

GitHub and Namespace runners, not quiet-host. Wall time runs from a run's first job to `ci-ok`; successful runs only.
Before is 2026-12-20 05:25Z to 2026-12-24 02:45Z. After is 2026-12-24 only, up to about 23:10Z: from 12:53Z for main and from
13:45Z for pull requests, when the last of the changes had landed. One day is a small sample for the rows with 5 to 7 runs.

| | before: runs | median | p90 | after: runs | median | p90 |
|---|---|---|---|---|---|---|
| Pushes to main | 47 | 17m03s | 20m44s | 41 | 9m41s | 10m58s |
| Pull requests reaching Windows | 3 | 14m25s | 16m48s | 7 | 11m13s | 12m42s |
| Pull requests reaching the Mac | 50 | 5m08s | 9m20s | 7 | 3m53s | 9m24s |
| Pull requests with Rust, Linux jobs only | 43 | 4m09s | 7m11s | 42 | 4m00s | 5m09s |
| Pull requests with scripts and docs only | 6 | 2m00s | 2m48s | 5 | 1m55s | 1m58s |
| All pull requests | 102 | 4m39s | 9m37s | 61 | 3m57s | 9m24s |

Main's gain is far outside the runs' spread. An ordinary Rust pull request's median did not move (4m09s, 4m00s); its slow runs got
faster (p90 7m11s, 5m09s). On main `windows (rest)` was the last job in 29 of the 41 runs (median 8m50s), before `linux-coverage`
(7m28s) and `windows-openh264` (7m23s). On a pull request `linux` (2m43s) and `linux-lint` (2m43s) are last most often.
What one change costs is clearer, with one comment line added to one crate (#4863):

| crate changed | run | wall | `linux` | runners |
|---|---|---|---|---|
| `apps/simee` | 51590330429 | 2m24s | 93 s | Namespace |
| `crates/sim-api` | 51589510382 | 2m57s | 136 s | Namespace |
| `crates/sim-core` | 51588302950 | 6m00s | 318 s | GitHub's (Namespace's four places were taken) |

What changed: the Windows jobs start beside Linux's (#4761) and test in two halves (#4789), main saves fresh entries
(#4787, #4869), the Mac's lints and browser tests moved (#4764), 16 test threads and one more place on Namespace
(#4762, #4765), and entries that pushed others out of the cache are gone (#4760, #4848, #4872).
No check was removed or made optional. The price is main's `linux`, which now builds the whole workspace: a median of 466 s
where it was 216 s. It runs beside the longer Windows jobs.

```sh
python3 -I scripts/ci/pr-wall-time.py --event push --since 2026-12-20T05:25:00Z --until 2026-12-24T02:45:00Z   # main, before
python3 -I scripts/ci/pr-wall-time.py --event push --since 2026-12-24T12:53:00Z --until 2026-12-24T23:10:00Z   # main, after
python3 -I scripts/ci/pr-wall-time.py --since 2026-12-20T05:25:00Z --until 2026-12-24T02:45:00Z                # pull requests, before
python3 -I scripts/ci/pr-wall-time.py --since 2026-12-24T13:45:00Z --until 2026-12-24T23:10:00Z                # pull requests, after
```

A re-run (`gh run rerun --failed`) reads too short: only its last attempt's jobs are counted.

## A fresh entry on every push to main (2026-12-23)

A pull request that changed no Rust still compiled the whole workspace in `linux`, and 31 to 80 workspace
crates in `linux-tls-off`, `linux-lint` and `mac-cross-lint` (PR #4765, run 51500778375, whose entries were
one commit old). Two causes:

- **Main built something else.** Main's `linux` built six packages, and a `-p` selection resolves its own
  features, so the pull request's `--workspace` build found nearly nothing it could use. Main now builds the pull
  request's command and runs the same six packages' tests from it (`-E 'package(=…)'`).
  `linux-tls-off` restored that entry too, although it builds with `tls` off; it now has its own.
- **An entry was saved only when a manifest or the lockfile changed**, so it fell behind main, and one change to
  `sim-core` rebuilds about half the workspace. `ci-setup-save` now takes `commit`, and saves on every push to
  main that runs the job, under a key that ends in that commit. ci-setup asks for the exact key, finds none, and takes
  the newest entry with the same `Cargo.lock` (`partial`). `cache-prune.sh` keeps the newest of each family.

`linux`'s test build on a hosted runner, after an entry built by main's old command and by the pull request's
(run 51501057879, one runner each, one comment line appended to the named file):

| change | old entry | new entry |
|---|---|---|
| none | 167 s, 53 crates | 1 s, 0 crates |
| `apps/simee/src/main.rs` | 171 s, 53 | 19 s, 1 |
| `crates/sim-api/src/lib.rs` | 163 s, 53 | 71 s, 4 |
| `crates/sim-android/src/lib.rs` | 186 s, 54 | 96 s, 11 |
| `crates/sim-core/src/lib.rs` | 197 s, 55 | 186 s, 28 |

The entry grows from 697 to 887 MB (zstd). The price is on main: these jobs build every workspace crate and
save on each push, beside the longer `windows` and `linux-coverage`. Main runs one at a time and each prunes
what it replaced. The entries add up to 7.6 GB (2026-12-24, after a run), and about 2.2 GB more while a run on main
saves: a new entry of more than a few hundred MB needs room made for it (below, "The Lean proofs' entry"). Two that didn't
earn theirs went that day: a second copy of the Windows desktop's build (1.2 GB, `demo-render.yml`), and the Lean
proofs' packages (2.9 GB), which `verify.yml`'s nightly run saved every night and never found the next (5 of 5
runs, 2026-12-20 to 2026-12-24). The nightly now downloads everything, which is what it is there to check, pull
requests only restore that entry, and only a push to main that touches the proofs saves it.

**The Lean proofs' entry (2026-12-25, #1977).** That entry put the repository at 10.54 GB, and the same
evening it, the Linux desktop's and macOS's were gone. A desktop job without its entry takes 941 to 1,248 s on Linux
(305 to 584 s with it) and about 2,100 to 2,240 s on Windows (731 to 1,146 s). The proofs' entry held all of
Mathlib's prebuilt files, though Aeneas's library imports a sixth of them, and Charon's nightly compiler:

| in the entry | before | after |
|---|---|---|
| Mathlib's prebuilt files | 9,117 | 1,504 (`scripts/verify.sh` asks for the imported modules) |
| Charon's nightly compiler | 458 MB | none (rustup installs it in about 20 s) |
| whole entry | 2,870 MB | about 720 MB (compressed with `zstd -3` in run 51697003220) |

This does not get the repository under the cap. The other entries, one of each, add up to 9.7 GB (2026-12-25 01:50Z; the
three desktop entries are 3.7 GB of it), and main's jobs save about 2.4 GB of new ones beside the old before
`cache-usage` prunes, so GitHub still evicts. `cache-prune-early` shortens that overlap: it prunes once before `linux`
saves the largest, when the shorter jobs have saved theirs (1.4 GB).

The smaller entry, saved at 02:21Z, was gone again by 03:40Z, with the Linux and macOS desktops' (2026-12-25).
`bench-host-art.yml` had saved 1.46 GB of downloads on a pull request, which no other branch can restore, so it no
longer caches them. Save a large entry only from main.

`mac-cross-lint` saves only when both the workspace and the desktop are in scope, so an entry without the
desktop's crates never replaces one that has them.

## The on-device repository cache (2026-12-23)

`ondevice-android` kept what Bazel downloads (the Android SDK, Maven jars, Kotlin, the JDK) in an
Actions cache entry, `ondevice-bazel-repo-<hash>`. It was 5.8 GB of the 10 GB the whole repository gets.
The job no longer saves or restores it, for two reasons.

**It was slower than no cache.** 78 successful jobs of 2026-12-20 to 2026-12-24 (UTC), split by whether
the restore step found the entry (GitHub-hosted runners; step times from `gh api .../runs/<id>/jobs`):

| | restore | build and test | both, median (range) |
|---|---|---|---|
| entry found (59 jobs) | 65 s | 77 s | 142 s (108 to 331) |
| no entry (19 jobs) | 0 s | 92 s | 92 s (77 to 228) |

A run with grotz's remote cache downloads only the few files its actions need, so most of what the
restore unpacked was never read. A push that saved the entry also spent a median of 40 s on it.

**It evicted everyone else's entries.** With it, `cache-usage` reported 9.4 to 12.9 GB; without it, 5.7
to 6.7 GB. Over the cap GitHub deletes other entries, the Windows sysroot of
`windows-cross-lint` (`xwin-sysroot-0.25.0`, 142 MB) among them. `cargo xwin` then downloads the sysroot
from Microsoft, which took 7 and 10 minutes in the two logs read (jobs 158841207092 and
159137187752). In 157 runs of that job the clippy step took a median of 58 s, and 513 to 1,076 s in 8 of
them; three of those ended the pull request's run, at 10.4, 12.1 and 14.1 minutes. (Since 2026-12-29 that job
needs no sysroot: development.md "Windows".)

## rustdoc's restored output (#3309)

`linux-lint` and `mac-cross-lint` spent 171-225 s of each 4.5-5.5 min job in `cargo doc` (pull
request runs 50548053044 to 50567347646, 2026-12-19 and 20, 8-CPU Namespace runners), against
22 s in `linux` on 2026-12-05 and 55-58 s under #4291. The step is a constant: the same on every
pull request, whatever it touches. Nothing in cargo's cache logic explains it, so the step was
measured, on the `-lint-` entry that main had saved (a scratch workflow on a branch, runs
50569778277, 50570947246 and 50570967500, 2026-12-20, `cargo doc --locked --workspace --no-deps
--profile ci`, the same 55 `Documenting` lines in every variant):

| Variant | 8-CPU Namespace | 4-CPU `ubuntu-latest` |
|---|---|---|
| After clippy, restored `target/doc` (what the jobs ran) | 230 s | 158 s |
| Without clippy first | 233 s | 272 s (one run each; the 4-CPU runner varies by 70%) |
| `-j1`, restored `target/doc` | 243 s | 355 s |
| `rm -rf target/doc` first | 23 s | 39 s |
| `rm -rf target/doc` first, `-j1` | n/a | 89 s |

- **Cause.** The saved entry carries `target/doc`: 358 MB, 16,857 files, `search.index` 42 MB,
  `trait.impl` 24 MB, `src` 81 MB. rustdoc merges every crate it documents into those cross-crate
  files, and with them present each invocation waits for the others: a wrapper around rustdoc
  logged 31 s of wall time and 3 s of CPU for each of the 55 crates, tiny ones such as
  `simee-emu-gpumath` included, starting one every 4 s (8 CPUs) with the rest queued. That is
  also why more CPUs didn't help (`-j1` was not slower than the default on 8) and why doc alone
  costs what doc after clippy costs: clippy's metadata saves nothing, since the only shared work
  is the 12-20 s of `Checking`. On an empty directory the same invocations took 0.1-3 s each.
- **Fix.** Both jobs run `rm -rf target/doc` (and `target/aarch64-apple-darwin/doc`) before
  `cargo doc`, and main deletes the same directories before it saves an entry, so a pull request
  restores 358 MB less. Cargo documents all 55 crates again whether or not the directory is there
  (it checks that the HTML exists), so every pull request, push and merge group still documents
  the whole workspace for both targets with `-D warnings`: only the merge is gone, not a crate.
  The self-hosted Macs already do this for the same reason (#1507).
- **Result.** Job and `cargo doc` step times from `gh api repos/<repo>/actions/runs/<id>/jobs`
  (`started_at` and `completed_at` of the job and the step), 2026-12-19 and 20. Before: the 19
  pull request runs from 50543099422 to 50567347646 that ran the jobs, all on 8-CPU Namespace
  runners; and the 10 pushes to main from 50544193442 to 50567780564, on 4-CPU `ubuntu-latest`
  (a push also saves the cache entry, so those carry the trim step). After: this change's pull
  request runs 50571797054 (Namespace) and 50572876403 (`ubuntu-latest`: the pool was full).

  | Job (step) | Before, Namespace, median [range] | After, Namespace | Before, `ubuntu-latest` (main), median [range] | After, `ubuntu-latest` |
  |---|---|---|---|---|
  | `linux-lint` | 297 s [267-314] | 121 s | 516 s [278-571] | 205 s |
  | its `cargo doc` | 209 s [191-225] | 24 s | 380 s [162-433] | 48 s |
  | `mac-cross-lint` | 286 s [261-373] | 114 s | 438 s [351-591] | 157 s |
  | its `cargo doc` | 192 s [171-233] | 22 s | 295 s [233-477] | 34 s |

  Clippy and the rest of each job did not move on the same runner type (Namespace: 47 s and 25 s,
  43 s and 30 s; `ubuntu-latest` is slower for all of them, clippy 83 s and 62 s). `linux`'s test
  step (216-231 s on Namespace) is now the longest of the required jobs a pull request waits for.
- **Guard.** `scripts/check-rustdoc-fresh.py` (the `checks` job; `scripts/test-check-rustdoc-fresh.sh`)
  fails a job that uses `ci-setup` and runs `cargo doc` without a removal before the first one and
  after the last. It fails the old `ci.yml` for both jobs.
- **Not done, and why.** Documenting only the crates a pull request changes and their dependents
  would re-document at most 55 crates in 23 s, and cargo's own freshness check already does it when
  the saved entry is recent (it is not: the entry is saved once per key, 11 commits old in these
  runs, so a change under `simee-core` dirties everything). A parallel doc job would have moved a
  200 s step to another runner, two more jobs for scope, plan and pool routing, to leave a 23 s
  step. Documenting by `-p` shard changes
  which features cargo unifies (`-p` selections resolve their own, see
  `check-feature-unification.py`), so a shard could skip the docs of a feature another crate turns on.

## ci-setup in the Linux jobs (#4251)

`linux`, `linux-tls-off`, `kvm-arm64-smoke`, `mac-cross-lint` and `windows-cross-lint` start with
[tinkworks/ci-setup](https://github.com/tinkworks/ci-setup): one step that fetches the commit,
restores the pinned toolchain and restores the dependency cache at the same time, where
`actions/checkout`, the rustup install and rust-cache ran one after another (26 to 34 s before the
build). `linux-coverage` uses it for the checkout and toolchain only (`skip: deps`) and keeps
rust-cache for its dependencies: `ci-setup prune` needs each cargo command run again as JSON and
`cargo llvm-cov` has no such mode here. The self-hosted Mac and Windows jobs and the nightly's
Linux jobs keep their steps (ci-setup runs on hosted Linux and Apple silicon, with no Windows).

- **Pin.** `tinkworks/ci-setup@<commit> # v0.3.11`: the commit the tag names, whose `binary.json`
  holds the SHA-256 of the binary the action runs. A release is a change to the pin, checked by CI.
- **Saving.** ci-setup only restores. The `ci-setup-save` action is each job's last step, on main,
  and saves the toolchain (`linux` and `mac-cross-lint`, which own an entry) and the dependencies
  under the keys ci-setup reported, unless they were an exact hit. Main only, and only after the job
  finished, as with rust-cache. Since 2026-12-23 every push to main saves the entries that hold workspace
  crates ("A fresh entry on every push to main").
- **Key.** `deps-<OS>-<arch>-<name>-<hash of every Cargo.toml, Cargo.lock, .cargo/config.toml and
  rust-toolchain.toml>`: `<name>` is `linux`, `linux-tls-off` (which shared `linux`'s until 2026-12-23), `lint`, `kvm-arm64-smoke`, `mac-cross`. rust-cache's key
  also hashed `CARGO_*` variables and `RUSTFLAGS`; ci-setup's does not, so a change to the job's
  linker or flags goes in the `name`. A restore from another key is `partial`: main then saves a
  new entry, which `cache-prune.sh` (families in `cache-prefix.jq`) later reduces to the newest.
- **Dispatched runs** (`ci-dispatch.yml`, a `ref` that may be a branch or tag) pass the commit that the job's scope step
  checked out as ci-setup's `sha`, which takes only a full commit id, and save nothing.
- **Workspace crates** work as before: `cache-mtimes.sh` runs right after the setup step, and its
  save mode is every push to main (until 2026-12-23, only with `deps != 'hit'`).
- **Trim.** Before the save, `ci-setup prune` deletes what the job's cargo commands, run again as
  JSON (everything is fresh, nothing builds), no longer use: an entry saved after a partial restore
  would keep the crates of the lockfile and features before.
- **Toolchain with a target.** `mac-cross-lint` keeps its own toolchain entry, `toolchain-<OS>-<arch>-cross-`,
  with `aarch64-apple-darwin` added after a miss and saved, so a hit has the target and a run does
  not call `rustup target add`. `windows-cross-lint` (#4219) takes the same
  steps with its own prefix, `toolchain-<OS>-<arch>-wincross-`.

Checked locally (macOS, `--profile ci`, 2026-12-08) in a scratch clone: build `simee-api` at
7ec2f3a, record it, check out 198001e (two `crates/sim-api` files), date every file as checkout
does and run the script: `cargo build -p simee-api -v` reports only `simee-api` dirty
(`scene_record.rs` changed). Without the script, 18 workspace crates compile. A further commit
appending to `crates/sim-core/src/lib.rs` rebuilds `simee-core` and the 11 crates from it up to
`simee-api`, and leaves the 6 that don't depend on it fresh.

### Warm before and after in CI (measured 2026-12-10)

GitHub runner, not quiet-host (see "Comparing a CI change"). Pull request runs of `ci.yml`, every
run whose `linux` job succeeded (the run as a whole may have failed or been cancelled elsewhere).
Before: the 22 such runs created between #2647's merge (2026-12-08 19:58Z, which last changed the
`linux` job's steps) and #2684's (21:56Z); no earlier run is comparable, so there are 22, not 30.
After: the first 30 created after main's first green run following #2715 (48188468709, 23:37Z),
up to 2026-12-09 01:26Z. Each pull request run builds the merge with the current main, so every
"after" run has the script. Medians with the range and the number of jobs; "Compiling" is cargo's
`Compiling` lines in the job log, all cargo commands and dependencies included, then the distinct
workspace crates among them. A pull request "touches" a crate when `compare/main...<head sha>`
names a file under its `crates/` or `apps/` directory.

| Runs | `linux` | Compiling (lines / workspace crates) | `mediamtx` | Compiling (lines / workspace crates) |
  |---|---|---|---|---|
| Before, touches `sim-core` | 297 s [255-365] (17) | 35 / 24 | 156 s [135-181] (16) | 129 / 20 |
| Before, leaves `sim-core` alone (none touched one crate only) | 272 s [260-335] (5) | 35 / 24 | 167 s [146-221] (5) | 129 / 20 |
| Before, all | 289 s [255-365] (22) | 35 / 24 | 157 s [135-221] (21) | 129 / 20 |
| After, touches `sim-core` | 307 s [219-324] (21) | 25 / 19 | 156 s [129-194] (21) | 143 / 21 |
| After, touches one other crate | 286 s [248-318] (4) | 34 / 25 | 163 s [149-169] (4) | 146 / 24 |
| After, leaves `sim-core` alone | 281 s [231-318] (9) | 25 / 19 | 161 s [135-169] (6) | 145 / 23 |
| After, all | 302 s [219-324] (30) | 25 / 19 | 157 s [129-194] (27) | 143 / 21 |
| After, the script diffed (incremental) | 298 s [219-321] (17) | 20 / 17 | 154 s [129-194] (15) | 143 / 21 |
| After, the script fell back (full workspace build) | 307 s [235-324] (13) | 41 / 29 | 159 s [130-174] (12) | 147 / 25 |

Neither job got faster: the medians moved by less than the runner's 20% noise. Two reasons, both
in the logs:

- **The cached commit trails main.** An incremental run still compiles 17 workspace crates,
  `simee-core` and its dependents among them, whatever the pull request touches. Run 48199322461
  changes one file, `crates/sim-api/src/ios.rs`, and compiles 17: its cached commit was 07ad9df,
  and main had changed `crates/sim-core/src/lib.rs` and three other `sim-core` files since. The
  13 it skips (`simee-emu`, `simee-emu-vmm`, `simee-debug`, `simee-rtc`, `simee-trace` and
  others) are the ones the changed files don't reach. A one-crate pull request rebuilds only its
  crate only when main has changed nothing below that crate since the last save; in both such
  runs here, it had.
- **13 of 30 runs fell back** (`cache-mtimes: Cargo.toml changed` or `Cargo.lock changed since the
  cached commit`): main changed a manifest after the save without changing rust-cache's key, so
  those runs deleted the restored artifacts and built the whole workspace, as before the change.

`mediamtx` restores `linux`'s entry but compiles the same 20-25 workspace crates as before: it
built `simee-rtc` with `rust-crypto` (a feature until #3657, now in every build) and `simee-whep-tests` with `openh264`, feature sets `linux`
doesn't build, so the units it needs are not in the entry.

Cache size: the `linux` entry is 594-619 MB with the workspace crates against 630 MB without
(the `cache-usage` jobs of runs 48154551657, before, and 48336197916 and 48520604310, after), so
the crates did not measurably grow it. The repository's total is over the 10 GB cap: 10.29 GB in
11 entries on 2026-12-10 10:25Z (run 48520604310) and 12.05 GB on 2026-12-09 20:56Z
(48400186135), against 9.41 GB before. The desktop entries hold most of it (Windows 3.3 GB,
Linux x64 2.0 GB, Linux arm64 1.5 GB in run 48520604310), with an `ondevice-gradle` entry of up to
2.8 GB (run 48326561121); the `linux` entry is about 6%.

The runs: before 48148799239 48149264356 48149310792 48150119939 48152576973 48152694552
48153786938 48154863859 48154974424 48155149850 48157024682 48158725254 48160195430 48160969572
48162792464 48164509801 48165105873 48165319304 48165400802 48165410290 48167426604 48169411605;
after 48189147286 48189293933 48189319799 48190109127 48190610977 48190979322 48191240433
48191288387 48192155363 48194076002 48195179491 48195221698 48195710455 48195875220 48198601496
48198796274 48199322461 48200445893 48201202495 48201296932 48201363691 48201446540 48201653055
48203098253 48204262314 48204525283 48204531414 48204613573 48204793152 48204918756.
Reproduce (`R=repos/auto-mobile-oss/simee`):

```sh
# Pull request runs in a window (page with &page=N)
gh api "$R/actions/workflows/ci.yml/runs?event=pull_request&created=2026-12-08T19:58:43Z..2026-12-09T03:14:00Z&per_page=100" \
  --jq '.workflow_runs[]|[.id,.created_at,.head_sha]|@tsv'
# Per run: the successful linux and mediamtx jobs and their seconds
gh api "$R/actions/runs/<run>/jobs?per_page=100" --jq '.jobs[]
  | select((.name=="linux" or .name=="mediamtx") and .conclusion=="success")
  | [.id,.name,((.completed_at|fromdate)-(.started_at|fromdate))]|@tsv'
# Per job: Compiling lines, distinct workspace crates, the script's mode
gh api "$R/actions/jobs/<job>/logs" | sed 's/\x1b\[[0-9;]*m//g' > job.log
grep -c 'Compiling [^ ]* v' job.log
grep -o 'Compiling [^ ]* v[^ ]* (/home/runner' job.log | cut -d' ' -f2 | sort -u | wc -l
grep -m1 -o 'cache-mtimes: .*' job.log
# Per run: the files its pull request changes (sim-core, one crate, or other)
gh api "$R/compare/main...<head sha>" --jq '.files[].filename'
# Cache size: a main push run's cache-usage job
gh api "$R/actions/jobs/<cache-usage job>/logs" | sed 's/\x1b\[[0-9;]*m//g' | grep -A12 'Actions cache:'
```

## Scoping in each job's first step (#4218)

Every job used to wait for `plan` (`needs: plan`), the job that ran `ci-scope.py`: 17 s of work
(median over the last 20 pull-request runs), plus the pickup of a runner for it and again for each
job behind it, ahead of any test. A `needs:` puts a whole job on the critical path; a step does not.

Now each scoped Linux job (`linux`, `linux-tls-off`, `linux-coverage`, `kvm-arm64-smoke`,
`mac-cross-lint`, `ondevice-android`, `wasm`) checks out the change (depth 2) and runs
`scripts/ci/job-scope.sh <job>` as its first steps. The script runs the same `ci-scope.py` calls
`plan` did and prints `run=true|false` by the rules the job's `if` carried; every later step has
`if: steps.scope.outputs.run == 'true'`. A job that has nothing to do ends after those two steps.
`lint-test` stays behind a job, `runner-scope` (the old `plan`), because a skipped job must not take a
Mac runner (since #4220 a pull request skips it unless it carries `ci:mac` or changes macOS-only code, `pr_mac`; the Mac runs after the merge in `post-merge-mac.yml`): a step-level skip would still wait for one. Nothing else needs it, and `lint-test`
already waited for `mac-route` beside it. `lint-intel` and `emu-release` (nightly and manual runs
only, which scope everything) no longer read the scopes. `scripts/ci/test-job-scope.sh` checks the
decisions against the old conditions for a table of changed-file lists, the fail-safe (anything it
can't read runs the job), and that every scoped job runs the script first and gates every later step.

Measured with `gh run view <run> --json jobs,createdAt` (docs/build.md "Comparing a CI change";
`python3 -I scripts/ci/pr-wall-time.py --runs 20` for the wall time):

| | before (5 runs, 2026-12-17) | after (this change's run 50129331393, same day) |
|---|---|---|
| `linux` starts, after the run is created | +19 to +39 s, median +23 s (`plan` 2 to 22 s, then a second pickup) | +3 s |
| the scoping, as a step | `plan` job, 17 s median over 20 runs | 5 to 10 s, in each job's first steps (checkout included) |
| PR time to `ci-ok`, median over 20 runs | 7 min 25 s (p90 13 min 8 s) | one run is no median: the run took 21 min because `windows` (14 min) now waits for `linux` (#2789); re-measure with 20 runs after merge |

So every Linux job now starts about 20 s earlier on every pull request. The wall time to `ci-ok` is
set by the slowest chain: the Mac queue (`lint-test`), and `windows` behind `linux`.

## Windows beside the Linux jobs (2026-12-23)

`windows` and `windows-openh264` waited for `checks`, `linux-lint` and `linux` to pass (#2789), so that a
failed core never started a Windows runner. They now start when `runner-scope` has the change's scope.

`windows` is the longest job of a push to main (median 787 s), so the wait was all critical path. Measured
from `runner-scope`'s end to `windows` being created, over `ci.yml` runs of 2026-12-20 to 2026-12-24 (UTC):

| | runs | wait, median (range) |
|---|---|---|
| push to main | 38 | 222 s (163 to 356) |
| pull request that starts Windows | 3 | 207 s (198 to 410) |

What the gate saved: one of `checks`, `linux-lint` and `linux` failed in 2 of 40 finished runs on main, so
it avoided starting Windows about once in 20 runs. The runners are GitHub's hosted ones, which cost nothing for a
public repository, and both jobs waited a median of 2 s for one. Both still have to pass for `ci-ok`.

## Windows in two halves (2026-12-24)

`windows` was the longest job of a push to main: the workspace's clippy (89 to 130 s), then the workspace's test build and
tests. `windows-openh264` ran that clippy on pull requests (#3981). The job is now a matrix of two, beside each other:

- `big` tests `simee-core`, `simee-prototype` and `simee-body`, whose test builds take the longest (145, 82 and 82 s in
  cargo's timings, run 51503450167), then runs the workspace's clippy.
- `rest` does everything else `cargo xtask check` did, and alone saves the cache entry. It runs the clippy too in the
  run of main that saves, because the entry's check builds come from it.

Both read the job's `BIG`: `big` as `-p`, `rest` through `SIMEE_CHECK_TESTS_ELSEWHERE` as `--exclude`, so a package is in
exactly one, and a name that is no package fails `big`. The same tests run: 4,625 in `big` and 6,682 in `rest`, against
11,307 in one whole job of the same tree (runs 51506562182 and 51506552964).

Later the same day `rest` was still the last job of 29 of main's 41 runs (8m50s, against 5m43s for `big`), for two reasons
that were not tests. `cargo xtask check` asked `ci-scope.py` what the change reaches before it started any step,
32 to 43 s, although it gates nothing on Windows; now only a gated step asks. And it checked tear's
lockfile (18 to 22 s) while clippy and the tests waited, which `checks` does too. `big` also took five more packages, whose
dependencies it builds anyway: `simee-emu-vmm`, `simee-recording`, `simee-plan`, `simee-a11y` and `simee-trace`.

Dispatched twice on main and twice on the branch at the same time (2026-12-24 23:56Z, GitHub's runners; #4942):

| | `rest` | `big` | tests, `rest` + `big` |
|---|---|---|---|
| main, 51689804984 and 51689808885 | 548 s, 560 s | 320 s, 362 s | 7,002 + 4,670 = 11,672 |
| branch, 51689796531 and 51689800798 | 457 s, 334 s | 470 s, 381 s | 4,915 + 6,757 = 11,672 |

The longer half went from 548 and 560 s to 470 and 381 s. `windows-openh264` took 391 to 490 s in the same four runs, so it is now
about as long.

### Windows in three parts (2026-12-30)

`rest` had grown into the slowest Windows job again: a median of 12.2 min on pull requests, in one of them 315 s of compiling and 251 s
of running 163 test programs one after another. A third part, `api`, now tests the packages in the job's `API`, with the
clippy of simee-api's `transcribe` feature beside the tests (`scripts/ci/lint-beside-tests.sh`) when that clippy is due.

`API` holds simee-api, simee, simee-mcp and simee-whep-tests, and four crates that are there for their features. Cargo turns
a feature on for the packages one command builds, so a crate tested apart from the one that asks for its feature loses the
tests behind it, and nothing fails. The first try left out 67 tests of simee-netshape (`inspect`), the second 4 of simee-rtc
(`testing` with `tls`). Compare the counts with a whole run before moving a package between the parts.

Dispatched on GitHub's runners the same morning, the `transcribe` clippy included in `api`:

| | `rest` | `big` | `api` | longest | tests |
|---|---|---|---|---|---|
| main, 52742482914 | 808 s | 477 s | | 808 s | 14,080 |
| main, 52742507667 | 753 s | 541 s | | 753 s | 14,080 |
| main, 52744999867 | 709 s | 643 s | | 709 s | 14,080 |
| three parts, 52747376771 | 543 s | 597 s | 547 s | 597 s | 14,080 |
| three parts, 52747391310 | 417 s | 640 s | 556 s | 640 s | 14,080 |

The 226 ignored tests are the same too. `big` didn't change, and is now the longest.

### Lints beside the tests on Windows

`windows-openh264` ran `cargo check --workspace`, clippy and the tests one after another (a median of 69, 100 and 218 s in
16 runs of main, 2026-12-24 and 2026-12-25). Each is mostly a chain of a few long crates that leaves CPUs idle, but cargo locks a target directory
for a whole build, so they can't share one. `scripts/ci/lint-beside-tests.sh` copies the restored target directory (1.1 GB,
2 to 3 s) and runs the lints in the copy while the tests build and run. Dispatched twice on main and twice on the branch
(2026-12-25 01:10Z), the same 1,609 tests:

| | main, 51699546871 and 51699556620 | branch, 51699542130 and 51699551631 |
|---|---|---|
| `windows-openh264` | 527 s, 479 s | 369 s, 388 s |

Tried and not adopted:

- The same for `windows (big)`: 482 and 332 s, against 434 and 497 s on main. It builds many crates that don't wait for each
  other, so its CPUs are already busy; two runs each don't show a gain.
- `rust-lld` instead of MSVC's linker for `windows-openh264`: 483 s in its one run, against 355 s for a run without it.
- `--test-threads 16` for `linux-coverage`: 190 s for the tests in its one run, inside the 163 to 226 s of seven runs at 8.
- `--tests` for `linux-coverage`, as `linux` has: 418 and 559 s, against 528 and 482 s on main. No gain shown, and the job is the only
  one that links the 36 examples on Linux.

Measured and not adopted (run 51500346667, two runners each, one after another on each runner: the workspace's test
build with no dependency cache, then its tests):

| | build | `cargo test` | nextest, 4 threads | nextest, 8 threads |
|---|---|---|---|---|
| as it is | 357 s, 585 s | 131 s, 152 s | 152 s, 169 s | 92 s, 132 s |
| rust-lld | 423 s, 554 s | 157 s, 165 s | 152 s, 173 s | 119 s, 137 s |
| Defender exclusions | 414 s, 550 s | 151 s, 182 s | 155 s, 176 s | 122 s, 132 s |
| both | 414 s, 547 s | 157 s, 193 s | 153 s, 175 s | 119 s, 136 s |

The runner decides the build time (357 to 585 s for the same work), not the linker or Defender. Nextest at
eight threads saves about 30 s, part of it from running last on a warm disk.

## Folding the small jobs into `plan` (#2790)

(Since #4218 `plan` is `runner-scope` and only `lint-test` waits for it; see above.)

`ci.yml` had `changes`, `mac-route`, `fmt`, `docs-scripts` and `mac-runner-lost` as jobs of 4 to 90
seconds, each with its own wait for a hosted runner, and `changes` then `mac-route` then `lint-test`
in series. Now `plan` is the one gating job and is only the change scope (`ci-scope.py`): every job
that read `needs.changes.outputs.*` reads `needs.plan.outputs.*`. `fmt` and `docs-scripts` are one
job, `checks`, that runs beside `plan` and gates nothing but `ci-ok`, so a pull request that fails a
linter still starts its tests. `mac-runner-lost` is two advisory steps of `ci-ok`. Of the five
small jobs, two stay jobs:

- `mac-route` stays its own job, but no longer waits for anything: it holds the runner-listing
  secret, and `plan` runs the pull request's scripts, so folding it would put the secret in a job
  that runs pull request code (docs/development.md "Self-hosted Mac runners"). `lint-test` waits for
  `plan` and `mac-route` side by side.
- `mac-runner-queue` stayed here at first; it polled for up to 15 minutes on a Linux runner and is gone: `ci-ok` reports each self-hosted job's wait in one read (#3952).

`checks` is beside `plan` on purpose. The first version put `fmt` and `docs-scripts` in `plan`: `plan` then took 2 min 28 s (run 48401740150) against 38 s for `changes`, and the first
heavy job (`linux`) started 151 s after the run's first job was created instead of 38 s, with a lint
failure skipping every test. As their own job they cost one runner for the two, and `ci-ok` waits
for them.

Not done: `kvm-x86` and `ondevice-android` have different scopes and toolchains from every other job, so
a shared job would run one of them on changes that don't reach it.

Measured with `gh api repos/auto-mobile-oss/simee/actions/runs/<id>/jobs?filter=latest`: jobs that ran
(of those listed, skipped ones included), seconds from the run's first job being created to the first
job that is not `changes`/`plan`/`mac-route`/`fmt`/`docs-scripts`/`mac-runner-*`/`ci-ok` starting, and
run wall time. Host load at measuring time decides the queue part, so read the job counts first.

Results (2026-12-09, 20:20 to 21:10 UTC, the account was lightly loaded, so queue waits were seconds;
the 6 to 10 minute waits in the issue show only under load). Before: the 8 latest successful pull
request runs of `ci.yml` (48355877895 to 48397146595; one, 48371318768, is an outlier that ran
only part of the jobs and is left out of the time rows). After: run 48403569226 of this branch (its
`ci.yml` edit scopes every job, the widest run).

| | before | after |
|---|---|---|
| tiny jobs per run (`changes`, `mac-route`, `fmt`, `docs-scripts`, `mac-runner-lost`) | 5 | 3 (`plan`, `mac-route`, `checks`) |
| jobs in the largest run | 19 ran, 23 listed | 17 ran, 21 listed (`mac-runner-queue` included in both) |
| first heavy job starts, from the run's first job created | median 40 s (28 to 44 s) | 37 s |
| runner waits in series before `lint-test` | `changes`, then `mac-route` | `plan` and `mac-route` side by side |
| pull request wall time | median 945 s (458 to 1034 s) | 850 s |

The wall time rows compare different pull requests (the longest job, `linux`, differs by scope), so
read them as no regression, not as a win. The win this change is for, one wait for a runner before
the heavy jobs instead of two or three in series, is not visible on an idle account; compare again
with `docs/build.md` "Comparing a CI change" after a busy day. The goal of "at most about 9 jobs" is not
met: the heavy jobs (`linux`, `linux-tls-off`, `linux-coverage`, `desktop-*`, `kvm-arm64-smoke`,
`mac-cross-lint`, `lint-test`, `mediamtx`, `ondevice-android`, `kvm-x86`) are separate runners by design.
`mac-runner-queue` now needs `plan` and `mac-route`, as `lint-test` does, so it starts when `lint-test`
is created (run 48403569226: 20:58:09 created, watchdog 20:58:11, polling to 20:58:52). It exited with
"No self-hosted job of this run is queued" because `simee-mac-1` was idle and `lint-test` started in
a second; a queued Mac was not seen in this run.

## `ci-ok` and the Bazel pilot after the last job (#3309, 2026-12-20)

Two things ran after the jobs that gate a merge. `ci-ok` took 79 to 89 s from its start to its end
on five pull-request runs of 2026-12-20, 63 to 64 s of it one step: `scripts/ci/mek-check.sh
lockRules` polling for a `mek / lockRules` check. mek stopped posting per-job checks (one `mek`
check per commit, tinkworks/mek#349, once its whole pipeline is done, 23 to 24 min on #4567 and
#4570), so the loop always ran out its 60 s and `ci-ok` then ran lock-rules itself, on every pull
request. Now `ci-ok` reads once, and runs lock-rules only when the pull request changes a `Cargo.lock`.
The Bazel pilot (`bazel.yml`) ran `cargo test` on the same crates after `bazel test` on every pull
request; it now runs on main and on a manual run (docs/bazel.md).

Measured with `gh run view <run> --json jobs` (a step's `completedAt` minus `startedAt`; GitHub's
hosted runners, not quiet-host):

| | before (5 runs, 2026-12-20) | after |
|---|---|---|
| `ci-ok`, job | 79 to 89 s (median 83 s) | 7 s and 9 s (runs 50570027288, 50572358719, both with a red macOS `lint-test` from #4592, which ends the verdict step early) |
| `ci-ok`, the `mek-check.sh lockRules` step | 63 to 64 s | skipped (no lock file changed); `lock-files` 0 s, the sparse checkout 1 to 2 s. A pull request that changes a lock file (a probe, run 50574842055): 2 s here, then lock-rules itself, 15 s in all (the sparse checkout turned off 7 s, ci-setup 1 s) |
| `bazel`, job on a pull request | 390 to 670 s (median 580 s): `bazel test` up to 234 s, then `cargo test` 297 to 411 s | 163 s and 114 s (runs 50570027263, 50572358670): `bazel test` 129 s and 73 s, no `cargo test` |

Before runs (ci.yml / bazel.yml): 50566909390 / 50566909392, 50567347646 / 50567347575,
50563650517 / 50563650454, 50561252419 / 50561252408, 50560900428 / 50560900509.

## The `checks` job in lanes, and the script tests as their own job (#3309, 2026-12-20)

`checks` ran 19 steps one after another on one runner: median 165 s over the 39 successful pull
request runs before this change (min 133, p90 197, max 203; runs 50541854436 to 50586570904). One
step in it, the script tests, was 72 s (median; 57 to 92), `scripts/lint.sh` 32 s (26 to 45), and
the rest, one step at a time: checkout 5, toolchain 9, `ci-scope.py check` 4, `test-repo-rules.sh` 4,
`cargo fmt --all --check` 7, `cargo metadata --locked` over `desktop/` 13 to 15 (it fetches a git
dependency), `tear/` 3.

**Where the script tests' time goes** (70 tests, one run; `scripts/script-tests.sh` prints each time):
`test-ci-scope.sh` 42 s, `ci/test-job-scope.sh` 37 s, `bench/test-quiet.sh` 24 s (issue 4358 is on its
flakiness; not touched here), `bench/test-ios-slim.sh` 14 s, `bench/test-renderers.sh` 11 s, and no
other test over 10 s. The runner script already ran four at once, but in file order, so the 42 s
and 37 s tests started after the sleeping ones had taken the slots. Two of them are CPU, not waiting:
`test-ci-scope.sh` is one process, 13 scopings of the whole tree (profile: `Crate.deps()` called
415,000 times and `gated_spans()` 12,000 times on the same inputs; issue 4604), and `test-job-scope.sh`
ran `ci-scope.py changes --base HEAD` six times at once, each unpacking a second copy of the tree
(14 s of one core each against 6 s without the base).

**What was kept**, each measured:

| change | measured |
|---|---|
| The slowest script tests start first (`scripts/script-tests-slow.txt`, read by `script-tests.sh`) | the whole script-test run on a 4-CPU VM, 106 s to 70 s |
| `test-job-scope.sh` scopes five of its six rows without `--base` (the first keeps it, as the jobs run it); identical output on all six rows (compared with and without `--base`) | that test's user CPU 82 s to 47 s, 31 s to 22 s of wall time |
| The checks run as lanes at once (`scripts/ci/checks.sh`): `lint`, `repo`, `fmt`, `locks`; each lane's log is its own group and a failed step is named | three lanes in one job, 98 to 134 s for the job (3 runs): the runner's four CPUs are the limit, not the order |
| The script tests are their own job, `script-tests`, so they have four CPUs to themselves | below |
| `tinkworks/ci-setup` (`skip: deps`) restores the toolchain, in place of the rustup install | toolchain 9 s to 2 to 3 s |
| The linters' installs are one action (`.github/actions/lint-tools`) both jobs use | no change in time |

**What was tried and dropped:** moving `test-ci-scope.sh` (the longest test, 50 s of one core) into a
lane of the `checks` job to even the two jobs. The `checks` job went to 76 s and 93 s (two runs) while
`script-tests` only fell to 46 and 48 s: the bound is CPU, so a move shifts work, it does not remove it.
Reverted. A single job with the three lanes (`repo`, `lint`, `script`) is above: the two jobs' CPU does not fit
four cores in 75 s.

**The result** (GitHub-hosted `ubuntu-latest`, 4 CPUs, not a quiet host; a job is its started-to-completed
time, from `gh api repos/<repo>/actions/runs/<id>/jobs`):

| | before (39 runs) | after (5 runs, same code) |
|---|---|---|
| `checks` job | median 165 s, p90 197 s | 49, 51, 58, 62, 64 s: median 58 s |
| `script-tests` job (new) | (a step of `checks`: median 72 s) | 62, 66, 66, 69, 71 s: median 66 s |
| the longer of the two (what a pull request waits for) | 165 s | 62 to 71 s, median 66 s |

After runs: 50588191590, 50589046714, 50589283059, 50589479219, 50589651006. The runner-to-runner spread
is 15 to 20 s on the same commit; the `script-tests` step is 50 to 58 s of its job and is the long pole.

**Every check still runs, on every pull request it ran on.** `scripts/ci/test-checks.sh` compares
`checks.sh --list` with the 19 commands the job ran before (none missing, none added) and checks that
ci.yml runs each lane once between the two jobs and has no check step of its own. The list:

| lane (job) | steps |
|---|---|
| `lint` (`checks`) | `scripts/lint.sh --require shellcheck shfmt typos actionlint yamllint` |
| `repo` (`checks`) | `ci-scope.py check`, `check-map.py`, `test-repo-rules.sh`, `repo-rules.sh`, `test-check-feature-unification.sh`, `check-feature-unification.py`, `test-check-rustdoc-fresh.sh`, `check-rustdoc-fresh.py`, `check-porting-map.py`, `check-fixture-provenance.py`, `x86-coherence-mistakes.sh --check` (added later, #4838), `check-package-files.py` (added later, #5160) |
| `clients` (`checks`; steps of `repo` before) | the Python client's `unittest`, `python-client.sh --require` and `go-client.sh --require` (added later, #4126) |
| `fmt` (`checks`) | `cargo fmt --all --check`, `rustfmt` of `desktop/src/main.rs` and `tear/src/main.rs` |
| `locks` (`checks`) | `cargo metadata --locked` over `desktop/`, `website/` and `tear/` |
| `script` (`script-tests`) | `scripts/script-tests.sh`, strict, four at once |
| `dex` (`script-tests`) | `host-art/test-dex-names.sh`, which mek's machines can't run |

The lychee step still ends `checks`. `script-tests` is in `ci-ok`'s `needs`, in `ci-plan.sh`'s plan
(a dispatch that names `checks` names it too, as it was a step of that job), in
`dispatch-verdict.sh`'s known ids and in `scripts/ci/dispatch.sh`'s help; `test-ci-plan.sh` and
`test-dispatch.sh` check each. `scripts/check.sh` and `cargo xtask check` already ran their own lanes and
the same `script-tests.sh`; the steps they run are unchanged.

**A failure still fails the job, named** (scratch commit, run 50589843041, removed afterwards): a
`test-pr-wall-time.sh` that exits 1 made `script-tests` red with `FAIL scripts/test-pr-wall-time.sh` and
the test's own `! FAIL` line; a script with an unquoted `rm -rf $1/*` made `checks` red with
`checks: FAILED: lint: lint.sh`, the SC2086 finding in the lane's log group, and an error annotation per
failed step.

**What is left to reach 75 s with room:** the job is CPU-bound, and `ci-scope.py` is the CPU (about
half of the script tests' and all of `ci-scope.py check`). Caching `Crate.deps()` and `gated_spans()`
there takes `test-ci-scope.sh` from about 53 s to 30 s with the same output (a scratch patch; the file
was being edited elsewhere, so issue 4604 has the sketch).

## The `linux` job on Fly: test threads and incremental compilation (#3309, 2026-12-20)

`linux` on a pull request ran 171 to 273 s (median 254 s over the 14 green pull-request runs of
2026-12-20 before this change, all on Fly runners): about 130 s of build and 94 s of tests. Runners
are `performance-8x` machines (8 CPUs, AMD EPYC) that keep `target` on a volume. Two changes, each
kept because a measurement supports it:

- **Test threads, 8 to 16.** Run on one runner after one build, on the same 13,041 tests (PR #4598,
  run 50584953674): 8 threads 92.3 s, 16 threads 58.1 s and 58.0 s, 32 threads 51.6 s and 52.1 s,
  48 threads 52.1 s. Most tests wait rather than compute (the `compute` test group keeps one per
  CPU). 16 is two per CPU, the ratio the file's comment already described for four CPUs; going to 32
  saves 6 s more and raises the chance a timing-sensitive test flakes. Namespace's
  8-vCPU runners got sixteen on 2026-12-23: 42.8 s and 60.6 s for 13,592 tests (run 51500272956,
  both attempts) against 81.7 s and 78.4 s at eight (runs 51476867535 and 51478265294), with no
  retry. Hosted runs keep eight, which was not measured at more there.
- **Incremental compilation on the Fly runners.** Nearly every run recompiled 27 to 29 of the 55
  workspace crates (`Compiling simee-*` in the log): each job checks out another pull request's
  merge commit onto the volume, so cargo rebuilds the crates either side touched and everything
  above them. `CARGO_INCREMENTAL: 0` (workflow-wide, and `[profile.ci] incremental = false`) is right
  for a runner that restores a cache. With `CARGO_INCREMENTAL=1` set on the test step on a Fly
  runner (the environment variable overrides the profile) rustc reuses what in those crates did not
  change. The first job on a runner after the switch builds everything once, and its `target`
  grows by about 8.6 GB; the next job grows it by about 3 GB, and the one after that does not (the
  one runner followed through three jobs: 19.3, 27.9, 31.1, 31.0 GB). rustc keeps one session per crate and collects
  the older one, so it is bounded; `ci/fly-runner/job-started.sh` still removes the least recently
  used `target` at 80% of a 150 GB volume.

Each "after" run below changed `sim-core` (a new `pub fn` appended to `lib.rs`, the change that
rebuilds the most), on PR #4598, `linux` job, build and test seconds from the log
(`Compiling` line of the step to `Starting N tests`, and nextest's `Summary`):

| | job | build | tests | crates compiled | `target` before | run |
|---|---|---|---|---|---|---|
| before, median of 14 | 254 s (171 to 273) | 130 s (53 to 141) | 93.5 s (89 to 105) | 28 (2 in one run) | n/a | e.g. 50583248486, 50581464132 |
| after, warm | 148 s | 58 s | 61 s | 27 | 27.9 GB | 50586804656 |
| after, warm | 159 s | 68 s | 61 s | 27 | 31.1 GB | 50587652724 |
| after, warm | 172 s | 81 s | 63 s | 28 | 38.3 GB | 50588418954 |
| after, first job on a runner | 246 s | 154 s | 61 s | 54 | 19.3 GB | 50586159383 |
| after, first job on a runner | 257 s | 163 s | 66 s | 54 | 29.7 GB | 50587150200 |
| after, first job on a runner | 240 s | 152 s | 60 s | 54 | 28.0 GB | 50587975821 |

Warm runs are the second and later job on a runner after the switch, cold ones the first (`target`
rebuilt with incremental state). Three warm runs have a median of 159 s, against 254 s. That is
less than the 150 s aimed for, and it is measured with a deliberately wide change in a quiet pool: a real
pull request alternates with others' on a runner, so the median needs to be read from `pr-wall-time.py`
again after a week of merges. A cold first job costs what a job cost before.

**Run only the tests a change reaches (not done).** `ci-scope.py changes --base <parent>` over the
last 50 commits of main (2026-12-20): `tests=all` for 32, and a subset for 18, of which 2 touch no
crate (documents) and 9 name 4 to 11 crates; the other 7 name 29 to 30 of the 55. So about one pull
request in five could skip much of the 94 s, and the ones that could are mostly the cheap ones.
A gate would also have to be right about feature unification (`-p` selections build dependencies
with other features than `--workspace`). Not done; main still runs every test after the merge.

**Not measured.** Thread counts between 16 and 32.

### The build step: what the timings show (#3309, 2026-12-20)

Measured on a Hive worker VM (Intel Xeon 2.2 GHz, **4 CPUs**, 3.8 GB, mold, rustc 1.99.1), not a Fly
runner: the absolute seconds are about twice a Fly runner's, so read the ratios. The command is the
`linux` job's (`cargo nextest run --locked --workspace --features simee/openh264,simee/hevc,simee/vp8,simee/vp9,simee/av1,simee/aac,simee/opus
--cargo-profile ci --no-run`) with `CARGO_INCREMENTAL=1`, warm, after a one-line change appended to
`crates/sim-core/src/lib.rs` or `crates/sim-api/src/lib.rs`. The linker was wrapped to log each link's
wall time.

- **Linking is about a third of the CPU, and not on the wall clock's critical path.** In a warm
  `sim-core` change the 96 links took 54 to 58 s (summed wall time of each link; mold is
  multi-threaded, so it overlaps compile work), and the whole build used 121 s of CPU (`user` 90 s +
  `sys` 32 s, with `--tests`, whose links took 43 s). Each link is 0.5 to 2.8 s (the largest, `simee`'s
  `e2e` and `e2e_android`). Debuginfo is already off (`[profile.ci] debug = false`) and mold is already
  the linker (`.github/actions/mold`), so there is no faster linker or split debuginfo to switch on.
- **The critical path** (`--timings`, `sim-core` change, 63 s on 4 CPUs): `sim-core` lib (12 s) then
  `sim-api` lib (8 s), then `simee-api`'s unit-test build (26 s, the longest unit after
  `simee-core`'s own test build at 31 s), then the `simee` test binaries. On 4 CPUs the units queue
  behind each other, so this path is not purely a dependency chain.
- **Kept: `--tests`.** `cargo nextest run` without a target selection also builds every example
  (28 of the workspace's 96 links; none is run by a test, and `linux-lint`'s `clippy --all-targets`
  still compiles them). `--tests` builds the libraries, binaries and integration tests, the targets with
  `test = true`. `cargo nextest list` gives the same 13,265 tests with and without it (diff of both
  sorted lists empty).

  | change | before (all targets) | after (`--tests`) | links before / after |
  |---|---|---|---|
  | `sim-core`, warm, 3 to 4 runs | 64, 67, 66 s (median 66) | 59, 60, 64, 59 s (median 59.5) | 96 / 68 |
  | `sim-api`, warm, 2 to 3 runs | 37, 33 s | 31, 31, 28 s | 25 / 23 |

  About 6 s, 9%, on 4 CPUs.
- **Dropped: one test binary for `apps/simee`'s ten non-device test files** (`tests/cli/main.rs` with a
  `mod` each; `e2e`, `e2e_android` and `parity_backend` stay apart because `.config/nextest.toml`'s
  `device` group names them). The test list stays at 13,265 (names gain a module prefix; the one
  override that named `cli_android` needed its filter changed). With `--tests`, `sim-core` change:
  57, 60, 56, 58 s (median 57.5) against 59.5; `sim-api` change 33, 25, 33 against 31, 31, 28, so it
  is inside the noise. Links went 68 to 59 and the dropped examples already took the cheap ones. Not
  worth the renamed test ids and the conflicts with other lanes editing these crates. (`sim-prototype`'s
  28 files are #4595's.)
- **Dropped: `[profile.ci] codegen-units`** 16 and 64 against the default 256 under incremental
  compilation: `sim-core` change 67 to 69 s and 65 to 69 s against 64 to 67 s; `sim-api` change 33 to
  37 s and 27 to 38 s against 33 to 37 s. No gain.
- **Why crates a pull request didn't touch rebuild (measured, #4677).** The cause is real source
  differences between the merge commits a runner builds one after another, not stale mtimes, a
  deleted file or an environment difference. Measured on 2026-12-20 on a scratch pull request (#4682,
  closed) whose `linux` job, on Fly runners, ran the job's own build (`cargo test --no-run --locked
  --workspace --tests --features simee/openh264,simee/hevc,simee/vp8,simee/vp9,simee/av1,simee/aac,simee/opus --profile ci -v`,
  `CARGO_INCREMENTAL=1`) and printed cargo's `Dirty <crate>: <reason>` lines, with `git reflog`
  naming the checkout before it. Each row is one `linux` job (`gh api .../jobs/<id>/logs`):

  | job | the runner's previous checkout | crates dirty | reason cargo printed |
  |---|---|---|---|
  | 156249873299 (run 50637028832) | another pull request's | 27 | `simee-core`: `crates/sim-core/src/lib.rs` has changed (newer than the artifact); 26 more because `simee-core` was rebuilt |
  | 156251628705 (run 50638010459) | pull request 4667's merge commit | 27 | the same; `git diff` of the two merge commits shows that one line of `sim-core/src/lib.rs` was removed (39 files differ) |
  | 156252707843 (run 50638365647) | the same tree, a different (empty) commit | **0** | none |
  | 156253938933 (run 50638750894) | one commit earlier, 16 files differing, all in `sim-api` and docs | 4 | `simee-api`: `sim-api/src/methods.rs` has changed; `simee-mcp`, `simee-whep-tests` and `simee` rebuilt above it |
  | 156255209728 (run 50639095606) | one earlier, one line added to `sim-whep-tests/src/lib.rs` | 2 | `simee-whep-tests`: that file has changed; `simee-api` (which dev-depends on it) rebuilt |

  Every crate cargo marked dirty is one the previous checkout's diff reaches: a file it reads
  differs, or a crate below it was rebuilt. An unchanged tree rebuilds nothing, and a one-line change in a leaf crate
  rebuilds that crate and what depends on it, so `actions/checkout` (`clean: false`, then
  `git clean -ffdx -e /target`) rewrites exactly the files that differ and cargo's mtime check is right. The
  27 to 29 rebuilds per run follow from each runner alternating between pull requests' merge commits,
  whose base `main` also moves: a one-line change in `sim-core` reaches 26 crates. `scripts/ci/cache-mtimes.sh`
  has nothing to fix here: it dates the files of a cache restore, and a Fly runner restores none. Dating files
  by content would not help either, since a crate whose sources differ must rebuild; incremental compilation
  (above) already reuses what in it did not change.

  The observation in #4677 (29 `Checking` lines on an empty commit) was `linux-lint`, not `linux`: its
  `target` lived outside the checkout, so it is a different cause, in a job that no longer runs on Fly (#4658).
- **Where the rest is.** The Fly warm runs above were 148 to 172 s, of which about 60 s is tests and
  the rest of the step. The target of 150 s is not reached by
  build changes alone; the numbers say the build is already near what incremental compilation and mold
  give, and the larger lever left is the tests ("Run only the tests a change reaches", above).

## Namespace places: which lint jobs overflow to hosted runners (#3309, 2026-12-20)

`linux-pool-routing.sh` sends `kvm-arm64-smoke`, `mac-cross-lint`, `linux-tls-off` and `linux-lint`
to Namespace while fewer than `SIMEE_NS_POOL_SLOTS` (4) of its jobs are queued or running, and to a
hosted runner otherwise. A hosted runner takes about twice as long. Measured on the last 50
`ci.yml` pull-request runs (2026-12-20 06:01 to 12:20 UTC, all the owner's; `gh api` for the runs and
each run's jobs; the routing step's own log lines say "Namespace 4 busy of 4" on the runs that
overflowed):

| job | Namespace, median (range) | hosted, median (range) | lost hosted |
|---|---|---|---|
| `kvm-arm64-smoke` | 129 s (117 to 147) | 308 s (186 to 340) | 179 s |
| `mac-cross-lint` | 110 s (81 to 133) | 207 s (147 to 218) | 97 s |
| `linux-tls-off` | 112 s (105 to 128) | 194 s (154 to 217) | 82 s |
| `linux-lint` | 106 s (69 to 130) | 175 s (132 to 201) | 69 s |

(Successful runs over a minute; 26 to 31 on Namespace and 9 to 13 hosted per job.) 53 of the 200 lint jobs, in 17 of the 50 runs, ran hosted. `linux` on Fly took a median of 251 s in
the same runs (86 s to 89 s on the two warmest), so a hosted `kvm-arm64-smoke` (308 s) is what ends
the slowest pull requests.

What the numbers show, for each way of cutting the overflow that was considered:

- **Which job goes hosted first (done).** The order was `mac-cross-lint`, `linux-lint`,
  `kvm-arm64-smoke`, `linux-tls-off`; it is now the table's order, most lost hosted first. Replayed
  (below) it moves the count of hosted jobs by nothing, since most overflows find all four places
  busy, and the seconds the lint jobs take by 0.7%. It is kept because it costs nothing and puts the
  one job that outlasts `linux` on Namespace first.
- **Counting a place busy longer than it is (done).** A job's place is counted busy from creation
  until it completes. Of the 16,115 place-seconds in the 147 Namespace jobs of those runs, 1,407
  (9%) are the wait for the machine to start and 2,553 (16%) belong to runs that were then cancelled
  by a newer push. A run routes about 7 s after it starts, creates its lint jobs 14 s later and they
  start 9 s after that, so a place whose job ends within 25 s is free by then. The
  script now counts a running Namespace job as free when its usual time (the table's medians) ends
  within 25 s of the routing, or ended up to 25 s ago and it is still finishing. A job that has run
  far past its usual time, a queued one and one with no usual time (`linux`, `windows-cross-lint`)
  stay busy.
- **`linux` waits for a place when it is next (2026-12-23).** With the Fly runners off, `linux` needs a
  Namespace place too, and it loses the most hosted: a median of 377 s (4 runs) against 202 s (15 runs)
  between 2026-12-23 18:58 and 2026-12-24 02:45 UTC. It went hosted in the 3 pull requests that started
  while another held all four places (runs 51446828904, 51476883860 and 51476905647), and in each a
  place came free 30, 80 and 70 s later. So when every place is taken and no job waits for one, the script now
  sends `linux` to Namespace, where it gets the next place. If a job already waits, `linux` goes hosted as before.
  Undone on 2026-12-28: `linux` now also runs `scripts/check-volumes.sh`, which can't set up a loop device on
  Namespace's machines (2 of the 2 jobs that reached it), so `linux` never goes there and the lint jobs have all the places.
- **Lint jobs on a Fly runner (measured 2026-12-20, no).** `linux-lint` and `linux-tls-off` ran on the
  Fly runners from a scratch pull request (a `runs-on` change and the Fly steps of `linux`, not merged),
  each with its own `CARGO_TARGET_DIR` on the volume (`/work/_work/simee/<job>/target`) so it cannot
  touch `linux`'s build. Six runs each over an hour, empty commits and a touched `sim-core` and `simee`
  source among them, with `linux` and `linux-coverage` running beside them:

  | job | Fly (wall, each run) | Fly median | Namespace median | hosted median |
  |---|---|---|---|---|
  | `linux-lint` | 213 (cold), 203, 207, 217, 189, 191 s | 205 s | 106 s | 175 s |
  | `linux-tls-off` | 158 (cold), 151, 154, 155, 168, 54 s | 155 s | 112 s | 194 s |

  Per step, `linux-lint` on Fly took 74 to 86 s for the first clippy, 45 to 67 s for `cargo doc` and
  46 s for the second clippy; on Namespace they take about 42, 21 and 22 s, and hosted 75, 43 and 41 s (the last eight pull-request runs). A Fly
  runner has 8 CPUs and 16 GB (about 15 GB available and a load under 1 when a job starts), so memory
  and cores were free: the job is simply no faster there than on a hosted runner's four CPUs. Warm is no better than cold: the second clippy run on an unchanged
  commit rechecked every workspace crate (29 `Checking` lines) and took 74 s against 86 s cold. One
  `linux-tls-off` took 54 s (nothing to build); the same runner and an equal tree took 151 s the next
  time, unexplained.
  Sizes: `linux-lint`'s `target` is 0.77 GB and `linux-tls-off`'s 1.46 GB, against `linux`'s 32 GB
  growing to 48 GB over the hour (incremental state), on a 147 GB volume that was at 25% and then 36%;
  the two add 2.2 GB, so the 80% rule in `job-started.sh` is not what limits this.
  What it costs is the place: a runner takes one job, so a lint job in front of `linux` makes it wait.
  Replayed with `linux-pool-sim.py --fly-lint linux-lint=205,linux-tls-off=155` over the same 50
  runs, with a lint job allowed on Fly only while more than `--fly-keep` runners stay free after
  `linux` is placed (2026-12-20):

  | rules | lint jobs hosted, of 200 | lint job seconds | `linux` wait before it starts |
  |---|---|---|---|
  | now (`order+soon`) | 41 | 26,064 | 50 s |
  | both on Fly after Namespace, 1 runner kept | 34 | 25,870 | 58 s |
  | both on Fly before Namespace, 1 kept | 37 | 29,010 | 145 s |
  | `linux-tls-off` only, after Namespace, 1 kept | 35 | 25,841 | 58 s |
  | both, after Namespace, 2 kept | 40 | 26,093 | 50 s |

  The best of them cuts 6 or 7 hosted jobs and 0.7 to 0.9% of the lint seconds, makes `linux` wait
  longer, and changes neither the median nor the longest pull request (`linux` still ends them).
  Fly first is worse: the job takes 40% to 90% longer there than on Namespace. `linux-lint` is slower
  on Fly (205 s) than hosted (175 s), so there it would lose even when Namespace is full;
  `linux-tls-off` gains 39 s over hosted (155 against 194 s) in the jobs that overflow. That is not
  enough to add a third route to the routing script and a Fly variant of each job's steps (every
  guard `linux` has would need the same test again). Not done; the Fly runners stay `linux` and `linux-coverage`. Reopen if a Fly runner gets faster cores
  or if Namespace's places shrink.
- **Folding a small job into another (not done).** `linux-lint` and `linux-tls-off` share a toolchain
  and a cache, but a job's own setup (checkout, scope, `ci-setup`, apt) is 15 to 25 s of 104 to 112 s,
  so folding the two saves at most that much place time and makes one job of about 190 s, longer than
  either, while the longest job today is `linux` at 251 s and `kvm-arm64-smoke` at 128 s. Not worth
  it on these numbers; every check stays a separate job.
- **More places (not on this plan).** Namespace caps Linux at 32 vCPU at once on the Developer plan the
  trial runs on, which is four of these 8 vCPU runners, and at 64 vCPU (eight) on the Team plan
  ([its limits](https://namespace.so/docs/architecture/compute/resource-limits), read 2026-12-20). The jobs
  agree: in the last 60 pull-request runs (2026-12-20, 07:55 to 14:44 UTC, 170 Namespace jobs) at most 4 ran
  at once. A fifth place would only move the wait from a hosted runner to Namespace's queue, so the
  variable stays at 4 on this plan. On a larger one, the replay below with more places: 5 places
  48 jobs hosted, 6 places 36, 7 places 26, 8 places 17 (current rules, same 200 jobs). Raising the
  variable is the owner's call (#4583).

`scripts/ci/linux-pool-sim.py --from DIR` replays the saved runs through the routing rules (each job
keeps its creation offset, scaled by the pool's median ratio when its pool changes; Namespace and Fly
hold at most their slot counts at once and queue the rest). Its `current` row reproduces the actual
count within 4% (55 jobs hosted, 53 actually):

| rules | lint jobs hosted, of 200 | lint job seconds, created to completed |
|---|---|---|
| before | 55 | 27,136 |
| most lost first | 55 | 26,954 |
| most lost first, places ending within 25 s free (now) | 41 | 26,044 |

That is 14 fewer hosted jobs (25%), all in 7 of the 50 runs (each saw one to four Namespace jobs within
25 s of their usual end), and 1,092 s fewer in the lint jobs over 6 hours; the median and
longest pull request are unchanged because `linux` ends them. With 5 places the same rules give 40;
with 8, 13. The routing script is the base branch's copy, so a pull request's own run still uses the
old rules until it merges: the effect shows on the `linux pools:` line of `mac-route` (and its
job summary) on the runs after the merge.

## Comparing a CI change

GitHub runner, not quiet-host: these numbers never enter [benchmarks.md](benchmarks.md). For a
change to CI's build:

1. Take the three green `push` runs of `ci.yml` on main before the merge and the first three after
   the run that saved the new cache entries (warm against warm). A pull request's own runs are
   cold when the change moves rust-cache's key; compare those only against cold main runs.
2. Per job and run, for pull-request runs: `python3 -I scripts/ci/pr-wall-time.py --since <date>`
   (`--runs N` for the last N; `--json` for the machine form; `--from <dir>` reads saved responses)
   prints each run's wall time, the job that finished last, and every job's queue wait and run time
   with the median and p90. It uses the definitions above: wall time runs from the run's first job
   created to `ci-ok` completed, skipped jobs are left out, and `plan`, `mac-route`, `checks`,
   `mac-runner-*` and `ci-ok` are never named last or longest. `--event push` reads main's runs instead.
   Per step, `gh api repos/auto-mobile-oss/simee/actions/runs/<id>/jobs`
   gives `started_at` and `completed_at`, and `gh run view --job <job id> --log | grep 'Finished'`
   splits a step into compiling and running.
3. Report the median of the three per job, before and after, with the run ids, labeled "GitHub
   runner, not quiet-host". Runner load varies by 20% between runs (`linux` above: 619-753 s), so a
   change smaller than that needs more runs before it is called a win.

# sim-core split baseline (#2634, epic #2633)

Status: **not published**. The quiet-host gate refused for 30 minutes (other lanes' `rustc` and a
1-minute load of 12 to 60 on 16 CPUs), so the rows below come from `--no-quiet-gate`: load 13 at
the start and 32 at the end, 3 rounds, `summarize.py check` says not publishable (gate disabled;
the clean-build wall times and the unit-duration sums are also over their noise budgets). Read the
CPU-seconds rows and the crate counts, which load doesn't inflate; read the wall and unit times as
upper bounds. Every later step of the split compares against these rows, so rerun them on a quiet
host before the first extraction merges and replace the "unpublished" label (the host records
beside the results, and the timings HTML, are kept outside the checkout).

Measured 2026-12-08 on a MacBook Pro (`Mac15,9`, Apple M3 Max, 16 CPUs, 128 GB, macOS 26.6.2),
`main` at 3877368c, medians of 3 with the three rounds in brackets. Reproduce:

```sh
BUILD_TIMES_TIMINGS_DIR=<dir outside the checkout> scripts/bench/build-times.sh \
  --only "ci ci4 inc-a11y inc-body inc-recording inc-form_factor" --rounds 3
```

`ci` is `cargo test --workspace --no-run --profile ci --timings` into an empty target directory
(CI's test build); `ci4` is the same with `-j 4`, the CPU count of CI's runner. The incremental
rows warm a target directory with `cargo test --workspace --no-run` (dev test profile), append one
comment line to the file named, and time the same command again; "crates compiled" counts cargo's
`Compiling` lines.

| Measure | All CPUs | `-j 4` |
|---|---|---|
| Clean test build, wall | 79 s [61, 87, 79] | 116 s [116, 88, 130] |
| Clean test build, CPU (user + system) | 377 s [371-384] | 359 s [342-372] |
| Critical path, sum of unit durations | 76 s [67-107] | 87 s [74-108] |
| `simee-core` lib | 22.7 s [15.5-24.1] | 15.2 s [15.1-21.8] |
| `simee-core` lib test (its largest unit) | 42.2 s [30.7-44.2] | 40.9 s [30.1-54.1] |
| `simee-core` 7 other targets (examples, `frame_trace_*` tests) | 0.4-1.1 s each | 0.3-0.6 s each |

The critical path (`scripts/bench/cargo-timings.py`: from the unit that ends last, back through
the unit that unblocked each) is not stable between rounds. Round 1 at all CPUs: `proc-macro2`,
`quote`, `syn`, `serde_derive`, `serde`, **`simee-core` lib (15.5 s)**, `simee-bundle`,
`simee-coresim`, `simee-host`, `simee-android` (5.4 s), `simee-encode`, `simee-api` lib (12.6 s),
`simee-api` lib test (22.7 s). Round 3 and every `-j 4` round: `aws-lc-sys` build script run
(21-31 s), `aws-lc-sys`, `aws-lc-rs`, `rustls-webpki`, `rustls`, `simee-netshape`, `simee-api` lib
(11-15 s), `simee-api` lib test (26-34 s). So `simee-core` is on the critical path when `aws-lc-sys`
isn't the longer chain, and its test unit (30-44 s) runs beside the `simee-api` chain either way:
a split shortens the wall time only until the `aws-lc-sys` and `simee-api` chains take over, and
lowers CPU-seconds wherever a change stops recompiling dependents.

| One-line change in | Wall | CPU | Crates compiled |
|---|---|---|---|
| `a11y/` (`wire.rs`) | 24 s [21-32] | 83 s [81-84] | 18 [18, 18, 18] |
| `body/` (`mod.rs`) | 25 s [21-38] | 80 s [74-84] | 18 [18, 18, 18] |
| `recording/` (`mod.rs`) | 18 s [17-31] | 83 s [82-83] | 18 [18, 18, 18] |
| `form_factor.rs` | 30 s [20-39] | 83 s [83-84] | 18 [18, 18, 18] |

Every change recompiles 18 crates (`simee-core` and the 17 that depend on it, as the epic says),
whichever module it is in; that is the number the split lowers. Wall time varied with the other
lanes' load (17 to 39 s for the same change); CPU did not (74-84 s).

## Slow tests (#3474)

`python3 -I scripts/ci/slow-tests.py` reads the JUnit report `cargo nextest run --profile ci`
writes (`target/nextest/ci/junit.xml`) and prints the 10 slowest tests as a Markdown table (binary,
test, seconds), ready for a job summary. It exits 1 when a test that is not in
`scripts/ci/slow-tests.baseline` took longer than 3 s (`--budget`), or one that is took more than
25% (`--margin`) past its recorded time, and prints a `::warning::` line per test under
`GITHUB_ACTIONS`. A report that is missing, empty or malformed exits 2. `--write-baseline` rewrites
the baseline from the report (one sorted `binary test seconds` line per test over the budget), which
is how a slow test is accepted. Tested by `scripts/ci/test-slow-tests.sh` on a real report and an
edited copy (`scripts/ci/testdata/slow-tests/`). No workflow runs it yet; wiring it into `ci.yml` is
the workflow side's follow-up.

## The module coupling scan

`python3 -I scripts/sim-core-modules.py` (`--json`, `--detail`, `--with-tests`) lists, per
top-level module, its lines, what it uses in `sim-core`, what uses it, the crates outside that use
it, its cycle, and the leaves; `scripts/test-sim-core-modules.sh` checks it on a fixture tree. At
`main` 3877368c: 174 modules, 126,175 lines (the epic's 166 and 121k were taken earlier).

- **Leaves:** 86 modules, 47,133 lines use nothing else in `sim-core`; 108 modules, 58,527 lines
  are used by no other module (several are both: `a11y` 6.3k lines is used only by `diff`).
  `vhal` (1.3k) and `grpc` (1.2k) use nothing and nothing in `sim-core` uses them.
- **Cycles, library code only** (`#[cfg(test)]` blocks and `tests.rs` files left out, because a
  test's use doesn't stop the library from being split): `duo`, `fold`, `form_factor`, `hid`,
  `rotation` (4.3k lines, used by 23 modules and 10 outside crates) and `body`, `ios_display`,
  `overlay`, `safe_area` (11.6k lines; `body` alone is 9.9k). The edges between them are
  `ios_display`, `overlay` and `safe_area` using `body`'s screen types, and `body` using
  `ios_display`.
- **With tests counted** (`--with-tests`): one set of 11 modules, 17.4k lines: `body`, `device`,
  `duo`, `fold`, `form_factor`, `hid`, `ios_display`, `overlay`, `rotation`, `safe_area`,
  `window`. The epic's 12-module, 17.8k-line set also names `logcat` and `carplay`; `carplay` uses
  the set and `logcat` uses nothing, and nothing in the set uses either, so the scan puts neither
  in the cycle (the epic's count may include test-only or doc-comment paths).
- The emulator side's modules (`vhal`, `grpc`, `guest_time`, `segment`, `frame_trace`,
  `audio_tee`, `memory`, `stream`, `dns`, `profile`, `frames`, `rotation`, `fold`, `hid`, `clock`,
  `cert`, `form_factor`) total 14.0k lines.
- `body` (used by `desktop`, `sim-api`, `sim-android`) uses `device`, `duo`, `fold`,
  `form_factor`, `ios_display`, `platform`; `scene` (4.4k) uses `body`, `frame`, `hinge`,
  `rotation`; `recording` (7.8k) is used by `app_info`, `playback` and `timeline`, and by `desktop`
  and `sim-api` outside.

The scan reads `crate::x`, `crate::{x, ...}` and a top-level file's `super::x`, with comments and
strings blanked. It does not follow `#[cfg(test)] use` lines outside a `mod` block (they count as
library edges) or macro-generated paths.

## Split step: 3D bodies and scenes (#2638)

`body`, `scene`, `environment`, `finish`, `headnav`, `hinge`, `mark` and `screen_hold` (21,307
lines with their tests) moved from `simee-core` to `simee-body`, above it. `hinge_relay` stayed:
`simee-coresim` uses it and doesn't draw bodies. Counted from `cargo metadata` (normal and build dependencies), 20 crates besides `simee-body`
depend on `simee-core` and still do; only 6 depend on `simee-body` (`simee`, `simee-android`,
`simee-api`, `simee-mcp`, `simee-encode`, `simee-whep-tests`), and the desktop. `simee-emu`, `simee-emu-vmm`, `simee-coresim`, `simee-camera`, `simee-recording` and the rest no
longer compile the body table, the meshes or the scene, and `body::tests` (meshes and sculpts, most
of `simee-core`'s slowest tests) is its own test binary, `simee-body`'s: 321 tests, 52.6 s in a
4-CPU Linux VM, beside `simee-core`'s 1,941 in 26.3 s (one run each, not quiet-host, not
comparable with the macOS rows above; `cargo test -p simee-body -p simee-core -j2`). Wall and CPU
times for the one-line-change rows are not yet remeasured for this step: they wait for the quiet-host
rerun the baseline above asks for.

## Split step: trace and profile formats (#2636)

`perfetto`, `profile`, `compose_trace`, `choreographer`, `art_trace`, `hprof`, `androidmem`,
`agtrace`, `frames`, `launchd_profiles`, `swift_symbols` and `xctrace` (12,770 lines with their
tests) moved from `simee-core` to `simee-trace`, below it; `sim-core`'s `lib.rs` re-exports them.
`hitches` stayed in `sim-core`. `crates/sim-core/src` went from 106,576 to 93,822 lines. Five
crates depend on `simee-trace`: `simee-core` and four that name it directly (`simee-android`,
`simee-api`, `simee-emu-vmm`, `simee-emu`).

Status: **not published, not the quiet-host protocol.** Measured 2026-12-10 in a 4-CPU Linux VM
(a Hive worker: Intel Xeon @ 2.20 GHz, x86_64, rustc 1.99.1, mold linker) with nothing else
running, so these rows are not comparable with the macOS rows above and never enter
[benchmarks.md](benchmarks.md). "Before" is `324dcc14`, the commit preceding the extraction (#2700);
"after" is `3ca2f6ed`, the extraction itself, so no other split step is in the comparison. Each
tree is its own git worktree and target directory; rounds are sequential. Medians of 3, the rounds
in brackets, all with the `ci` profile and all CPUs (`-j 4`):

```sh
export CARGO_TARGET_DIR=<dir per tree>
rm -rf $CARGO_TARGET_DIR   # before each of 3 clean rounds
cargo test --workspace --no-run --profile ci --timings   # wall, rusage CPU, cargo-timings.py
# warm from the third clean round, then 3 times:
echo "// measure N" >> crates/sim-core/src/perfetto.rs   # after: crates/sim-trace/src/perfetto.rs
cargo test --workspace --no-run --profile ci             # timed; "compiled" counts `Compiling` lines
git checkout <the file>
```

Wall and CPU (user + system) come from the child's `rusage`; the critical path and unit sums from
`python3 -I scripts/bench/cargo-timings.py <cargo-timing.html>`.

| Measure | Before | After |
|---|---|---|
| Clean test build, wall | 175.5 s [165.5-176.4] | 169.1 s [165.2-173.5] |
| Clean test build, CPU | 595.6 s [592.9-598.6] | 575.9 s [575.3-576.0] |
| Critical path, sum of unit durations | 124.9 s [124.4-127.1] | 119.8 s [117.0-120.0] |
| Sum of all unit durations | 633.1 s [630.1-634.8] | 606.9 s [605.1-607.1] |
| `simee-core` lib | 33.3 s [31.9-33.4] | 27.9 s [27.8-28.0] |
| `simee-core` lib test | 66.9 s [65.6-68.3] | 54.8 s [54.2-55.3] |
| `simee-trace` lib / lib test | | 3.4 s [3.35-3.49] / 7.0 s [5.5-7.5] |
| One-line change in the moved code, wall | 114.4 s [113.9-122.3] | 114.2 s [112.5-116.3] |
| The same, CPU | 355.5 s [355.1-357.2] | 355.2 s [349.3-363.1] |
| The same, crates compiled | 20 | 21 |

The one-line change edits `perfetto.rs`, in `sim-core` before and in `sim-trace` after: the same
code in two places.

The critical path is the same chain in every round, before and after: `aws-lc-sys`'s build script
run (34-35 s), `aws-lc-sys`, `aws-lc-rs`, `rustls-webpki`, `rustls`, `simee-netshape`, `simee-api`
lib (26-27 s) and `simee-api` lib test (44-50 s). `simee-core` is on it in none of the six
rounds, so what the split saves in wall time comes from less CPU work, not a shorter path.

What this says:

- The clean test build gets a few percent cheaper: -3% CPU (20 s), -3.6% wall (6 s, about half
  the 11 s spread of the before rounds) and -4% critical path. `simee-core`'s own units shrank
  the most: the lib test unit from 66.9 s to 54.8 s (-18%) and the lib from 33.3 s to 27.9 s,
  because the 12.8k lines and their tests now compile in `simee-trace` (10 s for both units).
- An edit in the moved code does not get cheaper. `simee-core` depends on `simee-trace` (its
  `lib.rs` re-exports the modules), so a `simee-trace` edit recompiles `simee-trace`, `simee-core`
  and the crates above it: 21 crates against 20, and the same wall and CPU time (114 s, 355 s).
  The saving for an edit comes only where nothing in `simee-core` depends on the moved code, as with
  the body step. Dropping the re-exports so callers name `simee-trace` would change that; this
  step moved no `use` sites and the effect is not measured.
- An edit in what stays in `sim-core` costs the same as before: `simee-trace` is below it and
  compiles for neither.

## Split step: spec documents (#2633)

`plan`, `gym` and `diff` (4,872 lines with their tests and `tests/plan_corpus/`) moved from `simee-core`
to `simee-plan`, above it. The scan finds nothing in `simee-core` and no other crate using them, and
they use only `a11y`, `frame`, `form_factor` and `platform`, so no caller changed and `simee-core`
loses its `serde-saphyr` dependency (the desktop's and the website's lock files drop it and four
crates only it pulled in). The `diff` tests still read `sim-core/testdata/observe/`, which
`simee-a11y`'s tests read too.

Measured 2026-12-10 in a 4-CPU Linux VM (a Hive worker, rustc 1.99.1, mold), idle otherwise, not the
quiet-host protocol, so these never enter [benchmarks.md](benchmarks.md). "Before" is `f59aa881`,
"after" is the same commit with this change; each has its own empty target directory;
`CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 cargo test --workspace --no-run -j 2 --timings`, one clean
run each, then three rounds of a one-line change (the wall time of the rebuild; medians, rounds in
brackets).

| Measure | Before | After |
|---|---|---|
| `sim-core` source lines (tests included) | 87,086 | 82,218 (`sim-plan`: 4,872) |
| `simee-core` lib compile in the clean build | 28.2 s | 20.1 s |
| `simee-core` test unit in the clean build | 46.7 s | 44.7 s |
| Total CPU of the clean build (`--timings`) | 782 s | 763 s |
| Clean build wall (one run each) | 392 s | 384 s |
| One-line change in `sim-core`'s `lib.rs` | 224.1 s [221.9-231.5], 21 crates | 227.0 s [221.7-233.0], 22 crates |
| One-line change in the moved code (`plan`) | 229.8 s [228.5-231.3], 21 crates | 6.4 s [6.3-6.5] (2 rounds), 1 crate |

What this says: a change to the plan, gym or diff code stops recompiling `simee-core` and its 20
dependents (-97% wall). The clean build gets 1.4% cheaper in CPU and the lib `simee-core` hands to
`simee-api` and the rest builds 8 s sooner. Edits to what stays in `simee-core` cost the same within
noise, plus the one new crate that depends on it, as the earlier steps found. The third `plan` round
for "after" is missing: the first round after the `lib.rs` rounds also rebuilt everything (reverting
`lib.rs`), so it is left out.

## Split result: rebuild time before and after (#2641)

Status: **not published, not the quiet-host protocol.** Measured 2026-12-09 in a 4-CPU, 3.8 GiB Linux VM (a Hive worker, x86_64,
rustc 1.99.1, mold linker) with the VM otherwise idle, so these are not comparable with the macOS
rows above and never enter [benchmarks.md](benchmarks.md). The epic's other baseline rows (clean
`--timings` at full and `-j 4`, CI's `linux` and `linux-coverage` compile times) were taken on a Mac
and on GitHub runners; they are not rerun here.

"Before" is `5efaa684`, the commit preceding the first split merge (#2680, iOS tooling out of
`sim-core`; #2699, #2697, #2700 and #2755 followed, and #2685 added the measurement modes).
"After" is `f00c5d3b`, `main` with `sim-trace` and `sim-body` extracted. Each tree has its own
target directory, built clean once and then warm; rounds are sequential, not interleaved (the disk
holds one target directory per tree). Medians; the rounds are in brackets.

```sh
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_TARGET_DIR=<dir per tree>
cargo test --workspace --no-run -j 2          # clean, then warm
echo "// measure N" >> crates/sim-core/src/lib.rs   # or the body file below
cargo test --workspace --no-run -j 2          # timed; "compiled" counts `Compiling` lines
git checkout <the file>
```

`CARGO_INCREMENTAL=0` because the disk and RAM don't hold incremental state for a test build;
every compile is a whole-crate compile, which is what CI does too.

| Measure | Before | After |
|---|---|---|
| `sim-core` source lines (`crates/sim-core/src/**/*.rs`, tests included) | 132,929 | 83,196 |
| Clean `cargo test --workspace --no-run -j 2` (one run each) | 332 s | 377 s |
| One-line change in `sim-core`'s `lib.rs`, wall (4 rounds) | 197.5 s [194.9-199.4] | 225.0 s [221.6-229.1] |
| The same, crates compiled | 18 | 21 |
| One-line change in the 3D body code, wall (3 rounds) | 200.4 s [199.3-201.3] | 131.0 s [128.7-131.1] |
| The same, crates compiled | 18 (`sim-core` and 17 dependents) | 8 (`sim-body` and 7 dependents) |

The body row edits `crates/sim-core/src/body/mod.rs` before and `crates/sim-body/src/lib.rs`
after, the same code in two places. Where the 21 after-crates come from: the extractions put
`simee-body`, `simee-recording` and `simee-apple-tooling` above `simee-core`, so a `sim-core`
change recompiles them and the 17 crates that already depended on it. `a11y`, `emu-proto` and
`sim-trace` sit below it and compile for neither change.

What this says:

- A change inside a module that moved gets cheaper: -35% wall and 10 fewer crates for a body
  edit. Edits in `sim-recording`, `sim-apple-tooling`, `sim-a11y` and `emu-proto` have the same
  shape (they stop recompiling `sim-core` and its other dependents); only the body edit was timed
  here. A `sim-trace` edit does not: `sim-core` depends on it, so it recompiles everything (see
  "Split step: trace and profile formats (#2636)").
- A change to what stays in `sim-core` got more expensive: +14% wall and three more crates,
  because the new crates depend on it and are rebuilt with it. The split moved cost from the
  edits to the modules that left toward the ones that stayed. The remaining `sim-core` is 83k lines
  that 20 crates use, so the next lever is shrinking what those 20 depend on, not splitting out
  more leaves that few of them use.
- A clean build is not faster (377 s against 332 s, one run each, so within what a 4-CPU VM
  varies): the same code compiles in more crates, with more per-crate overhead and a longer chain
  (`sim-core`, `sim-body`, `sim-api`).

## Next split candidate: `sim-api` (#2641)

Scan of `main` at f00c5d3b with a throwaway script (the scan reads `crate::x` paths in each
top-level module's files and in its `*_tests.rs` files, like
[the `sim-core` scan](#the-module-coupling-scan); `scripts/sim-core-modules.py` is hard-wired to
`sim-core`, and generalizing it is part of the step below). `sim-api` is 121,796 lines (18,687 in
test files), 106 top-level modules, plus 1,664 in `lib.rs`; the epic's 106k is the older count.
Only `simee`, `simee-mcp`, `simee-whep-tests` and the desktop depend on it, so a change inside it
rebuilds those and nothing else: the cost is `sim-api`'s own lib and test unit, which every `simee`
build waits for (10.5 s and 21 s on the Mac in the epic; not measured on this VM).

| Cluster | Lines | Uses (other modules) | Used by |
|---|---|---|---|
| `record`, `scene_record`, `scene_play`, `transcode` | 18,600 | 16: `catalog`, `methods`, `perf`, `schema`, `stream`, `frames`... | 11 |
| `android` and its `android_*` family | 13,600 | 46 | 10 |
| `tooling`, `storage`, `storage_leftovers` | 11,600 | 7 | 8 |
| `ios` (macOS only; Linux builds `ios_unavailable.rs`) | 10,100 | 19 | 13 |
| `prefs` | 6,300 | 3: `ios`, `methods`, `params` | 6 |
| `links` (with `links/wear`) | 5,000 | 5 | 4 |
| `camera`, `camera_device` (moved in step 2a) | 4,800 | 7: `forward`, `ios`, `launchd_env`, `methods`, `params`, `shutdown`, `transport` (and, found in step 2a, `lib.rs`'s `serving`, `default_socket`, `desktop_socket` and `Client`) | 2 (`ios`, `methods`) |
| `stream` | 3,200 | 4 | 5 |

The coupling is one hub, not a layered tree. Nearly every module reaches back into two files:
`params` (1,220 lines, argument helpers; 64 paths, used by 69 modules) and `methods` (7,727 lines,
the method table). Of `methods`, 60 paths are `methods::call` and 47 are `methods::Session`,
plus `dispatch` (17) and `resolve` (15): a method calls other methods through the table, so every
cluster above sits in a cycle with `methods`, and none can leave `sim-api` until that cycle has a
seam. `progress` (call hooks, 360 lines), `transport` (207), `shutdown` (518) and `params` have no
such dependency on the methods and are what a lower crate would take.

Recommendation: the numbers say yes, in two steps, and not before the first.

1. **Break the hub.** A crate below `sim-api` (`sim-api-core`) with `params`, `progress`,
   `transport`, `shutdown`, the `Session` type and a `call`/`resolve` seam the table fills in at
   startup (a function pointer or trait object, not a dependency). About 3k lines move, and it
   changes no behavior. Its payoff is measured only through step 2.
2. **Then extract leaves, cleanest first:** `camera` and `camera_device` (4.8k lines; used only by
   `ios` and `methods`), `prefs` and `links` together (11.3k; `links` uses `prefs`, and `ios`,
   `db`, `app_info` and `app_bundle` use them), `tooling` with `storage` (11.6k, used by eight modules), `stream`
   (3.2k). Leave `record` (18.6k, 16 modules, the most entangled) and `android` (46 modules) for
   last, and `ios` where it is: it is the most-used cluster and macOS only.

The expected win is smaller than `sim-core`'s: nothing besides four binaries depends on `sim-api`,
so a split lowers a `sim-api` edit's lib-and-test rebuild by the size of the unit that stays, and
does not shorten what dependents wait for until those units run in parallel (they do: crates at
the same depth compile together). Before filing the epic, measure `sim-api`'s lib and test unit
with `cargo build --timings` and `cargo test --no-run --timings` on a quiet host, and rerun the
rows above; if the two units together are under about 20 s at `-j 4`, the extra crate boundaries
cost more than they save, as the clean build above shows. This is a recommendation, not a filed
epic: the issue asks for one only "if the numbers say so", and the numbers say the first step is a
prerequisite whose payoff is unmeasured.

### Split step 1: `sim-api-core` (#3380)

Step 1 of the plan above: `params`, `progress`, `transport` and `shutdown` moved to a crate below
`sim-api` (`simee-api-core`, 2,361 lines with their tests), and `Methods`, a trait with the table's
`call` and `resolve`, which `Session` implements, is the seam. `sim-api` re-exports the moved
modules, so no path in it or in a caller changed.

Two choices differ from the plan's wording:

- `Session` stays in `sim-api`. Its fields are each backend's own session (`ios`, `android`,
  `prefs`, `observe`, `camera`, `lease`), types of modules that are still there; moving it would
  move them. A crate below `sim-api` takes `&mut dyn Methods` for the calls it makes through the
  table, and keeps its own session state. Whether `Session` itself becomes generic is step 2's
  question, once the first leaf shows what it needs.
- The one thing `shutdown` reached up for, stopping the setup step on a second signal
  (`tooling::setup::signal_active_group`), is a hook (`on_hard_exit`) that `sim-api`'s `watch`
  fills in; the end-to-end shutdown tests, which run the real method table in a child process,
  stay in `sim-api` (`shutdown_tests.rs`).

`cargo test -p simee-api --no-run -j 4 --timings`, a clean target dir (dependencies fetched
first), a 4-CPU, 7 GB Linux VM, 2026-12-12, no incremental output and no debug info
(`scripts/low-disk.sh env`), one clean run each (not the quiet-host protocol: a development log,
the same VM and day for both rows). The edit rebuild appends one comment line to
`crates/sim-api/src/lib.rs`, then the same command, three runs:

| Measurement | Before (`eb11fe3b`) | After | Change |
|---|---|---|---|
| Clean `simee-api` test build, wall | 180 s | 153 s | none claimed (one run each; the VM's spread is larger) |
| `simee-api` lib unit | 31.3 s | 26.2 s | |
| `simee-api` test unit | 71.0 s | 64.6 s | |
| `simee-api-core` lib unit | | 0.7 s | |
| `simee-api` edit rebuild, 3 runs | 93.4, 89.4, 88.3 s (median 89.4) | 85.9, 91.3, 96.8 s (median 91.3) | none (within spread) |

The bar for this step is no regression, and it holds. The lib and test units together are 102 s
before and 91 s after, one run each, which is inside what this VM varies by; the payoff is
step 2's, as planned. The clean `--workspace` critical path was not remeasured: the VM's 11 GB of disk does
not fit a whole-workspace test build.

#### Clean build, median of 3 (#3380)

The same command, three clean runs per commit (each in a fresh target dir, dependencies fetched
first, `scripts/low-disk.sh env`, one run after the other), on a 4-CPU, 3.8 GB Linux VM,
2026-12-17, load about 1.7 before each run (a shared cloud VM: a development log, not the
quiet-host protocol). "Before" is `ffdec9e0`, the parent of #3407; "after" is #3407 (`b41efe3f`);
"now" is `54af005a`, which has steps 2a to 2d as well. Only `-p simee-api` was measured: the
whole workspace's test build does not fit this VM, so the `--workspace` critical path is still
open (needs a host with the disk).

| Measurement (`cargo test --no-run -p simee-api --timings -j 4`) | Before | After #3407 | Now |
|---|---|---|---|
| Clean build, wall, 3 runs (median) | 266, 250, 269 s (**266 s**) | 244, 241, 250 s (**244 s**) | 264, 273, 272 s (**272 s**) |
| `simee-api` lib unit (median) | 32.9, 30.6, 32.4 s (**32.4 s**) | 31.2, 27.7, 29.2 s (**29.2 s**) | 30.5, 26.6, 29.2 s (**29.2 s**) |
| `simee-api` test unit (median) | 79.4, 77.1, 81.0 s (**79.4 s**) | 66.3, 67.7, 71.2 s (**67.7 s**) | 62.3, 58.5, 64.9 s (**62.3 s**) |
| `simee-api-core` lib unit | | 1.0 s | |

#3407 lowers the test unit by 11.7 s (15%) and the clean build by 22 s (8%), so the step is not a
regression; the wall time includes the other crates' builds, which did not change, and the 3-run
spread is 19 s. "Now" is slower on the wall than "after"; this run did not look into why (the workspace gained
`simee-api-tooling`, 6.5 s, and other code since), and the 3-run spread is 19 s. The test unit
keeps falling as leaves leave: 79.4 s, 67.7 s, 62.3 s.

`record` and `transcode` moved next (step 2e). `scene_record` and `scene_play` still wait for the
scene code they use to move first (#4336).

### Split step 2a: `sim-api-camera` (#3423)

`camera` and `camera_device` (4,763 lines with their tests) moved to a crate below `sim-api`
(`simee-api-camera`; `camera` is its `lib.rs`, `camera_device` its `device`). `sim-api` re-exports
it as `camera`, so no path in it or in a caller changed. The first leaf showed what a leaf needs
of the rest, which the table above undercounted:

- `launchd_env` (451 lines, pure) moved down into `sim-api-core`: the CarPlay and icon-drag shims,
  the shaper and `ios` use it too.
- `forward` could not move (the recorder uses it, and it names `Client` and the table). What the
  camera takes from `forward` and `lib.rs` (`serving`, `is_desktop`, `serves_on`, the two sockets,
  the handshake with another server, a simulator's surfaces) is one trait, `Process`, that
  `sim-api` implements in `camera_host.rs`; `Peer` is a connection after the handshake.
- The `Session` it read (`s.android`, `s.ios`, `s.camera`, the device sets) is another,
  `Ctx: Methods`, whose `camera_and_ios` hands out the two borrows together. The iOS backend is
  an `IosHost` the camera already had a trait for; `Backend`, which wraps it, moved to `camera_host.rs`.
  `Session` itself stays in `sim-api`: step 2's question was whether it becomes generic, and for a leaf
  that is a trait object, not a type parameter.
- The feeds live in a static, so they hold the `&'static dyn Process` they were first made with.
- Tests: 55 stay with the module and run through `testing::TestCtx`, a session without the table
  (an AVD's name or a simulator's UDID resolves, nothing else), over the module's fakes (`testing`,
  behind the `testing` feature so `sim-api`'s tests share them). 14 need the real table or this
  process and are `sim-api`'s `camera_tests.rs`: `boot`'s camera flags, the schema and docs check,
  and the real handshake rules; `camera_host.rs` keeps the one test of a Windows-only helper. The
  tests of a call to another server run in the crate against `TestProcess`, which speaks JSON
  lines with no handshake; `camera_tests.rs` has their real-handshake counterparts.

`cargo test -p simee-api --no-run -j 4 --timings`, a clean target dir (dependencies fetched first),
a 4-CPU, 7 GB Linux VM, 2026-12-12, no incremental output and no debug info (`scripts/low-disk.sh env`),
one clean run each, before at `origin/main` (`82b4d5ad`) and after in a separate target dir (not
the quiet-host protocol: a development log, the same VM and hour for both rows). The edit rebuild
appends one comment line to `crates/sim-api/src/lib.rs`, then the same command, three runs:

| Measurement | Before (`82b4d5ad`) | After | Change |
|---|---|---|---|
| Clean `simee-api` test build, wall | 150 s | 141 s | -6% (one run each; the VM's spread is about this size) |
| `simee-api` lib unit | 24.1 s | 21.8 s | -2.3 s |
| `simee-api` test unit | 59.0 s | 54.6 s | -4.4 s |
| `simee-api-camera` lib unit | | 1.3 s | |
| `simee-api` edit rebuild, 3 runs | 81.8, 85.8, 99.9 s (median 85.8) | 75.2, 79.1, 76.7 s (median 76.7) | -11% median |

The edit rebuild is the number that decides whether leaf extraction pays: its median drops 9 s
(the lib and test units together lose 6.7 s of 83 s), about the share of the unit that left. With
three rebuilds a side on a shared VM that is a direction, not a result.

### Split step 2b: `simee-prefs-links` (#3424)

`prefs` (with its Android and iOS backends, `plist` and the feed) and `links` (with `records` and
`wear`) moved to one crate below `sim-api` (`simee-prefs-links`, about 11,000 lines with their
tests), together because `links` uses `prefs`' dates. `sim-api` re-exports both, so no path in it
or in a caller changed. What reached back up became a seam:

- `links` already ran against two host traits, `PairHost` (CoreSimulator's pairs) and `RecordHost`
  (devices, files, forwards and adb). The traits, every method and the Wear OS code moved; the
  `Hosts` adapter over `Session`, `resolve` through the table, `reconcile`, the export's hints and
  `delete`/`companion`/`link_new` stay in `sim-api`'s `links.rs`.
- `prefs`' session picks the backend of a non-default iOS device set from `ios::Session`'s set and
  connection opener. The crate takes the set and the opener (`Session::backend_in_set`);
  `sim-api`'s `SessionExt::backend_on` reads them off its iOS session. `PerSet`, `MAX_SETS` and
  `Opener` moved with it.
- Tests that call the method table (`help`, the deprecation warning's wire reply, the schemas, a
  session with the fake backend) stay in `sim-api` (`prefs_tests.rs`, `links.rs`'s two registry
  tests); the fake backend reaches them through the crate's `testing` feature. The rest moved with
  their modules.
- The in-device tool `native/prefstool.m` and `prefs/ios/prefswatch.m` moved with the crate and
  keep their relative `include_str!` paths; the macOS-only test that builds `prefswatch_test.m`
  from `CARGO_MANIFEST_DIR/src/prefs/ios/` finds it in the new crate (not run on this Linux host;
  it is in `.config/macos-tests.txt`'s run).

`cargo test -p simee-api --no-run -j 4 --timings`, a clean target dir (dependencies fetched
first), a 4-CPU, 7 GB Linux VM, 2026-12-12, no incremental output and no debug info
(`scripts/low-disk.sh env`), one clean run each, both trees built one after the other on the same
VM and day (a development log, not the quiet-host protocol). The edit rebuild appends one comment
line to `crates/sim-api/src/lib.rs`, then the same command, three runs:

| Measurement | Before (`782bfd39`) | After | Change |
|---|---|---|---|
| Clean `simee-api` test build, wall | 151 s | 142 s | none claimed (one run each) |
| `simee-api` lib unit | 23.1 s | 22.1 s | |
| `simee-api` test unit | 64.0 s | 53.3 s | 10.7 s less |
| `simee-prefs-links` lib unit | | 3.2 s | |
| `simee-api` edit rebuild, 3 runs | 89, 88, 92 s (median 89) | 77, 76, 73 s (median 76) | 13 s less (15%) |
| `simee-api` edit rebuild, lib unit (3 runs, median) | 25.3, 24.9, 26.7 s (25.3) | 22.2, 22.2, 20.5 s (22.2) | |
| `simee-api` edit rebuild, test unit (3 runs, median) | 62.7, 62.8, 64.3 s (62.8) | 55.2, 53.1, 51.9 s (53.1) | |

The edit rebuild is the first row where a split pays: a `sim-api` edit no longer recompiles the
moved modules' lib and test code, and the new crate's own test unit (not built by this command)
only rebuilds when it changes. `cargo nextest run -p simee-api -p simee-prefs-links` passes 2,110
tests on the merged tree.

### Split step 2c: `simee-api-tooling` (#3425)

`tooling` (with its Apple half and setup, check, change and cleanup submodules), `storage` (with
`storage_dedupe`, `storage_leftovers`, `storage_runtimes` and `storage_trim`) and `sizer` moved to one
crate below `sim-api` (`simee-api-tooling`, about 15,000 lines with their tests). `sim-api`
re-exports `tooling` and `storage`, so no path in it or in a caller changed. The issue's list
undercounted what the cluster reaches back for; what it found:

- `Session` is one trait, `Ctx: Methods`, that `sim-api` implements in `tooling_host.rs`: the Android
  backend's environment, the state directory (a test's fake one there), the processes a test lists
  instead of the host's, and the two things the recorder answers (the recordings directory under the
  perf store, and whether a process is writing a recording). The 55 table paths turned out to be all
  `call`, so `Methods` was wide enough: no `Session` field is read through the table.
- `bounded` (child processes with a time limit) and `process::alive` (signal 0, taken out of
  `inspect`) moved down into `sim-api-core`: `doctor`, `inspect` and the cluster all use them.
- `prefs::ios::state` (`storage_trim`'s device-state read) is `simee-prefs-links`' now, so the crate
  depends on it, not on a hook.
- `doctor`'s `whpx_report` moved into `tooling` (the crate takes `emu-whpx` on Windows, `sim-api`
  drops it); `doctor` calls it there.
- The daily background check (`tooling::check::start_daily`) used to build a `Session` of its own; it
  takes a function that makes one, which `sim-api`'s two `serve` entries pass.
- Tests: they stay with their modules (2,211 `#[test]`s before and after across the three crates). The
  tests of `storage` that create, clone and delete devices through the real table (`storage_tests.rs`, 13) and the one of the inventory's Apple half on a
  non-macOS host (`tooling_host.rs`) stay in `sim-api`.

`cargo test -p simee-api --no-run -j 4 --timings`, a clean target dir (dependencies fetched first), a
4-CPU, 7 GB Linux VM, 2026-12-13, no incremental output and no debug info (`scripts/low-disk.sh env`),
one clean run each, before at `origin/main` (`ef262ebe`) and after in a separate target dir, one after
the other (not the quiet-host protocol: a development log). The edit rebuild appends one comment line
to `crates/sim-api/src/lib.rs`, then the same command, three runs:

| Measurement | Before (`ef262ebe`) | After | Change |
|---|---|---|---|
| Clean `simee-api` test build, wall | 146 s | 139 s | -5% (one run each; the VM's spread is about this size) |
| `simee-api` lib unit | 22.4 s | 19.0 s | -3.4 s |
| `simee-api` test unit | 54.5 s | 47.9 s | -6.6 s |
| `simee-api-tooling` lib unit | | 5.2 s | |
| `simee-api` edit rebuild, 3 runs | 72.0, 76.1, 73.4 s (median 73.4) | 64.3, 62.2, 62.2 s (median 62.2) | -11 s (-15%) |
| `simee-api` edit rebuild, lib unit (3 runs, median) | 20.4, 21.8, 20.0 s (20.4) | 17.8, 16.9, 17.9 s (17.8) | |
| `simee-api` edit rebuild, test unit (3 runs, median) | 51.0, 53.7, 52.9 s (52.9) | 46.0, 44.9, 43.9 s (44.9) | |

As in step 2b the edit rebuild is where it pays: a `sim-api` edit no longer recompiles the moved
modules' lib and test code, and the new crate's own test unit (not built by this command) rebuilds only
when it changes.

### Split step 2d: `simee-api-stream` (#1656)

`stream` (3,272 lines with its tests) moved to a crate below `sim-api` (`simee-api-stream`; `stream` is
its `lib.rs`). `sim-api` re-exports it as `stream`, so no path in it or in a caller changed; the
recorder (`record`, 11 modules) keeps using `Clock`, `Media`, `Target`, `lookup`, `hub_opener` and
`opt_int` through that path, so the cluster left without dragging `record` along. What reached back up
is one trait, `Ctx: Methods`, that `sim-api` implements in `stream_host.rs`:

- `device_set`: the iOS device set of the call (`s.ios.set()`), asked before `info`.
- `input_session`: a fresh session for a stream's input thread, which calls `touch`, `key` and the rest
  through the table. The streams' process-wide registry is made on the first `call::<C>`, so the
  session type is a type parameter of `call`, not of `Streams`.
- The two lookups (`info`, `screen`) go through `Methods::call`; call cancelation is `sim-api-core`'s
  `progress`.
- Tests: 43 stay with the module and 3 need the real table (routing and catalog, the docs check, a
  lookup on a session with a fake Android backend): `sim-api`'s `stream_tests.rs`. 46 `#[test]`s before
  and 46 after. `shutdown_tests.rs` starts a fake stream in a child process; its fakes are the crate's
  `testing` feature (`testing.rs`, unix), which also exposes `Streams::with_hubs` and
  `Connected::new` for the recorder's tests.

`cargo test -p simee-api --no-run -j 4 --timings`, a clean target dir (dependencies fetched first), a
4-CPU, 7 GB Linux VM, 2026-12-13, no incremental output and no debug info (`scripts/low-disk.sh env`),
one clean run each, before at `origin/main` (`62d69ed4`) and after in a separate target dir, one after
the other (not the quiet-host protocol: a development log). The edit rebuild appends one comment line
to `crates/sim-api/src/lib.rs`, then the same command, three runs:

| Measurement | Before (`62d69ed4`) | After | Change |
|---|---|---|---|
| Clean `simee-api` test build, wall | 149.2 s | 154.0 s | none (one run each; the VM's spread is larger) |
| `simee-api-stream` lib unit | | 1.1 s | |
| `simee-api` edit rebuild, 3 runs | 74.8, 76.5, 74.8 s (median 74.8) | 71.6, 72.1, 72.7 s (median 72.1) | -2.7 s (-4%) |
| `simee-api` edit rebuild, lib unit (3 runs, median) | 19.9, 21.4, 20.9 s (20.9) | 19.1, 19.8, 20.6 s (19.8) | |
| `simee-api` edit rebuild, test unit (3 runs, median) | 54.7, 54.8, 53.7 s (54.7) | 52.2, 51.9, 51.9 s (51.9) | |

The win is smaller than steps 2b and 2c (about 4% of an edit rebuild against 15%), as the moved
module is a fifth the size of theirs. The clean build row is unchanged within the VM's spread.

### Split step 2e: `simee-api-record` (#4336)

`record` and `transcode` (about 20,900 lines with their tests) moved to a crate below `sim-api`:
`record/mod.rs` is its `lib.rs`. `sim-api`'s `record.rs` re-exports what its callers use, so no path
in them changed. What a recording needs of its process is the `Host` trait (a session, the build's
identity, the wire of `owner.sock`, the catalog), which `record.rs` implements. Owner-only files,
process groups, the performance store's folder and the native/stock runner went to `sim-api-core`
first, because both sides use them. Tests that need the method table are `sim-api`'s
`record_tests.rs`.

The edit rebuild of `cargo test -p simee-api --no-run -j 4 --timings` (one comment line appended to
`crates/sim-api/src/lib.rs`), before at `origin/main` (`d9da5c9b7`) and after in turn, three runs each,
on a shared 16-CPU Mac (Apple M3 Max), 2026-12-28. Its load was 16 to 57, so only CPU seconds are
compared (a development log, not the quiet-host protocol):

| CPU seconds (user + system) | Before | After | Change |
|---|---|---|---|
| No incremental output, as CI builds | 100.2, 94.6, 93.7 (median 94.6) | 90.8, 87.0, 87.1 (median 87.1) | -7.5 s (-8%) |
| Incremental, as a local build (before at `6c5eccc2d`) | 16.6, 16.0, 16.2 (median 16.2) | 15.2, 15.0, 15.1 (median 15.1) | -1.1 s (-7%) |

The incremental rebuild took 8.4 s of wall time (median) both before and after, so a local edit
doesn't feel the split.

## Critical path and feature unification (2026-12-17, #4293)

The full log, commands and tables are in [research/cargo-critical-path.md](research/cargo-critical-path.md).
On a 4-CPU Linux VM, cold, the commands of `linux` in order (first clippy 426 s, rustdoc 275 s, codec
clippy 403 s, test build 714 s; the instrumented workspace test build 1169 s) kept 3.1 to 3.7 of 4 units
active: they are bound by CPU, and the chain matters in the last seconds, where `simee-api`'s test
unit runs with about two units beside it. The chain also runs through two C and C++ build scripts
(`aws-lc-sys` 132 s, `openh264-sys2` 243 s). A Mac was not measured; the host was shared, so wall times
carry about 20% noise.

Feature unification was the one rebuild between commands: `num-traits/i128` (turned on by the codec
crates) and `regex-syntax`'s `default` (turned on by proptest) differed between clippy, the codec
clippy and rustdoc, so the codec clippy re-checked 26 workspace crates (836 s of unit time, 68 units).
Both features are now named on `simee-core`'s normal dependencies (root `Cargo.toml`, "Feature pins"),
and the same step re-checks 8 (369 s, 42 units). `scripts/check-feature-unification.py` compares the
commands' unit graphs and fails on a new case; CI's `checks` job runs it. `ci` does not force a second
build in any job. The follow-ups are filed under #3309.

## One test binary per crate (#1656)

Every `tests/*.rs` file is a crate of its own: compiled alone, linked alone, with its own copy of the
test harness and of whatever it pulls from the crate. A Linux profile of a `sim-core` edit
(nightly `-Zself-profile`, 4 vCPUs, rust-build#315) shows linking at 36% of the CPU time of the
rebuild (96 links, median 0.7 s each), against 3% of a clean build. `simee-prototype` has 28 test
files; as one binary (`tests/it/main.rs`, a `mod` line per file, the files moved into `tests/it/`;
a new file there needs a `mod` line, and a new `tests/*.rs` would still be a binary of its own):

| `cargo nextest run -p simee-prototype --no-run`, 3 rounds alternated | 28 binaries | 1 binary |
|---|---|---|
| clean | 69.0 s (68.7–70.7) | 58.6 s (58.4–60.5) |
| after a one-line edit in `src/lib.rs` | 4.95 s (4.8–5.1, 6 runs) | 3.65 s (3.4–3.9, 6 runs) |
| `target/debug` | 1,436 MB | 697 MB |

The test run is unchanged (nextest runs a process per test): 388 tests before and after. The names
change: `embed_export::every_valid_spec_...` in binary `it`, which `.config/nextest.toml`'s override
for the two corpus tests now says. The published row, taken through the quiet-host gate on the whole
workspace's test build, is [Build times](benchmarks.md#one-integration-test-binary-for-simee-prototype-1656).

Not done: the other crates with several test files (`apps/simee` 13, `sim-rtc` 5, `apps/emu` 5,
`sim-encode` 4, `sim-coresim` 4). `apps/simee`'s e2e files serialize on statics and a nextest test
group (`binary(e2e)`, `.config/nextest.toml`), so they need care; the rest is mechanical.
