# crates/sim-trace: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

- `agtrace.rs` (AttributeGraph trace files: SwiftUI view body evaluations per view, passes and time)
- `androidmem/` (an app's `smaps`, `dumpsys meminfo` and `--unreachable` reports)
- `art_trace.rs` (ART's streaming method trace, `am profile start --streaming`: methods, threads, exact calls and wall time per method with self time, composables by their `Composer` parameter; a cut or foreign file is an error or `Cut`, never a panic; `testing::Writer` encodes one; #723, docs/research/compose-method-trace.md)
- `capture.rs` (on-demand traces, #668: each template's and category's `perfetto` text config with its own time limit, and the summary of a finished trace (the app's frames, top functions, launch phases) or why there is none)
- `choreographer.rs` (Android frames from a Perfetto trace's `Choreographer#doFrame` slices, no `trace_processor_shell`: the emulator emits no FrameTimeline; counts over the refresh budget, percentiles, the worst; #668)
- `compose_trace.rs` (Compose's own trace sections as recomposition passes, per-frame work and per-composable counts, and the capture's config; docs/research/compose-trace.md)
- `frames.rs` (the always-on frame monitor, #665: a ring of presentation times, rollups with interval percentiles and long frames, and `dumpsys gfxinfo` frame stats)
- `hprof.rs` (a heap dump's class histogram, and in `hprof/` its object graph, retained sizes and leaks)
- `launchd_profiles.rs` (the launchd jobs a farm device runs without, as a checked table, #199: why each is off, what it saved and what stops working)
- `perfetto.rs` (a Perfetto trace's ftrace print events, track events and CPU profile samples, read from the protobuf with no schema and no `trace_processor_shell`; `track_events` reads the track events alone, within limits, of a trace nobody vouches for, #6293)
- `profile/` (the whole-system profiler's symbols and output, #186: kallsyms and `System.map`, ELF `.symtab`/`.dynsym`, an address as a kernel, library, `[jit]` or `[unknown]` frame, folded stacks and the kernel's share, a Perfetto trace of `PerfSample` packets, pruning an AVD's old profile sessions to the newest few; docs/research/vm-profiler.md)
- `query.rs` (questions asked of a stored trace, #4120: a Perfetto trace's samples or slices, or an Instruments export, as a `Profile`; top functions, hang stacks, a call tree, a time window and a comparison of two, each bounded; an Android trace's late frames with their cause, FrameTimeline's reasons and the garbage collector's share, or `unavailable` and why)
- `swift_symbols.rs` (Swift body getters of View types from `nm` and `swift-demangle` output, `atos` and `dwarfdump --uuid` lines, matching trace type names to getters: generics, nesting, private types; #734)
- `xctrace.rs` (xctrace's record and export arguments, the pairs it can't serve, the capture `Template`s and each one's Instruments template or refusal (`frames` is refused on a simulator: Animation Hitches is unsupported; #668), exported tables and the SwiftUI instrument's)
- `xctrace_profile.rs` (an Instruments export's `time-profile` stacks, `potential-hangs` and `swiftui-updates` rows, reading the nested `<frame>` elements and `ref`s the flat table reader drops; #4120)
- `xctrace_stream.rs` (the innermost functions of a `time-profile` export of any size, one tag at a time with bounded memory, #668)
