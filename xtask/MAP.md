# xtask: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

`cargo xtask check [--quick|--all]`: `scripts/check.sh`'s steps as a Rust program that runs on every host, Windows included (no bash). `.github/workflows/windows.yml` runs it.



- `bound.rs` (the per-step time budget: defaults per step, the `SIMEE_CHECK_STEP_TIMEOUT` override in seconds, and `run_bounded`, which kills a step past its budget with its process tree: a process group on unix, a Job Object on Windows) and `stop_on_signals`, which passes SIGINT/SIGTERM on to the running steps' groups
- `desktop_app.rs` (`cargo xtask desktop-app [--open]`: the release desktop built in its own target directory on every host, as a Windows folder with exe and README, a bare exe on Linux, `scripts/desktop-app.sh` on macOS; the per-host plan is pure data)
- `lanes.rs` (how `cargo xtask check` spends the CPUs: the cargo steps in order beside a few threads of light steps, and the CI scopes (`scripts/ci-scope.py changes`) that skip clippy, rustdoc and the tests a change cannot reach)
- `prototype_models.rs` (`cargo xtask prototype-models [--check]`, #4056: the Kotlin and Swift prototype models under `ondevice/`, written from sim-prototype's contract; the test `the_committed_models_are_current` fails when either file is stale). In `prototype_models/`: `capabilities.rs` (the lists of what each renderer advertises, from `prototype-capabilities.json`), `contract.rs` (an order-keeping JSON reader and the rule tree), `node_action.rs` and `selection.rs` (which definitions become models, their names, docs, native types and defaults), `render.rs` (objects, fields, identifiers), `unions.rs` (tagged unions) and `tests.rs`
