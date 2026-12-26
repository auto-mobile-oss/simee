# MCP clients

Connect an MCP client to `simee mcp` (the stdio server in [mcp.md](mcp.md)) with one command:

```bash
simee mcp install claude-code        # write the entry into the client's config
simee mcp install claude-desktop     # the same for Claude Desktop
simee mcp install cursor --dry-run   # print the file it would write, change nothing
simee mcp config vscode              # print the snippet and the file it belongs in
simee mcp install claude-code --http # connect to a running `simee mcp --http`, with its token
```

Clients: `claude-code`, `claude-desktop`, `cursor`, `vscode`, `windsurf`, `codex`, `gemini`.

`install` merges one entry into the client's file. Other servers, their order and (for Codex's TOML)
comments stay as they are. It refuses to replace an existing entry of the same name without
`--force`; an identical entry is left alone. A file that isn't plain JSON (comments, trailing
commas) is refused untouched instead of rewritten. The write is atomic (a temporary file in the
same directory, then a rename), keeps the original file's permissions, and writes through a
symlink to the file it points to; a symlink to a missing file is refused rather than replaced. If
another program rewrites the file while `install` works (Claude Code updates `~/.claude.json`
itself), `install` merges again from the new content once, then refuses. A new file is created
private (`0600`). Restart the client afterwards.

| Option | Meaning |
| --- | --- |
| `--scope user\|project` | The client's per-user file (default) or the file in the current directory |
| `--name NAME` | The server's name in the client's config (default `simee`) |
| `--toolsets LIST` | Sets `SIMEE_MCP_TOOLSETS` for the server, e.g. `core,debug` (validated; see [Toolsets](mcp.md#toolsets)) |
| `--env KEY=VALUE` | More environment for the server (repeatable) |
| `--command PATH` (alias `--bin`) | The binary the client starts. Default: the path you ran `simee` as, when that is a symlink to this binary (a Homebrew `bin/simee` outlives `brew upgrade`), else this binary's own path. Always absolute |
| `--dry-run`, `--force` | `install` only |
| `--http [URL]` | Connect to a running `simee mcp --http` at URL (default `http://127.0.0.1:8377/mcp`) instead of starting `simee mcp` ([Over HTTP](#over-http)). Not with `--toolsets`, `--env` or `--command`: those configure a server the client starts |
| `--token-file PATH` | With `--http`: the server's token file (default `mcp-token` in simee's state directory, the one `simee mcp --http` uses) |
| `--token-env VAR` | With `--http`: write a reference to the environment variable VAR instead of the token |
| `--no-auth` | With `--http`: no token (a server started with `--no-auth`) |
| `--show-token` | With `--http`: show the token in `config` and `--dry-run` output instead of a placeholder |

The command is an absolute path because GUI clients (Claude Desktop, VS Code, Cursor) don't start
with your shell's `PATH`.

## Where each client reads its config

| Client | `--scope user` | `--scope project` | Key | Docs |
| --- | --- | --- | --- | --- |
| Claude Code | `$CLAUDE_CONFIG_DIR/.claude.json`, else `~/.claude.json` | `.mcp.json` | `mcpServers` | [Claude Code MCP][cc] |
| Claude Desktop | macOS `~/Library/Application Support/Claude/claude_desktop_config.json`; Windows `%APPDATA%\Claude\claude_desktop_config.json`; Linux `$XDG_CONFIG_HOME` or `~/.config`, then `Claude/claude_desktop_config.json` | none | `mcpServers` | [Connect to local servers][local] |
| Cursor | `~/.cursor/mcp.json` | `.cursor/mcp.json` | `mcpServers` | [Cursor MCP][cursor] |
| VS Code | macOS `~/Library/Application Support/Code/User/mcp.json`; Windows `%APPDATA%\Code\User\mcp.json`; Linux `~/.config/Code/User/mcp.json` | `.vscode/mcp.json` | `servers` | [VS Code MCP][vscode] |
| Windsurf | macOS and Linux `$XDG_CONFIG_HOME` or `~/.config`, then `devin/mcp_config.json`; Windows `%APPDATA%\devin\mcp_config.json`. Also updated if it exists: `~/.codeium/windsurf/mcp_config.json` | none | `mcpServers` | [Windsurf MCP][windsurf] |
| Codex | `$CODEX_HOME/config.toml`, else `~/.codex/config.toml` | `.codex/config.toml` (trusted projects) | `[mcp_servers.NAME]` | [Codex MCP][codex] |
| Gemini CLI | `~/.gemini/settings.json` | `.gemini/settings.json` | `mcpServers` | [Gemini CLI MCP][gemini] |

Claude Code's `~/.claude.json` is also where its local and user scopes live; `install` adds the
top-level `mcpServers` entry, which Claude Code treats as user scope. Claude Code asks for approval
before using a project `.mcp.json` server the first time.

Claude Desktop's Linux path is the one the MCP docs give; Anthropic ships Claude Desktop for macOS
and Windows, so treat Linux as unverified. The VS Code path is not on the page cited (it defers to VS Code's configuration reference); it is the client's usual location and was not checked by running the client. The table's per-OS entries are covered by unit tests.

## Snippets

`simee mcp config <client>` prints the same content under a `# Client: path` line, with this
machine's binary path (and the arrays spread over several lines; they are shortened here). With
`--toolsets core,debug`, each gets `SIMEE_MCP_TOOLSETS`:

Claude Code and Cursor (`type` is part of their stdio entries):

```json
{
  "mcpServers": {
    "simee": {
      "type": "stdio",
      "command": "/usr/local/bin/simee",
      "args": ["mcp"],
      "env": { "SIMEE_MCP_TOOLSETS": "core,debug" }
    }
  }
}
```

Claude Desktop, Windsurf and Gemini CLI (same, without `type`):

```json
{
  "mcpServers": {
    "simee": {
      "command": "/usr/local/bin/simee",
      "args": ["mcp"],
      "env": { "SIMEE_MCP_TOOLSETS": "core,debug" }
    }
  }
}
```

VS Code (`servers`, not `mcpServers`):

```json
{
  "servers": {
    "simee": {
      "type": "stdio",
      "command": "/usr/local/bin/simee",
      "args": ["mcp"],
      "env": { "SIMEE_MCP_TOOLSETS": "core,debug" }
    }
  }
}
```

Codex:

```toml
[mcp_servers.simee]
command = "/usr/local/bin/simee"
args = ["mcp"]

[mcp_servers.simee.env]
SIMEE_MCP_TOOLSETS = "core,debug"
```

Claude Code can also add it itself: `claude mcp add simee -- simee mcp`.

## Over HTTP

With `--http`, the client connects to a `simee mcp --http` you keep running (in another process,
container or machine; [mcp.md](mcp.md#over-http)) instead of starting its own `simee mcp`:

```bash
simee mcp install claude-code --http                           # http://127.0.0.1:8377/mcp
simee mcp --http                                               # then start the server, and restart the client
simee mcp install cursor --http https://box.lan:8377/mcp --token-file ~/box-token
simee mcp install claude-code --http --scope project --token-env SIMEE_MCP_TOKEN
```

The bearer token:

- **Where it comes from.** The first token in the server's token file: `--token-file`, else
  `mcp-token` in simee's state directory, which is where `simee mcp --http` reads it. `install`
  creates that file (one random 256-bit token, mode `0600`) when it is missing, and checks an
  existing one as the server does (a regular file you own that only you can read).
- **Where it goes.** Into the client's file, as `Authorization: Bearer <token>`. That file is then
  made readable by you only (`0600`) if others could read it, and `install` says so. That happens
  also when the same entry was already there and nothing else changes. A new file is created `0600`
  anyway. On Windows the file keeps the access list it inherits.
- **Plain HTTP off this machine.** An `http://` URL whose host isn't loopback gets a warning on
  stderr: the client would send the token in the clear. Use HTTPS (`--tls-cert`/`--tls-key` on the
  server, an `https://` URL here) or a TLS proxy in front of a loopback server.
- **Never into a project file.** A project file (`--scope project`) is often committed, so a token
  is refused there. With `--token-env VAR`, `install` writes a reference to the environment variable
  in the client's own syntax (below) and reads no token. The client must then be started with VAR
  set (`export SIMEE_MCP_TOKEN=$(head -1 <token file>)`).
- **Never printed.** `install` names the token file, not the token. `config` and `--dry-run` show
  `<token from PATH>` in its place unless you pass `--show-token`. Neither creates a token file.
- **Rotating it.** Rewrite the token file (the server re-reads it), then run the `install` again
  with `--force`.

The HTTP entry each client gets:

| Client | Entry | `--token-env VAR` writes |
| --- | --- | --- |
| Claude Code | `"type": "http"`, `"url"`, `"headers": {"Authorization": "Bearer …"}` | `Bearer ${VAR}` |
| Cursor | `"url"`, `"headers"` | `Bearer ${env:VAR}` |
| VS Code | `"type": "http"`, `"url"`, `"headers"` (under `servers`) | refused: no documented environment reference in a header (VS Code prompts through `inputs` instead); use `--scope user` |
| Windsurf | `"serverUrl"`, `"headers"` | `Bearer ${env:VAR}` |
| Codex | `url`, `http_headers = { Authorization = "Bearer …" }` | `bearer_token_env_var = "VAR"` |
| Gemini CLI | `"httpUrl"` (Streamable HTTP; its `url` means SSE), `"headers"` | `Bearer ${VAR}` |
| Claude Desktop | refused: `claude_desktop_config.json` starts local (stdio) servers only, and remote servers are added in Settings > Connectors | |

Claude Desktop runs the same server over stdio (`simee mcp install claude-desktop`), so it needs
nothing from HTTP. The Gemini CLI documents environment expansion for settings values in general,
not for MCP `headers` in particular.

### Verified with a client

On 2026-11-29, on Linux, `simee mcp install claude-code --http` and `simee mcp install
claude-code`, each run once into an empty home directory, made both entries. Claude Code 2.1.81's
`claude mcp list` then reported both "✓ Connected": the HTTP one against a running `simee mcp --http`
with the token from its default file, and the stdio one. Claude Code read the file from
`$CLAUDE_CONFIG_DIR` when that was set, which is why `install` follows it. Claude Desktop (macOS and
Windows only) and the other clients were not run; their entries follow their documentation, cited
above and in [mcp.md](mcp.md#sources).

## Compatibility

What each client's own documentation says it supports of simee's MCP features
([mcp.md](mcp.md)). "Not documented" means the page cited doesn't mention it, not that it is
absent; simee doesn't depend on any one cell, because tools work everywhere and the rest is
additive. Checked 2026-11-28 against the pages linked above.

| Client | Tools | Resources | Prompts | Tasks | App (`device_view`) | Elicitation | Roots |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Claude Code | yes | yes (`resources/list`, `list_changed`) | yes (`prompts/list`) | yes, v2.1.304+ | not documented | yes | yes |
| Claude Desktop | yes | not documented | not documented | not documented | not documented | not documented | not documented |
| Cursor | yes | yes | yes | not documented | yes (MCP Apps) | yes | yes |
| VS Code | yes | not documented | not documented | not documented | yes, experimental | yes | not documented |
| Windsurf | not rechecked | not documented | not documented | not documented | not documented | not documented | not documented |
| Codex | yes (allow and deny lists) | not documented | not documented | not documented | not documented | not documented | not documented |
| Gemini CLI | yes | yes (`@server://…`) | yes (slash commands) | not documented | not documented | not documented | not documented |

Notes from the sources:

- Claude Code: tasks "require v2.1.304 or later" and only some tool calls become tasks; it answers
  `roots/list` with the launch directory plus extra working directories ([Claude Code MCP][cc]).
- Codex reads the server's `instructions` at initialization ([Codex MCP][codex]).
- A tool list changed during a session with `set_tool_enabled` ([mcp.md](mcp.md#turning-tools-on-during-a-session)),
  tried over stdio on 2026-12-25:
  - Codex CLI 0.180.0 doesn't pick it up. simee answered that `prefs` was on, and the agent had none of its tools,
    in the same turn and in the thread's next one. Start the server with the toolsets you need.
  - Gemini CLI 0.22.5 says at startup that it listens for simee's tool changes. Its agent wasn't tried (no sign-in there).
  - Claude Code documents `list_changed`; not tried.
- Gemini CLI names tools `mcp_{server}_{tool}`; keep the server name free of underscores
  ([Gemini CLI MCP][gemini]).
- Windsurf's docs now sit under Devin's ([Windsurf MCP][windsurf], read 2026-11-30). Cascade's own
  file is `devin/mcp_config.json` (the file its "Open MCP config file" action opens), so `install`
  writes it. `~/.codeium/windsurf/mcp_config.json` (and `windsurf-next`) is, per that page, only
  for the editor's MCP discovery (`chat.mcp.discovery.enabled`), and older builds read it; `install`
  updates it when it already exists and never creates it. Not checked by running Windsurf.
- `simee`'s default `core` toolset keeps the tool count modest for clients that cap or search
  tools; widen it with `--toolsets` ([Toolsets](mcp.md#toolsets)).

## Check the connection with MCP Inspector

[MCP Inspector][inspector] needs Node.js and runs through `npx`:

```bash
# Web UI: prints a URL with a per-launch token
npx @modelcontextprotocol/inspector simee mcp

# Scriptable: list the tools and exit
npx @modelcontextprotocol/inspector --cli simee mcp --method tools/list

# Over HTTP, with the token, in the current revision's stateless form
npx @modelcontextprotocol/inspector --cli --protocol-era modern --transport http \
  --server-url http://127.0.0.1:8377/mcp --header "Authorization: Bearer $(head -1 <token file>)" --method tools/list
```

The command after the Inspector's own flags is the one a client would start, so a working
Inspector session is the same server a client gets. Environment goes in the Inspector's server
settings (for example `SIMEE_MCP_TOOLSETS`): its CLI starts a stdio server with a small default
environment, so a variable set only in the shell that runs `npx` doesn't reach it. The Inspector
keeps stdio `env:` values in the OS keychain or, without one, in `~/.mcp-inspector/secrets.json`;
don't put the HTTP bearer token there on a shared machine.

If a client doesn't show simee: run `simee mcp config <client>` to see which file it reads, check
that the `command` path exists, restart the client, and look at its MCP log (Claude Desktop:
`~/Library/Logs/Claude/mcp-server-simee.log` on macOS).

[cc]: https://code.claude.com/docs/en/mcp
[local]: https://modelcontextprotocol.io/docs/develop/connect-local-servers
[cursor]: https://cursor.com/docs/context/mcp
[vscode]: https://code.visualstudio.com/docs/copilot/customization/mcp-servers
[windsurf]: https://docs.devin.ai/windsurf/plugins/cascade/mcp
[codex]: https://developers.openai.com/codex/mcp
[gemini]: https://geminicli.com/docs/tools/mcp-server/
[inspector]: https://modelcontextprotocol.io/docs/tools/inspector
