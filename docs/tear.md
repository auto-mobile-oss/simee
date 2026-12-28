# Model tests with Tear

[Tear](https://github.com/anomalyco/tear) (MIT) runs real code through seeded sequences of
actions and checks named invariants after each step. It shrinks a failure to its shortest sequence
and prints a `tpbt1_` token that replays it. simee's models live in [`tear/`](../tear/README.md):
one host binary that serves every model to `tear test`, driving simee's own crates with nothing
mocked. This page covers running them, writing one, what CI does with them, and where Tear doesn't
fit. The table of models, and what each one found, is in [tear/README.md](../tear/README.md).

Tear complements simee's other tests:
- Unit tests check one case.
- `crates/sim-prototype/tests/it/properties.rs` uses proptest to check a pure function over many
  inputs.
- A Tear model checks a stateful component over sequences of operations: locks, queues, journals,
  protocol state machines, decoders that keep state between messages.

## Setup

`tear/` is its own workspace, like `desktop/`, because `tear-host` is a git dependency (Tear's
crates aren't on crates.io). It is pinned to a commit in `tear/Cargo.toml`. The CLI must speak the
same protocol, so install it at that commit:

```bash
scripts/tear.sh install      # cargo install --locked --git https://github.com/anomalyco/tear --rev <pin> tear-cli
```

Tear's `install.sh` and its npm package (`@anomaly/tear`) also ship the CLI. Its prebuilt Linux
and macOS assets had no published SHA-256 when this was written, and the CLI must match the
pinned `tear-host` anyway. So build from source at the pin. To bump Tear, change the `rev` in
`tear/Cargo.toml` and refresh `tear/Cargo.lock`. Then run `scripts/tear.sh install` and every
model, with its planted bug, before committing.

Tear needs a Rust with edition 2024. The repository's pinned toolchain has it. The models run on
Linux and macOS. They use `flock`, Unix sockets and real threads, so Windows is out of scope, and
`tear/` is not part of the main workspace's Windows build.

## Running

Always go through `scripts/tear.sh`:

```bash
scripts/tear.sh test --runs 200 --seed 1             # every model
scripts/tear.sh test --test journal --runs 2000      # one model
scripts/tear.sh test --test redir --masks run        # fail on a known bug instead of skipping it
scripts/tear.sh plant --runs 300                     # every model's planted bug: each must fail
scripts/tear.sh test --test hpack --replay tpbt1_... # one failure, exactly (add --twice to compare)
```

The wrapper builds `tear/` with `cargo build --locked` before every run and passes `--no-build`.
At the pinned commit, `tear test` decides from file times whether its binary is fresh, and it
watches only the crate's own `src/`. A change in a path dependency (`sim-api`, `emu-vmm`, ...) or
in `Cargo.lock` would run the old binary and could pass falsely
([anomalyco/tear#7](https://github.com/anomalyco/tear/issues/7)). Tear's later fix still skips
lockfile-only changes. The wrapper also tells Tear where cargo put the binary: Tear looks in
`$CARGO_TARGET_DIR` or `<git root>/target`, and doesn't read a `build.target-dir` from cargo's
config. A build that fails because `tear/Cargo.lock` is stale (a path dependency gained a
dependency) says how to refresh it.

Exit codes are Tear's: 0 pass, 1 a failure, 2 inconclusive, 3 a build or usage error.

`--seed` fixes the sequence of trials, so a run can be repeated exactly. `--time 75m` stops
starting trials after that long. `--keep-going` collects distinct failures instead of stopping at
the first.

## Writing a model

Tear's own guide is `tear skill`. In simee:

1. **One target per model**, in `tear/src/<name>.rs`, registered in `tear/src/main.rs` and given
   one line in `tear/MAP.md` and a row in `tear/README.md`.
2. **Drive the real code.** Where it's private, add a narrow seam behind a `tear` cargo feature
   (`sim-api` and `emu-vmm` have one), never a copy of the logic. Where the code under test is glue in a crate
   the model can't link (`sim-api`'s `Session`), mirror that glue in a few lines and cite
   `file:line`, as `journal` does with `revert_one`.
3. **Two to a dozen actions, a few named invariants.** Check an invariant in the host's `act` (the
   app's own view) or in the test's `reply` (what the model expects). Keep model state only for
   what the code can't show.
4. **Prefer deterministic interleavings.** Put the interleaving in the actions: a `Deliver { n }`
   that hands bytes over in pieces the model picks, a writer whose writes run between a reader's
   calls (`audio-tee`). Then a replay is exact.
5. **Plant a bug** (`bug: Some(BUG)` in `TestInfo`, chosen with `ctx.bug`) that breaks an
   invariant, and check that `scripts/tear.sh plant` fails on it. A model whose planted bug passes
   proves nothing, and the nightly run fails on it.
6. **A real bug a model finds** gets an issue with the shrunk trace and replay token. Fix it in its
   own commit with a regression test. If the fix is larger, mask the bug with
   `Failure::known_bug(name).with_issue("#N")` so runs keep exploring past it. The fix removes the
   mask.

## Limits

- **Threads Tear doesn't schedule.** `round` and `parallel_round` run actions on real OS threads.
  Their order is the OS's and isn't recorded in the replay token
  ([anomalyco/tear#76](https://github.com/anomalyco/tear/issues/76)). A replay of such a failure
  reproduces it only sometimes (`clock-gate` did, about a third, until its planted bug held the lost worker in its guest section), and `--twice` may diverge. The same
  goes for work an app hands to its own thread over a channel: Tear never sees that queue, so runs
  pass without proving anything about the order it dequeues in. Don't count such a model as
  coverage of ordering. Make the scheduling seam explicit (the action decides who runs next), or
  write the gap in the model's doc comment and in its issue.
- **Wall-clock waits.** Code that sleeps or times out (a 10 s lock wait, a 5 s shutdown) makes runs
  slow. Offer the action only when it can't wait (`state-lock` takes only a free lock), or give the
  code an injectable clock.
- **Stateless functions.** A parser with no state between calls gains little from sequences. A
  unit test or proptest over its inputs is the better tool. Tear pays off where a later step
  depends on an earlier one.
- **Devices.** Nothing here boots a device. Code that needs one (CoreSimulator, a guest) is
  modeled at its pure seam, or not at all.

## In CI

Tear stays out of pull request CI (owner decision, 2026-12-11, #3362). Run the models on the pull
request that changes modeled code, and say so in its description. `.github/workflows/tear-nightly.yml`
runs every night on Linux:

1. `scripts/tear.sh test --runs 2000 --seed 1 --time 75m --keep-going`. The seed is fixed, so a
   night's failure repeats with the same command. The 70 models took 42 minutes for all their runs (2026-12-25, `ubuntu-latest`), and a busy
   runner takes longer. The summary says "time budget reached" for a model that was cut short: raise `--time` then, and the job's `timeout-minutes`.
2. `scripts/tear.sh plant --runs 2000`: every model's planted bug must still fail. Each stops at its first failure, so only a bug
   that isn't found takes them all.
3. The job summary lists each model's result, with the failed assertion and the replay command.
   The log and Tear's JSON report are uploaded as the run's artifact.

It isn't in `ci-ok`, and nothing waits for it. Run it on a branch, for one model, another seed or a
replay token from a failure:

```bash
gh workflow run tear-nightly.yml --ref "$BRANCH"
gh workflow run tear-nightly.yml --ref "$BRANCH" -f test=journal -f runs=5000 -f seed=7
gh workflow run tear-nightly.yml --ref "$BRANCH" -f test=hpack -f replay=tpbt1_...
```
