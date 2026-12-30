# simee (Python client)

A typed client for the JSON-lines API of [simee](https://github.com/auto-mobile-oss/simee), which runs iOS simulators
and Android emulators. It needs only the standard library and Python 3.9 or newer.
It isn't on PyPI yet, so use it from a checkout of simee:

```sh
PYTHONPATH=clients/python/src python3 your_script.py
```

Its version is the simee release it was made for. Before 1.0, a new minor version may rename or
retype generated parameters and results.

Start a server with `simee serve`, or pass `start=True` to have the client find simee and run `simee --autostart` when
none answers (`start="/path/to/simee"` names one; not on Windows). With `install=True` too it installs a missing simee
first, and `install_dir`, `state_dir`, `cache_dir` and others say where everything goes: [docs/clients.md](https://github.com/auto-mobile-oss/simee/blob/main/docs/clients.md#find-install-and-start-simee)
has the options and errors. The client finds the server the way the CLI does: `$SIMEE_SOCKET`,
else `$SIMEE_STATE_DIR/simee.sock` when that is set, else `$TMPDIR/simee.sock`. Pass `simee.Client("/path/to.sock")` for another one.

```python
import simee

with simee.Client() as client:
    with client.session({"platform": "android"}) as session:
        client.tap(device=session.device, owner=session.owner, x=600, y=1300)
        screen = client.observe(device=session.device, owner=session.owner)
        for answer in session.follow(client.logs_watch):
            print(*answer["lines"], sep="\n")
```

- Every API method is a keyword-only method of `Client` (`client.tap(device=..., x=..., y=...)`).
  Required parameters are required arguments, a parameter left as `None` is not sent, and
  extra keywords pass through, so a parameter newer than the client still works. `client.call(name,
  params)` calls any method by name.
- Results are plain dicts. `simee.results` types them: `client.devices()` returns `List[DevicesResultItem]`
  to a type checker and an editor, and keys a result may lack are optional ones. Counts, bytes, ports, pids and
  whole milliseconds are `int`; a number that may have a fraction is `float`.
- When it first connects, a client compares the server's method table with its own (`simee.TABLE_HASH`) and issues a
  `simee.TableMismatchWarning` once when they differ. `Client(table_check=False)` turns that off.
- `simee.schema` has an example reply of every method (`example`) and checks a reply against its schema (`check`): for your
  own tests ([docs/clients.md](https://github.com/auto-mobile-oss/simee/blob/main/docs/clients.md#results)).
- `client.follow(client.logs_watch, device=...)` follows a feed: `logs_watch`, `watch` (the UI), `failures_watch`,
  `prefs_watch` or `sdk_events`. It yields each answer that has news, on a connection of its own, until the loop is
  left or the server ends the feed.
- `client.session(requirements)` opens a broker session (`session_open`) and closes it on exit;
  `session.call(method, params)` fills in its device and owner. The client heartbeats an open session every
  2 s from its own thread and connection. The server releases a session 2 minutes after the last call that
  carries its owner ends (never during one), and about 10 s after the client's last heartbeat.
- `client.call_binary("screenshot", {...})` asks for a result's bytes raw and returns
  `(result, data)`.
- A failed call raises `simee.ApiError` with the server's `error_detail`: `.code`, `.error_class` (the wire's
  `class`), `.retryable`, `.retry_after_ms` and `.same_device` ([api.md](https://github.com/auto-mobile-oss/simee/blob/main/docs/api.md) "Typed errors";
  `simee.ERROR_CODES` is the table). `RetryableError` may succeed later, `LeaseError` is another client's lease
  (`device_undoing`, a device that a canceled call's undo still has, is a `RetryableError`),
  `ConnectError` a missing server or a broken connection, `ProtocolError` a reply that is not a
  response. All are `simee.SimeeError`.
- A `Client` keeps one connection and serializes calls over it; use one per thread to run calls in
  parallel.
- A call that passes the client's `timeout` closes the connection. For `boot`, `boot_many`,
  `golden_ensure` and `session_open` that cancels the call in the server too: the devices it started
  are shut down. Give the client a timeout that covers the boot, or none (the default).

## Not yet

- Video: `stream_start` publishes to a WHIP server, and the script calls `stream_status` to keep it (every 30 s).
- Windows: the client opens a named pipe by name (`SIMEE_SOCKET` must be set; the default pipe is
  named for your SID) and does not check who owns it, which `simee call` does. Untested on Windows.
- The API has no TCP transport, so there is none here.

## Generated code

`src/simee/_methods.py`, `src/simee/results.py`, `src/simee/schemas.json` and `../methods.json` (the method table for a client in any
language: [docs/clients.md](https://github.com/auto-mobile-oss/simee/blob/main/docs/clients.md)) are generated from the API's method table. Never edit them: run
`cargo xtask docs` after changing an API method and commit the result. A test
(`generated_clients_are_current` in `crates/sim-mcp`) fails when they are stale.

## Tests

```sh
cd clients/python && python3 -I -m unittest discover -s tests
```

They run against a fake server on a unix socket, and a local file server with a fake `simee` for installs, and need no device.
`SIMEE_E2E_BIN=/path/to/simee` adds one that starts that simee's server with every directory redirected.

`scripts/python-client.sh` runs ruff and mypy (strict) at the versions in `uv.lock`, in `.venv`; `--fix` formats. It needs
[uv](https://docs.astral.sh/uv/) and a Python 3.11 or later. After changing a version in `pyproject.toml`, run `uv lock` here.
