# crates/emu-stubproto: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

What the native arm64 stub's supervisor makes of what a guest thread and its own process report, with
no system calls and no dependencies, so Charon and Aeneas translate it to Lean and `verify/` proves it
(docs/verification.md). `emu-arm64stub`'s `stub` makes the calls and hands their answers to it.

- `lib.rs` (the mailboxes' start-up words, `waitpid`'s status, `Thread` (a traced thread's states: seize, first stop, report, take, resume), a stop's `Trapped` fields, `Requests` (none after one with no answer), `given_up` (a fork given up), `pstate` and vector status words, and `mappable`; tests in `tests.rs`)
- `tests.rs` (unit tests: the properties the Lean proofs state, on sampled inputs)
