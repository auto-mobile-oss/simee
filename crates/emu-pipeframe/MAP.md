# crates/emu-pipeframe: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The goldfish pipe's guest-controlled bounds and the pipe services' message framing, with no I/O
and no dependencies, so Charon and Aeneas translate it to Lean and `verify/` proves it
(docs/verification.md). `emu-vmm`'s `devices::goldfish_pipe` calls it before it touches a command
page, a buffer or the signal buffer, and the `pipe` services (`qemud`, `clipboard`, `misc`) before
they slice a message.

- `lib.rs` (`page_fits`, the command page's fields; `buffer_count` and `add_transfer`, a command's buffers and its byte cap; `offset`, `split`, a read's two slices; `signal_batch` and `signal_slot`; `length_prefixed`, a 4-byte length prefix; `hex_value` and `hex4`, qemud's length; tests in `tests.rs`)
- `tests.rs` (unit tests: the same properties the Lean proofs state, on sampled inputs)
