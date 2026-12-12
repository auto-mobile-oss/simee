# wear-tray

Wear OS 7.0 (API 37) notification stream captures (384 and 454 round), copied byte for byte from
AutoMobile at commit `70ee1eb20e`, `test/fixtures/wear/systemtray/`, with its `provenance.jsonc`
(`test/fixtures/wear/provenance.jsonc`) and its Apache-2.0 `LICENSE`. The CtrlProxy hierarchy JSON
is read by the test-only converter in `src/wear_tray/tests.rs`; the XML by `sim_a11y::uiautomator`.
