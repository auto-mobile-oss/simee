# Client libraries

Official clients for the [JSON-lines API](api.md), so a script doesn't write lines to a socket by
hand. Each is generated from the method table (`METHODS` and each method's input schema), so a new
API method needs no client work; only the connection, sessions, errors and (later) streams are
written by hand. The table with every method's schema is published as `clients/methods.json`.

| Client | Status | Where |
| --- | --- | --- |
| Python | step 1: connection, sessions, calls, errors; not on PyPI yet (the name waits on #3893) | [clients/python](../clients/python/README.md) |
| Go | after Python | #4126 |

## Python

```python
import simee

with simee.Client() as client:
    with client.session({"platform": "android"}) as session:
        client.tap(device=session.device, owner=session.owner, x=600, y=1300)
        screen = client.observe(device=session.device, owner=session.owner)
```

The client finds the server the way the CLI does (`$SIMEE_SOCKET`, else `$SIMEE_STATE_DIR/simee.sock` when set, else `$TMPDIR/simee.sock`; a
named pipe on Windows). A failed call raises `simee.ApiError`, with `.code` when the message starts
with a stable code. Live streams, starting a server, and typed results are not in step 1; see the
client's README for what is missing.

## Keeping the generated files current

`clients/methods.json` and `clients/python/src/simee/_methods.py` come from
`crates/sim-mcp/src/client_gen.rs`. After changing an API method run `cargo xtask docs` (it
regenerates these files with the docs blocks) and commit the result. `generated_clients_are_current`
(part of `cargo t`) fails when they are stale; after a merge conflict in either file, regenerate it
and never merge by hand. The Python tests run with
`python3 -I -m unittest discover -s clients/python/tests`, against a fake server, and are one of
`scripts/check.sh`'s steps.
