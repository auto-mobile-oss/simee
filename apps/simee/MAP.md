# apps/simee: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

CLI: argument parsing and output formatting over `sim-api`'s methods (`record_cli.rs`: `record`, `recordings` and `recording`, the foreground `record start` being the owner of its take); `tests/e2e.rs` runs against a booted iOS device when `SIMEE_E2E_UDID` is set, `tests/e2e_android.rs` against a running AVD when `SIMEE_E2E_AVD` is; `tests/mcp.rs` runs `simee mcp` as a subprocess against a fake emulator.


