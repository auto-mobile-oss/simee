# Notice

The validator, patch protocol, revision store and event buffer in this crate are a Rust port of
AutoMobile's `src/features/prototype/*` (https://github.com/auto-mobile-oss/auto-mobile, Apache
License 2.0), at commit `c3d9a7e29f26e7e1395431c38a91af09bd82b7b8`.

- `contract/prototype-spec-contract.json` is AutoMobile's `schemas/prototype-spec-contract.json`.
  simee keeps it since (the first change is `derive`'s `first`, #4075), and `ondevice/schemas/` links to it.
- `contract/prototype-platform-permissions.json` is AutoMobile's `schemas/prototype-platform-permissions.json`; `ondevice/schemas/` links to it.
- `testdata/prototype-spec/` is AutoMobile's `test/fixtures/prototype-spec/` (the `valid`,
  `invalid`, `patch`, `revision` and `library-sensitive` directories, `corpus.json`,
  `patterns.json` and `provenance.jsonc`), with the cases simee added since. `ondevice/test/fixtures/prototype-spec/`
  links to them, so the renderers' tests and this crate read one copy (#4056).
  `testdata/corpus-baseline.txt` is this crate's own.
- `src/mock.rs` and `src/mock/` port AutoMobile's `PrototypeMockBackend.ts`, `prototypeMockCollections.ts`,
  `prototypeMockSchema.ts` and `prototypeMockBinding.ts` at commit `9064fa8e98`. `testdata/prototype-mock/requests.json`
  is `test/fixtures/prototype-mock/requests.json` from that commit, unchanged.
- `src/web_page/page.js` is the script of AutoMobile's prototype web page, unchanged: the string in
  `src/features/prototype/web/prototypeWebPageBundle.generated.ts` at commit
  `67ef9455c53454bbeb1eecc46f779772eea4ac4a`, which AutoMobile builds from `packages/prototype-web/src/page.ts`.
  `device_frames.json` is `deviceFrames.json` from the same directory and commit, and `page.css` its page's
  style rules. To take a newer script, write that string to `page.js`, copy `deviceFrames.json` with it, and
  update the commit here and the SHA-256 in `tests/it/web_page.rs`.

The Apache License 2.0 text is beside each copy (`LICENSE-AutoMobile-Apache-2.0`).
