# website: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

the public site, a Rune app in web document mode and its own workspace (like `desktop/`): `content.rs` (the README sections and `docs/*.md` it publishes, link and anchor rewriting)

- `demos.rs` (live streams via `public/live.js`); `scripts/build.sh` writes `website/dist` (wasm plus each page's static HTML); deployed to Fly by `.github/workflows/website.yml`. `media/` is the live demo's MediaMTX relay on Fly (`website-media.yml`), fed by `scripts/live-demo.sh`. Its copy carries no number of its own: measured claims come from the README and docs. Docs: `website/README.md`.
- `devices.rs` (drawn from `sim-core`'s form factor matrix)
- `docs.rs`
- `home.rs`
