# crates/emu-x86diff: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The comparison of simee's own CPU translator with a real CPU (#4827, docs/design/x86-translator.md
section 7). Not published. Everything but `kvm.rs` builds and is tested on every host. x86-64 Linux with
`/dev/kvm` runs `tests/kvm.rs`, `tests/vector.rs` (every SSE, MMX and x87 form with CR0, CR4, a waiting exception or a
misaligned operand in its way) and `tests/generated` (generated code; its list of what the generator leaves to the
interpreter is checked on every host).

- `accesses.rs` (what memory an instruction reaches and which faults each access can raise, for the rules in `leeway.rs`)
- `campaign.rs` (many cases of every form on two engines, on several threads; the report, and what fails a run)
- `case.rs` (`Case`: a CPU's state and up to 8 instructions, and its one line of text)
- `compare.rs` (what differs between two outcomes, without what the manual leaves undefined)
- `disassemble.rs` (instructions as text, for reports)
- `engine.rs` (the `Engine` trait, and `Planted`: an engine with a bug put into it)
- `forms.rs` (every encoding of every form the guest's CPU model has, found through the decoder; which piece a form belongs to and which run alone)
- `generate.rs` (a case of a form from a seed: encodings, addresses, operands)
- `interpreter.rs` (simee's interpreter as an engine, and what AMD's CPUs read otherwise)
- `kvm.rs` (the real CPU as an engine: batches of cases in one VM entry; x86-64 Linux only)
- `layout.rs` (the guest's memory: page tables, GDT, IDT, TSS and a slot for each case)
- `leeway.rs` (what the manuals leave to each CPU: orders of faults, wrapping segments, what a fault halfway leaves)
- `lib.rs` (what the crate is)
- `main.rs` (`x86-diff`, the command line)
- `monitor.rs` (the ring 0 program that enters each case and writes down how it ended)
- `outcome.rs` (`Outcome`: how a case ended; `Slot`: the memory it ran in, put back between cases)
- `privileged.rs` (the rules of `leeway.rs` for system and segment instructions: what KVM answers itself, what the monitor can't show, AMD's own ways)
- `rng.rs` (SplitMix64: a seed repeats exactly)
- `shrink.rs` (the smallest case that still differs)
- `undefined.rs` (what each instruction leaves undefined, from Intel's manual)
- `values.rs` (numbers, floats and addresses at the edges of things)
- `vectors.rs` (what is left to each CPU of SSE, MMX and x87: large operands that wrap or fault halfway, and AMD's own ways)
