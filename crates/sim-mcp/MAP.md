# crates/sim-mcp: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

the MCP server behind `simee mcp` (stdio, and Streamable HTTP in `http.rs`; no FFI; its one optional dependency set is the `tls` feature, on by default in `simee` (#714): rustls on the aws-lc-rs provider, rcgen, aws-lc-rs; `http/conn.rs` is what a connection reads and writes through, plain or TLS, with reads bounded by one deadline, and `http/tls.rs` the certificates and handshake): `rpc.rs` (messages, versions, error codes)

- `audit.rs`
- `backend.rs` (`Backend`: `sim-api` in production, a fake in tests; worker threads). Agent safety (docs/mcp-safety.md): `safety.rs` (confirmations, the policy's guarded backend, which devices a call names; `safety/reach.rs`: which devices every method reaches, and how a device limit holds for each)
- `bind.rs` (`simee mcp --session <id>`, #5464: a stdio server bound to one broker session, with a scoped token's rules and the session's heartbeat)
- `docs/mcp-clients.md` (`simee mcp install`).
- `client_examples.rs` (an example reply per method, written by hand or made from its output schema, and `schemas.json`, what the clients check a reply with, #5971)
- `client_gen.rs` (the generated half of the official clients, #4126: `clients/methods.json` and the Python wrappers and result types in `clients/python/src/simee/`, printed from `METHODS`, the input and output schemas and the error codes; `cargo xtask docs` rewrites them and a test fails when one is stale)
- `client_go.rs` (the Go client's generated half, `methods.go`, `results.go`, `enums.go` and `table.go` in `clients/go/`, printed as `gofmt` leaves it)
- `client_types.rs` (the clients' result types, read from the output schemas: records, their names, the shared types, the closed sets of strings, and what null and absent say)
- `daemon.rs` (`--pid-file` and the orphan watchdog of `simee mcp --http` and `simee serve` as a harness-private daemon, #3537, #5463)
- `docs_gen.rs` (the generated blocks of `docs/api.md` and `docs/mcp.md`, #1764: the method table, the toolsets and the tasks, printed from `METHODS`, the catalog and `tools::LONG_RUNNING`; `cargo xtask docs` rewrites them and a test fails when one is stale)
- `drain.rs` (stop taking calls on SIGINT/SIGTERM and wait for those in flight). Parameter schemas come from `sim-api`'s `schema.rs`. `tests/conformance.rs` pins the protocol revisions and checks negotiation on both transports (the `MCP conformance` workflow; docs/mcp.md "Conformance"). Docs: `docs/mcp.md`
- `keeper.rs` (`Keeper`, #5119: `session_heartbeat` every 2 s for the broker sessions opened through a server, until `session_close`, the session's end or the server's; it refuses the one-shot CLI's `one_shot` and `idle_s`)
- `outputs.rs` (`simee://outputs/{id}`, #4774: results over `SIMEE_MCP_INLINE_MAX_BYTES` kept as files and answered with a summary and a `resource_link`, and the host files a result names; read whole or in ranges for an hour by the client that made the call, the policy asked again)
- `policy.rs`
- `prompts/` (the MCP prompts and their tests (`prompts.rs`, with the argument variants each is rendered with))
- `prototype_exports.rs` (`simee://prototype/{id}/{web,embed,compose,swiftui}`, #2533: a shown prototype through `prototype_export`, also under AutoMobile's `automobile:` name)
- `prototype_guide.rs` (the prototype authoring guide printed from `sim-prototype`'s contract, and the starter specs in `prototype_starters/`, copies of reference concepts a test keeps equal; resources, outside `tools/list`, #4062)
- `recording_files.rs` (`/recording/<ticket>/<path>` over HTTP, #6293: a recording's listed files for a player in a page, with ranges, tags and what a ticket opens)
- `resources.rs` (`simee://` URIs)
- `scope.rs` (session-scoped bearer tokens, #4282: `session_open`'s `mcp` mints one confined to the session's device, `session_close` and the session's end revoke it; `Scoping` is the backend wrapper `http.rs` puts in front of the real one)
- `selection.rs` (`set_tool_enabled`, #4773: the tools and toolsets each client turned on or off for itself, within what the operator and its policy allow)
- `server.rs` (which request does what; the current revision statelessly, `initialize` for older clients)
- `snapshots/` (`tools-list-core.json`, the pinned `tools/list` the tools test compares against (`SIMEE_MCP_UPDATE_SNAPSHOT=1` rewrites it))
- `tasks.rs` (the Tasks extension)
- `tickets.rs` (the tickets of the two routes a page opens without a bearer token: made, bound to a credential, claimed, forgotten)
- `tools.rs` (one tool per `METHODS` entry, annotations, results, which methods are tasks)
- `viewer.rs` (its `/stream.avcc` over HTTP, #1175: tickets that name a device and carry the client's guarded backend, the pump, backpressure)
- `watch.rs` (polled change notifications), `app.rs` + `app.html` (the device view, an MCP App: a WebCodecs player for the HTTP stream, screenshots otherwise)
