# xtask: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

`cargo xtask check [--quick|--all]`: `scripts/check.sh`'s steps as a Rust program that runs on every host, Windows included (no bash). `.github/workflows/windows.yml` runs it.



- `desktop_app.rs` (`cargo xtask desktop-app [--open]`: the release desktop built in its own target directory on every host, as a Windows folder with exe and README, a bare exe on Linux, `scripts/desktop-app.sh` on macOS; the per-host plan is pure data)
