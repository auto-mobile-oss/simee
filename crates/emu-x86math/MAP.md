# crates/emu-x86math: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The arithmetic simee's x86-64 translator rests on, with no I/O and no dependencies, so Charon and Aeneas translate it to
Lean and `verify/` proves it (docs/verification.md). `emu-x86gen`, `emu-x86cache` and `emu-x86run` are to call it; none
of them exists yet.

- `chunks.rs` (`Chunk`: the piece of a region that one vCPU fills with its blocks, `Regions::chunk`, which gives them out, and their numbers)
- `displacement.rs` (32-bit branch displacements: `displacement` reaches its target or refuses, `patch` also wants 4-byte alignment, `align_padding` gives it)
- `lib.rs` (who calls what, and what is proved)
- `lines.rs` (`line_mask`, the 64-byte lines of a page a range touches, and `page_piece`, the bytes of the range inside that page)
- `points.rs` (a block's point table: `encode_point`, `next_point` and `find_point`; `Point`, `FlagsAt` and `Term`)
- `regions.rs` (`Regions`: where the next block goes in the code cache's 16 regions, and which region is evicted)
- `tests.rs` (unit tests: the properties the Lean proofs state, on sampled inputs)
- `tlb.rs` (the TLB check: `tlb_mask`, `tlb_offset`, `page_tag`, `check_limit`, `check`, and `empty_tag` for a slot that holds nothing)
