# Cargo's critical path, pipelining and feature unification (#4293)

Where the workspace's cargo time goes on a 4-CPU Linux host, in the order CI's `linux` and
`linux-coverage` jobs run it. Measured 2026-12-17. A development log, not a published result: the
host was a shared VM and the quiet-host protocol ([bench-protocol.md](bench-protocol.md)) was not
used, so [benchmarks.md](../benchmarks.md) does not quote it. The same step took 426 s in one cold
run and 522 s in another, so read wall times to about 20% and the unit counts and unit seconds as the
stable numbers. No Mac was available: the macOS rows the issue asks for are not measured.

Machine: Intel Xeon 2.40 GHz VM, 4 vCPUs, 8 GB RAM, Linux 6.1, rustc 1.99.1, `CARGO_BUILD_JOBS=4`,
`CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0`, the `ci` profile, cold target directory, the
steps run one after another on one target directory.

## Result

- **Every step is bound by CPU, not by the chain of crates.** Averaged over the run, 3.1 to 3.7 of 4
  units were active (3.97 in the instrumented build). Cutting a crate off the critical path moves
  wall time only where the chain runs with idle CPUs beside it; the chains below do that in the last
  seconds of a step, not before.
- **One fix landed, from the feature-unification count.** `num-traits/i128` (turned on by the codec
  crates) and `regex-syntax`'s `default` (turned on by proptest, a dev-dependency) were enabled in one
  command and not the next. The `num-traits` flip rebuilt `simee-core` and everything above it in the
  second clippy: 26 workspace crates, 836 s of unit time. See [Feature unification](#feature-unification).
- **Three C and C++ builds sit on the critical path of a clippy.** `aws-lc-sys` (132 s and 163 s in
  two cold runs), `openh264-sys2` (243 s and 101 s). They are build-script runs, so a clippy pays for
  them, and their time depends on how many jobserver tokens the rest of the build leaves them.
- **The tail of every step is `simee-api`'s test unit** (91 to 221 s with about two units active
  beside it). That is the split #3380 and #3309 are doing, now with the seconds attached.
- **None of the three pipelining blockers the issue lists is present**, but a dev-dependency cycle
  holds `simee-api`'s test unit back about 30 s. See [Pipelining blockers](#pipelining-blockers).
- **`ci` does not force a second build** in any CI job. See [Profile check](#profile-check).

## Reproduce

```bash
# One target directory, the commands of the `linux` job in order; each writes target/cargo-timings/.
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_BUILD_JOBS=4
F=simee/openh264,simee/hevc,simee/vp9,simee/av1
FA=$F,simee-emu/openh264,simee-emu/hevc,simee-emu/vp9,simee-emu/av1
cargo clippy --locked --all-targets --profile ci --timings -- -D warnings
RUSTDOCFLAGS='-D warnings' cargo doc --locked --workspace --no-deps --profile ci --timings
cargo clippy --locked --workspace --all-targets --features $FA --profile ci --timings -- -D warnings
cargo nextest run --no-run --locked -p simee-encode -p simee-camera -p simee-netshape -p simee-mcp \
  -p simee-api -p simee --features $F --cargo-profile ci --timings

# The instrumented build `linux-coverage` runs. `cargo llvm-cov nextest --no-run` is deprecated and
# fails (it looks for profiles), so take the instrumentation's environment and build with nextest.
eval "$(cargo llvm-cov show-env --export-prefix)"
cargo nextest run --locked --workspace --cargo-profile ci --no-run --timings

# The chain, the idle CPUs beside it, the slowest units and build-script runs of one report.
python3 -I scripts/cargo-timings-chain.py target/cargo-timings/cargo-timing-<stamp>.html

# Feature unification: compares every dependency's features across the commands, compiling nothing.
python3 -I scripts/check-feature-unification.py
```

`scripts/cargo-timings-chain.py` walks back from the last unit to finish; each unit's predecessor is
the unit whose finish (or, for a pipelined dependency, whose metadata) unblocked it last.

## Per step, before the fix (cold, in order)

| Step | Wall | Units | Unit seconds | Active on average |
|---|---|---|---|---|
| clippy `--all-targets` | 426 s | 450 | 1549 | 3.65 |
| rustdoc `--workspace --no-deps` | 275 s | 96 | 844 | 3.13 |
| clippy with the codec features | 403 s | 205 | 1379 | 3.43 |
| `nextest --no-run` (the feature crates) | 714 s | 245 | 2277 | 3.21 |
| `nextest --no-run` (`tls`/`inspect` off) | 577 s | 62 | 1348 | not recorded |
| instrumented `nextest --no-run`, whole workspace | 1169 s | 356 | 4566 | 3.97 |

The last two rows share a target directory with the rows above them here; CI runs them in other jobs
with their own caches, so a CI job starts from the rows' own cold or warm state, not from this
sequence. The instrumented build is 190 workspace units at 3863 s and 166 dependency units at 703 s:
85% of its CPU is the workspace's own crates, so a dependency cache would not touch it. Its slowest
units: `simee-core` lib test 436 s, `simee-api` lib test 338 s, `simee-prototype` 254 s and its lib
test 219 s, `simee-body` lib test 249 s and lib 114 s. `simee-prototype` and `simee-body` are at
`opt-level = 2` in `Cargo.toml` for their tests' sake, which an instrumented build pays for too; I did
not measure the same build with them at 0, so that is a candidate, not a finding.

## Critical chains

First clippy (426 s): `aws-lc-sys` build script (132 s, from 75 s) then `aws-lc-sys`, `aws-lc-rs`,
`rcgen`, `simee-netshape`, `simee-api-core`, `simee-prefs-links`, `simee-api-tooling`, `simee-api`
(check, 40 s), `simee-mcp`, `simee-whep-tests`, then `simee-api`'s test check (131 s, 2.9 units
active). In a second cold run the same script took 163 s and the chain was the same.

Second clippy, codec features (403 s): `openh264-sys2` build script (243 s, from 10 s), `openh264`,
`simee-camera`, `simee-api-camera`, `simee-api` (39 s), `simee-mcp`, `simee-whep-tests`, `simee-api`
test check (91 s, 1.8 active). After the fix, in a cold run: the same chain, with the script at 101 s
(it had 2 units to share the jobserver with, not 4) and the test check at 156 s: 345 s wall.

Test build (714 s): `fancy-regex`, `simee-prototype` (149 s), `simee-api` lib test (221 s, 1.9
active). Rustdoc: `simee-core` (95 s, 2.0 active), `simee-plan` (28 s).

Longest single units (cold, clippy): `simee-core` check-test 156 s, `simee-api` check-test 131 s,
`simee-core` check 86 s, `simee-emu-vmm` check-test 37 s. Proc-macros and build scripts other than
the C builds are small: the slowest ordinary build-script run was 1 s (`blake3`), and the slowest
non-workspace units are `str0m` (22 s check, 93 s built), `rustix` (16 s), `syn` (14 s).

Idle CPUs beside a chain unit of more than 5 s (fewer than 3 active): `simee-api` check-test in every
step above, `simee-core` and `simee-plan` in rustdoc. Nothing else on a chain had idle CPUs beside it.

## Pipelining blockers

- `crate-type = ["cdylib", "rlib"]`: only `website/Cargo.toml`, which is its own workspace and not
  part of these builds.
- A crate in its own `[dev-dependencies]`: none (checked by name for every crate and app; the matches
  on `sim-api-*` and `emu-*` are other crates).
- Large `build.rs`: five, `apps/emu` (97 lines), `crates/sim-encode` (31), `apps/simee` (12),
  `crates/emu-vmm` (16), `crates/emu-gfxstream` (10). None ran over 0.5 s. The build scripts that
  matter are dependencies: `aws-lc-sys` and `openh264-sys2`, above.
- **A dev-dependency cycle through a test-support crate** (the closest thing to the self-dev-dependency
  case): `simee-api`'s `[dev-dependencies]` name `simee-whep-tests` (for `display::FakeDisplay`, used
  by one test module in `src/record/tests.rs` behind `cfg(all(target_os = "linux", feature =
  "openh264"))`), and `simee-whep-tests` depends on `simee-api` and `simee-mcp`, which depends on
  `simee-api`. A dev-dependency is a dependency of every test unit of the package, so `simee-api`'s
  lib-test unit cannot start until `simee-api`, then `simee-mcp`, then `simee-whep-tests` are built.
  In the first clippy `simee-api` (check-test) started at 294.6 s, 0.4 s after `simee-whep-tests`
  finished; its other dependencies were done by about 264 s. That is about 30 s of the step's tail,
  read from the report (no run without the edge was made), with 1.8 to 2.9 units active beside it.
  `display.rs` needs only `sim_core::stream` and std, so it can live below `simee-api`. Filed.
- In the test build the same unit started at 489 s, after `simee-prototype` (149 s, at `opt-level = 2`),
  not after `simee-whep-tests` (done at 424 s): there the cycle was not what it waited for.

## Feature unification

A dependency's build key includes its features, and cargo unifies them over what one command selects.
With `--unit-graph` (`RUSTC_BOOTSTRAP=1 cargo check ... -Zunstable-options --unit-graph`, which
compiles nothing) the dependency units that differ between the commands of `linux`:

| From | To | Dependency | Feature |
|---|---|---|---|
| clippy `--all-targets` | clippy with the codec features | `num-traits` (lib and build script) | `i128`, from `num-rational` and `num-integer` under `av-data`, which the VP9, H.265 and AV1 crates use |
| clippy `--all-targets` | rustdoc | `regex-syntax` | `default`, from proptest, which only the tests of `simee-core` and `simee-prototype` select |
| clippy `--all-targets` | the `-p` test build | `regex-syntax` | the same |

What each rebuilt, counted from `Checking` and `Compiling` lines in a cold run, before the fix:

- Second clippy: 10 dependency units that the first clippy built (`num-traits` three units, then its
  dependents `serde-saphyr`, `crypto-bigint`, `crypto-primes`, `rsa`, `proptest`, `gdbstub`,
  `gdbstub_arch`: 49.7 s of unit time), and with `serde-saphyr` and `num-traits` changed, 26
  workspace crates, from `simee-core` up: 836 s of unit time, 68 units in all.
- Rustdoc: `regex-syntax`, `regex-automata`, `regex`, `fancy-regex`: 18.4 s of unit time.

The fix names both features on a normal dependency of `simee-core` (`num-traits` with `i128`,
`regex-syntax` with its defaults, in the root `Cargo.toml` and `crates/sim-core/Cargo.toml`), so
every command enables them. Neither crate is used by `simee-core`'s code; both are already in its
dependency graph, and `Cargo.lock` gains the two edges. After it, in a cold run on a fresh target
directory:

| | Before | After |
|---|---|---|
| second clippy: dependency units the first clippy already built | 10 (49.7 s) | 0 |
| second clippy: workspace crates re-checked | 26 (836 s) | 8 (369 s), the ones the codec features reach |
| second clippy: units, unit seconds | 205, 1379 | 109, 738 |
| second clippy: wall | 403 s | 347 s |
| rustdoc: dependency units the first clippy already built | 4 (18.4 s) | 0 |

The wall rows come from one run each on a host whose first clippy took 426 s and 522 s for the same
work, so the 56 s is inside the noise; the unit counts are exact. The step is now bound by its chain
(the `openh264-sys2` script, then `simee-api`'s two units), not by the rebuilt crates.

`scripts/check-feature-unification.py` fails when any dependency has other features in one of those
commands, with the crate and the feature (`scripts/test-check-feature-unification.sh` tests it on
hand-written graphs; CI's `checks` job runs both). It found both cases above before the fix. The
three commands it compares are clippy, the codec clippy and rustdoc: the `-p` subset test builds
select fewer packages, so their feature sets differ for other reasons (`syn`'s `full`, `cc`'s
`parallel`, `anstyle`) and `linux-tls-off` is a job of its own.

Not changed: `sim-api-core`, `sim-api-camera`, `sim-api-tooling`, `sim-api-stream`, `emu-avd` and
`emu-sdk` take their `testing` feature in `[dev-dependencies]` of `simee-api` and `simee-emu`. A plain
`cargo build` (no tests) builds them without it and `cargo test` with it, but no CI job runs both on
one target directory, so no rebuild between commands was found.

## Profile check

Every `cargo` command in the Linux, macOS and desktop jobs of `ci.yml`, `macos-lint`,
`post-merge-desktop-*` and `demo-render.yml` names `--profile ci` or `--cargo-profile ci`; the ones
that do not are the Windows jobs (the dev profile throughout, `CARGO_PROFILE_DEV_DEBUG` set on the
step), the wasm check (another target), `release.yml` and `cargo build --release`. No job builds
`dev` and `ci` of the same target. `ci` is not only `incremental = false` (CI also sets
`CARGO_INCREMENTAL=0`): it sets `debug = false` for the workspace's own crates, which `dev` keeps at
line tables, and it puts the three VMM crates at `opt-level = 0` for tests (`Cargo.toml`), so
replacing it by an environment variable would change the workspace crates' debug info and the VMM's
opt-level. Left alone. Locally, `cargo build` (dev) and `cargo nextest run` (test profile, which
differs from dev only in the same three VMM crates' `opt-level`) rebuild those three and what depends
on them: `simee-emu-vmm`, `-hvf`, `simee-emu`.

## Measured and not changed

- `openh264-sys2` at `opt-level = 3` (`Cargo.toml`, for the encode tests' sake, #3524) against 0,
  `cargo build -p simee-encode --features openh264 --profile ci`, one cold run each: the build-script
  run took 82.6 s and 44.1 s, the whole build 247 s and 233 s. A clippy shares that script's output
  with the test build, so it cannot take a lower opt-level for itself. The 38 s is the price of the
  faster encode tests and was left.
- `aws-lc-sys`: the C build is 132 to 163 s of the first clippy's chain. It is the crypto provider of
  rustls, rcgen and `simee-netshape` (`Cargo.toml` names why: one stack, no CMake), so replacing it is
  a decision, not a tweak. Filed.

## Follow-ups

Filed under #3309 (the epic); each with the number it rests on. `simee-api`'s test unit as the tail
of every step (91 to 221 s with about two units active beside it) belongs to the sim-api split (#3380 and its steps, under #3309)
and is not filed again.

- #4347: the `aws-lc-sys` C build on the first clippy's critical path (132 s and 163 s);
- #4348: the dev-dependency cycle `simee-api` to `simee-whep-tests` to `simee-api` (about 30 s of the first
  clippy's tail, read from its report);
- #4349: the instrumented build's CPU in `simee-core`, `simee-prototype` and `simee-body`'s test units
  (436 s, 473 s and 363 s) and whether their `opt-level = 2` belongs in the coverage job.

Not measured: a Mac, a warm cache restore, and any of the above as a change; each issue says what
measurement would settle it.
