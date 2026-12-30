# slow-tests fixtures

Inputs for `scripts/ci/test-slow-tests.sh`.

- `junit-real.xml`: a real report, written by `cargo nextest run --profile ci -p simee-hostclock -p simee-emu-fdt`
  (copied from `target/nextest/ci/junit.xml`, which `.gitignore` ignores, so the copy has another name; 2026-12-12).
- `junit-slow.xml`: the same report, hand-edited: `simee-hostclock tests::mono_ns_advances_with_real_time`
  has `time="4.250"` instead of `0.036`. Nothing else differs.
- `junit-flaky.xml`: a real report from `cargo nextest run --profile ci` (`retries = 1`) on a scratch crate with three
  tests (2026-12-13): `tests::steady` passes, `tests::passes_on_retry` fails its first try and passes the retry
  (a `<flakyFailure>`), `tests::always_fails` fails both tries (a `<failure>` and a `<rerunFailure>`).
