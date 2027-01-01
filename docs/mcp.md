# MCP server

`simee mcp` is a [Model Context Protocol](https://modelcontextprotocol.io) server on stdin and
stdout (or, with `--http`, on MCP's Streamable HTTP transport), so an agent can do everything simee can do: create, boot and drive iOS and Android devices,
look at their screens, read their logs, and watch them change.

| MCP feature | What simee gives it |
| --- | --- |
| Tools | One per method in `sim-api`'s table, generated from it, and `device_view`, with output schemas and annotations, in toolsets a client picks (`core` by default) |
| Resources | Devices, runtimes, form factors, camera sources, each device's info, screen, screenshot, apps, logs and processes, and an app's preferences by template |
| Subscriptions | Change notifications for those resources and for the resource list, throttled by kind, by re-reading them only while subscribed |
| Prompts | Common workflows (boot and install, reproduce a bug, audit contrast, find slowness, test across form factors) that name the tools to call and their toolsets |
| Tasks | The tools listed under [Tasks](#tasks), as pollable, cancellable tasks |
| App | `device_view`: a device's screen with tap, swipe, type and button controls, in the conversation |
| Safety | Confirmations for destructive tools, a per-client device and toolset policy, a read-only mode, host admission for boots and an audit log ([mcp-safety.md](mcp-safety.md)) |

The default transport is stdio: nothing on the network can reach it. `simee mcp --http` serves the
same server over HTTP for agents in other processes, containers or machines ([Over HTTP](#over-http)).
The server runs in its user account, with the same reach as `simee` itself.

## Set it up

One command per client writes simee into the client's own config file, keeping everything else in
it ([mcp-clients.md](mcp-clients.md) has each client's file, the options and the snippets):

```bash
simee mcp install claude-code       # Claude Code starts `simee mcp` (stdio)
simee mcp install claude-desktop    # Claude Desktop, the same
simee mcp install cursor            # also: vscode, windsurf, codex, gemini
simee mcp install claude-code --http   # or connect to a running `simee mcp --http`, with its bearer token
```

Restart the client afterwards. The entry names this binary by its absolute path, since GUI clients
don't start with your shell's `PATH`. The SDK and AVD home come from the environment
(`ANDROID_HOME`, `ANDROID_AVD_HOME`), as for the CLI; pin them with `--env KEY=VALUE`.

Which transport: stdio, the default, needs nothing running and nothing on the network can reach
it; each client starts its own server. HTTP is for a client in another process, container or
machine, or several clients sharing one server; it needs the server running and a bearer token
([Over HTTP](#over-http)). Which tools: `--toolsets` ([Toolsets](#toolsets)). What to restrict:
[mcp-safety.md](mcp-safety.md).

What the server keeps on disk (its audit log, the HTTP token and a development certificate) lives
in simee's state directory: `$SIMEE_STATE_DIR`, else `~/Library/Application Support/simee` on macOS
and `$XDG_STATE_HOME/simee` or `~/.local/state/simee` elsewhere. `SIMEE_MCP_AUDIT_DIR` moves only
the audit log; `--audit-log PATH` comes before both ([mcp-safety.md](mcp-safety.md#the-audit-log)).
Logs: `simee mcp` (and `simee serve`) take `--log-format text|json`, `--log-sink stderr|file|both`,
`--log-level` (a level or `RUST_LOG`-style directives such as `warn,sim_mcp=debug`) and `--log-dir`,
or `SIMEE_LOG_FORMAT`, `SIMEE_LOG_SINK`, `SIMEE_LOG_LEVEL` and `SIMEE_LOG_DIR`. The default is the
text on stderr it always was. With `json`, every line on stderr is one object with `time`, `level`,
`target` and `message`, a panic and the error the server ends with included. An API call that fails
is logged as a warning, and each one's start and success at `debug`, from `sim_api::call`
(`--log-level info,sim_api::call=debug` keeps them, `info,sim_api::call=off` drops them all) with `method`, `device` as the call gave it, `session` or `lease`
when the call names its `owner`, and at its end `code` (the error's, [api.md](api.md)) and `elapsed_ms`; never a
parameter's value or the error's text, which can hold what was typed. Nothing is ever logged to stdout. The file is `simee-mcp.log` in the log
directory (default `<state dir>/serve`).

With any of the four given (a flag or its variable), the server also logs `simee: heartbeat` at
`info` from `sim_api::heartbeat` as it starts and every 30 seconds after, with `in_flight` (the API
calls running) and `oldest_ms` (the oldest one's age, 0 with none). It has a thread of its own, so a
stuck call doesn't stop it: no heartbeat for three intervals means a dead or hung process, and an
`oldest_ms` that keeps growing a stuck call (a long poll or a boot is a long call too). Plain defaults
log none; `--log-level info,sim_api::heartbeat=off` turns it off.

A test or smoke run sets `SIMEE_STATE_DIR` (or `SIMEE_MCP_AUDIT_DIR`, or passes `--no-audit-log`) so
its calls stay out of the user's own log.

To look at the protocol by hand, one line per message:

```bash
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{}}' | simee mcp
```

## Protocol

The server speaks the current revision, [2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28):
stateless, with no handshake. Every request names its version and carries its client's capabilities
in `_meta` (`io.modelcontextprotocol/protocolVersion`, `io.modelcontextprotocol/clientCapabilities`);
`server/discover` returns what the server offers; results say `resultType`, and the list and read
results say how long they may be cached (`ttlMs`, `cacheScope`).

A client of an earlier revision (2025-11-25, 2025-06-18, 2025-03-26) opens with `initialize` and is
served in that shape: no `_meta`, results without `resultType` or cache hints, `structuredContent`
as an object, `resources/subscribe` for change notifications, and a long method blocks (with
`notifications/progress` if the request has a progress token) instead of becoming a task. The older
revisions' own experimental tasks (`tasks/result`, `tasks/list`) are not implemented.

A request that names a version the server doesn't speak gets -32022 with the `supported` list; a
current-revision request without `io.modelcontextprotocol/clientCapabilities` (an object, `{}` for
none) gets -32602. `initialize` answers with the version the client asked for when it is one of the
three, and otherwise with 2025-11-25, the newest of them.

Extensions: `io.modelcontextprotocol/tasks` is advertised by the server and used for a client that
declares it; `io.modelcontextprotocol/ui` (MCP Apps) is how the view reaches a host that renders
apps, and costs a host that doesn't nothing, since the view tool also answers with text.

Stdout carries protocol messages and nothing else; diagnostics go to stderr. The server exits when
stdin closes, after answering the requests it has in flight (waiting at most 10 s, or until nothing reads its stdout, then canceling what still runs and giving it 10 s to undo itself), then finishes the recordings it holds (up to 600 s, logged on stderr).

### Conformance

`crates/sim-mcp/tests/conformance.rs` pins the four revisions above and checks negotiation on both
transports: stdio served from a real OS pipe, Streamable HTTP from a loopback socket, against a stub
backend (no device). It covers `server/discover`'s version list, -32022 with the list for an
unknown version, -32602 for missing `_meta` fields, `initialize` agreeing on each older revision and
offering the newest for one it lacks (2024-11-05), output schemas only from 2025-06-18, the HTTP
headers below, and older revisions' sessions. CI runs it on its own in the `MCP conformance`
workflow (`.github/workflows/mcp-conformance.yml`, after each merge to main) as well as in the test jobs:
`cargo test -p simee-mcp --test conformance`.

It is a Rust test, not a CI job driving an outside tool, because of what each tool checks
(researched 2026-11-29):

- The [MCP Inspector](https://github.com/modelcontextprotocol/inspector)'s CLI calls methods and
  prints results. Its own documentation calls it "deliberately not a conformance suite": it shows that
  one client can connect, not that negotiation follows the rules. It would also add Node and an npm
  dependency tree to CI, and its 2.x line needs Node 22.23.4 or later.
- The [official conformance suite](https://github.com/modelcontextprotocol/conformance) drives
  servers over HTTP only (it has no stdio mode). Most of its server scenarios expect fixture tools
  (`test_simple_text`, `test_prompt`, …) that a real server doesn't have. Its 2026-07-28 scenarios
  exist only in an untagged alpha (0.2.0-alpha.12; the stable 0.1.16 stops at 2025-11-25).
- The Rust test runs both transports and both eras with no new dependency, in a fraction of a
  second, on every host CI builds (Linux, macOS, Windows). It can assert exact codes and statuses,
  which the specification fixes. Its weakness is that it is written by the same people as the server.
  The Inspector checks below are the outside view for that.

Checked by hand with the official SDK's client, Inspector CLI 2.17.0 (2026-11-29, Linux):
`initialize`, `tools/call` and `resources/read` against `simee mcp` and `simee mcp --http` with a
bearer token, in both its `legacy` and `modern` protocol eras. Every call succeeded, and a wrong token
was refused. Running the official suite's fixture-free scenarios (`server-initialize`,
`server-stateless`, `http-header-validation`) in CI is worth revisiting once its 2026-07-28 support is
released.

### Why the protocol layer is hand-written

The official Rust SDK (`rmcp`, 3.11) implements this revision and its Tasks extension, and was
considered first. It is not used because of what it costs this workspace and what it gives back:

- It is async on `tokio`; everything here, from `sim-api`'s sessions to the display clients, is
  blocking and thread-per-connection, and an iOS session's service connection must stay on the
  thread that made it. Each call would cross `spawn_blocking` for nothing.
- Its dependency tree is 75 crates (`cargo tree -e normal`, with `default-features = false` and
  only `server` and `transport-io`) and an empty program that depends on it builds in 41 s on two jobs;
  the whole workspace's `Cargo.lock` has 140 packages. The hand-written layer adds none: `sim-mcp`
  uses `serde_json` and `sim-api` ([benchmarks](benchmarks.md#mcp-server)).
- The revision is small now that it is stateless: a request, a result, ten methods. The parts
  that need care (`_meta` handling, the task table, `subscriptions/listen` ordering) are
  specified closely, and the tests here check the shapes the specification gives. The SDK is
  moving fast (3.6 to 3.11 were released between 2026-10-20 and 2026-11-17), so depending on it
  means a dependency to keep bumping.

If the protocol surface grows past what is easy to keep right by hand (sampling, elicitation,
completions), moving this layer onto the SDK is the thing to revisit; the tools, resources and tasks
are written against a `Backend` trait and `serve` function, not against the transport.

## Tools

Every method in `sim-api`'s table is a tool of the same name with the same parameters; `simee call
help` lists them. A method added to the table is a tool in the next build, without touching this
crate:

- The description is written for an agent, from the same text `help` and [the API reference](api.md)
  show, so the two can't drift: the method's description from the table, then what it does to the
  device (read-only, sets a value, acts, caution, destructive: from the annotations below), that
  coordinates are device pixels where it takes them, whether it is slow (a task), whether it
  pages, `Platforms: Android, iOS.` (where it works), its parameter list as written there and its
  toolset.
- The input schema is generated from the parameter list (`sim_api::input_schema`): names, which are
  required, choices (`display?(main|carplay)`), ranges (`level(0-100)`), defaults
  (`settle_foreground?(true)`), which platform reads a parameter (`iOS: device_type`), and its unit
  from its name (`_ms` milliseconds, `_s` seconds, `_pct` percent; `x`/`y` device pixels on `tap`,
  `swipe`, `scroll` (and its `dx`/`dy`), `pinch` and `multi_touch` (and their distances and spacing), `touch`, `stylus`, `pointer` and `vision`). Choices on an optional parameter have no default unless
  one is written: leaving `profile?(slim|slim-wallpaper|automobile)` out applies none (a quoted single value,
  `kind?("x")`, is the one value an optional parameter takes, likewise with no default). A test
  checks every advertised `default` against what the dispatchers do without the key (the options
  each parses the parameters into, with the key and without), so a default the server doesn't apply
  can't be advertised. A parameter's type comes from its name, in `crates/sim-api/src/schema.rs`; a
  test lists any name that doesn't have one yet. A tool that takes `bundle_id` on Android devices also
  advertises `package`, its Android alias (the package name; give one, not both), and `bundle_id`
  stays the required name.
  A tool with two backends (docs/api.md "Backends") takes `backend` (`auto`, `native` or `stock`);
  its result says which path ran in `backend_used`, and why it fell back in `fallback_reason`.
  JSON Schema can't say "one of `ticks` or `delta`" without `anyOf` at the top, which tool
  clients refuse, so such a group's members are each optional and their descriptions say which they
  go with; `required` holds what every platform needs. A test checks the lists against the
  dispatchers: the Android dispatcher is driven on running fake devices (a method it refuses before
  reading parameters doesn't count as probed, and fails the test), and the iOS arms' own required
  reads are scanned from their source, since that backend only builds on macOS.
- The output schema says what the result is (`sim_api::output_schema`, from a line per method in
  `crates/sim-api/src/outputs.rs`, which a test checks against the results of fake Android devices
  and the listings), and every result carries it as `structuredContent` beside the JSON text (a one-line summary instead, for a big result, when `SIMEE_MCP_SHORT_TEXT=1`). A
  method with nothing to report answers `ok` and `{}`. For the current revision `structuredContent`
  is the result as it is (an array for `devices`); for 2025-11-25 and 2025-06-18 it is an object,
  with anything else under `result`, and the output schema says the same. 2025-03-26 has no output
  schemas, so its clients get none.
- Annotations follow what the method does, from one table in `crates/sim-api-engine/src/catalog.rs` that
  classifies every method (a test fails for one that isn't listed). Read-only means it changes
  nothing on the device or the host: listings, reads, screenshots. Settings are idempotent;
  `exec`, `launch`, `prototype_launch`, `startup_time`, `push`, `notify`, `intent`, `network_shape`, `network_mock`, `network_breakpoints`, `network_release`, `network_inspect`, `network_replay`, `cert_install`, `console`, `kill`, `background_app` and `crash_app` (an app's unsaved state can go with its process), `ctrlproxy` (installs and runs an XCTest runner that drives the device), `fault`, `integrity`, `manufacturer_profile`, `locale` (an Android language change restarts the framework), `export`, `app_export` and `app_import` (an app's files, signed-in state included, written to a host file or over what is on the device),
  `audio_capture_start`, `stream_start`, `stream_stop` and `network_har` (it replaces the file it writes) are marked destructive (they run code, reboot or restart
  things, change what the device trusts, write a file, or send the screen elsewhere), and so are
  `delete`, `erase`, `reset`, `device_snapshot`, `shutdown`, `shutdown_all`, `rm`, `uninstall`, `terminate`, `clear_container`, `push_file`, `pull_file`,
  `reset_keychain`, `keychain_items` (`action: list`, its default, only reads), `keystore`, `cert_remove`, `write`, `defaults_write`, `prefs_write`, `prefs_delete`, `prefs_batch`, `db_exec`, `plan_run`, `plan_suite`, `host_app`, `host_app_stop`, `host_test`, `android_test`, `build_app`, `sdk_request`,
  `unlink`, `perf_baseline`, `perf_record_delete`, `mem_artifact_delete`, `perf_retention`, `recording_export`, `recording_delete`, `recording_track_import` (with `replace: true` a track's rows go; without it, it only adds one), `pool_drain`, `pool_delete`, `tooling_apply`, `tooling_rollback`, `tooling_cleanup`, `tooling_images` (it installs or removes system images), `relocate` (the original goes once its copy is checked), `tooling_setup`, `tooling_xcode` (`action: remove` moves an Xcode to the Trash; a pin, a list and a dry run don't), `reclaim` (`perf_retention`: a shorter retention deletes history, so a call that names a limit confirms; one that only reads doesn't). (A test checks both ways: this list names every tool whose `destructiveHint` is true, and every tool it names has the hint.) A call's arguments can raise it: `network_flows` is read-only, but with
  `reveal: true` (decrypted bodies and credential headers as sent) it isn't, so a read-only client
  is refused it and any other confirms it, as `network_har` does with `bodies: true` or `reveal: true` ([mcp-safety.md](mcp-safety.md)). `openWorldHint` is true for `open_url` (the device may fetch the URL
  from anywhere) and `stream_start` (it publishes to a WHIP server you name), `tooling_check` (it fetches Google's SDK manifests), `tooling_stage` (it downloads Google's archives) and `tooling_apply` (it fetches the renderer's archive when named). A method nobody has classified gets the specification's defaults (writes, may
  destroy), not a claim of safety.
- `profile_vm` is marked read-only though it has two side effects, both bounded: its kallsyms read
  lowers the guest's `kptr_restrict` to 0 for that one `cat` (an `EXIT` trap in the same shell puts
  the old value back, even when the shell is killed), and it leaves its profile files
  (`profile-<pid>-<n>.samples`, `.folded`, `.perfetto-trace`) in the AVD's `simee/` directory, where
  each new profile keeps the newest 5 sessions and removes older ones.
- `processes`, `logs`, `connections`, `devices_usage` (its `devices`) and `recordings` (its `recordings`) page: with `limit` (1 to
  1000) the result is a page, `{items, next_cursor, total}` (a `logs` call with `stop_stream: true` pages `{stream_stopped, lines, next_cursor, total}` instead, and one with `backend`, `since`, `buffer` or `clear` pages its `lines` beside `backend_used`; `devices_usage` and `recordings` keep their shape, with
  their list cut to the page and `next_cursor` and `total` beside it); pass `next_cursor` back as
  `cursor` for the next page, until it is `null`. The pages after the first come from a snapshot
  of the first call's list, kept 10 minutes (4 at most, and 32 MiB of JSON in all: the oldest go first, and a first page that holds the whole list keeps none), so a process list or a log window doesn't
  shift between pages. Without `limit` or `cursor` the result is the whole list, as before.
- A failing method is a tool result with `isError: true` and its message, so the agent can correct
  itself; protocol errors are for unknown tools and malformed requests.
- `screenshot` returns an image block (and the size): a full-size PNG by default. Its description
  recommends `max_size: 1024` and `format: "jpeg"` for reading the screen, a small fraction of the
  PNG's bytes; the block's `mimeType` follows the format, and a resized image's structure adds
  `image_width` and `image_height` beside the screen's `width` and `height` (coordinates stay in
  the screen's units; docs/api.md "screenshot"). The structure also has `captured_ns` and a `uri` that reads the
  image again ([Large results and host files](#large-results-and-host-files)). It doesn't take the API's `path`: writing a
  file anywhere on the host isn't something a read-only tool may do, so the schema leaves it out
  and a call that passes it gets a tool error. Other results are JSON as text and as
  `structuredContent` (the text a summary line with `SIMEE_MCP_SHORT_TEXT=1`, for a big result).
- `screenshot` and `contrast_check` take `simulate` (a color-vision deficiency or `blur`) and `severity`: the image, and for `contrast_check` the judgment, are of the screen as that viewer sees it, computed on the host (docs/api.md "screenshot").
- `contrast_check` is held to the same rule: no `path`, and each annotated PNG (one per appearance
  with `appearance: both`) is an image block, so the findings, a few lines of JSON, are the only
  text (each result's `image` is its place among the image blocks). It is marked as an action, not a read: with `appearance: both` it switches an iOS
  device's appearance and puts it back.

Two tools are not API methods: `device_view` (see [the app](#the-device-view-app)) and `set_tool_enabled`
(see [turning tools on](#turning-tools-on-during-a-session)).

### Toolsets

A hundred tools are more than most agents should choose from, so the server serves toolsets, named
in `SIMEE_MCP_TOOLSETS` (commas between names; `all` for every tool). Unset, it serves `core`. The names
below, and `core`'s tools, are generated from `sim_api::catalog` (`cargo xtask docs`); each method's page in
[docs/api/methods/](api/methods/) names the toolset that serves it:

<!-- generated:toolsets -->
- `core` (the default)
  - `devices`
  - `boot`
  - `shutdown`
  - `info`
  - `screen`
  - `screenshot`
  - `tap`
  - `swipe`
  - `type`
  - `key`
  - `button`
  - `rotate`
  - `open_url`
  - `install`
  - `uninstall`
  - `launch`
  - `terminate`
  - `apps`
  - `logs`
  - `appearance`
  - `location`
  - `set_tool_enabled`
  - `device_view`
- `lifecycle`
- `apps`
- `input`
- `observe`
- `settings`
- `debug`
- `files`
- `prefs`
- `network`
- `audio`
- `stream`
- `camera`
- `host`
- `perf`
- `record`
- `all`: every tool
<!-- /generated -->

```json
{"mcpServers": {"simee": {"command": "simee", "args": ["mcp"], "env": {"SIMEE_MCP_TOOLSETS": "core,debug,prefs"}}}}
```

`type` pastes text the US keyboard lacks (on iOS also what a non-US keyboard would change) through the device's clipboard (emu's clipboard pipe and
KEYCODE_PASTE over adb on Android, the pasteboard and Cmd+V on iOS), which then holds that text unless
`restore_clipboard` is set (see `docs/api.md`). A `type` call takes at most 5,000 characters (Android
presses a key every 5 ms, so a call can run for tens of seconds) and is a task for a client with the tasks
extension. A `tools/call` with `sync: true` is answered inline instead (the device view's calls, which treat any result as done).

Every method is in one group (`sim_api::catalog::group`, a test fails for one that isn't), and
`core` is a list there too. `tools/list` holds what was picked; a call to a tool that isn't served
is refused (`-32602`) with the toolset that has it and the setting to add it, and never reaches the
API. An unknown toolset name stops `simee mcp` with the names there are. The default list is
pinned in `crates/sim-mcp/src/snapshots/tools-list-core.json` (`SIMEE_MCP_UPDATE_SNAPSHOT=1` rewrites
it), so a change to what most agents see shows up in review.

#### Exact tools

On top of the toolsets, a server adds or removes single tools by name (#3533): `SIMEE_MCP_TOOLS`
(or `simee mcp --tools`) adds tools whatever toolset has them, and `SIMEE_MCP_DISABLED_TOOLS` (or
`--disable-tools`) removes them, toolsets and additions alike. Names are separated by commas; a flag
replaces its variable. The server serves (toolsets ∪ added) − removed, so a name in both is removed.

```sh
simee mcp --tools exec,logs               # core, plus two debug tools without the rest of debug
SIMEE_MCP_DISABLED_TOOLS=erase simee mcp   # core without erase
```

A name that isn't a tool stops `simee mcp` before it serves anything, with the tools close to it
(for `--tools exce`: "unknown tool `exce` in --tools (did you mean exec?)"). Removing a `core` tool is allowed and said on
stderr. A call to a removed tool is refused (`-32602`) naming the setting, and a client's policy
(docs/mcp-safety.md) narrows within what the server serves, so its `toolsets` can't bring a removed
tool back; an added tool outside a client's toolsets isn't served to that client either. Nothing is
added unless asked for, so the default list and its budget don't change.

#### Turning tools on during a session

`set_tool_enabled {tools?, toolsets?, enabled?}` changes the calling client's own list without a restart (#4773;
AutoMobile's `setToolEnabled`): `{"toolsets": ["debug"]}` turns a toolset on, `{"tools": ["swipe"], "enabled": false}`
turns one tool off. It answers `{added, removed, toolsets}`, and the client is told with
`notifications/tools/list_changed`. A name that is unknown or not allowed refuses the whole call.

- **What the operator set still holds.** A tool in `SIMEE_MCP_DISABLED_TOOLS`, outside the client's policy, or that
  changes something when the client is read-only stays off; a toolset turned on without some of its tools lists them in `blocked`.
  `SIMEE_MCP_TOOLSETS` and `SIMEE_MCP_TOOLS` say where a client starts, not how far it may go: to fix the list,
  disable `set_tool_enabled` itself (`simee mcp --disable-tools set_tool_enabled`) or give the client `toolsets` in a policy.
- **Not every client reads its list again.** Codex CLI 0.180.0 keeps the list it got at the start for the whole thread, so
  a toolset turned on there can't be used: start the server with it in `SIMEE_MCP_TOOLSETS`
  ([what each client does](mcp-clients.md#compatibility)).
- **Unlike AutoMobile,** a tool that isn't listed is refused, not run by name, and the choice isn't kept across restarts.
- **Whose list.** Over stdio it is the connection's, and over HTTP an `initialize` session's. The current revision has no sessions,
  so over HTTP the choice belongs to the token and the client's name together: two clients share a list only when both match.
  The server keeps the 256 choices used last; a client not heard from for longer starts over.
- A session-scoped token isn't offered it: `session_open` chose its toolsets.
- **Turning a toolset off** leaves the tools another toolset that is on also has (`tap` is in `core` and in `input`): name the
  tool to drop it. A resource subscription that is open goes on until it is canceled.

#### Size budget

The `core` `tools/list` is in every agent's context on every turn, so its size is budgeted in
bytes, in `crates/sim-mcp/tests/evals/baseline.json`, and `cargo test -p simee-mcp --test evals`
fails on either rule:

- a hard ceiling, `core_budget_bytes` (41,000 bytes, about 10,000 tokens: the list was 29,762 bytes
  when it was set at 32,000, so a few tools fit and a dozen don't; raised by 200 for `boot`'s
  `balloon` and `balloon_mib`, #2719, when the list stood 10 bytes under it, by 200 for
  `install`'s `if_changed` and `reset_data`, #3051, when it stood 57 bytes under it, and by 300 for
  `appearance`'s `follow_host`, #2463, which with #3051's growth brings the list to about 32,638
  bytes, 62 under it, and by 200 for `tap`'s `wait_settled`, `retry_if_no_change` and `system_alerts` and
  `swipe`'s `system_alerts` (with the mode's choices in the schema), #4465 and #4471, after the effect and
  long-running sentences every tool carries were shortened by about 190 bytes: the list stood at 32,870,
  30 under it; `tap`'s and `swipe`'s `frame` (#4470) then fit with no raise: it is a string in the schema (the API
  also takes `{epoch, seq}`) with a one-line description, and what repeated was cut: the coordinates sentence lost
  "upright", and "device pixels" is said on a point's first coordinate (`x`, `x1`), not on each of `y`, `x2` and `y2`
  as well; #4614: #4605 and #4591 each fit alone and not together (32,918), so a tool's `title` is said once
  (on the tool for 2025-06-18 on, in its annotations for 2025-03-26, which has none on the tool), not in both: the list
  stands at 32,534, 366 under it; by 1,700 for the element parameters of `tap`, `type` and `swipe` (`selector`, `direction`,
  `look_for`, ...), #4767, when the list stood at 34,543: an agent that names an element saves the observe before the tap;
  and by 700 for `apps`' `type`, `search` and `backend`, #4770, which bring it to 35,215: an agent finds an app by its name in one call;
  and by 200 for `screenshot`'s `crop` and `observe`'s `scope`, #4778, which bring it to 35,361: a part of the screen costs fewer tokens than all of it;
  and by 700 for `swipe`'s `edge`, `inset`, `at` and `return` options, #4781, which bring it to 35,904: Android's back gesture, and a
  drawer peeked at and let go, are one call with no `screen` read before it;
  and by 1,000 for `install`'s and `uninstall`'s signer checks, recovery and app bundles, #4780, which add 822 bytes;
  and by 200 for `location`'s `clear`, #4779, which brings it to 37,233;
  and by 1,400 for `tap`'s and `swipe`'s `coordinate_space` and `logs`' `since_last_action`, #4785, which bring it to 37,858:
  an agent taps where it saw something in a scaled screenshot, and reads only the lines its last action caused. The rest is
  room for `system_alerts` on `button`, `key` and `type` (#4785), `type`'s input method modes (#2516) and `open_url`'s
  `accept_prompt` (#4472), 38,711 with all of them;
  and by 900 for `set_tool_enabled` (#4773): with it an agent starts on `core` and turns on a toolset when it needs one,
  where the choice was a restart or every tool on every turn;
  and by 300 for `backend` on the core tools that work on iOS through `simctl` too, #2451, after what `auto` means moved
  from each tool's schema to the server's instructions;
  and by 800 for `cpu_idle_pct` in the admission prediction, #5479, which passed it by 34 bytes; the rest is room for
  the next small additions);
- drift, `core_tools_list_bytes`: no more than 10% over the committed baseline, which a change that
  grows the list rewrites (`SIMEE_EVALS_UPDATE_BASELINE=1`) so the diff shows the cost.

When a change would pass the ceiling, in this order: write a description shared by many tools
once (a parameter's text lives in `schema.rs`, not in each method's help); a bare "iOS only" or "Android only" note on a parameter is left out of the tool's schema when its `Parameters:` line already lists it under that platform; put the new tool in a
toolset other than `core` (a client adds it with `SIMEE_MCP_TOOLSETS`); only then raise
`core_budget_bytes`, by hand, with the reason in the PR. The `all` list isn't budgeted: it is
what a client asks for by name, and the evals table reports its size.

Not every method works on every device: the description of each says which platforms, and a call on
the wrong one fails with the platforms it works on. On a Linux host there are no iOS devices (and no
way to boot an Android one), so listings are empty or Android only.

The tools, with the platforms each works on (iOS-only methods fail on Android devices and the
reverse):

| Tools | Platforms |
| --- | --- |
| `help`, `identity`, `host`, `devices_usage`, `farm_status`, `ready`, `farm_ceiling`, `scene_get`, `scene_set`, `scene_describe`, `scene_render`, `scene_locate`, `scene_tap`, `scene_play`, `scene_record`, `form_factors`, `devices`, `runtimes`, `create`, `delete`, `boot`, `boot_many`, `admission_check`, `clone`, `shutdown`, `screen`, `safe_area`, `screenshot`, `thumbnail`, `contrast_check`, `a11y_tree`, `a11y_element`, `tap`, `swipe`, `scroll`, `pinch`, `multi_touch`, `drag_path`, `drag_and_drop`, `touch`, `button`, `type`, `key`, `open_url`, `install`, `uninstall`, `launch`, `startup_time`, `terminate`, `apps`, `app_info`, `location`, `info`, `rotate`, `rotary`, `stylus`, `processes`, `kill`, `exec`, `logs`, `crash_reports`, `settle`, `profile`, `device_types`, `device_view` | Android, iOS |
| `location_route` | Android, iOS (a GPX or KML route, or points, played as timed location updates at a speed or by the route's own timestamps: iOS through `location`, Android through the console's `geo fix` with altitude and speed; the route plays in the server after `start` returns, and `pause`, `resume`, `stop` and `status` reach it by device; `wait: true` plays it in the call) |
| `motion_trace` | Android (the console's motion sensors recorded over time, or a recorded trace or CSV replayed at its times over one console session, at most 60 s, and the sensors put back; iOS has no motion-sensor injection) |
| `console`, `xr`, `vehicle`, `touchpad` | Android |
| `select` | Android, iOS (iOS: HID key chords, native only) |
| `fold` | Android, iOS (iOS: the iPhone Duo, through SpringBoard's display tool: a sweep with the real device's hand-fold timing and continuous profile by default, or `motion: "hand"` to replay SpringBoard's hand recording; or `continuous: true` with `angle`, through the runtime's hinge relay as Xcode's slider, returning at once) |
| `battery`, `cellular`, `phone_call`, `sms`, `sensor` | Android (the emulator console's `power`, `gsm`, `sms send` and `sensor`, typed and read back) |
| `shake` | Android, iOS (Android: the console's `sensor`, the accelerometer swung and restored; iOS: UIKit's shake motion event from its `com.apple.UIKit.SimulatorShake` notification, posted natively through CoreSimulator or with `backend: stock` by `simctl spawn notifyutil -p`) |
| `memory` | Android (emu's console `memory`: the emulator's host RSS, how much of it is guest RAM and, with `-balloon`, the balloon's size and target and the guest's free memory; a target sizes the balloon) |
| `export`, `import` | Android, iOS (Android: an AVD's simee disks; iOS: a simulator's data directory, without its caches; `import` follows the bundle's platform) |
| `app_export`, `app_import` | Android, iOS (one app as a bundle: Android: its APKs and its data directory as tar with owner and mode, over `run-as` or root; iOS: its bundle, data and group containers; `app_import` takes a bundle of the device's own platform) |
| `car_start`, `car_stop` | Android (Android Auto: Google's Desktop Head Unit against the phone, then `display: "car"` on `screenshot`, `tap` and `swipe`, and `vehicle` for speed, gear, night and parking-brake; see [research/car-pairing.md](research/car-pairing.md)) |
| `stream_start`, `stream_status`, `stream_stop`, `streams` | Android, iOS (macOS: VideoToolbox, both platforms; Linux: Android only, in a build with `--features openh264`) |
| `record_start`, `record_stop`, `record_status`, `record_mark`, `record_track_append`, `record_ring`, `record_save`, `recordings`, `recording`, `recording_events`, `recording_frame`, `recording_attach`, `recording_track_import`, `recording_export`, `recording_files`, `recording_hold`, `recording_release`, `recording_delete` | Android, iOS (a recording of the screen: H.264 in 2 s fMP4 segments with a manifest, in a directory per recording under the performance store's; macOS: VideoToolbox, both platforms; Linux: Android only, in a build with `--features openh264`. It shares the device's one encode with a stream. `record_start` returns once the first segment's init is written and answers a `lease_token`: only `record_status` with it renews the lease, and a status by device or without the token never does. A recording lives in its device's recorder owner (the first process to record the device: the MCP server when no other does, so it then ends with the server or its lease); `recording_delete` always confirms. `recording_files` lists what of a recording can be copied now, by paths relative to its directory, and `recording_hold` and `recording_release` keep it there meanwhile (a read-only client can list, not hold). `record_ring` keeps a device's last seconds in memory in the MCP server (a task while it waits for the first frame; nothing arms one implicitly; it ends with the server) and `record_save` writes them as a new recording. `recording_events` pages a track's rows, redacted unless `reveal: true`, which confirms and a read-only client is refused; `recording_frame` returns the screen at a time as an image, as `screenshot` does (no `path`: a client can't make it write a file). `recording_export` writes a recording as a HAR file, a Perfetto trace, an AutoMobile plan, its video trimmed as a WebM or a redacted bundle of the whole recording (a tar archive; its video unredacted) (`replace: false` refuses a file already at `path` instead of replacing it; a task; `reveal: true` confirms and a read-only client is refused it). Not in `core`: add the `record` toolset. See [api.md](api.md#recordings-record_-recordings-recording-recording_delete)) |
| `frames`, `frame_stats` | Android, iOS (`frames`: the host-side frame monitor, emu's on Android, the frame callback on iOS; `frame_stats`: Android's `dumpsys gfxinfo`, iOS's Core Animation commit signposts from the device's log, docs/research/ios-app-frames.md) |
| `network_inspect`, `network_flows`, `network_stats`, `network_har`, `network_replay` | Android, iOS (HTTPS inspection, in a default build (the `inspect` feature): the device trusts the host's simee CA while it is on; iOS through its keychain, Android through its system, APEX and user CA stores on a google_apis image (Chrome reads only the user store), or with `trust: "manual"` a CA the person installs on a Play Store image (refused without it, except on an AVD simee's emu runs, which takes the CA through emu's system image at each boot, no root, `trust: "image"`; `trust: "manual"` is refused on an image with root), with the guest's HTTP proxy at the host. Android lists flows only while inspecting. `network_flows` redacts credential headers and leaves bodies out unless `reveal: true`, which a read-only client is refused and any other confirms; `network_inspect` and `network_replay` (it sends a captured request again through the device's proxy) always confirm; `network_har` writes a HAR 1.2 file, without bodies or credentials unless `bodies: true` or `reveal: true`, either of which confirms) |
| `network_mock`, `network_mocks` | Android, iOS (mock rules in the inspecting proxy (#708): answer, delay or rewrite requests that match by method, host, path, query and headers, over HTTP/1.1 and HTTP/2; each flow a rule decided carries `mocked`. They act on what `network_inspect` decrypts or watches; `network_mock` is destructive, like `network_shape` (it changes what apps receive, and `body_file`s and a rules `file` are read from the host: regular files only, at most 16 MiB), and `network_mocks` reads ([api.md](api.md) "Mock rules")) |
| `network_breakpoints`, `network_paused`, `network_release` | Android, iOS (breakpoints in the inspecting proxy (#709): a request, or its response, a rule matches is held until `network_release` lets it go, edited or as it was, or its `timeout_ms` (30 s by default, 120 s at most) runs out; over HTTP/1.1 and HTTP/2, on what `network_inspect` decrypts or watches. `network_breakpoints` and `network_release` are destructive, like `network_mock` (they pause traffic and change what the app receives); `network_paused` reads, with credential headers redacted; a flow a breakpoint held carries `breakpoint` ([api.md](api.md) "Breakpoints")) |
| `certs`, `cert_install`, `cert_remove` | Android, iOS (the device's trusted CAs, system and user, and whether it trusts the host's simee inspection CA. Android: the system store apps read and, with root (a google_apis image), the user store; `cert_install` puts a CA in the system store until reboot or in the user store. iOS: the trust store's added roots and the runtime's own; `cert_install` through `simctl keychain add-root-cert` on a booted device. `cert_remove` takes away only what was added; both always confirm, and a read-only client is refused them) |
| `environment` | Android, iOS (the environment the desktop's 3D view lights the device with, saved per device in simee's state directory, which the desktop reads; it changes how the device is drawn and never its frames; see [desktop.md](desktop.md#environment-effects)) |
| `device_finish` | Android, iOS (the case color the desktop's 3D view draws the device in, saved per device in simee's state directory, which the desktop reads; it changes how the device is drawn and never its frames; see [desktop.md](desktop.md#case-color-and-environment-picker-1471)) |
| `camera_sources` | Android, iOS (the host's cameras and the synthetic sources; needs no device) |
| `inspect_ca` | Android, iOS (the host's simee inspection CA and the devices given it, read from simee's state directory; needs no device) |
| `camera_link`, `camera_unlink`, `camera_links` | Android, iOS (iOS: device-wide shim injection, needs `simee serve`; see [camera.md](camera.md)) |
| `media_session` | Android (over simee's own adb client or the `adb` binary; the sessions apps have open, a wait for a playback state, and transport keys, #2520) |
| `audio_state`, `audio_volume`, `audio_mute` | Android, iOS (Android: the guest's media stream, over adb; a mute before API 35 sets the volume to 0 and the unmute restores it; API 34's volume is set as root, so a Play Store API 34 image can't change it) |
| `screenshot_compare`, `screen_compare` | Android, iOS (two PNG files, a named baseline and the live screen, two saved observe frames or a fresh capture of a device, compared on the host; need no device unless a source is `device`; not in the core toolset) |
| `audio_transcribe` | Android, iOS (a WAV file on the host, such as a capture's `path`; needs no device; Whisper on candle, in a simee built with `--features transcribe`, the model fetched on first use; a task for a tasks-capable client) |
| `audio_capture_start`, `audio_capture_stop` | Android, iOS (Android: emu's playback tap writes the PCM the guest plays to a WAV, one capture per device, simee's emu only; its id names the AVD, so the stop needs no device; the stop adds `peak_hz`, the strongest tone, and `mute` is iOS's) |
| `audio_wait` | Android, iOS (waits for sound, silence or a tone at `tone_hz` on the capture's tap, a 20 ms RMS detector with hysteresis and a `min_ms` hold; Android needs simee's emu; a task for a tasks-capable client) |
| `prefs_stores`, `prefs_read`, `prefs_write`, `prefs_delete`, `prefs_batch`, `prefs_watch` | Android, iOS (Android: an app's SharedPreferences and DataStore files over adb, `run-as` for a debuggable app or root, a write stops the running app (every process of it) first; iOS: its domain and app-group suites; see [api.md](api.md#app-preferences-prefs_)) |
| `observe`, `watch`, `observe_stop` | Android, iOS (the whole UI, every window with its accessibility tree, in wire format v1 ([observe.md](observe.md)). Android: simee's UiAutomation server, run with `app_process` and no APK, started by the first `observe` or `watch` and left running, holding the device's one UiAutomation connection, until `observe_stop` or a reboot ends it; `watch` is a cursor long poll that runs as a task. `observe` and `watch` are read-only, except `watch` with `stop: true`, a set (it ends the feed every caller shares); `observe_stop` is a set that also ends the device's watch feed. iOS: simee's accessibility helper in the simulator, one per device kept by the server and shared by `observe` and the watch feed; `observe` and `watch` turn the device's automation mode on by default (without it, no windows) and hold it until `observe_stop` or the server's shutdown puts it back; `automation: "off"` opts out, and `automation: "assert"`, which fails `busy` where another simee process asserts it, is a set. A read-only client's `observe` or `watch` turns the mode on too (left out, `automation` is a read), but it can't call `observe_stop`, so the mode stays on until the server shuts down: pass `automation: "off"` from such a client to leave the device as it is) |
| `act`, `global_action`, `hit_test` | Android, iOS (iOS's `act` runs in its accessibility helper and HID input, #2429 and #2434; its `global_action` is `home` only) (actions through the same reader as `observe` (#2115): `act` runs an accessibility action (`click`, `set_text`, `scroll_forward`, `focus`, `custom:<label>`...) on the node an observe frame names by window `id` and `key`, answers whether the framework accepted it, and refuses a key that is gone with the code `stale`; a recycled list row keeps its key when rebound to other data, so pass `expect` (the node's `label`, `value` or `identifier` from observe), which the device checks before acting and answers `stale` when it differs; an action is never sent twice, and an error with the code `ambiguous` means observe before retrying; `global_action` runs back, home, recents, notifications, quick settings and the rest; `hit_test` reads the node at a screen pixel. `act` and `global_action` act each time (in the `input` toolset); `hit_test` is read-only (in `observe`); all three are tasks, since the first call may start the reader ([observe.md "Actions"](observe.md#actions))) |
| `wait_for` | Android, iOS (waits for an element to appear, go, be tappable, have the focus or show a text, or for the screen to stop changing (#4768); read-only, and a task: it waits up to 60 s ([api.md](api.md) "Waiting for the screen")) |
| `nav_graph` | Android, iOS (an app's screens and the calls that led between them, learned from the accessibility tree (#4035); [api.md](api.md) "An app's screens") |
| `navigate_to` | Android, iOS (goes to a screen `nav_graph` knows by replaying those calls (#4035); a task: up to 5 min) |
| `explore` | Android, iOS (presses its way through an app to learn its screens, or validates the known ways (#4035); a task: up to an hour) |
| `share_sheet` | Android, iOS (lists, picks from or closes an open share sheet (#4100); a task: a long Android list is looked through first ([api.md](api.md) "Share sheet")) |
| `set_ui_state` | Android, iOS (sets a form's fields, switches and pickers in one call, leaving what already has its value and reading back what it changes (#4776); a task: up to 120 s ([api.md](api.md) "Filling in a form")) |
| `notification`, `notifications` | Android, iOS (a phone's or tablet's notifications (#2471): `notifications` lists them, read-only; `notification` finds, taps, dismisses, answers or clears them in the shade or Notification Center and closes it after; a task: it waits up to 60 s for a match ([api.md](api.md) "Notifications")) |
| `foreground` | Android, iOS (what is in front, read-only: the foreground app and its pid, Android's resumed activity, task and user, whether the screen is on and the lock screen in front, the keyguard and the display's rotation through one shell of dumpsys (`backend: native` over simee's own adb client, `stock` over the `adb` binary); iOS's front app and App Switcher through observe's helper and its lock and screen state from SpringBoard's notification states (`backend: stock`: `simctl spawn`'s notifyutil and launchctl list, and the host's ps for the focal app; no App Switcher); null where a platform or read doesn't say) |
| `app_state`, `wait_for_app_state`, `background_app`, `crash_app` | Android, iOS (an app's lifecycle (#2442): `app_state` reads foreground, background, suspended or terminated with the pid, `wait_for_app_state` waits up to `timeout_ms` for one, both read-only; `background_app` presses Home when the app is in front and with `kill` kills it once it is behind (Android `am kill`, iOS SIGKILL), and `crash_app` signals it (SIGABRT by default) and waits for the crash report naming its pid, both marked destructive. Two paths each: Android's native is simee's own adb client and stock the `adb` binary, over the same commands; iOS's native is libproc, `foreground`'s native read, the HID and kill(2), its stock `simctl spawn launchctl` and the host's `ps` (`background_app` has no stock path: simctl has no Home); all four are tasks, since iOS's first read can start observe's helper) |
| `db_list`, `db_tables`, `db_query`, `db_exec` | Android, iOS (an app's SQLite databases through the platform's own `sqlite3 -json`: the host's on iOS, in the app's data and app-group containers; the guest's on Android, as the app through `run-as`, so a debuggable build on an API 34 or later image. `db_query` and `db_tables` are read-only, live through SQLite's own locking or with `snapshot: true` from a consistent copy of the database and its WAL, at most `limit` rows; `db_exec` writes beside the running app (Android: `stop_app: true` stops it first) and is marked destructive, so a read-only client is refused it; see [api.md](api.md#app-databases-db_)) |
| `connections`, `traffic`, `network_shape`, `network_state`, `network_clear` | Android, iOS (Android: the emulator console's `network speed` and `network delay`, simee's `network loss` (not on the stock emulator; `loss_pct` is the percent of packets dropped in each direction, where on iOS it delays connections, reads and writes as retransmissions would, see [debugging.md](debugging.md#ios-network-shaping-no-root)), airplane mode for offline, and the guest's socket tables and per-uid counters over adb; rules, proxy and inject are iOS's) |
| `port_reverse` | Android (`adb reverse` mappings from a device port to a host port, kept per AVD in its `simee/` directory so a boot through simee makes them again; iOS has none: a simulator shares the Mac's network) |
| `app_compat` | Android (an app's compatibility changes: `dumpsys platform_compat` listed, and `am compat` / `cmd activity compat` overrides enabled, disabled or reset per app, `target_sdk:N` for every change a target bump turns on; stock through adb, native through simee's adb client; iOS has no per-app equivalent) |
| `integrity` | Android (what an app's root and emulator checks find, and signs of root shown to apps or hidden from them (#2514); [android.md](android.md) "Fault injection") |
| `fault`, `fault_state` | Android (fault injection over adb's shell: Doze, an app's standby bucket or inactive flag, battery saver, data saver, a thermal status, always-finish, a filled `/data`, `am send-trim-memory` and `am kill`, package disable, hide and hibernation, SELinux permissive and a read-only `/data` (root), held memory, named kill profiles, and a reset that clears every condition; what simee set per app is kept in the AVD's `simee/fault.json`; iOS has none) |
| `erase`, `status_bar`, `clear_status_bar`, `increase_contrast`, `hardware_keyboard`, `memory_warning` | Android, iOS (Android: SystemUI's demo mode, settings and `am send-trim-memory` over adb; `erase` on the AVD's disks) |
| `containers`, `ls`, `read`, `write`, `rm`, `du`, `clear_container` | Android, iOS (Android: in an app's container, through `run-as` for a debuggable app, root otherwise; `adb root` only with `root: true`, `pm clear` only with `pm_clear: true`) |
| `intent` | Android (`am start\|broadcast\|startservice` with typed extras, flags and user; stock over adb, native through simee's guest agent's binder calls from API 30, [#2617](https://github.com/auto-mobile-oss/simee/issues/2617)) |
| `app_links` | Android, iOS (Android: `pm get-app-links`, `set-app-links`, `set-app-links-user-selection`, `verify-app-links` and `reset-app-links` on API 31+, stock over adb, native through `DomainVerificationManager` for get and set to verified, [#2617](https://github.com/auto-mobile-oss/simee/issues/2617); iOS: swcd's associations read and overridden in its database, so a universal link opens the app with no apple-app-site-association fetch, [#3052](https://github.com/auto-mobile-oss/simee/issues/3052)) |
| `push_readiness` | Android, iOS simulators (read-only: whether a real push from FCM or APNs can reach an app, check by check, with what to do about each; [push.md](push.md)) |
| `notification_post` | Android, iOS simulators (injection: posts a notification on the device itself; it can't show what a server sent, [push.md](push.md)) |
| `push`, `notify`, `biometric` | Android, iOS (`push` is injection too: simee hands the payload to the device and no server is involved, so it can't show what a backend sent, or that it sent nothing; [push.md](push.md) is about real pushes. Android: an FCM message to the app's Firebase receiver, sent as root; an `am broadcast`; the fingerprint sensor through the console's `finger touch`. `reset_keychain` has no Android counterpart; see [android-notify-biometric.md](research/android-notify-biometric.md)) |
| `memory_sample`, `dynamic_island`, `backlight`, `keyboard_language`, `keyboard_layout`, `ca_debug`, `ca_debug_state`, `reset_keychain`, `defaults_read`, `defaults_write`, `network_env`, `audio_route`, `watch_gesture`, `remote_swipe`, `pointer`, `vision`, `carplay` | iOS |
| `wait_idle` | Android, iOS (a still screen: no frame for `quiet_ms`. iOS follows the display's frame callback. Android reads a frame count on a short poll, by `backend`: native is emu's count of the frames the guest posts, every window, over its console (simee's emu only); stock is the app's own `dumpsys gfxinfo` count for `bundle_id` or the app in front, one adb shell a read, so another process's animation isn't seen; auto prefers native and says `fallback_reason` when it falls back; within 500 ms of an input simee sent, it first waits for that input's first frame (`after_input=false` skips it, `first_frame_ms` says when it came); a task) |
| `device_resources` | Android, iOS (background work on or off in named groups, read back: launchd jobs on iOS, optional system apps, animations, screensavers and backup on Android; `restore` puts back what it turned off; see [api.md](api.md)) |
| `appearance`, `privacy`, `content_size` | Android, iOS (Android over adb, each reading back what it set: `cmd uimode night` (`mode` light or dark, and `auto` on Android); `pm grant|revoke` of the permissions an iOS service maps to, `deny` and `reset` with their user flags, and `read`, or for an app that targets an API before 23 their app-ops; `settings put system font_scale`, with `size: "reset"` on Android only; see [api.md](api.md#android-settings)) |
| `accessibility`, `accessibility_reset` | Android, iOS (the display and text accommodations by one set of field names, each change read back; every field answers `supported`, `needs_relaunch` and `rendered_in_captures`: on Android `settings put` over adb, where invert, color filter and extra dim are applied by the system but not drawn in the emulator's captures; on iOS only `invert` (`InvertColorsEnabled`), the rest unavailable with a reason; see [api.md](api.md#accessibility)) |
| `display_density` | Android (`wm density` and `wm size`: override, read, or `reset: true` to put both back; iOS has none: a simulator's screen is its device type's) |
| `settings` | Android (get, put, delete and list keys of the settings provider's system, secure and global tables, for the default user or `user` (an id or `current`), through `adb shell settings`; put and delete read the key back; get and list are read-only; `backend: native`, the guest channel's provider call, isn't built yet, so `auto` runs stock; iOS has none) |
| `display_profile` | Android (`cmd overlay` for the display-cutout and navigation-bar overlays, an OEM persona's display facets, and `debug.hwui.force_dark`, each read back; `rotate`'s `lock` and `user_rotation` set the rotation settings; `backend: native` isn't built yet, so `auto` runs stock; iOS has none) |
| `connectivity` | Android (`svc wifi\|data\|bluetooth\|nfc`, `cmd connectivity airplane-mode` and `cmd location set-location-enabled`, any subset, then all six read back; native over simee's own adb client, stock through the adb binary; iOS has no such radios) |
| `system`, `clock` | Android (`system`: do not disturb, the animation scales, brightness and the screen-off timeout, each set over the settings provider and `cmd notification` and read back; `clock`: the guest's wall clock and zone, set by `cmd alarm set-time` or `date`, `host: true` back to the host's time; `backend: native` (API 30+, `auto`'s choice) is simee's guest agent, the same service commands and provider calls with no shell; iOS has none) |
| `clipboard_get`, `clipboard_set` | Android, iOS (the clipboard's plain text, exact: iOS natively in process through CoreSimulator or stock through `simctl pbpaste` and `pbcopy`, a set read back; Android through emu's clipboard pipe on its console, no adb, a set waiting for the guest to take it; a device the stock emulator runs is refused) |
| `locale` | Android, iOS (the device's languages, region format, one app's languages, time zone and forced right-to-left, each set, read back and reset: iOS through the device's own `defaults` and `launchctl`, apps relaunching to pick each up; Android over adb, the device's locales applied by a framework restart only when they aren't already in force, its cost in `restart_ms`; see [api.md](api.md)) |
| `add_media` | Android, iOS (photos and videos from absolute host paths into the device's library, each checked on the host first: iOS natively through CoreSimulator or stock through `simctl addmedia`, and the Photos library read until it lists each file; Android through `adb push` to `/sdcard/DCIM/<album>` under names that replace nothing, a media scan, and the media store read until it lists each file; a task; see [api.md](api.md)) |
| `seed` | Android (made-up contacts, calendar events, call log entries and received messages from one plan, tagged by namespace so `reset` removes only them; messages and contact photos need root; a task; see [api.md](api.md)) |
| `add_files` | Android, iOS (documents (PDF, text, Office, OpenDocument, EPUB, archives) from absolute host paths where the system file picker and Files app list them, each checked on the host first: Android through `add_media`'s push, media scan and media store read into `/sdcard/Download` or `/sdcard/Documents` (stock `content` or simee's guest agent); iOS a copy into the Files app's On My iPhone, the local File Provider's storage (no stock path), of any file type with `any_type`; a task; see [api.md](api.md)) |
| `link`, `unlink`, `links`, `link_status` | Android, iOS (watch-phone: CoreSimulator's device pairs, iOS; headset-phone: on the host network on iOS, `net-forward` on Android; Wear OS watch-phone: `adb-forward`, saved in both AVDs and rebuilt on boot, see [design/device-links.md](design/device-links.md)) |
| `boot` with `companions` | Android, iOS (also boots the devices it is linked to, the phone first, each as `boot`, the group admitted as one with refuse or wait (all or none); the result's `companions` lists each with `booted` or its `error`, and a client limited to some devices is refused unless every linked device is allowed; and a companion that fails doesn't fail the call; it is the same task as `boot`) |
| `perf_series`, `perf_metrics`, `perf_records`, `perf_record`, `perf_record_open`, `perf_record_query`, `perf_record_compare`, `perf_record_delete`, `perf_retention`, `mem_artifacts`, `mem_artifact`, `mem_artifact_delete` | Android, iOS (`mem_artifact*` are the memory tools' kept heap dumps and reports: `mem_artifact_delete` always confirms; the performance store in `~/.simee/perf` (`%LOCALAPPDATA%\simee\perf` on Windows), by device id: history outlives a device; `perf_record_open` opens the artifact on the host running the server; `perf_record_delete` always confirms, and `perf_retention` confirms a change (a shorter retention deletes what it drops) but not a read with no limit named; see [research/perf-store.md](research/perf-store.md)) |
| `perf_watch` | Android, iOS (the device's samples as they are recorded, a long poll by cursor; the device is sampled once a second from the first call until 90 s after the last; a task) |
| `device_incidents` | Android, iOS (the emulators simee booted that went away without `shutdown`, newest first: exit code or signal, the end of `emu.log`, the last kept frame; a simulator has none until a broker session records its loss) |
| `perf_check`, `perf_baseline`, `perf_baselines` | Android, iOS (budgets and baselines over the same store, the same rules and verdicts on both platforms; a metric a platform doesn't record is `not_evaluated` with the reason; a failed check is kept as a `budget_breach` record; `perf_baseline` folds a window into an unexpired baseline of the same name at `weight`, and refuses one otherwise unless `replace: true` starts it over; see [api.md](api.md#budgets-and-regression-checks-perf_check) and [research/perf-budgets.md](research/perf-budgets.md)) |
| `mem_leaks`, `mem_heap`, `mem_vmmap` | Android, iOS (iOS: the host's memory tools on one app. Android: libmemunreachable's scan, the class histogram of an `am dumpheap` hprof, and `/proc/<pid>/smaps` by kind of mapping, as root; see [api.md](api.md#memory-tools-mem_)) |
| `mem_meminfo` | Android (`dumpsys meminfo`: categories and object counts, any app, no root) |
| `mem_alloc_sites` | Android (malloc_debug's `backtrace` heap dump, `am dumpheap -n`: live native allocations by stack, for an app launched with `malloc_stack_logging`; Android's counterpart to the iOS-only `mem_history`, by site rather than by address) |
| `ui_updates` | Android, iOS (which views or composables re-ran over a window. iOS, SwiftUI: source `trace`, the app's own graph trace when launched with `ui_trace`, or `instruments`, xctrace's SwiftUI template. Android, Compose: source `inspector`, simee's agent in a debuggable app, or `trace`, the runtime's own trace sections in a Perfetto capture of any app; see [api.md](api.md#ui-updates-ui_updates)) |
| `trace_start`, `trace_stop`, `trace`, `traces` | Android, iOS (system traces on demand, each a `trace` record of the performance store: Android's `perfetto` over simee's adb client or `adb`, iOS simulators through `xcrun xctrace` only, on macOS; see [api.md](api.md#system-traces-trace-trace_start-trace_stop-traces)) |
| `method_trace` | Android (ART method tracing of a debuggable or shell-profileable app for up to 8 s: exact call counts and wall time per method and per composable; see [api.md](api.md#method-trace-method_trace)) |
| `tooling_inventory` | Android, iOS (the host's SDK packages, simee's renderer, AVD homes, orphan `.avd` directories and goldens; on macOS the Xcodes, simulator runtimes with their devices, every known device set, and SDKs paired with a runtime build that isn't installed; with sizes, references and in-use state; read-only; [#865](https://github.com/auto-mobile-oss/simee/issues/865), design in [#834](https://github.com/auto-mobile-oss/simee/issues/834)) |
| `tooling_check` | Android, iOS (newer revisions of the installed system images, platform-tools and renderer against Google's SDK manifests, per install channel, never a downgrade; on macOS each Xcode and runtime against what `xcodes` lists, and each SDK's runtime pairing; read-only, `openWorldHint` since it fetches manifests and xcodes' lists; see [api.md](api.md))|
| `tooling_policy`, `tooling_pin` | Android (the approval policy for tooling updates and cleanup, `ask`, `auto` or `never` per class, with the lock file that makes `auto` possible, and the pins that hold a package back; a call with no parameters only reads; anything that may loosen it (a class set to `auto` or `ask`, a window, a lock file, an unpin) asks for confirmation, and a read-only client can set nothing; [#863](https://github.com/auto-mobile-oss/simee/issues/863), design in [#834](https://github.com/auto-mobile-oss/simee/issues/834)) |
| `tooling_install` | Android (install what the SDK lacks, from nothing: a system image by `api`, `tag` and `abi` (the host's by default), platform-tools and simee's renderer, [#2374](https://github.com/auto-mobile-oss/simee/issues/2374). Goes through the tooling policy's `download` class and confirms every time (a `dry_run` asks nobody), refuses when the volume lacks room, never replaces an installed package; a task, so it reports progress and can be canceled) |
| `tooling_images` | Android (system images by short name, `36` or `36/play`, the host's ABI: `list` them with what uses each and what a project file asks for, `install` them through `tooling_install`'s checks, `remove` them by `tooling_cleanup`'s reviewed plan, refused while an AVD or a golden uses one, [#3673](https://github.com/auto-mobile-oss/simee/issues/3673); confirms when it installs or runs a removal; a task) |
| `tooling_stage`, `tooling_apply`, `tooling_rollback` | Android, and iOS for `tooling_stage` and `tooling_apply` (download and unpack a package update beside the SDK; switch a stage in, keeping the replaced copy as the one rollback copy; restore it. On macOS they also download a simulator runtime build with `xcodebuild -downloadPlatform` and add it with `simctl runtime add --move`, never beside a booted device's runtime of the same OS and version, [#867](https://github.com/auto-mobile-oss/simee/issues/867). Each goes through the tooling policy and confirms every time; a switch is refused while a running device uses the package, or waits with `when: idle`; never a downgrade except a rollback; tasks, so they report progress and can be canceled; [#862](https://github.com/auto-mobile-oss/simee/issues/862), design in [#834](https://github.com/auto-mobile-oss/simee/issues/834)) |
| `tooling_cleanup` | Android, iOS (a dry-run-first cleanup of the SDK, or with `platform: ios` of simulator disk: caches of devices that aren't running and runtimes no device or Xcode needs: the plan with a `plan_token` reads and changes nothing; `dry_run: false` with that token deletes only what the reviewed plan named, after a fresh plan agrees, each item checked again right before it is touched. Unused system images, old renderer revisions, rollback copies past 7 days, partial downloads, goldens of a missing image; `compact` punches holes in idle images and loses nothing. AVDs only by name in `devices`, or `all_devices` with `confirm_all_devices`; a task; [#864](https://github.com/auto-mobile-oss/simee/issues/864), design in [#834](https://github.com/auto-mobile-oss/simee/issues/834)) |
| `storage` | Android, iOS (what devices, system images, simulator runtimes, goldens, recordings and caches take on disk, largest first, with last use, what uses each, whether it is kept, linked or a broken AVD stub, totals by kind and one-click `reclaim` suggestions; reads only; a task; [#1495](https://github.com/auto-mobile-oss/simee/issues/1495), [docs/storage.md](storage.md)) |
| `reclaim` | Android, iOS (frees disk by a rule (`unused_days`, `orphaned`, `broken`, `created_by`) or named `items`, or with `trim` keeps shut-down simulators and removes their logs, caches and, on slim devices, rendered wallpapers, or with `dedupe` keeps them and replaces their files identical to another's of the same runtime with APFS clones of one copy: the default dry run is the plan with a `plan_token` and reads only; `dry_run: false` with the token deletes what the reviewed plan selected, never a running, kept or linked device or anything in use, and confirms first, naming how many items, their size and the first few; a task; [#1495](https://github.com/auto-mobile-oss/simee/issues/1495)) |
| `storage_mark` | Android, iOS (marks items kept, out of every `reclaim`, or tags who created them (`created_by: test`); an id `storage` doesn't list is refused; [#1495](https://github.com/auto-mobile-oss/simee/issues/1495)) |
| `tooling_setup_plan`, `tooling_setup` | iOS (guided Apple setup on macOS: the plan reads what is there (each Xcode's license and first-launch state, paired runtimes, `xcode-select`) and lists the exact commands and every license they accept; `tooling_setup` runs that plan only with its `plan_token`, the one consent for all of it, and always asks the user first. An Xcode that isn't installed comes through the user's browser, where they sign in to Apple; a download that takes longer ends the run in `needs_download`, and the same call goes on ([#3662](https://github.com/auto-mobile-oss/simee/issues/3662)). A sudo password stops the run and names the command for the user's terminal, and for a user who can't use sudo it ends in `needs_admin` with a script for an administrator ([#6016](https://github.com/auto-mobile-oss/simee/issues/6016)); a task; [#1357](https://github.com/auto-mobile-oss/simee/issues/1357)) |
| `tooling_xcode` | iOS (which Xcode simee uses and simee's own pin for it, saved in the state directory and exported as `DEVELOPER_DIR` to simee's children: no `sudo`, no `xcode-select` change; a call with no parameters only reads, and so does `prepare: "plan"`, the script of the Xcode's privileged steps; a pin or unpin is a setting, so a read-only client can't make it; `action: install` with no `xip` downloads from the address in `from`, or opens Apple's download page in the user's browser, and asks the user first, naming the address ([#3662](https://github.com/auto-mobile-oss/simee/issues/3662)); [#866](https://github.com/auto-mobile-oss/simee/issues/866), design in [#834](https://github.com/auto-mobile-oss/simee/issues/834)) |
| `hang_watch` | Android, iOS (iOS: the main thread through libproc, with `sample`'s stack. Android: the system's own ANR from logcat, with the main thread's stack from `/data/anr` or DropBox, also in `crash_reports`) |
| `mem_history` | iOS (Android records allocation stacks or addresses, never both: see [research/android-memory-tools.md](research/android-memory-tools.md)) |
| `manufacturer_profile` | Android (a phone maker's keyboard, battery manager and display on a stock device, together, and all put back by `reset`; see [api.md](api.md)) |
| `keyboard_profiles` | Android (through CtrlProxy on the device; how `type {mode: "ime"}` types, #2516) |
| `repair_input` | iOS (brings back the legacy HID path after Xcode 27's Device Hub switched the device's input to `dtuhidd`: clears and posts `com.apple.coredevice.dtuhidd.active`, restarts `backboardd` and waits for SpringBoard, about 10 s, as a task, which sends the app in front to the background. You rarely need it: while the flag is set, touches, keys and buttons go through `dtuhidd` itself, and only what it can't carry (3+ fingers, the pencil, pointer, Apple Pay, Action; watch, TV, CarPlay and Vision touches and keys) fails with an error naming `dtuhidd`; `repair: true` on an input call repairs first (10 to 45 s inline: only `type` runs as a task) and sends it the legacy way; see [ios-versions.md](ios-versions.md#dtuhidd-input-switch-xcode-27)) |
| `park`, `unpark` | Android, iOS (iOS: a settled spare's processes stopped with SIGSTOP, never its `launchd_sim`, and continued; Android on simee's emu: the guest's clock frozen with the console's `clock freeze` and resumed, its wall clock then set to host time plus the skew recorded at the park; `balloon_mib` inflates the balloon of a device booted with `balloon` before the freeze, and the unpark gives the prior target back. A device tool that needs the device running unparks it first and says `unparked: true` (with a `warning` when the readiness wait ran out or the clock wasn't stepped); `info` and `screen` and `screenshot` answer with `parked: true` on iOS (`processes` answers as usual), `info` and `thumbnail` on Android, and resources, subscriptions and the server's own lookups never unpark; see docs/api.md "Parking") |

A test keeps this page honest: it fails if a tool isn't named here.

## Resources

| URI | Contents |
| --- | --- |
| `simee://devices` | Every device on both platforms, with its state (JSON) |
| `simee://runtimes` | iOS runtimes and Android system images |
| `simee://device-types` | iOS device types |
| `simee://form-factors` | The form-factor matrix, with inputs or why one is unsupported |
| `simee://camera/sources` | Every source a device camera can link to, and the host's camera permission (`camera_sources`) |
| `simee://sessions`, `simee://sessions/{session}` | The broker's open sessions, or one of them, open or ended (`sessions`); a subscription follows `session_watch` |
| `simee://links` | Every device link with its kind, members and state, derived when read (`links`) |
| `simee://prototype/guide` | What a prototype spec can say: fields, nodes, actions, events, platform modules with the runtimes that serve each, limits; printed from the validator's contract, so a test fails when it drifts (`prototype`) |
| `simee://prototype/starters/{chat,ride,band}` | Valid starter specs (a messaging app, ride-hailing, a fitness-band companion) to show with `prototype` and edit (#4062) |
| `simee://prototype/icons{?query}` | The icon names a spec can use that contain `query`, at most 100, with how many there are in all; also read as `automobile:prototype/icons?query=…`, which the validator's unknown icon error names (`prototype`) |
| `simee://prototype/{id}/web{?device,frame,revision}` | A prototype shown from this server, as one HTML page in a device frame (`text/html`): `frame` a frame's id (default `pixel-9`, or `iphone-16` for one shown on iOS), `revision` a kept revision (default the latest), `device` the one meant when it was shown on several (`prototype_export`, #2533) |
| `simee://prototype/{id}/embed{?device,revision}` | The same prototype as the JSON envelope AutoMobile's web library mounts (`application/json`) |
| `simee://prototype/{id}/compose{?device,revision}` | The same as one Kotlin file with Jetpack Compose (`text/x-kotlin`) |
| `simee://prototype/{id}/swiftui{?device,revision}` | The same as one Swift file with SwiftUI (`text/x-swift`) |
| `simee://devices/{device}/links` | The links the device is in (`links` with `device`); a subscription says when one goes `active`, `pending` or `broken` |
| `simee://devices/{device}` | The device's info (`info`): identity, form factor, sub-platform, profile, paths |
| `simee://devices/{device}/screen` | The screen now, a PNG shrunk so its longest side is at most 1024 px (a 1206×2622 iPhone is 402×874): what an agent reads (a booted device) |
| `simee://devices/{device}/screenshot` | The screen now, a PNG at the device's own size (a booted device) |
| `simee://devices/{device}/logs` | The newest 200 lines of the last 5 seconds of the log, the unified log or logcat (`text/plain`; a booted device) |
| `simee://devices/{device}/network` | The requests the device's proxy has logged, as `network_flows` lists them by default: no bodies, credential headers redacted (a booted device; iOS and Android; needs the `network_flows` tool's toolset) |
| `simee://devices/{device}/network/errors`, `simee://devices/{device}/network/slow`, `simee://devices/{device}/network/stats` | The logged requests that failed (not answered, or 4xx or 5xx), those that took 2 s or more, and the log summed by host and endpoint (`network_stats`) (a booted device) |
| `simee://devices/{device}/apps` | Installed third-party apps, by bundle id or package name (`apps`) |
| `simee://devices/{device}/apps/{bundle_id}` | One app's version and build, signing, entry points and deep links (`app_info`) |
| `simee://devices/{device}/tree` | Every window's accessibility tree now (`observe`; a booted device); a subscription says when what is on the screen changed |
| `simee://devices/{device}/processes` | The device's processes with CPU and memory (`processes`; a booted device) |
| `simee://devices/{device}/failures` | The device's 20 newest crash reports (`crash_reports`; a booted device); a subscription follows `failures_watch` |
| `simee://devices/{device}/perf` | The last minute of its recorded frame rate, CPU and memory (`perf_series`); a subscription samples the device and follows `perf_watch` |
| `simee://devices/{device}/incidents` | The times its emulator went away without simee stopping it (`device_incidents`); a subscription says when it is lost again |
| `simee://devices/{device}/prefs/{bundle_id}` | Every key of an app's preference stores, typed (`prefs_read`, read fresh); a subscription follows the app's change feed (`prefs_watch`) |
| `simee://devices/{device}/prefs/{bundle_id}/{store}` | One preference store of an app (a `store` id from `prefs_stores`); a subscription follows its change feed. Write and delete keys with the `prefs_write`, `prefs_delete` and `prefs_batch` tools |
| `simee://devices/{device}/sdk-events/{bundle_id}` | The events the AutoMobile SDK in an app sent (`sdk_events` without a cursor): the oldest 1000 the log holds, with `cursor`, `dropped` and `connected`; a subscription says when the log changes |
| `simee://devices/{device}/db/{bundle_id}/{path}{?sql,limit}` | One read-only query of an app's SQLite database (`db_query`, its answer as JSON with its change `token`): `{path}` as `db_list` lists it, `sql` the query (the database's tables and views when left out), `limit` its rows; a subscription polls the database's change token and re-runs the query only after the app commits (iOS and Android; needs the `files` toolset) |
| `simee://outputs/{id}{?offset,length}` | A result too big to send inline, or a file a result names on the host (an exported recording, a crash report): see [Large results and host files](#large-results-and-host-files) |
| `ui://simee/device` | The device view's page (`text/html;profile=mcp-app`) |

A resource read never unparks a parked device (#653, #2717): nobody asked for it, and a subscription
reads every second or two. On iOS, info, screen, screenshot and processes are read from the host as
it is; logs, apps and preferences fail saying the device is parked (call the tool, or `unpark`). On
Android only the device's info (and its thumbnail) is read as it is, and every other resource that
reaches the device fails the same way.

`{device}` is a UDID or an AVD name; `{bundle_id}` and `{store}` are as the `prefs_*` tools take
them. Each is percent-encoded as one path segment. A database's `{path}` is too
(`data%2Fuser%2F0%2Fcom.example%2Fdatabases%2Fnotes.db`; its own `/` segments are read as the
same resource), and its `sql` is percent-encoded in the query string, where `+` is a plus sign,
not a space. `simee://device/{device}…` is read as
`simee://devices/{device}…`, and a subscription is announced under the spelling the client gave.
A resource is served only when the server serves the tool it reads through (`processes` is the
`debug` toolset's, `prefs_read` the `prefs` toolset's, `runtimes`, `device_types` and
`form_factors` the `lifecycle` toolset's, `links` (both link resources) the `lifecycle`
toolset's, `camera_sources` the `camera` toolset's, `db_query` the `files` toolset's, and the prototype guide, starters and exports the `debug` toolset's, since `prototype` and `prototype_export` are there): a client of the
default `core` server can't read, list, template or subscribe to them, and a read says which
toolset has it. `simee://outputs/{id}` is served by every server, to the client that made the call.
`resources/list` includes each device's resources that apply to it (screens for a booted device,
its tree, logs, processes, failures, performance and apps too, and the apps of a simulator that is off), and `resources/templates/list` the
templates. Preferences, database queries and an app's details are templates only, since every app
has some, and so are a device's losses, which most never have. (An emulator's console is the `console` tool.) A device that doesn't exist is the
specification's "resource not found" (`-32602` for the current revision, `-32002` for the earlier
ones); one that isn't running is an internal error that says so.

`screen` is the one to subscribe to. A client that wants the device's own pixels reads
`screenshot`, the `screenshot` tool's answer unchanged. Neither takes a size.

### Large results and host files

A result over 64 KiB of JSON is kept as a file (#4774). The answer then has a line of text saying so,
a `resource_link` to `simee://outputs/{id}`, and a `structuredContent` that still matches the tool's
output schema, with its lists emptied and its long texts cut. `SIMEE_MCP_INLINE_MAX_BYTES` sets the
size; `0` sends every result inline. An answer that is a picture is always sent whole. The same call
by the same client with the same result, `help` for one, gets the link and file it got before: nothing
is written again, and the file is kept an hour from then.

A picture is kept as a file too (#5507): beside its image block, `structuredContent` of `screenshot`,
`recording_frame`, `thumbnail`, `wait_idle` and `scene_render`, and `screenshot` in that of `observe` and
`watch` with `screenshot: true`, has `uri` (a `simee://outputs/{id}` that reads as the image),
`mime_type` and `bytes`. A client that passes on only the structure still has the picture.

A result that names a file on simee's host carries a link to that file too: an exported recording, a
crash report, a HAR, a performance record, a pulled file. A client on another machine reads it over
the connection it already has.

- A read returns at most 1 MiB, or `length` bytes (8 MiB at most) from `offset`. `_meta`
  `simee/range` has the file's `size` and the `next_offset` to go on from, null at the end. Text is
  never cut inside a character; anything that isn't text is base64 in `blob`.
- An output can be read for an hour, by the client that made the call (its bearer token over HTTP),
  while the device policy still allows that call. After that, or once the file is gone, the read says
  it expired. The newest 256 are kept, at most 64 of them pictures kept this way.
- Clients of the 2025-03-26 revision, which has no `resource_link`, are sent every result inline.
- In a broker session opened with `artifacts`, a kept result goes to `outputs/` in the session's directory
  instead, and stays there.
- Kept results are files only their owner can read, under `<state dir>/mcp-outputs/`, deleted after
  they expire or when the server ends. A file a tool wrote stays where it is.

**Subscriptions.** The API has nothing to subscribe to, so a subscription re-reads: while a client
is subscribed (`subscriptions/listen` with `resourceSubscriptions`, or `resources/subscribe` for an
older client), a watcher re-reads each subscribed resource at that kind's pace and sends
`notifications/resources/updated` when it differs from the last read. The pace is also the most
often it can be announced, so a burst of changes is one notification, and the client reads the
state at that moment:

| Resource | Re-read every | Counts as a change |
| --- | --- | --- |
| `screen`, `screenshot` | 1 s (`SIMEE_MCP_SCREEN_FPS`, above 0 and up to 30 frames a second) | The device's frame differs; an unchanged frame isn't shrunk or sent |
| `logs` | 1 s, through the device's log stream (the first read starts it; later reads spawn no `log show`) | A new newest line: lines aging out of the window say nothing, and a burst is one notification |
| `network` | 1 s | A request was logged (the newest `seq` moves, or a request's `proxy_id` is not the one you last saw: a proxy restart, which asks you to read from 0); the log aging out says nothing, and a burst is one notification. Read `network_flows` with `since` (the last `seq` seen) for what is new, `seq` for one request |
| `network/errors`, `network/slow`, `network/stats` | 1 s | Another request failed, another took 2 s or more, or any was logged; a proxy restart asks you to read again, as for `network` |
| `perf` | 1 s, a poll of `perf_watch` | Samples were recorded |
| `failures` | 2 s, a poll of `failures_watch` | A failure was filed, also one filed while the device couldn't be read |
| `tree` | 1 s | A window, a node or the focus differs; when the tree was read and how long it took don't count |
| `processes` | 2 s | A process starts or exits (its pid and path); CPU and memory moving don't count |
| `devices` and the resource list (`resourcesListChanged`, a server that serves `devices`) | 1 s | A device appears, disappears, or starts or stops running (`notifications/resources/list_changed`) |
| `prefs` (an app's stores, or one) | 1 s, a poll of the app's change feed (`prefs_watch`, which reads nothing on the device); 2 s re-reads when there is no feed | A key changed (the feed lists a change, or dropped some, or restarted); with no feed, the bytes differ |
| `db` (a query of an app's database) | 1 s, `db_query` with `if_changed` (a few `stat`s on the device, no `sqlite3`, while the database's files are unchanged) | The query's columns and rows differ once a commit moved the token; a commit that leaves them alone (another table) says nothing |
| Everything else (`info`, `apps`, the catalogues) | 2 s | The bytes differ |

**Proxy restarts.** `network` is read by request number, and the numbers begin again when the
proxy restarts. Each flow `network_flows` lists carries a `proxy_id`, one value per proxy start,
and the feed's cursor keeps the `seq` and `proxy_id` of the newest request it saw. A restart that
logged anything (a flow from another `proxy_id`, however many it logged and however much of the
log it rolled) sends `notifications/resources/updated` with
`"_meta": {"simee/reset": true}` in its params (`_meta` is where every revision this server speaks
allows a notification to carry metadata, and its keys are prefixed): the client drops what it
holds of the feed and reads it again from the start. An ordinary new request has no `_meta`. A
cursor whose request merely aged out of the proxy's bounded log, or a long request that ended
after a later one began, is not a restart (the `proxy_id` is the same): it is an ordinary update.
A proxy that predates `proxy_id` is judged by the numbers alone.

**Preference feeds.** A subscribed `prefs` resource doesn't re-read the store: its first read
starts the app's change feed (`prefs_watch`, the feed the tool of that name polls, shared by every
reader in the server's process) and reads the store once, as the baseline, and after that each
second asks the feed, without waiting, whether a key changed since. A feed that dropped changes
before they were read, or started again (its cursor is gone), sends the update with
`"_meta": {"simee/reset": true}`: re-read the store. A feed that ended (the device stopped) is
started again at the next read, which re-reads the store and announces it if it differs. A store
whose feed can't be had (its platform has no feed yet, or the server runs its most feeds) is
re-read every 2 s instead. When a feed is lost after it told of a change (it ended, or a poll
failed), the store's re-read is a fresh baseline: it is announced with `simee/reset` whatever it
finds, since the client's copy may differ from the last read even when the store is back to it.
The last subscription to a store (counted across every connection to the server) stops its feed
when it unsubscribes or its connection ends (`prefs_watch` with `stop`), so a client that cycles
through many stores doesn't fill the server's 64 feeds. Subscriptions are counted by the feed,
so `booted` and the device's UDID naming one store are two holds on one feed. A `prefs_watch` tool
caller following the same feed then gets `"reset": true` and a new cursor at its next poll (a new
feed: re-read the store); only a caller waiting at the moment of the stop sees `"ended": true`.

**Database queries.** A subscribed `db` resource is polled through `db_query`'s change token
([api.md](api.md#app-databases-db_), "Changes"): its first read runs the query and keeps the
`token` it answers; after that each second asks `db_query` with `if_changed: <token>`, which reads
only the database's and its WAL's size, inode and modification time and the WAL's and the WAL
index's headers and answers `unchanged` while they are the same. When the app commits (a WAL append, a checkpoint, a WAL
restart) the poll runs the query and keeps the new token, and the update is sent only if the
query's columns and rows differ from the last read. The server keeps nothing but that token and a
hash of the rows per subscription; the API keeps nothing at all. A read that fails (the device
stopped, the database is gone) drops the token and counts as a state, so its return is announced.
On Android each poll is one `run-as` shell through adb, so the app must be a debuggable build.
A connection's database subscriptions are polled one after another (on Android one adb exec
each), so many on one connection stretch the round past a second.

What is already there when a subscription starts is its baseline: nothing is sent for it. A
subscription added to a connection that has others keeps their baselines. A resource that can't
be read (a device that isn't running) counts as a state, so booting a device announces its screen.

**Cost.** A connection with no subscriptions has no thread and makes no read: reading, listing
and listing templates are the calls they ask for and no more. A `subscriptions/listen` is one thread (and an older client's
subscriptions together another, per connection or HTTP session), reading what it watches one
resource after another, and sleeping until the next read is due: 1 wake-up a second for a screen,
the list, or both, and no CPU a test can see
([benchmarks.md](benchmarks.md#mcp-idle-subscription)). The reads themselves are what costs:
a subscribed screen is one `screenshot {format: "hash"}` a second, which makes no image (more at a higher `SIMEE_MCP_SCREEN_FPS`), and
a subscribed iOS `logs` keeps the device's log stream running for as long as someone reads it (it
stops after 5 idle minutes) and reads its last 5 seconds from it, so only the first 5 seconds of
a subscription (while the stream is younger than its window) run `log show` on the device. Each
read is one period after the last finished, so a slow screenshot lowers the rate instead of
piling up. The thread stops when the client cancels the listen (`notifications/cancelled`),
unsubscribes its last resource, or its connection ends (stdin closes; the HTTP session is deleted
or expires), and no notification follows.

Subscribing to `simee://device/{device}/…` and `simee://devices/{device}/…` is one read, announced
under each spelling. An older client (`initialize`) has no way to ask for `list_changed`, so it is
not offered it and the device list isn't read for it; `subscriptions/listen` is where
`resourcesListChanged` is. `toolsListChanged` is offered there too, and an older client is sent
`notifications/tools/list_changed` without asking: a client's list changes when it calls
`set_tool_enabled` ([above](#turning-tools-on-during-a-session)). A server without that tool offers neither.

Over HTTP every stream of notifications queues at most 256 of them for a client that reads
slowly: a session's `GET` stream, and the response stream of a `POST` (a `subscriptions/listen`'s
notifications, a long call's progress). A queue keeps only the latest update for each resource
(and for the list, for the request's progress, and for each task's state), so a screen announced
30 times a second never pushes out a logs or prefs update queued behind it. Past 256 different
things the oldest notification is dropped (each is only "something changed"; the client reads the
state when it next looks), so a stalled client never holds up the watcher. Two messages are never
dropped or merged: a `subscriptions/listen`'s acknowledgement, which comes first, and a request's
response, which comes after the notifications queued before it.


### Large results and host files

A result over 64 KiB of JSON (`SIMEE_MCP_INLINE_MAX_BYTES`; `0` sends everything inline) is kept as a
file. The answer is then one line of text with the size, a `resource_link` to `simee://outputs/{id}`
and the file's path on the host, and `structuredContent` with every list emptied and long texts cut,
still what the tool's output schema says. A result that names a file simee wrote or found
(`recording_export`, `perf_record_stop`, `network_har`, `app_export`, `pull_file`,
`audio_capture_stop`, `audio_synthesize`, `crash_reports`, `crash_app`, `screenshot_compare`'s
`diff_path`) carries a link to it as well, so a client on another machine can read what it can't open.

Read an output with `resources/read`: at most 1 MiB, or `length` bytes (up to 8 MiB) from `offset`.
`_meta` `simee/range` says `{offset, length, size, next_offset}`, `next_offset` being null at the end.
JSON and text come as `text`, never cut inside a character; the rest as `blob`. An output belongs to
the client whose call made it and lasts an hour; each read asks the policy again whether that call is
allowed, and one that has expired says so. Clients of revision 2025-03-26, which has no
`resource_link`, are sent everything inline.

## Prompts

`prompts/list` and `prompts/get` serve workflows an agent (or its user, from a prompt menu) can
start with a few arguments. Each prompt's text is one user message that names the tools to call, in
order, with their arguments, and the end state to reach, then a line saying which toolset has each
tool, whether this server serves them, and if not, the `SIMEE_MCP_TOOLSETS` value to restart it
with (the agent can't change it itself). The texts are kept short, since they land in the agent's
context.

| Prompt | Arguments | Tools, in order | End state |
| --- | --- | --- | --- |
| `boot-and-install` | `platform` (`ios` or `android`), `form_factor`, `app_path` | `devices`; if none, `form_factors`, `runtimes`, `device_types` (iOS), `create`; `boot` with `admission: "wait"`; `install`, `apps`, `launch`; `screenshot` | A booted device of that form factor running the app in front |
| `reproduce-bug` | `device?`, `steps`, `capture` (`logs`, `recording` or `both`) | `devices` (no `device`); `screen`, `screenshot`; `logs` with `stream` (logs); `tap`, `swipe`, `type`, `key`, `button`, a `screenshot` after each step (recording); `logs`, `crash_reports` | Whether it reproduced, the steps as run, the screenshots and log lines |
| `capture-bug` | `device?`, `steps` | `devices` (no `device`); `record_start`, `screenshot`, then `tap`, `swipe`, `type`, `key`, `button` with a `record_mark` on each step, `record_status` with the lease token to keep the recording alive, `record_stop`, `recording` | The recording's id and directory, whether it reproduced, the markers with their times, and the manifest's warnings (needs the `record` toolset, which the text says) |
| `audit-contrast` | `device?`, `screen_description?` | `devices` (no `device`); `screenshot`, then `tap`, `swipe`, `button` to reach the screen (at the screenshot's upright pixels); `contrast_check` with `appearance: "both"` | Each finding with its element, box (upright pixels, as the screenshot), colors and ratio, worst first |
| `find-slowness` | `device` | `host`, `devices_usage`, `processes`, then `mem_vmmap`, `mem_heap`, `mem_leaks` on the app's process | The cause with its numbers: the host, the device's share, or a process |
| `across-form-factors` | `app_path`, `form_factors` (separated by commas) | `form_factors`, `devices`, `create`; `boot_many` with `admission: "wait"`; per device `install`, `apps`, `launch`, `screenshot`; `shutdown` when done | A screenshot per form factor with its layout problems |

- Arguments are strings, as MCP has them. `prompts/get` refuses (`-32602`) an unknown prompt,
  an argument the prompt doesn't take, a value that isn't a string or isn't one of its choices,
  and missing or blank required arguments (all of them, in `data.missing`).
- Every revision the server speaks has prompts; 2025-03-26 has no `title` on a prompt or its
  arguments, so its clients get none. The capability is `prompts: {listChanged: false}`: the
  prompts are fixed for a build.
- `prompts/list` pages by `cursor` and `nextCursor`, 50 to a page (so one page today); a cursor
  that isn't a previous page's `nextCursor` is `-32602`. Its result carries the same cache hints
  as `tools/list`.
- There is no screen recording over MCP (recording isn't an API method), so `reproduce-bug`'s
  `recording` is a screenshot after each step. There are no stream tools, so there is no prompt to
  stream a device.
- The prompts are a table in `crates/sim-mcp/src/prompts.rs`, each with the tools its text may
  name. Tests check that each is a tool (a renamed tool fails them), that the text names nothing
  else in backticks and every one of them in some set of arguments, and that each named tool is
  either served or named with the toolset and setting that serve it. The eval suite
  ([mcp-evals.md](mcp-evals.md)) plays each prompt's reference plan against the server and checks
  its end state.

## Tasks

A client that declares `io.modelcontextprotocol/tasks` gets a task, instead of a blocked call, for
these tools: the ones whose page in [docs/api/methods/](api/methods/) says `MCP task: yes`
(generated from `LONG_RUNNING` in `crates/sim-mcp/src/tools.rs`; `cargo xtask docs`).

A call can run for seconds (`db_exec`'s one `sqlite3` run for up to 60 s; see `ui_updates`, `trace` and
`method_trace` in docs/api.md): the result
has `resultType: "task"`, a `taskId`, `pollIntervalMs` (1 s) and `ttlMs` (an hour). The methods are
a list in `crates/sim-mcp/src/tools.rs`; every other tool answers inline.

- `tasks/get` returns the task: `working` (with `statusMessage` saying how long it has run and
  the call's last step, below), then `completed` with the tool's result in `result`, or `failed`
  with a JSON-RPC `error`. `failed` is for the server's own failures; a tool that returns
  `isError: true` completes, as the extension specifies.
- `notifications/tasks` carries the whole task when it ends, and at each step while it works, to a
  client that listened for its id (`subscriptions/listen` with `taskIds`).
- `tasks/cancel` (and `notifications/cancelled`, for a blocked call) is cooperative, as the
  extension allows: the task is `cancelled` at once, and the call stops at its next safe point,
  undoing what it had half done:
  - `boot_many` starts no more devices and shuts down, within a second, those it was booting that
    it had started: the ones it found off when their turn came and booted itself. A device that was
    running or booting when its turn came (another caller's, even one started after this call was
    admitted) is left as it was. Its result has the devices that finished, a reason for every
    other one and `canceled: true`, and the canceled task keeps it as its `result`: listeners
    hear the task again (`notifications/tasks`, still `cancelled`) once that result is in.
    A blocked call that is canceled, and any call whose client goes, has nobody to read its result:
    then those that finished are shut down too, and the clones of `clone_from` deleted.
  - `boot` shuts down the device it was booting, if it started it (by the same rule).
  - A device another owner has leased since (`device_lease`, `session_open`) is left running in
    every case, and the error says so.
  - `golden_ensure` stops at the next settle sample, shuts down and deletes the device it was
    building and frees the build lock; `session_open` gives back the device it was preparing.
  - `create`, `clone` and `import` delete the device they made, if the cancel came while they ran.
  - A call waiting for the host to admit its devices (`admission: "wait"`) stops waiting and starts
    nothing.
  - `install`, `erase`, `settle`, `shutdown`, `export`, the memory tools and `ui_updates` stop only before they
    start (an install after measuring its bundle): once running they can't be interrupted, finish
    in the background, and their result is discarded.

  The status message says which applies.

### Progress

A long call reports its steps as `sim-api` reaches them: `boot_many` the devices done of all
(`3 of 8 done`, as each finishes), `boot`, `create`, `clone` and the other long methods their phases
(`install`: checking, then installing with the bundle's size, 0 to 2). A client that gave a
progress token on a blocked call gets each step as `notifications/progress` with `progress` and
`total` in those units (devices, phases), at once; between steps a heartbeat every 2 s keeps it
informed (and its timeout reset) with a value partway to the next unit, so the value only
increases. A call that counts nothing, or whose first progress was a heartbeat, reports seconds
instead (`progress` is the seconds it has run, no `total`). Nothing is sent after the response. A
task's steps are its `statusMessage`. The older revisions get the same notifications.

`boot_many` boots the same way whether or not anyone watches it: its backend's window keeps
`concurrency` devices booting and starts the next as soon as any finishes, with the same ports,
shaper builds and settle timeouts. A hook in the window tells the call as each device finishes
(the step a watcher hears) and is asked before each start (how a cancel starts no more). Phases
inside a device's boot (settled), bytes for `install`, `export` and `import`, and stopping a
`settle` or a memory tool mid-run need hooks in the backends (`ios.rs`, `sim-android`,
`memtools.rs`) and are not here yet.
- A `boot`, `boot_many`, `create` or `clone` result carries `admission` (and `pacing`) in
  `structuredContent` only; the text is one line, such as `ok (admit)`, so it doesn't repeat them.
- A result's text is its full JSON by default, because the specification only says a server
  returning `structuredContent` SHOULD also return the JSON as text, and a host may pass the model
  nothing but `content`. A server started with `SIMEE_MCP_SHORT_TEXT=1` (or `true`) sends a
  current-revision client a result over 4 KB of JSON (an `observe` tree, `logs`, `devices`, `info`) as
  one line of text and the whole result as `structuredContent`, such as `ok: 1432 nodes, 3 windows;
  full result in structuredContent`. The line keeps every top-level scalar (`next_cursor`, `total`,
  `truncated`, ids): `ok: 100 items, next_cursor="c-42", total=900; full result in structuredContent`.
  Use it only with a host that reads `structuredContent`. Older revisions and results at or under
  4 KB always keep the full text. It halves the bytes of each such result (Linux VM, unoptimized
  build: 100 nodes 27.0 KB to 13.6 KB, 500 nodes 136.6 KB to 68.4 KB, 2000 nodes 553.6 KB to 276.9 KB).
- At most 8 task calls run at once; a ninth is refused with a tool error until one ends. A
  canceled task's call counts until it has stopped (an install until it ends), so cancelling
  makes room only as calls stop. Finished tasks are kept for an hour.
- A server runs 8 calls at once. So that waiting for a recording's files doesn't take them all, 4 `recording_files`
  calls at a time wait as long as their `wait_ms` says and others at most 500 ms. Such an answer may have nothing
  new: call again.
- `tasks/update` only acknowledges: nothing a simee task does needs the client's input.

`create {install: true}` (#2374) installs a missing Android system image through `tooling_install`: with no `confirm` it answers `needs_confirmation` and creates nothing; `confirm: true` (after asking a person) installs and creates, and `boot: true` boots the result, so one task call goes from nothing to a booted device. `emu -provision` (SDK downloads) and recording are not API methods, so they are not tools or tasks yet;
when they become methods they join the list above by a one-line change.

## The device view (app)

`device_view` (`device`, default `booted`) is an [MCP App](https://modelcontextprotocol.io/extensions/apps/overview):
its tool definition points at `ui://simee/device`, and a host that renders apps shows that page in a
sandboxed frame next to the conversation. The page:

- shows the device's screen, refreshed once a second while it is visible;
- sends a click as `tap`, a drag as `swipe` (in the device's pixels, mapped from where the pointer
  is on the picture), the text box as `type`, and the Home, Back, Recents and Lock buttons as
  `button`;
- does all of this by calling the same tools an agent calls, through the host, so it works on
  either platform and needs no connection of its own. A button the device's form factor lacks
  shows the tool's error in the status line.

The page is one file (`crates/sim-mcp/src/app.html`) with no external origins; it takes the host's
theme variables where it is given them. A host without app support sees the tool as an ordinary
one that returns the screen size.

Over HTTP the view is live: `device_view`'s result carries `stream.url`, the server's
`/stream.avcc` with a ticket for that device, and the App resource's CSP allows that origin
(`connectDomains`). The page decodes the device's H.264 there with WebCodecs onto a canvas, and
falls back to one screenshot a second when it can't (no stream over stdio, a refused or stalled
stream, no WebCodecs). When the picture's shape changes (a rotation, a fold), the page asks for the
screen's size with a `screenshot` before it sends the next tap or swipe. The format, the tickets and the backpressure are in
[streaming.md](streaming.md#in-a-browser-without-a-media-server-1175).

## Over HTTP

```bash
simee mcp --http                       # http://127.0.0.1:8377/mcp, loopback; token from the state directory
simee mcp --http 127.0.0.1:9000 --token-file ~/.config/simee/mcp-token   # loopback, a token file of your choice
simee mcp --http 0.0.0.0:8377 --tls-cert cert.pem --tls-key key.pem   # every interface, HTTPS (see TLS)
simee mcp --http 0.0.0.0:8377 --tls-self-signed --tls-name box.lan      # HTTPS, a development certificate
simee mcp --http 0.0.0.0:8377 --insecure-remote   # every interface, plain HTTP (see Security)
simee mcp --http --no-auth             # loopback, no token: any local user or process can connect
simee mcp --http 127.0.0.1:8377-8387   # the first free port in the range (at most 64 ports)
```

Given `HOST:FIRST-LAST`, the server tries each port in order and binds the first free one. Only a
busy port moves on to the next; any other error fails at once, and a range with every port busy is
refused, naming the range. The bound address is on stderr in one stable line, `simee mcp: listening
on http://127.0.0.1:8379/mcp` (`https://` with TLS), so several private servers on one host (one per
CI job) need no agreed ports. The TLS and non-loopback rules apply to every port in the range.
`simee mcp install --http URL` writes one fixed URL, so a range there is refused: give it the URL
the server printed.

### One process for the socket and MCP

`simee serve --mcp-http ADDR` serves the [JSON socket](api.md) and this transport from one process: `ADDR` and every flag of
`simee mcp --http` for the bind, TLS, tokens, OAuth, policy, audit log and tools mean the same, with the same refusals (the
flags that limit clients limit MCP's, not the socket's, and are refused without `--mcp-http`). With no `ADDR` it is the host config's
`mcp.http`, else 127.0.0.1:8377. `session_open {mcp: {}}` on the socket then answers a session's own
endpoint ([mcp-safety.md](mcp-safety.md) "A token for one session's device"), and `session_close` on either front ends it.
A session that another process ends loses its token within 2 seconds. A SIGTERM waits for the calls of both. `--pid-file`,
`--launcher-pid` and `--orphan-idle` are `simee serve`'s own ([api.md](api.md) "Private server"): the file names the socket, the log
names the MCP address, and an open MCP session keeps an orphaned server up as a connection does.

### Readiness

`GET /readyz` says whether this host can take work: 200 or 503, with `ready`'s answer (`{ready, reasons,
capacity: {ios: {free, max}, android: {free, max}}}`) as JSON. It needs no token, so a load balancer can poll it
every few seconds: it starts no process, and its reasons name pools and goldens but no path. On a loopback
bind it answers loopback host names only, as `/mcp` does. [farm.md](farm.md#a-host-service) says what `ready` checks.

### Private daemon

A harness that starts `simee mcp --http` for its own use can have it clean up after itself
([#3537](https://github.com/auto-mobile-oss/simee/issues/3537)):

```bash
simee mcp --http 127.0.0.1:8377-8387 --pid-file "$RUN/mcp.pid" --launcher-pid $$ --orphan-idle 60
```

- `--pid-file PATH` writes `{"pid", "addr", "url", "version", "token_file", "state_dir"}` once the server
  listens, so a harness reads the port that was bound (the one a range chose) and the token file from it.
  `url` is the endpoint, `http://127.0.0.1:8379/mcp` or `https://` with TLS, the same as the `listening on`
  line's; `addr` is its `host:port` only, with no scheme or path. The file is
  written under a temporary name and renamed (atomic), mode 0600. A file left by a process that is gone
  is replaced; one naming a running process is refused: the server binds, then exits with an error. The server
  removes it on a clean exit and on the SIGINT/SIGTERM drain (not on a second signal or `SIGKILL`;
  the next start replaces it). Removing the file yourself makes the server drain and exit.
- `--launcher-pid PID` with `--orphan-idle SECS` (default 900) makes the server drain and exit, as
  SIGTERM does (exit code 143), once that process is gone and no MCP session has been open for
  `SECS`. A session its client abandoned without closing it counts until it has been idle for the
  server's session idle limit (an hour), so it adds up to that to the wait. It checks every second (`kill(pid, 0)`; a process another user owns counts as alive). An open
  session, or the launcher coming back, restarts the window. Unix only: on Windows the flag is refused.

Every request carries `Authorization: Bearer <token>`. On its first run the server writes a random
token to its default token file and prints the file's path (never the token); later runs reuse it.

This is the Streamable HTTP transport: one endpoint, `/mcp`.

- `POST` carries one JSON-RPC message. A notification or a response is accepted with 202. A request
  is answered with `application/json`, or with a `text/event-stream` when something about it comes
  before its response (`notifications/progress` for a long call with a progress token, a
  `subscriptions/listen`'s acknowledgement and notifications); that stream ends with the response.
  A client that accepts only JSON gets the response alone.
- A client of the current revision (2026-07-28) is stateless: it needs no session, and its requests
  share one server (tasks are found by their unguessable ids). It cancels a request by closing its
  response.
- A client of an earlier revision opens with `initialize`, whose response carries an
  `Mcp-Session-Id`. Every request after it must name that session (400 without one, 404 for one
  that ended or expired); each session is its own server, as each stdio connection is, with its
  own negotiated revision, requests and subscriptions. `GET` opens the session's stream for what
  belongs to no request (`notifications/resources/updated`); `DELETE` ends the session.
  `notifications/cancelled` names one of the session's own requests.
- A request of the current revision (one whose `_meta` names it) mirrors its body in headers, as
  2026-07-28 requires: `MCP-Protocol-Version` equal to the `_meta` version, `Mcp-Method` equal to
  the method (case-sensitive) and, for `tools/call`, `prompts/get` and `resources/read`, `Mcp-Name`
  equal to the `name` or `uri`. `Mcp-Name` may use the `=?base64?…?=` form, which is decoded before
  comparing. A missing or different one is 400 with -32020 (HeaderMismatch). A missing
  `clientCapabilities` is 400 with -32602, a method the server doesn't have is 404 with -32601, and
  an unsupported version is 400 with -32022.
- `MCP-Protocol-Version`, when sent, must be a revision the server speaks (400 otherwise). An older
  revision's client may leave it out (2025-03-26 had none).
- Request ids and progress tokens are replaced by ones unique to the process on the way in and put
  back on the way out, so clients that reuse ids don't see each other's answers. Every message goes
  through the same server code as stdio: the transport only carries it.
- Streams carry no event ids, so a dropped stream can't be resumed with `Last-Event-ID`; a long call
  is better made a task (Tasks extension) and polled.

### TLS

`simee mcp --http` serves HTTPS itself when asked, so a client on another machine can connect with
a token and nothing else in between. TLS is the `tls` cargo feature, on in the default build (#714). It is
[rustls](https://github.com/rustls/rustls) on the aws-lc-rs provider, the crypto HTTPS inspection
uses too, built with the host's C compiler (cmake or NASM on some targets), and nothing else on the
system. A build with `--no-default-features` refuses the flags below and says how to build it
(`--features tls`).

```bash
# A certificate you have: PEM files, the chain leaf first (Let's Encrypt's fullchain.pem works).
simee mcp --http 0.0.0.0:8377 --tls-cert fullchain.pem --tls-key privkey.pem

# A development certificate: made on first use, kept in the state directory, named for the
# addresses clients will use.
simee mcp --http 0.0.0.0:8377 --tls-self-signed --tls-name box.lan
```

- **What it speaks.** TLS 1.3 only (a TLS 1.2 client is refused), ALPN `http/1.1`, no client
  certificates, no 0-RTT. The key can be RSA, ECDSA (P-256 or P-384) or Ed25519; others are refused at start. The certificate and key are read
  once, at start: restart the server after renewing them.
- **Plaintext on a TLS port** is refused: the client gets a `400` in the clear that says this port
  serves HTTPS, and the connection closes. A bind that isn't loopback with neither TLS nor
  `--insecure-remote` (also spelled `--insecure`) is refused at start; with TLS it needs no
  acknowledgement. `--insecure-remote` is for plain HTTP, and TLS doesn't relax any other rule:
  the bearer token (below) is still required on every request, and `--no-auth` still only works on
  loopback.
- **The self-signed certificate** is ECDSA P-256, valid for two years, and names `localhost`,
  `127.0.0.1`, `::1`, the address the server binds when that is one address (not `0.0.0.0`) and
  each `--tls-name`. It lives in `mcp-tls.pem` in the state directory (with the token file's
  rules: a directory only you can write, a regular file you own, mode 0600, no symbolic link), and
  later runs reuse it, so the fingerprint stays the same. It is made again, and says so, when it
  was made for other names, has under 30 days left, or is damaged. A copy without the key,
  `mcp-tls-cert.pem`, is written beside it: that file is what to give a client. Never copy
  `mcp-tls.pem` off the machine: it holds the key.
- **Trusting it.** The server prints the certificate's SHA-256 fingerprint in the form
  `openssl x509 -fingerprint -sha256` prints, so a client can pin it or be checked against it:

  ```bash
  curl --cacert mcp-tls-cert.pem -H "Authorization: Bearer $(cat mcp-token)" https://box.lan:8377/mcp ...
  openssl s_client -connect box.lan:8377 </dev/null 2>/dev/null | openssl x509 -noout -fingerprint -sha256
  ```

  A client that connects to an address or name the certificate doesn't carry fails its name check
  (that is what `--tls-name` is for).
- **Limits.** The handshake runs on the connection's own thread, holds one of its slots and has
  the same deadline as a request head (`request_timeout` from the accept), so a client that stalls
  or trickles a handshake is cut off as one that trickles a request is, and TLS doesn't raise the
  connection caps. After it, a head or a body has one deadline however slowly its bytes arrive,
  even when they trickle inside one TLS record; bodies and heads are bounded and framing is as
  strict as over plain HTTP. A connection turned away for the limits can't be told so in TLS: it
  gets the `503` in the clear. A failed handshake is logged (at most once a second), with the
  client's alert when it sent one (`UnknownCA`: the client doesn't trust the certificate).
- **Cost.** On a kept-alive connection TLS adds nothing a test can see. A call on a new connection
  pays the handshake ([benchmarks](#tls-cost) below).

#### TLS cost

`https_call_overhead` (`cargo test --release -p simee-mcp --features tls https_call_overhead --
--ignored --nocapture`) times `identity` `tools/call`s against the server in the same process,
next to `http_call_overhead`'s plain rows. Medians of 5 rounds, two runs, a 4-vCPU Xeon @ 2.2 GHz
Linux VM (not an Apple silicon host), 2026-11-28:

| Call | Plain HTTP | HTTPS (TLS 1.3) |
| --- | --- | --- |
| Kept-alive connection, bearer token | 100 µs | 93-102 µs |
| New connection, one call (plain: no token) | 227 µs | 1.5-1.6 ms resuming the last session; 2.1 ms with a full handshake |

A client that keeps its connection pays the handshake once. Not measured: macOS, TLS under
concurrent load, a network between the two ends. These rows are not in
[benchmarks.md](benchmarks.md) yet.

### OAuth

A client that signs in through an authorization server (the MCP authorization spec's flow) can use
this server as its resource server. `--oauth-resource` turns it on (the `tls` cargo feature's
crypto does the signature checks, so it is in the default build and not in a `--no-default-features`
one):

```bash
simee mcp --http 0.0.0.0:8377 --tls-cert cert.pem --tls-key key.pem \
  --oauth-resource https://box.lan:8377/mcp --oauth-issuer https://auth.example.com \
  --oauth-jwks ~/.config/simee/jwks.json --oauth-scope mcp
```

- `GET /.well-known/oauth-protected-resource/mcp` (RFC 9728: the well-known segment goes between
  the resource's host and path) answers without a token with the resource, its authorization
  servers (`--oauth-authorization-server`, default the issuer), `bearer_methods_supported:
  ["header"]` and the scopes. A client that gets a 401 reads `WWW-Authenticate: Bearer
  resource_metadata="…"` (RFC 6750 §3), finds the authorization server there and runs the flow with
  it.
- The access token is a JWT (RFC 9068), checked on every request without any call to the
  authorization server: the signature (RS256 or ES256; `none`, the HMAC algorithms and `crit` are
  refused) against the key set in `--oauth-jwks` (a JWK Set file: RSA and P-256 keys, picked by
  `kid`), `typ` `at+jwt` or `application/at+jwt` (RFC 9068: an ID token signed with the same key is refused), `iss` equal to `--oauth-issuer`, `aud` naming `--oauth-resource` exactly (RFC 8707: a token
  minted for another server is refused), `exp` (30 s of clock skew forgiven), `nbf`, a `sub`, and
  each `--oauth-scope` in `scope` or `scp`. A bad token is 401 with `error="invalid_token"`; a
  good one lacking a scope is 403 with `error="insufficient_scope"`.
- The key file is re-read when it changes and replaces the whole key set, so a rotation is
  rewriting it and revoking a key is leaving it out. A file that is deleted, empty, unreadable or
  holds no usable key trusts no key (every token is refused, and the server logs why) until it is
  good again; a half-written file costs a few 401s, not a restart. A session belongs to its token's `iss` and `sub`, as it belongs to a
  static token.
- Without `--token-file`, OAuth tokens are the only credentials and no token file is made. With
  one, either works. `--no-auth` and `--oauth-resource` contradict each other. A non-loopback bind
  still needs TLS or `--insecure-remote`, and a non-loopback `--oauth-resource` must be `https`.

**Providers whose tokens say `typ: JWT`.** Many authorization servers sign access tokens with the
header `typ: JWT`, not RFC 9068's `at+jwt`, and this server refuses them (`invalid_token`: "the
token type `JWT` is not an access token"), because the check is what stops an ID token signed with
the same key from passing as an access token. Keycloak's tokens are such by default; its client
settings have an option to use `at+jwt` as the access token header type (Clients, the client,
Advanced, "Use 'at+jwt' as access token header type": turn it on), and an Audience mapper puts
`--oauth-resource` in `aud`. Microsoft Entra ID issues `typ: JWT` access tokens with an `aud` of
the application's ID, and has no setting for either, so its tokens are refused as they come: put
an RFC 9068 authorization server (Keycloak configured as above, say) in front of it, federating
sign-in to Entra. Check a provider's current documentation; the header names a token's own type,
so decode a sample token's header (`cut -d. -f1 | base64 -d`) to see what it sends.

Not built: the authorization server itself, token introspection (RFC 7662), dynamic client
registration, and fetching the key set by URL (the server makes no outbound request). Keep the
JWKS file in step with the issuer's by hand or with a cron job; fetching it is a follow-up.

### Security

- A client that spawns `simee mcp` for an agent that has one broker session starts it with `--session <id>`: calls need no
  `device` or `owner`, and another's is refused ([mcp-safety.md](mcp-safety.md) "A token for one session's device").
- The server heartbeats the broker sessions a client opens (`session_heartbeat` every 2 s) until `session_close` or the
  client's connection ends; then the device is released about 10 s later. A session is also released 2 minutes after
  the last call that carries its `owner`, so pass `owner` with each call ([session-broker.md](design/session-broker.md)
  "When a session is released").
- `session_open` with `mcp` over HTTP mints a bearer token for one session's device only, with no fleet
  tools, that dies at `session_close` or the session's end ([mcp-safety.md](mcp-safety.md) "A token for one
  session's device"). The client sends it to the answered `mcp.url` as `Authorization: Bearer <token>`: the
  token is the line in the file `mcp.token_file` names, or `mcp.token` when `inline_token: true` asked for it.
- A `--no-default-features` build has no TLS and no OAuth. Over HTTPS the token is protected from the
  network. Without TLS, for access from another
  machine put the server behind a TLS-terminating reverse proxy (nginx, Caddy) on the same host,
  keep it bound to loopback, and keep the token on. A non-loopback bind without TLS serves plain
  HTTP, where the token crosses the network in the clear, so it is refused unless
  `--insecure-remote` acknowledges that (a trusted network only).
- Authentication is on by default, on every bind, loopback included: a request without a valid
  `Authorization: Bearer <token>` gets 401. Tokens come from `--token-file` (default: `mcp-token`
  in simee's state directory, `$SIMEE_STATE_DIR`, else `~/Library/Application Support/simee` on
  macOS and `$XDG_STATE_HOME/simee` or `~/.local/state/simee` elsewhere). A missing file is created
  with one random 256-bit token, mode 0600, in a directory created 0700. The file must be a regular
  file (a symbolic link is refused), owned by the user running the server and readable by them
  only, and its directory must not be writable by group or others (or owned by another user):
  these are checked on the open file, so it can't be swapped in between. One token per line (one
  per client, say); `#` lines are comments. Rotate by rewriting the file: it is re-read when it
  changes, and a removed token is refused on the next request.
- `--no-auth` turns the token off, and is refused on a non-loopback bind. Loopback is not private:
  without a token, every other user and process on the host can drive the devices (another account
  on a shared Mac, a CI job on a shared runner, a container on the host network), and so can anyone
  who reaches a reverse proxy on this host, since the proxy connects from loopback (nginx's default
  `proxy_pass` even sends a loopback `Host`). Use it only on a single-user machine with no proxy.
- A session belongs to the token that opened it: a request, `GET` stream or `DELETE` naming another
  token's session gets 404, as for a session that doesn't exist, and a full session table makes
  room only from the caller's own sessions. (Without a token every client is the same caller.)
- A request with an `Origin` header (a browser page) is refused with 403 unless the origin is a
  loopback one, and on a loopback bind a `Host` that isn't a loopback name is refused too: a page on
  another site can't reach the server through DNS rebinding.
- `/stream.avcc`, the device view's video, is one of two paths a page of another origin may read: it
  takes no bearer token but a ticket (`?t=`, 256 random bits) that a `device_view` call made
  through the client's policy, naming one device and holding that client's policy, kept 10 minutes
  past its last use and never past an hour in all. Where the server authenticates, the ticket is
  bound to the token that made the call: every claim checks that token again (a rotated token file
  or a revoked OAuth key ends it), and an open stream checks every second and ends with the reason.
  It shows video only. `Host` is checked as above. At most 8 streams run at once,
  and a viewer whose write blocks for 2 s, or who takes over 10 s for one picture, is dropped.
- `/recording/<ticket>/<path>`, a recording's files ([below](#a-recordings-files)), is the other. Its ticket is made,
  bound and ended in the same way by a `recording_files` call, and names one recording. Every request asks the client's
  policy again. At most 16 files are sent at once, 64 KiB of each in memory.
- Framing is strict, so a proxy and this server can't read one request two ways: `Content-Length`
  is ASCII digits only, chunk sizes hex digits only, `Transfer-Encoding` at most once and exactly
  `chunked`, never both; a `GET`, `DELETE` or other non-`POST` with a body is refused. Any 4xx or 5xx
  answer closes the connection (`Connection: close`), so nothing after an error is read as a request.
- Bounds: a body is at most 8 MiB (413 past it, before it is read) and a request head 16 KiB (431).
  A connection's first request head must be in within 10 s of the connection opening, and a later
  one within 10 s of its first byte (at most 8 blank lines may come before a request line); the
  deadline is never extended by what arrives. A body then has 10 s of its own. An idle kept-alive
  connection closes after 15 s. At most 64 connections are served at once, and 8 from one address that
  have not yet authenticated (a connection gives its address slot back with its first request that
  carries a valid token, or at once with `--no-auth`); 503 past either, each on its own thread
  (no async runtime), and 32 sessions. A session with no request for an hour is closed, its `GET`
  stream with it (the stream's pings don't count as use).
- A waiting response looks every 0.5 s whether its client is still there (an event stream sends a
  comment every 15 s, and at every look once the client has stopped sending), and a client that has
  gone (a write to it fails, or the connection is reset) cancels its request. A client that only shut down its sending side is still served: if it accepts
  `text/event-stream` its response becomes a stream whose pings tell whether it is still reading;
  otherwise its call runs to the end.

### A recording's files

A player in a page reads a recording from the server that has it (#6293). Over HTTP the answer of `recording_files {id}`, a
call without `since`, also has `url`: `http://127.0.0.1:8377/recording/<ticket>/`. Each file that the recording lists is
under it by its path, `<url>manifest.json` first:

```js
const { url } = answer.structuredContent;
const manifest = await (await fetch(url + "manifest.json")).json();
const start = await fetch(url + manifest.video.file, { headers: { Range: "bytes=0-65535" } });
```

- **Which files.** What `recording_files` lists now, and nothing else: another path is 404. While the recording runs only
  its sealed files are served, so not the manifest yet. The video's closed segments are among them when its transcode is off. A deleted recording's files are 404 too.
- **Secrets.** The `url` opens the manifest, the video, the sound, `device_state.jsonl` and `perf/samples.jsonl`. The
  manifest is redacted as a bundle's is: no attachments, secrets out of the tracks' labels, home folders as `~`, and
  `redaction.state` is `redacted`. So its length and checksum aren't the `bytes` and `sha256` that `recording_files` lists,
  which are the recorded file's; its `ETag` is its own. The other tracks and the attachments are 403: they hold typed text, tokens and headers as recorded, which no tool shows
  unasked. `recording_files {id, reveal: true}` gives a `url` that opens every file. As with `recording_events`, a person
  confirms that and a read-only client is refused it. A page that isn't to see secrets is better served an unpacked
  `recording_export {format: "bundle"}`.
- **Ranges.** `GET` and `HEAD`, with one `Range` (`bytes=0-99`, `bytes=100-`, `bytes=-100`); 416 past the end.
- **Replaced files.** Each file has an `ETag`, a sealed file's checksum as it was when it was sealed. A program other than
  simee that writes other bytes of the same length into a sealed file isn't noticed. Send it back as `If-Range`, and the range is of the file you have, or the
  answer is the whole new one (200). With `If-Match` the answer is 412 instead. A file that is replaced or deleted while it is
  sent goes on as it was.
- **The ticket** is a secret: whoever has the `url` can read those files. It lasts 10 minutes unused and an hour at most;
  after a 403 call `recording_files {id}` again. A reverse proxy's access log would have it, so leave `/recording/` out of it.
- With a wildcard bind (`0.0.0.0`) the `url` names the loopback address, as `device_view`'s does: a page on another host puts
  the server's address in its place.
- 503 with `Retry-After` when 16 files are being sent already. A transfer whose client reads nothing for 2 s, or takes 20 s for
  64 KiB, ends: ask for the rest with a `Range`.
- Each request lists the recording's files, so it costs more the more files there are: ask for a few big ranges, not many
  small ones.

Per-call overhead, a `tools/call` of `identity` (`sim-api`'s real method) in a loop: each run is the
median of 5 rounds, and the table gives the median of 3 runs, µs per call. Apple M3 Max,
2026-11-27, release build, with other builds running (load average 20 to 30):

| Path | µs per call |
| --- | --- |
| stdio (the server reading from one OS pipe and writing to another, as `simee mcp` does) | 19.5 |
| HTTP on loopback, one kept-alive connection | 44.9 |
| HTTP, kept-alive, with a bearer token | 45.6 |
| HTTP, a new connection per call | 106.4 |

So HTTP adds about 25 µs per call on a kept-alive connection (checking a token adds about 1 µs)
and about 85 µs with a connection per call: small next to a device method (a `tap` or `screenshot`
takes milliseconds). Reproduce: `cargo test --release -p simee-mcp http_call_overhead -- --ignored --nocapture`.

## Limits and what is not here

- Completions, logging and sampling are not offered; the specification deprecates three of them.
  Elicitation is used, and only to confirm a destructive call ([mcp-safety.md](mcp-safety.md)).
- Cancelling stops `boot`, `boot_many`, `create`, `clone` and `import` at their next safe point
  and undoes what they half did; it doesn't stop an install, erase, settle or memory tool already
  running (above).
- The change notifications are polled, at each resource's pace above, and only for what a client
  subscribed to; a change shows up at the next read, not when it happens. A subscribed screen
  has its pixels hashed at each read even when it doesn't change, and an input made through simee's own tools doesn't bring the next read forward.
  A change between a client's last read and its subscription's baseline read isn't announced.
- Over HTTP: OAuth checks JWT access tokens against a key file (no introspection, no key fetch by
  URL: [OAuth](#oauth)), TLS only in a build with the `tls` feature (on by default) and with certificates read at start,
  no resumable streams, and an `Origin` allowlist beyond loopback and the connection limits aren't
  configurable.
- Tool calls run in the server's process, on its own threads, with a session per thread; they don't
  go through a running `simee serve`, so a long-lived MCP server holds its own simulator connection.
- A tool is as powerful as the method: `exec` runs programs inside an iOS device, `write` and `rm`
  change its files (confined to the device's data directory), `delete` and `erase` destroy data.
  Review a client's approval prompts accordingly; the annotations say which tools only read.

## Sources

- [Specification 2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28) and its
  [changelog](https://modelcontextprotocol.io/specification/2026-07-28/changelog): stateless
  requests, `server/discover`, `subscriptions/listen`, error codes, the stdio transport.
- Transports: [2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports)
  and [2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports)
  (Streamable HTTP: one endpoint, `Mcp-Session-Id`, `MCP-Protocol-Version`, `Origin` validation).
- [Versioning](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning) and
  [Streamable HTTP](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http)
  in 2026-07-28: per-request versions, -32022's `supported` list, the dual-era rules, the mirrored
  headers and -32020; [lifecycle 2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle)
  for `initialize`'s negotiation.
- Conformance tooling, for the comparison in [Conformance](#conformance): the
  [Inspector](https://github.com/modelcontextprotocol/inspector) (its README and
  `docs/cli-smoke-testing.md`) and the [conformance suite](https://github.com/modelcontextprotocol/conformance)
  (README, `--help`, `requirements/`).
- Authorization: the MCP [authorization spec](https://modelcontextprotocol.io/specification/2025-06-18/basic/authorization)
  (a server is an OAuth resource server; protected resource metadata; audience binding),
  [RFC 9728](https://www.rfc-editor.org/rfc/rfc9728) (protected resource metadata),
  [RFC 6750](https://www.rfc-editor.org/rfc/rfc6750) (bearer challenges),
  [RFC 8707](https://www.rfc-editor.org/rfc/rfc8707) (resource indicators),
  [RFC 9068](https://www.rfc-editor.org/rfc/rfc9068) (JWT access tokens) and
  [RFC 8725](https://www.rfc-editor.org/rfc/rfc8725) (JWT best practice: fixed algorithms, no `none`).
- [Tasks extension](https://github.com/modelcontextprotocol/ext-tasks) (`io.modelcontextprotocol/tasks`).
- [MCP Apps](https://github.com/modelcontextprotocol/ext-apps) (`io.modelcontextprotocol/ui`,
  specification 2026-01-26): `ui://` resources, `_meta.ui.resourceUri`, the postMessage protocol.
- [`rmcp`](https://crates.io/crates/rmcp), the official Rust SDK, for the comparison above.
