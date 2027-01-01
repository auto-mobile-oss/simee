# MCP safety

An agent that drives [`simee mcp`](mcp.md) can erase a device, kill a process or boot a dozen
simulators on a laptop that has room for three. This page is what the server does about that: it
asks a person before a destructive call, limits what each client may touch, applies the host's
health check to boots, and writes down every call. None of it needs the agent's cooperation, and
all of it is on without a flag except the limits on devices and tools, which you choose.

| Default | What it does | How to change it |
| --- | --- | --- |
| Destructive tools confirm | `delete`, `erase`, `kill`, `clear_container`, `reset_keychain`, `rm`, `uninstall`, `prefs_delete`, `unlink`, `network_inspect`, `network_replay`, `cert_install`, `cert_remove`, `perf_record_delete`, `mem_artifact_delete`, `recording_delete`, `perf_retention`, `tooling_stage`, `tooling_apply`, `tooling_rollback`, `tooling_setup`, `tooling_cleanup` and `reclaim` with `dry_run: false`, a `create` with `install: true` (it downloads a system image first), and `shutdown` of a device this client didn't boot ask a person first, as do a `prefs_batch` with a delete in it, a `keystore` reset, a `recording_track_import` with `replace: true`, a `console` command that stops the emulator or deletes a snapshot, a `network_flows` with `reveal: true`, a `recording_events` or `recording_export` with `reveal: true`, and a `network_har` with `bodies: true` or `reveal: true` | Add tools with `confirm` in the policy file. Nothing turns it off |
| Boots are admitted | `boot`, `boot_many`, `create` and `clone` fail fast, with the verdict, when the host can't take another device | `--admission ignore` |
| Calls are audited | Every `tools/call` is a line in `mcp-audit.log` in simee's state directory | `--audit-log PATH`, `--no-audit-log`, `SIMEE_MCP_AUDIT_DIR` (the log's directory), `SIMEE_STATE_DIR` |
| No limits on devices or tools | A client may touch any device, use the toolsets the server serves and turn on others (`set_tool_enabled`, docs/mcp.md) | `--allow-device`, `--created-devices-only`, `--read-only`, `--policy FILE` |

The rules apply to MCP only. `simee call`, the socket API and the CLI are the user's own hands and
are not held to a client's policy.

## Confirming destructive calls

A call to a tool in the first row of the table is not run until a person has agreed to it. How the
person is asked depends on the client:

- **A client that declares `elicitation`** is asked through MCP. For the current revision
  (2026-07-28) the call returns an `input_required` result whose `inputRequests` holds one
  `elicitation/create` form: a yes/no, defaulting to no, with a message that names the device and
  what will happen (`erase 'iPhone 17' (UDID): its content and settings are deleted`). The client
  shows it, and retries the call with `inputResponses` and the `requestState` it was given. Over
  stdio, a client of 2025-11-25 or 2025-06-18 (the revisions that have elicitation) is asked with an `elicitation/create`
  request of the server's own, which the client answers on the same stream. Either way only an
  accepted form that says yes runs the call; a decline, a dismissal, a no, an error or no answer
  within ten minutes refuses it.
- **Any other client**, and a client of an earlier revision over HTTP (that transport can't carry the
  question back), has to pass `confirm: true` in the arguments. The refusal says so:

  ```text
  refused: `erase` needs the user's confirmation: erase `iPhone 17` (UDID): its content and
  settings are deleted. This client doesn't support elicitation, so it can't be asked. Ask the
  user, and only if they agree call `erase` again with `confirm: true` (nothing was done).
  ```

The server never confirms for the person. In particular, `confirm: true` from a client that **can**
be asked counts for nothing: an agent can write it as easily as any argument, so such a client is
asked every time. `confirm` is removed from the arguments before the method runs.

The `requestState` of the current revision's flow is a keyed hash of the client, the tool and the
arguments, so a yes given for one call can't be replayed on another (a different device, say). It is
not a one-time token: the same yes retried with the same arguments runs the call again, which is the
same call the person agreed to.

`shutdown` is destructive only for a device this client didn't boot: a device that wasn't running
when the client's `boot` or `boot_many` asked for it is the client's own to stop, and needs no
confirmation. Booting a device that was already running doesn't make it the client's.

A policy can add tools to the confirming set (`"confirm": ["write", "exec"]`); that client's `tools/list` then shows them with the `confirm` field and the sentence, as for the tools that always confirm. A name that isn't a
tool is an error when the policy is read: a misspelt tool would confirm nothing.

### What confirms, and what doesn't

A `console` command with a control character (a CR, LF, NUL or tab, say), or one 4095 bytes long or
longer, is refused outright, whatever it says. The stock console drops a CR instead of ending a line
on it, ends a command at a NUL and starts a new line after 4095 bytes, while `emu`'s console ends a
line at an LF, so `ki\rll`, `kill\0x` and 4095 bytes before `kill` are each a `kill` that no reading
of the text finds: a command that could be read two ways isn't run. What is left is one short line of
plain text per command (send several as `commands`), and every command of the call is read for what
it does. The names are the stock console's, in `sim_core::console`, which `emu`'s own console parser
matches through, so a name `emu` accepts for a deletion can't be one this layer doesn't know.

| Confirms | Why |
| --- | --- |
| `delete`, `erase` | The device, or what is on it |
| `rm`, `clear_container` | Files, or an app's whole container |
| `uninstall` | The app and its data |
| `install` with `existing` and `reset_data: true` | The data of an app the device already has, unless the client's own open session installed it (it wasn't there before) on that session's device and the call carries the session's `owner` |
| `reset_keychain` | Every keychain item |
| `keychain_items` with `action: delete` | An iOS app's keychain items: its saved passwords, tokens and keys. `list` only reads, and never their secrets |
| `keystore` with `action: reset` | An app's KeyStore keys, and with them whatever they encrypted. `list` and `attestation` only read |
| `prefs_delete`, and `prefs_batch` when an op has `delete` | A preference key |
| `kill` | Ends a process on the device |
| `unlink` | Unpairs a watch, which CoreSimulator may shut down and erase as it does |
| `shutdown`, and `console` with `kill`, `crash` or `avd stop` | Stops a device. Not asked for one this client booted |
| `console` with `avd snapshot del` or `delete` | A snapshot's data. Always asked, also for a device this client booted |
| `network_replay` | Sends a captured request again with its headers as sent (cookies, tokens) to a server that may act on it twice |
| `network_inspect` (on or off) | Adds this host's simee root CA to the device and decrypts its HTTPS (or takes both away) |
| `cert_install`, `cert_remove` | Adds a root CA to the device (on Android, by default to the system store every app trusts, until reboot), so whoever holds its key can read and change the device's TLS; or takes one away. The `cert_install` prompt names the CA: its subject, SHA-256 and target store, parsed from the PEM |
| `recording_delete` | A recording and every file in its directory (its video segments, markers, manifest): not recovered. Asked on every call; the question names who holds it for a copy now and until when, and says when `force: true` deletes it all the same |
| `recording_track_import` with `replace: true` | The rows of the track of that name: not recovered. Without `replace` an import only adds a track, and one that is there is refused |
| `perf_record_delete`, `mem_artifact_delete`, `perf_retention` | A performance record or a kept memory artifact and its file (a trace, a heap dump, a report), or whatever a shorter retention drops: `records_gb: 0` deletes every record. Asked on every call, a read of the retention too |
| `tooling_stage`, `tooling_apply`, `tooling_rollback` | Download a package update (gigabytes for a system image) into the SDK's download area, switch it in over the installed one, or restore the rollback copy. Asked on every call, whatever the tooling policy says: the policy's `ask` needs a person's yes, which this confirmation is, and the call then runs with `confirm: true` (a client's own `confirm` is replaced, never forwarded). A switch is refused while a running device uses the package, with `when: idle` it waits; a pin or `never` refuses whatever was confirmed. A read-only client can make none of them |
| `tooling_cleanup` with `dry_run: false` | Deletes what a reviewed cleanup plan named: unused system images, old renderer revisions, rollback copies, partial downloads, goldens whose image is gone, with `platform: ios` the caches of simulator devices that aren't running and runtimes nothing needs, and, only when the call names them, AVDs with everything on them. The default call is a plan and only reads (a read-only client may make it); running it needs the `plan_token` of a plan whose candidates still match, so what is deleted is what was reviewed, and each item is checked again right before it goes (a device that started, a pin, the lock file, a stage or apply holding the package). The prompt says whether devices go: `devices` names each one, `all_devices` says all the plan lists. Asked on every run, whatever the tooling policy says, and the call then runs with `confirm: true` (a client's own `confirm` is replaced, never forwarded). A client limited to some devices is judged per device: each name in `devices` must be one it may touch (in the call's set), and `all_devices` is refused; a run with `platform: ios` (caches of every idle simulator, runtimes every device shares) is refused too. A read-only client can't run one |
| `reclaim` with `dry_run: false` | Deletes what a reviewed reclaim plan selected by rule or by name: devices with everything on them (through `delete`), broken AVD stubs, recordings, and system images, simulator runtimes, goldens and caches (through `tooling_cleanup`, whose pins, lock file and Xcode pairings still hold). Running, kept (`storage_mark`) and linked devices and anything in use or of unknown use are never selected. The default call is a plan and only reads; a rule's run needs the `plan_token` of a plan whose selection still matches. Asked on every run, and the call then runs with `confirm: true` (a client's own `confirm` is replaced, never forwarded). The question is built from the plan read again as a dry run at that moment: how many items, their total size, the first five by name and kind (then "and N more"), and, when the run's token no longer matches, that it will delete nothing. A run that names items and sends no token is pinned to the token of that plan, so it too deletes nothing if the selection changes after the person answers. A client limited to some devices can't run one (a rule names no device the limit could judge); a read-only client can't either |
| `tooling_xcode` with `action: install` and no `xip` | Downloads the `.xip` from the address in `from` (a bucket's with this Mac's AWS credentials), or opens Apple's download page in the user's browser, or with `backend: stock` runs the user's `xcodes` or `mas`, then installs the Xcode (gigabytes). The question names the address, without its query. An install from a `.xip` that is named isn't asked about |
| `tooling_setup` | Runs a reviewed Apple setup plan on the Mac: it may open Apple's download page in the user's browser (its address is in the plan), install an Xcode and simulator runtimes, and accepts the Xcode and Apple SDKs Agreement (`sudo xcodebuild -license accept`) for the user. The plan (`tooling_setup_plan`) installs and runs nothing: it reads, lists every command and license, and saves the plan under its token; running it needs that plan's `plan_token`, and a plan that changed since runs nothing. Asked on every call, so an agent never installs or accepts a license on its own. The question names the Xcode, the runtimes and whether `xcode-select` changes, and from the saved plan its target, how many commands run and every license accepted with its version (or says no plan with that token is saved). One run at a time. For a user who can't use sudo the run accepts nothing and ends in `needs_admin` with a script an administrator runs, which accepts the license only with `--accept-license`. simee never handles an Apple ID: a sign-in stops the run. A read-only client can't run one |
| `tooling_policy` unless it only tightens, and `tooling_pin` with `unpin` | Loosens the approval policy. Anything but a class set to `never` or a cleared window may: `auto` (updates or cleanup of that class then run without asking anyone, once a lock file names the exact revisions), `ask` (lifts a `never`), a `window` (an apply may then run while a device uses the target), a `lock` file or `snapshot_lock` (what lets `auto` take effect), and an unpin (updates and cleanup can reach the package again). A read of the policy, a pin, and a pure tightening don't ask. A read-only client can set none of them |
| `network_flows` with `reveal: true` | Returns decrypted bodies and credential headers (`Authorization`, `Cookie`, `Set-Cookie`, API keys) as sent. Not a read: a read-only client is refused it. Without `reveal`, a listing has those headers as `[redacted]` and no bodies, and is a read |
| `recording_events` with `reveal: true` | Returns a recording's rows as recorded: text typed on the device, key presses, tokens and passwords in arguments and log messages, credential headers and secret query values of flows. Not a read: a read-only client is refused it. Without `reveal`, the same rows come back redacted (`sim_core::redact`, and the HAR rules for flows), and `q` searches the redacted text |
| `recording` with `reveal: true` | Returns a recording's manifest as recorded: its attachments (names, kinds, times), the tracks of a newer simee, client tracks' labels, and warnings, labels and device names with the host's paths. Not a read: a read-only client is refused it. Without `reveal`, the manifest is the redacted one of a `bundle`. `record_stop` answers that one, and `recordings` and `record_status` of a finished recording have home directories as `~` |
| `recording_files` with `reveal: true` | Over HTTP, its answer's `url` then opens every file of the recording as recorded, attachments too, to whoever has the `url`, for an hour at most. Not a read: a read-only client is refused it. Without `reveal` the `url` opens the manifest (redacted), the video, the sound, the device states and the samples only |
| `recording_export` with `reveal: true` | Writes a recording's flows (`har`) or whole timeline (`perfetto`) to a file (mode 0600) as recorded: credential headers and secret query values, and for `perfetto` also typed text, tokens and passwords in event arguments and log messages. Not a read: a read-only client is refused it. Without `reveal` they read `[redacted]` (the rules of `recording_events`; `redact: false` is refused). The file goes wherever the server's user can write, so every export is `Danger` |
| `network_har` with `bodies: true` or `reveal: true` | Writes decrypted bodies, or credential headers as sent, to a HAR file on the host (mode 0600; Windows has no modes, so the file has its directory's access). Without them the file has those headers as `[redacted]` and no bodies, and isn't asked about; a read-only client can't write one either way |

| Doesn't confirm | Why not, and what to do |
| --- | --- |
| `write`, `defaults_write`, `prefs_write`, and a `prefs_batch` that only sets | They replace a value with another: the work of a test run, which an agent does constantly. Add them to `confirm` for a client that shouldn't |
| `exec`, `launch`, `push`, `notify`, `network_shape`, `network_mock`, `network_breakpoints`, `network_release`, the rest of `console` | They run code or change state, but delete nothing by themselves. `network_breakpoints` pauses the device's traffic (a request or a response its rules match waits in the proxy), and `network_release` lets one go with an edit the app then receives: both are classed `Danger` and their tools are marked destructive like `network_mock`'s. A pause is bounded: every hold ends at its `timeout_ms` (30 s unless given, 120 s at most), released as it was, and at most 64 exchanges are held at once, so a forgotten breakpoint can't hang an app for good. `network_paused` lists what is held, with credential headers redacted, and is a read. `network_mock` changes what the device's apps receive (canned answers, delays, rewritten responses), so its tool is marked destructive like `network_shape`'s; it reads the `file` and `body_file` paths it is given from this host (regular files only, at most 16 MiB) and writes its own rules file owner-only. `exec` can do anything its program can: put it in `confirm`, or out of the client's toolsets, where that matters |
| `terminate`, `stream_stop`, `trace_stop`, `camera_unlink` | They stop something that starts again |
| `export`, `audio_capture_start`, `network_har` without `bodies` or `reveal` | They write a file on the host where the caller says (`network_har` replaces a file already there; its tool is marked destructive). The policy has no path rules yet |

## Which devices and tools a client may use

The rules come from flags, from a policy file, or both:

```bash
simee mcp --read-only                          # look, never change
simee mcp --allow-device 'ci-*' --allow-device 'pixel-?'    # these devices only
simee mcp --created-devices-only               # only the devices this client made
simee mcp --policy ~/.config/simee/mcp-policy.json
```

A policy file is one JSON object. `default` is every client's rules; `clients` changes them for the
client of that name. A client's rules are the default's with its own fields on top.

```json
{
  "default": {"devices": ["ci-*", "@created"], "toolsets": ["core", "debug"]},
  "clients": {
    "review-bot": {"read_only": true, "devices": ["*"]},
    "ops": {"admission": "ignore", "confirm": ["uninstall"]}
  }
}
```

| Field | Meaning |
| --- | --- |
| `read_only` | Only tools that change nothing run, and only those are listed (the catalog's `Read` effect in `sim-api`; a tool nobody classified counts as changing something) |
| `devices` | UDID or name patterns, where `*` matches any run of characters and `?` one; `@created` is the devices this client made. A device outside the list is left out of what the client lists and refused when named. A named device is looked up in the call's `set` (an iOS device has another UDID in each set). An empty list allows none |
| `toolsets` | The toolsets this client may use, within what the server serves (`SIMEE_MCP_TOOLSETS`, plus `SIMEE_MCP_TOOLS`, less `SIMEE_MCP_DISABLED_TOOLS`; docs/mcp.md "Exact tools"): the client gets the tools that are in both, so a tool the server removed stays removed. It also bounds what the client turns on for itself with `set_tool_enabled`: without it, only the disabled tools do. Tools outside it aren't listed and are refused, naming the toolset |
| `confirm` | More tools that need confirmation |
| `admission` | `refuse` (default) or `ignore`, below |

`tools/list` and the resource templates differ by client (its toolsets and read-only), so they are
answered with `cacheScope: private`: a cache shared between clients mustn't serve one's list to another.

Flags set the `default` and replace the same field of the file's `default` (`--allow-device` replaces
its `devices`). `--allow-device` and `--created-devices-only` together mean the pattern's devices and
the client's own. A key the server doesn't know is an error: a policy that silently skips a rule is
worse than none, and a file that doesn't parse stops the server before it serves anything.

How `devices` is applied:

- Every call that names a device (`device`, or `devices` for `boot_many` and `link`) resolves the name the way
  the method does, through `info`, and checks the device it is. A UDID, a name and `booted`
  can't be used to name a device around the list. A name that doesn't resolve is refused, since it
  can't be checked. A resolution is kept for at most one second so a limited client's next call doesn't
  look the device up again; a tool that creates, renames, deletes, resets or links devices through this server
  (including `golden_ensure`, `link` and `unlink`, and a failed one) drops every kept one before and after it runs, `booted` and `emulator-<port>` are never kept, and a page of a cursor is judged
  from a fresh lookup. A rename made outside this server can go unseen for that second.
- A call names a device in more places than `device`. `camera_link`'s `source` and `boot`'s
  `camera_back` and `camera_front` can be `device:<name or UDID>[:x,y,w,h]`, which shows another
  device's screen on the camera: that device is checked too, however the source id is spelt. A
  stream (`stream_status`, `stream_stop`) is named by its id, and is judged by the device it shows,
  and a trace being recorded (`trace_stop`) by the device it records. A recording (`record_status`, `record_stop`, `record_mark`, `record_track_append`, `recording`, `recording_events`, `recording_frame`, `recording_attach`, `recording_track_import`, `recording_export`, `recording_files`, `recording_hold`, `recording_release`, `recording_delete`) is named by its id and judged by the device its manifest says (read through `recording`; one that can't be read or whose device isn't running can't be checked, so it is refused), and `recordings` lists only the recordings of devices the client may touch.
  A capture (`audio_capture_stop`) is named by an id (a counter on iOS, `android-<avd>` on
  Android), so a client with a device list may stop only the captures it started. A link (`link`, `unlink`,
  `link_status` with `link`) is named by its id and judged by both its members, read from `links`;
  an id that isn't there can't be checked, so it is refused. `unlink` and `link_status` by `device`
  are judged by every link of that device too, and `links` leaves out a link with a member the
  client may not see. `boot` with `companions` is judged by every device linked to its `device`, as
  sim-api boots them; a `link` argument doesn't choose which link (and `boot` refuses it, below).
- A client under a policy (a device list or `--read-only`) may send a tool only the arguments it
  lists, plus `set`, `confirm`, and paging's `limit` and `cursor`; any other is refused, since it
  could steer the check without steering the call. `platform` is one of them: a device tool takes
  it to pick between an iOS device and an AVD of the same name, and the check resolves `device`
  (and the links of a `boot` with `companions`) with the same `platform` the call carries.
- The check is in the backend every tool, resource and subscription reads through, so
  `simee://devices/...` resources and change notifications hide a device the same way `devices` does.
- A long list a client pages through (`processes`, `logs`, `connections`, `devices_usage`) is
  kept as a snapshot for its next pages. The snapshot belongs to the client that read it and its
  cursor holds a random 128-bit id, so another client holding the cursor gets "expired", and each
  next page asks the policy again about the call that made the list: a device the client may no
  longer touch (one it deleted, say) doesn't give up the rest of its list.
- Sessions, pools and plans are judged by their devices. `session_close`, `session_heartbeat`, `session_status` and a call that
  carries a session's `owner` need that session's device to be the client's. `pool_run`, `pool_set`,
  `pool_drain` and `pool_delete` need every candidate and member to be, and, for a pool that makes
  devices, the names it gives them (`pool-<name>-...`, or `@created` in the list); `pool_run` without
  `name` needs that of every pool. A client limited to its own devices (`@created`) has those its own `pool_run` made, not
  those the server's timer made: give it the pattern `pool-<name>-*`. `plan_status` and `plan_cancel` need the
  run's device. What can't be looked up is refused.
- `session_open` takes only the client's devices, and makes a new one only with `@created` (or `*`) in the
  list, since a session names what it makes itself. `provider` is refused: the provider picks the device.
  A `request_id` that finds a session on another device is refused, in `session_open` and `session_status`.
  `session_watch` leaves out the events of other devices' sessions (`device_lost` too), and is refused for a `session` on one.
- A performance record, a kept memory artifact, an item given to `storage_mark`, a golden and the devices a scene script or a
  comparison (`device:<name>`) names are judged the same way.
- `farm_ceiling` and `perf_retention` hold for every device on the host: a client with a device list may read
  them, not set them.
- `devices`, `devices_usage`, `sessions`, `pools`, `device_incidents`, `golden_list`, `plan_runs`, `inspect_ca`,
  `requirement_resolve` and `scene_get` leave out the devices a client may not see: a pool with another's device is left out whole, and `plan_runs`
  counts only runs on devices that are still on the host and the client's. `prototype_export` with an `id`, and the
  resources that read through it, know only the prototypes shown on those: another's is answered as one never shown. `farm_status` leaves out the others' devices (with who
  holds them) and queued boots, and counts only the client's in `headroom`'s `booted`, `held` and `reusable`; `running`, `limits` and
  what the host admits stay the whole host's, since the ceiling judges by them. `streams`, `traces`, `camera_links`, `perf_metrics`,
  `perf_records`, `perf_baselines`, `mem_artifacts`, `highlight`, `environment`, `gym_check`, `scene_describe`,
  `scene_render` and `device_finish` reach any device without `device`, so they are refused without it
  (the last three also take a `body` instead).
- The host's own inventory and logs aren't cut: `storage`, the plans of `reclaim` and `tooling_cleanup`,
  `tooling_images`, `tooling_inventory`, `errors`, `devtools`, `doctor` and `ready` can name any device or pool. Leave their toolsets out of
  a client that shouldn't read those names.
- A list with `*` in it (`"devices": ["*"]`, how `clients` lets one client out of the default's list) is no limit.
- Every method is in one table, `crates/sim-mcp/src/safety/reach.rs`, that says which devices it reaches. One that isn't there is refused
  for a client with a device list, and fails a test.
- `create`, `clone` and `import` make a device: its name has to be one the client may touch
  afterwards (matching a pattern, or `@created` in the list), or the call is refused before it makes
  anything. What the client creates is added to its devices as `@created` counts them, until it
  deletes it.
- A refusal says what was named, what the policy allows and who changes it:

  ```text
  refused: `erase` names `prod-1` (UDID), which this client may not touch (its policy allows ci-*).
  The operator widens it with `--allow-device` or the policy file (docs/mcp-safety.md)
  ```

### A token for one session's device

A test runner that gives an agent one device shouldn't hand it the server's token. Over
`simee mcp --http`, and on the socket of a `simee serve --mcp-http ADDR`, `session_open` takes `mcp: {toolsets?, tools_disabled?, inline_token?}` and answers, beside
the device, `mcp: {url, token_file}`. The file (0600, in `mcp-sessions/` under the
state directory, or `Config::scope_dir`) holds a bearer token that:

- reaches **that session's device only**: the policy's guard refuses every other device and
  hides it from `devices`; a call that names no `device` goes to the session's, with the session's `owner`,
  so it keeps the session; one that names another `owner` is refused;
- serves **no fleet or lifecycle tool**: `create`, `delete`, `clone`, `import`, `rename`, `erase`,
  `boot_many`, `reclaim`, `device_lease`, and every `tooling_*`, `farm_*`, `pool*`, `session*`,
  `golden_*`, `camera_*`, `link*` and `storage*` tool, which neither `tools/list` shows nor
  `tools/call` runs. `tools_disabled` removes more;
- serves **only the toolsets asked for**, within the server's own;
- **narrows and never widens**: it starts from the policy of the client that called `session_open` (its toolsets, read-only,
  confirmations and admission stay), and `session_open` is refused when that policy doesn't allow the device;
- **ends** at `session_close` (revoked before the device is reset, so a failed reset can't leave it
  alive), when the session ends (the server heartbeats it, so that is 2 minutes after the token's last tool
  call, or a few seconds after a call finds that the device exited or was deleted), or when the server stops. It then gets `401`, the MCP sessions it
  opened end, and the file is removed. For 10 minutes after the session's end that `401` says so: its
  JSON-RPC error has `data.error_detail` with `code: "session_ended"`, and `WWW-Authenticate` an
  `error_description` that says why (closed, `idle_timeout`, `owner_lapsed`, `device_lost`), so a client can
  open another session instead of suspecting its configuration. The server keeps the token's SHA-256 for
  that, not the token. Later, and for a token that never was, the answer is the plain one.

The result names the file and never the token, so the token stays out of tool results and the
audit log, and it is compared in constant time with every live token.

A client that can't read this host's files (one in a container, or one whose SDK takes the header as
configuration) asks for the value with `mcp: {inline_token: true}`: the reply then also has
`mcp.token`, to send to `url` as `Authorization: Bearer <token>`. Scope and revocation are the same.
The value is added to the reply alone. The audit log, `sessions.jsonl`, the receipt and the call
trace never have it, a result kept as a file (over `SIMEE_MCP_INLINE_MAX_BYTES`) has `[redacted]` in
its place, and a finished task gives it to the first `tasks/get` (and to `notifications/tasks`) and
says `[redacted]` after that. Whoever sees the reply has the token: a model that calls `session_open`
itself has it in its context, so let the runner make the call.

`mcp` is refused on a server
with no authentication (a token there would protect nothing) and by one with no MCP listener.
A client that declares a name (`clientInfo`) gets the token's rules whatever the name.

**More tokens for the session (#5506).** `session_token {session, toolsets?, tools_disabled?, ttl_s?, inline_token?}` answers
`{session, device, tools, dropped, mcp: {url, token_file}}`: another token for the same device, so a harness keeps the first one for its own
setup and hands its agent one with fewer tools. Its rules start from those of the token `session_open` returned
and only narrow, also to what the MCP client that asks may do itself: `toolsets` counts within that token's, `tools_disabled` adds to its own. Asking for more isn't refused: `tools` lists what the
new token can use, and `dropped` the tools of the `toolsets` asked for that it can't. It ends when the session does, or
after `ttl_s` seconds of the host being awake, and then gets `401` with `code: "token_expired"`. It is asked for where the
session was opened: over the socket (`simee session-token`) or by an MCP client with the server's own token. A session's token is never served
`session_token`, and a client limited to some devices gets one only for a session on a device it may touch.

**A retried open ends them all.** `session_open` with the `request_id` of an open session (the same call again, or `reissue: true`)
returns a new first token, and ends the old one and every token `session_token` made of it: they get the plain `401`,
the MCP sessions they opened end, and their files are removed (the first token's file has the new one). So a harness that asks
again gives its agent a new `session_token` too. A retry that is refused (another `mcp`, a device the client may not use)
ends none, and `session_status` never does.

**Tools preauthorized for the session (#5506).** An unattended run that clears an app's data between tests has nobody to ask.
Whoever opens the session can agree ahead of time: `session_open {mcp: {preauthorized: ["clear_container", "uninstall", "kill"]}}`
over `simee serve`'s socket. Nothing is preauthorized by default. The named tools then run without a confirmation, and:

- only on **that session's own device**, named by its id or left out. A call on another device is refused as ever, and one that
  could mean another (a `set`, or a device of the same name on the other platform) is asked about;
- only for **tokens that carry the grant**. A later token has none unless `session_token {preauthorized}` names it, and only
  one the session was opened with. A reissue (`reissue: true`) has none either unless its own `mcp` names it: an MCP client that
  knows the `request_id` gets a token that confirms;
- **never at an agent's word**: over MCP `preauthorized` is refused, whatever the client's token. An agent that can run commands on
  the host as you can also reach the socket: keep it from that;
- not for a tool the token's own rules refuse (the server's policy and tools, the ask's `toolsets` and `tools_disabled`): naming one
  refuses the open, before a device is taken;
- not for a tool the server's policy lists in `confirm`, one that destroys more for some arguments than the confirmation
  names, or a tool that acts on the host or the fleet;
- until the **session ends**, when its tokens do.

Every other tool confirms as before. Each preauthorized call has `preauthorized: {session, tool}` in the audit log. A policy file has no key for this.

Not yet: no CLI flag for the toolsets' default.

Over stdio there is no token: `simee mcp --session <id>` binds the whole server to one open session, with
the same rules (the session's device and owner by default, any other refused, no fleet tool, the policy
narrowed and never widened, a client's own entry included). It refuses to start when the session isn't open
or the policy doesn't allow its device. It heartbeats the session while it runs, and the session still ends
2 minutes after its last call; from then on every call fails with `session_ended`. It doesn't close the
session: whoever opened it does. `simee session-open --idle-s` opens one with a longer window.

### Who a client is

A client is named by what its transport vouches for (`Server::set_identity`, for a transport that
authenticates one: not wired for HTTP bearer tokens yet), else by the `clientInfo.name` it declares in
`initialize` or in each request's `_meta`, else `unknown`. A name a client declares is its own word:
two clients that share a transport can claim each other's name. So per-client rules are a convenience
for clients you run yourself (one `simee mcp` per client, over stdio, is the case where the name is
the client), and the **default** rules are the boundary: make them the strictest you accept, and don't
let a client's own entry be what keeps it from a device a stranger on the same HTTP server could ask
for under the name of another.

What a client has created and booted is kept in the server's memory by that name, so it is lost when
the server stops: after a restart, `--created-devices-only` clients can't touch devices an earlier
session made, and a `shutdown` of a device an earlier session booted asks for confirmation.

## Host-health admission

`boot`, `boot_many`, `create` and `clone` carry `admission` in `sim-api`: `ignore` reports what the
device would do to the host (the `admission_check` verdict: admit, hold or backoff, with every
reason) and goes ahead, `refuse` fails fast unless the verdict is admit, `wait` (boots) waits for room.
Over MCP the server applies `refuse` to a call that doesn't say, so an agent can't pile devices onto
a loaded host by not asking:

- The verdict comes back with the result (`admission` in `structuredContent`, `ok (admit)` in the
  text), and a refusal is an error that says it (`host_hold: admission hold: memory used is 88% ... (nothing was
  done)`).
- An agent can ask for `wait`. It can't ask for `ignore`: that call is refused, saying the operator
  allows it (`simee mcp --admission ignore`, or `"admission": "ignore"` for a client in the policy
  file).
- A host with little memory refuses a `create` too, since the verdict is about what booting the device
  would cost. Pass `--admission ignore` on a machine that is meant to run at its limit.

## The audit log

Every `tools/call` is one JSON line in `mcp-audit.log`. The first of these that is set says where:

1. `--audit-log PATH` (that file; `--no-audit-log` keeps none);
2. `$SIMEE_MCP_AUDIT_DIR` (`mcp-audit.log` in that directory, which moves the log alone);
3. `$SIMEE_STATE_DIR` (simee's state directory, which moves the token, the certificate and the
   other state too);
4. `~/Library/Application Support/simee` on macOS, `$XDG_STATE_HOME/simee` or
   `~/.local/state/simee` elsewhere.

An empty variable counts as unset. `$SIMEE_MCP_AUDIT_DIR` must be an absolute path (a relative one
follows the MCP client's working directory, so the server refuses it at start-up). A directory that
exists must be owned by you and not writable by its group or others, or the server refuses it and
says to `chmod 700` it; one that doesn't exist is created 0700. `simee mcp-audit` reads from the same place. Set one of them in
test and smoke runs, so their calls stay out of the user's own log. One call's line:

```json
{"ts_ms":1795830000123,"client":"claude-code","tool":"erase","args":{"device":"ci-1","confirm":true},"status":"ok","duration_ms":4120}
```

| Field | |
| --- | --- |
| `ts_ms` | Milliseconds since the epoch, when the call ended |
| `client` | Who it was (above) |
| `tool`, `args` | The tool, and the arguments as the client sent them, redacted |
| `status` | `ok`; `error` (the method failed); `refused` (policy, read-only, no confirmation, admission, a tool that isn't served); `input_required` (the client was asked to confirm; its retry is the next entry) |
| `duration_ms` | How long the server took, including a wait for the person's answer in the earlier revisions' flow |
| `detail` | Why it was refused or failed, shortened |
| `admission` | The verdict a boot came back with |
| `preauthorized` | `{session, tool}` when the call ran without a confirmation because the session's opener had named the tool |

A task (a `boot` for a client with the tasks extension) is logged when it ends, as it ended. A call
for a tool that doesn't exist is logged as refused with the name the client gave.

**Redaction** (the rules are `sim_core::redact`, which a recording's export shares). Before a line is written:

- a value whose key contains `password`, `passwd`, `passcode`, `secret`, `token`, `apikey`,
  `api_key`, `api-key`, `authorization`, `credential`, `cookie`, `private_key` or `bearer` (any case,
  at any depth: `env`, `args`) becomes `[redacted]`;
- text typed, written or delivered (`type`'s `text`, `write`'s `text` and `base64`, `defaults_write`
  and `prefs_write`'s `value`, `prefs_batch`'s `ops`, `push`'s `payload`, `notify`'s `extras`) is logged as its size;
- inside any string, the value after `password=`, `token:`, `Bearer`, `Authorization:` and the like,
  and the user and password of a URL, are masked;
- with `secret: true` on `open_url`, `intent` or `content`, the call's URL (`url`, `data`, `uri`) keeps only its
  scheme and host (`app://host/[redacted]`), and so does the URL where the call's error quotes it;
- a string longer than 256 characters is cut, saying how long it was.

That is a list of what's recognized, not a guarantee: a secret in a free-form string that doesn't
look like one (`curl -u me:hunter2`) is logged as written. Don't put credentials in tool arguments.

**A link that carries a secret** (a one-time sign-in link, `app://host/login/<secret>`) is logged as sent unless the
call says `secret: true`: nothing in a path says which part is secret. The flag is the caller's to give, and there is no
policy setting that gives it for every call. With it, the secret is also left out of a recording's own `events.jsonl` (not
only its export), of the navigation graph and of a plan `record_calls` writes. What it doesn't cover:

- a secret that is the host itself (`app://<secret>`) stays: the host is what the log keeps;
- a part of the link shorter than 4 characters, or written another way (percent-encoded), when an error quotes it alone;
- what the device and the app do with the link: Android's logcat prints an intent's data, and an app's own log and its
  captured requests hold what the app puts in them, so a recording with `logs` or `network` may hold the secret;
- another tool that carries the link as an argument (`exec`'s command line, `launch`'s `args`), and a plan's `openLink`
  written with the link in it: give the link as one of the plan's `params`, which are never logged.

**Size and files.** The log is capped at `--audit-max-bytes` (8 MiB): past it, `mcp-audit.log`
becomes `mcp-audit.log.1`, the older files move up one, and the oldest of the three kept is deleted,
so the history is at most four times the cap. Each file is mode 0600 (in a directory the server creates, made 0700; an existing
`$SIMEE_MCP_AUDIT_DIR` is checked as above, and any other existing directory is used as it is), a link
in the log's place is refused, and an existing file with looser permissions is tightened. A line is
one append, so servers sharing a file don't tear each other's lines (they can race at a rotation: give
each its own `--audit-log` for a clean history). The server won't start if it can't open the log.
Once it runs, a write that fails (a full disk) is reported on stderr, not on the call.

**Reading it.** `simee mcp-audit` prints the newest 50 entries, oldest first; `--limit`, `--tool`,
`--client` and `--status` narrow them, `--json` prints the lines as they are, and `--log` names
another file.

```bash
simee mcp-audit --status refused --client claude-code
simee mcp-audit --tool erase --json | jq .args
```

## What this doesn't do

- It isn't a sandbox. A client allowed `exec` runs programs inside an iOS device, and `write` and `rm`
  change its files; the policy decides which devices and tools, not what they do to a device it may
  touch. Withhold `debug` and `files` from a client you don't trust with them.
- A policy on `devices` doesn't hide that other devices exist from the host: it hides them from the
  client's tools, resources and notifications. `host`, `devices_usage` (filtered) and `identity` tell
  a client about the machine.
- `stream_status`, `stream_stop` and `audio_capture_stop` name a stream or a capture by the id its
  starting call returned, not by a device, so a device list can't check them.
- The client's name is self-declared (above), and HTTP bearer tokens don't name a client yet.
- Created and booted devices are remembered for one run of the server (above).
- Confirmation for a client of an earlier revision over HTTP is `confirm: true`: the transport doesn't
  hand the client's response to the server. The current revision's flow works over both transports.
- The log is written when a call ends, so a call that never ends (the server killed in the middle of
  an `erase`) isn't in it.
- `confirm_also` and `devices` match tool and device names as written; a tool added to `sim-api`
  later is not confirming until the policy names it. The six built in are what the issue
  (#294) names.

## Stopping the server (SIGINT and SIGTERM)

On SIGINT or SIGTERM, `simee mcp` (stdio or `--http`) shuts down in order, the way `simee serve`
does ([api.md](api.md), "Stopping a server"):

1. It stops taking tool calls. Every `tools/call` from then on, on a connection already open or one
   made during the shutdown, isn't run: it is answered with a tool error saying
   `canceled: server shutting down`, and filed in the audit log as refused. Other requests
   (`tools/list`, resource reads) are still answered until the process exits.
2. The calls in flight, tasks included, stop at their next safe point and get up to 10 s
   (the bound `simee serve` uses). A call that ends in an error meanwhile says the
   shutdown canceled it (`canceled: server shutting down (<its error>)`). A question waiting for the
   user's answer to a confirmation is dropped the same way, so the call is refused.
3. Each reply is sent before the wait for its call ends, so a client reads the answer before it sees
   the process exit. Calls still running after 10 s are abandoned, with a line on stderr.
4. A recording's stop that is still running (a stock recording's can take 135 s or more) is waited
   for, up to 600 s; a line on stderr names the recordings being finished, and another says when
   the wait gave up. The host service units allow 660 s before the manager kills the server.
5. The streams stop with their WHIP DELETE, traces being recorded are discarded (their `perfetto` or
   `xctrace` ended, for up to 30 s), every iOS device's kept log stream (a subscribed `logs`)
   is signaled, and the process exits 130 (SIGINT) or 143 (SIGTERM). A second signal exits at once.

Closing stdin is a different goodbye: the server waits up to 10 s for its requests, cancels those (and the tasks) that still run, gives them 10 s to undo themselves and exits 0. It also finishes the recordings it holds first, with the same 600 s bound and log lines as above.

## Sources

- [Elicitation, 2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/client/elicitation):
  the `elicitation/create` request and its three actions, the capability a client declares, and that a
  server must not ask for secrets in a form.
- [Multi Round-Trip Requests, 2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/mrtr):
  how the current revision asks (`input_required`, `inputRequests`, `inputResponses`, `requestState`,
  which a server must treat as attacker-controlled and protect when it affects authorization), and
  [the changelog](https://modelcontextprotocol.io/specification/2026-07-28/changelog) that replaces
  server-initiated requests with it.
- [Tools, 2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/server/tools): "there
  SHOULD always be a human in the loop with the ability to deny tool invocations", servers
  implementing access controls, clients logging tool usage for audit. It also says why a refusal is a
  tool result with `isError: true` and not a protocol error: clients give those to the model, which can
  correct itself, and a refusal that says how to confirm is feedback for it.
