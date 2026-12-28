# simee (Go client)

A typed client for simee's JSON-lines API. It needs only the standard library and Go 1.24 or newer. The
module is `simee.dev/go`, package `simee`; no version of it is tagged yet. Once one is, `go get simee.dev/go` needs
Go 1.25 or newer when it reads the repository itself: an older `go` doesn't know a module can be in a subdirectory
of one. Versions are tagged `clients/go/v1.2.3`.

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

- `Connect` finds the server the way the CLI does: `$SIMEE_SOCKET`, else `$SIMEE_STATE_DIR/simee.sock` when
  that is set, else `$TMPDIR/simee.sock`; `Options.Endpoint` names another. With `Options.Start` (the `simee`
  executable) it runs `simee --autostart` when none answers (not on Windows).
- Every API method is a method of `Client` that takes a params struct. Required parameters are plain fields,
  optional ones pointers (`simee.Ptr(600.0)`), slices or maps that are not sent when nil, and `Extra` carries any other
  by its wire name. `client.Call(ctx, name, params, &result)` calls any method by name.
- A field a result may lack, or that may be null, is a pointer. Numbers are `float64`, as JSON has one number
  type. A result that is one of several types is a `json.RawMessage` to decode into the one that fits.
- `client.OpenSession` opens a broker session (`session_open`). Its calls are the client's, with the session's
  device and owner filled in; `session.Close` releases it. The client heartbeats an open session every 2 s from a
  goroutine and connection of its own.
- `FollowWatch` (the UI), `FollowLogsWatch`, `FollowFailuresWatch`, `FollowPrefsWatch` and `FollowSdkEvents` follow
  a feed on a connection of their own, and yield each answer that has news until the loop is left or the feed ends.
- `client.CallBinary` asks for a result's bytes raw (`screenshot`'s PNG).
- A failed call returns a `*simee.APIError` with the server's `error_detail`: `Code`, `Class`, `Retryable`, `RetryAfter`
  and `SameDevice` ([api.md](../../docs/api.md) "Typed errors"; `simee.ErrorCodes` is the table). A missing server or a
  broken connection is a `*simee.ConnectError`, a reply that is not a response a `*simee.ProtocolError`.
- Canceling a call's context returns at once and drops the connection; the next call connects again.

## Not yet

- Video: `stream_start` publishes to a WHIP server, and the program calls `stream_status` to keep it (every 30 s).
- Windows: the client opens the named pipe `SIMEE_SOCKET` names and does not check who owns it. Untested there.

## Generated code

`methods.go` and `results.go` are generated from the API's method table. Never edit them: run `cargo xtask docs`
after changing an API method and commit the result. A test (`generated_clients_are_current` in `crates/sim-mcp`)
fails when they are stale.

## Tests

```sh
scripts/go-client.sh
```

It checks `gofmt` and `go vet` and runs the tests against a fake server on a unix socket; they need no device.
