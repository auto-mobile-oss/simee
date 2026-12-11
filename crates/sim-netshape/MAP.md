# crates/sim-netshape: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

no-root network shaping: `native/netshape.c` (the injected socket/DNS shaper, built on demand with Xcode's simulator clang and cached by source hash; its portable core is tested on the host by `native/netshape_test.c` through `tests/native.rs`)

- `breakpoint.rs` (breakpoints, #709: rules, edits, and the registry of what is held, every hold with a timeout; the relays hold through the same mockers).
- `native/scproxy.m` (sets the device proxy in its `configd_sim`)
- `plain.rs` (plain HTTP routed request by request: each to the origin it names, in origin form, the upstream changed only once every response before it reached the client; #1823), `Profile`/`Rule` (the live profile file format). Inspecting proxy: `mock.rs` and `mock_h1.rs`/`mock_h2.rs` (mock rules, #708)
- `proxy.rs` (shaping HTTP/SOCKS proxy)
- `ws.rs` (WebSocket frames after a `101`, #3202: a bounded decoder per direction with masking, fragments, control frames and permessage-deflate; observes only; its frames reach the open flow through `Watcher::ws`)
