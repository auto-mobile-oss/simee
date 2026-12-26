# simee (Python client)

A typed client for simee's JSON-lines API. It needs only the standard library and Python 3.9 or
newer. Not on PyPI yet: the registry name waits on #3893. Use it from a checkout:

```sh
PYTHONPATH=clients/python/src python3 your_script.py
```

Start a server with `simee serve` first. The client finds it the way the CLI does: `$SIMEE_SOCKET`,
else `$SIMEE_STATE_DIR/simee.sock` when that is set, else `$TMPDIR/simee.sock`. Pass `simee.Client("/path/to.sock")` for another one.

```python
import simee

with simee.Client() as client:
    with client.session({"platform": "android"}) as session:
        client.tap(device=session.device, owner=session.owner, x=600, y=1300)
        screen = client.observe(device=session.device, owner=session.owner)
```

- Every API method is a keyword-only method of `Client` (`client.tap(device=..., x=..., y=...)`).
  Required parameters are required arguments, a parameter left as `None` is not sent, and
  extra keywords pass through, so a parameter newer than the client still works. `client.call(name,
  params)` calls any method by name.
- `client.session(requirements)` opens a broker session (`session_open`) and closes it on exit;
  `session.call(method, params)` fills in its device and owner. The client heartbeats an open session every
  2 s from its own thread and connection. The server releases a session 2 minutes after the last call that
  carries its owner ends (never during one), and about 10 s after the client's last heartbeat.
- `client.call_binary("screenshot", {...})` asks for a result's bytes raw and returns
  `(result, data)`.
- A failed call raises `simee.ApiError` (`.code` is the stable code a message starts with, if
  any). `RetryableError` is a busy device or host, `LeaseError` another client's lease,
  `ConnectError` a missing server or a broken connection, `ProtocolError` a reply that is not a
  response. All are `simee.SimeeError`.
- A `Client` keeps one connection and serializes calls over it; use one per thread to run calls in
  parallel.

## Not yet

- Live streams, starting a server and finding one by itself, the typed shape of results.
- Windows: the client opens a named pipe by name (`SIMEE_SOCKET` must be set; the default pipe is
  named for your SID) and does not check who owns it, which `simee call` does. Untested on Windows.
- The API has no TCP transport, so there is none here.
- uv, ruff and mypy (the owner's choice for this client) are not set up yet; the code is annotated
  for mypy and the tests use `unittest`.

## Generated code

`src/simee/_methods.py` and `../methods.json` (the method table with each method's input schema,
for a client in any language) are generated from the API's method table. Never edit them: run
`cargo xtask docs` after changing an API method and commit the result. A test
(`generated_clients_are_current` in `crates/sim-mcp`) fails when they are stale.

## Tests

```sh
cd clients/python && python3 -I -m unittest discover -s tests
```

They run against a fake server on a unix socket and need no device.
