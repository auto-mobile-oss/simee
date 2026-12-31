# crates/emu-a64gen: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The code generator of simee's own arm64 CPU translator (#6235, docs/design/arm64-translator.md "The translator"):
guest A64 in, host A64 out, run nowhere here. `no_std`, no `unsafe`. `emu-a64run` runs what it makes.

- `area.rs` (a vCPU's area as generated code sees it: registers, jump caches and TLB tables)
- `asm.rs` (the host instructions the generator writes itself)
- `block.rs` (`block`: one guest block, its ways out and stubs)
- `gate.rs` (the code that enters and leaves translated code)
- `lib.rs` (`Mode` and `Reason`, what a block is made for and why it came out)
- `map.rs` (which host register holds each guest register)
- `tests.rs` (every word written decodes, on any host)
