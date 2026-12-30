# website: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

the public site, a Rune app in web document mode and its own workspace (like `desktop/`): `content.rs` (the README sections and `docs/*.md` it publishes, link and anchor rewriting)

- `demos.rs` (live streams via `public/live.js`); `scripts/build.sh` writes `website/dist` (wasm plus each page's static HTML); deployed to Fly by `.github/workflows/website.yml`. `media/` is the live demo's MediaMTX relay on Fly (`website-media.yml`), fed by `scripts/live-demo.sh`. Its copy carries no number of its own: measured claims come from the README and docs. Docs: `website/README.md`.
- `devices.rs` (drawn from `sim-core`'s form factor matrix)
- `docs.rs`
- `gem.rs` (the simee mark: an eight-sided gem turned about its vertical axis, flat-shaded and drawn as one Rune canvas of projected facets)
- `home.rs`
- `pages.rs` (the pages under the landing page's headline: Benchmarks, Debugging and Limitations, each quoting the README or a doc with captions and links)
- `tests.rs` (the site's tests: every page builds the same tree at every breakpoint, routes round-trip, every doc has a title and summary, links resolve, and the link preview and canonical origin in the head template)
- `theme.rs` (light and dark: the system's by default or the reader's choice, kept in `localStorage` (`simee-theme`) and mirrored onto `<html data-theme>` for the static page's CSS)
- `tokens.rs` (the site's tokens: a typeset paper, white page, black ink, CMU Serif and IBM Plex Mono, rules instead of boxes, the gem's green for links; kept in step with `index.html`'s CSS)
- `ui.rs` (the frame every page shares: running head with the theme toggle, footer rule, numbered sections, captions, links and Markdown in the paper's style)
