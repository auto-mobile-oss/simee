# crates/sim-whep-tests: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

not published; Chromium WHEP playback tests (#268): `display.rs` (a synthetic device: an emulator's display socket serving a screen the test controls)

- `mcp_view.rs` (the MCP App view's own stream in Chromium, no media server: `simee-mcp`'s `/stream.avcc` decoded by `app.html` under a fake Apps host, #1175)
- `publish.rs` (that display through `AndroidSource`, the host's encoder and the WHIP publisher, stages timed, a stall switch), `chrome.rs` and `cdp.rs` (headless Chromium on a temporary profile, a blocking DevTools client), `viewer.rs` with `player.js` (a WHEP player page and its snapshots)
- `timeline.rs` (stage percentiles, freeze detection, color comparison), and the MediaMTX harness of `simee-rtc`'s tests by path. Linux needs the encoder (`sim-encode`'s `openh264`, on by this crate's `--features openh264` or any package's that enables it; the tests ask `sim_encode::host_encoder`, never their own feature) and, for the WHIP tests, the DTLS backend (this crate's `openh264`); tests print SKIP without Chromium or MediaMTX unless `SIMEE_REQUIRE_CHROME` / `SIMEE_REQUIRE_MEDIAMTX` is set. Docs: `docs/streaming.md` "Chromium playback tests".
