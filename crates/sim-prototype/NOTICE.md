# Notice

The validator, patch protocol, revision store and event buffer in this crate are a Rust port of
AutoMobile's `src/features/prototype/*` (https://github.com/auto-mobile-oss/auto-mobile, Apache
License 2.0), at commit `c3d9a7e29f26e7e1395431c38a91af09bd82b7b8`.

- `contract/prototype-spec-contract.json` is AutoMobile's `schemas/prototype-spec-contract.json`,
  unchanged.
- `testdata/prototype-spec/` is AutoMobile's `test/fixtures/prototype-spec/` (the `valid`,
  `invalid`, `patch`, `revision` and `library-sensitive` directories, `corpus.json`,
  `patterns.json` and `provenance.jsonc`), unchanged, so both projects run the same cases.
  `testdata/corpus-baseline.txt` is this crate's own.
- `src/mock.rs` and `src/mock/` port AutoMobile's `PrototypeMockBackend.ts`, `prototypeMockCollections.ts`,
  `prototypeMockSchema.ts` and `prototypeMockBinding.ts` at commit `9064fa8e98`. `testdata/prototype-mock/requests.json`
  is `test/fixtures/prototype-mock/requests.json` from that commit, unchanged.

The Apache License 2.0 text is beside each copy (`LICENSE-AutoMobile-Apache-2.0`).
