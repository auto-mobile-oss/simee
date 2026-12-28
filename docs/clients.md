# Client libraries

Official clients for the [JSON-lines API](api.md), so a script doesn't write lines to a socket by
hand. Each is generated from the method table (`METHODS` and each method's input and output schema), so a new
API method needs no client work; only the connection, sessions, errors and feeds are written by hand.

| Client | Status | Where |
| --- | --- | --- |
| Python | starting a server, sessions, typed calls, results and errors, feeds; not on PyPI yet (the name waits on #3893) | [clients/python](../clients/python/README.md) |
| Go | the same; no version tagged yet | [clients/go](../clients/go/README.md) |

## Python

```python
import simee

with simee.Client() as client:
    with client.session({"platform": "android"}) as session:
        client.tap(device=session.device, owner=session.owner, x=600, y=1300)
        screen = client.observe(device=session.device, owner=session.owner)
        for answer in session.follow(client.logs_watch):
            print(*answer["lines"], sep="\n")
```

The client finds the server the way the CLI does (`$SIMEE_SOCKET`, else `$SIMEE_STATE_DIR/simee.sock` when set, else `$TMPDIR/simee.sock`; a
named pipe on Windows). With `simee.Client(start=True)` it starts one when none answers. A failed
call raises `simee.ApiError` with the server's code, its class and whether a retry can succeed
([api.md](api.md) "Typed errors"). The client's README has the rest and what is missing.

## Go

```go
client, err := simee.Connect(ctx, simee.Options{Start: "simee"})
if err != nil {
	return err
}
defer client.Close()
session, err := client.OpenSession(ctx, map[string]any{"platform": "android"})
if err != nil {
	return err
}
defer session.Close(ctx)
if _, err := session.Tap(ctx, simee.TapParams{X: simee.Ptr(600.0), Y: simee.Ptr(1300.0)}); err != nil {
	return err
}
for answer, err := range session.FollowLogsWatch(ctx, simee.LogsWatchParams{}) {
	if err != nil {
		return err
	}
	fmt.Println(strings.Join(answer.Lines, "\n"))
}
```

It finds the server the same way and, with `Options.Start`, starts one when none answers. A failed call returns a
`*simee.APIError` with the same fields. The client's README has the rest.

## `methods.json`

`clients/methods.json` is the method table for a client in any language. Each release has it as an
asset, so a client can pin a version and a diff between two versions shows what changed in the API.

- `methods`: each method's `name`, `description`, `parameters`, `platforms`, `toolsets` (the MCP server's),
  `deprecated`, `input_schema` and `output_schema` (null for a method whose result has no schema yet).
- `defs`: the types several results share; an output schema names one as `{"$ref": "#/defs/device"}`.
- `errors`: every error code with its `class`, `retryable`, `same_device` and meaning.
- `table_hash`, only in a release's file: the hash of every method's name, parameters and description. (The one in the
  repository leaves it out: it changes with every method, so any two open changes would conflict.) A server's `identity` answers
  `build` as `<version>+<table_hash>`, so a client can tell whether the server has the table it was made for.

## Keeping the generated files current

`clients/methods.json`, `_methods.py` and `results.py` in `clients/python/src/simee/`, and `methods.go` and
`results.go` in `clients/go/` come from `crates/sim-mcp/src/client_gen.rs` and `client_go.rs`. After changing an API
method run `cargo xtask docs` (it regenerates these files with the docs blocks) and commit the result. `generated_clients_are_current`
(part of `cargo t`) fails when they are stale; after a merge conflict in one, regenerate it
and never merge by hand. The Python tests run with
`python3 -I -m unittest discover -s clients/python/tests`, against a fake server, the Go client's
checks with `scripts/go-client.sh`; both are steps of `scripts/check.sh` and of CI's `checks` job.
