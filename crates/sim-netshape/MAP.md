# crates/sim-netshape: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

no-root network shaping: `native/netshape.c` (the injected socket/DNS shaper, built on demand with Xcode's simulator clang and cached by source hash; `native/netshape_host.c` builds the same code for `host_app`'s process on this host, #6177; its portable core is tested on the host by `native/netshape_test.c` through `tests/native.rs`).

- `breakpoint.rs` (breakpoints (#709): rules, edits, and the registry of what is held, every hold with a timeout; the relays hold through the same mockers)
- `capture.rs` (what the proxy keeps of one HTTP request while inspection is on, logged as a `Flow`, all bodies and header lists counted against one 64 MiB budget)
- `flowpage.rs` (what a `network_flows` read says about the flow ring: the seqs it holds, drops past a cursor, dropped or not-yet seqs, and the host and process filters; pure (#4193)).
- `flowstats.rs` (`network_stats`, #4782: the flow log summed by host and endpoint, ids folded, with failures and median and 95th percentile times)
- `h1.rs` (watches an HTTP/1.1 connection the proxy relays: requests and responses matched in order, read only, stopping on an unparsable head or an upgrade)
- `h2.rs` (watches an HTTP/2 connection relayed frame for frame: each stream is one exchange, with an HPACK decoder per direction)
- `har.rs` (HAR 1.2 export of a proxy's log (#710), writing every field browsers' importers require)
- `hpack.rs` (an HPACK decoder (RFC 7541) for watching HTTP/2, and `encode` (literals only) for the connections mock rules answer or rewrite)
- `inspect.rs` (HTTPS inspection (#182): the simee CA, per-host leaf certificates, and the TLS termination that lets the watchers record each request)
- `mitm.rs` (the decrypting side of a `CONNECT` tunnel while inspection is on (#182): ClientHello, origin TLS, and falling back to pass-through when either end refuses)
- `mock.rs` (mock rules for the inspecting proxy (#708): match by method, host, path, query and headers, then answer, delay or rewrite; rules live in a re-read JSON file)
- `mock_h1.rs` (mock rules on an HTTP/1.1 connection (#708): answered requests never reach the origin, rewrites go on changed, answers stay in request order)
- `mock_h2.rs` (mock rules on an HTTP/2 connection (#708): header blocks re-encoded as literals, answered streams kept off the origin, flow-control credit given back)
- `native/scproxy.m` (sets the device proxy in its `configd_sim`)
- `plain.rs` (plain HTTP routed request by request: each to the origin it names, in origin form, the upstream changed only once every response before it reached the client (#1823), `Profile`/`Rule` (the live profile file format))
- `proxy.rs` (shaping HTTP/SOCKS proxy)
- `replay.rs` (replay (#648): re-sends a captured request from the host through the device's own proxy so its shaping profile applies)
- `ws.rs` (WebSocket frames after a `101` (#3202): a bounded decoder per direction with masking, fragments, control frames and permessage-deflate; observes only; its frames reach the open flow through `Watcher::ws`)
