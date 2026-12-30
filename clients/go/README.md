# simee (Go client)

A typed client for simee's JSON-lines API. It needs only the standard library and Go 1.24 or newer. The
module is `simee.dev/go`, package `simee`:

```sh
go get simee.dev/go
```

The first version is v0.7.0. Its version is the simee release it was made for, tagged `clients/go/v0.7.0`. Before 1.0, a new minor version may rename or
retype generated parameters and results. With
`GOPROXY=direct`, `go` reads the repository itself and has to be 1.25 or newer: an older one doesn't know a module can be
in a subdirectory of one.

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
  that is set, else `$TMPDIR/simee.sock`; `Options.Endpoint` names another. With `Options.Start` it starts a
  server when none answers (`simee --autostart`, not on Windows): `"simee"` with the simee it finds, a path with that one
  ("Find, install and start" below).
- Every API method is a method of `Client` that takes a params struct. Required parameters are plain fields,
  optional ones pointers (`simee.Ptr(600.0)`), slices or maps that are not sent when nil, and `Extra` carries any other
  by its wire name. `client.Call(ctx, name, params, &result)` calls any method by name.
- A field a result may lack, or that may be null, is a pointer. Counts, bytes, ports, pids and whole milliseconds are
  `int64`; a number that may have a fraction is a `float64`. A string from a closed set has a type with constants
  (`simee.VerdictAdmit`); one from a newer server decodes too, and its `IsKnown()` is false. A result that is one of several
  types is a `json.RawMessage` to decode into the one that fits.
- When it first connects, a client compares the server's method table with its own (`simee.TableHash()`) and says once on stderr, or
  to `Options.Warn`, that they differ. `Options.SkipTableCheck` turns that off.
- The package `simee.dev/go/schema` has an example reply of every method, and `Check`, which checks a reply against its
  schema: for your own tests ([docs/clients.md](../../docs/clients.md#results)).
- `client.OpenSession` opens a broker session (`session_open`). Its calls are the client's, with the session's
  device and owner filled in; `session.Close` releases it. The client heartbeats an open session every 2 s from a
  goroutine and connection of its own.
- `FollowWatch` (the UI), `FollowLogsWatch`, `FollowFailuresWatch`, `FollowPrefsWatch` and `FollowSdkEvents` follow
  a feed on a connection of their own, and yield each answer that has news until the loop is left or the feed ends.
- `client.CallBinary` asks for a result's bytes raw (`screenshot`'s PNG).
- A failed call returns a `*simee.APIError` with the server's `error_detail`: `Code`, `Class`, `Retryable`, `RetryAfter`
  and `SameDevice` ([api.md](../../docs/api.md) "Typed errors"; `simee.ErrorCodes` is the table). `Leased()` says
  that another client's lease refused the call; `device_undoing` (a canceled call's undo still has the device) isn't one. A missing server or a
  broken connection is a `*simee.ConnectError`, a reply that is not a response a `*simee.ProtocolError`.
- Canceling a call's context returns at once and drops the connection; the next call connects again. For `Boot`,
  `BootMany`, `GoldenEnsure` and `OpenSession` that cancels the call in the server too: the devices it started are shut
  down.

## Find, install and start

On macOS and Linux (arm64, x86_64) the client can install simee, and name every directory it uses:

```go
client, err := simee.Connect(ctx, simee.Options{
	Start:      "simee",
	Install:    true, // Without it nothing is ever downloaded.
	InstallDir: "/data/simee/bin",
	StateDir:   "/data/simee/state",
	CacheDir:   "/data/simee/cache",
})
```

A simee older than v0.6.0 has none of the directory options, so naming one with it is a `*simee.SimeeTooOldError`. The version installed is the one this client was made for, `simee.Version`.

- `simee.Find(ctx, options)` looks in `Options.Executable`, `Options.InstallDir`, `$SIMEE_INSTALL_DIR`, `PATH`, then
  `~/.simee/bin`, and says the path, the version and which of them it was (`By`). One you named that doesn't run is an
  error; elsewhere it is passed over. With `Options.Version` set, a simee of another version is an error.
- `simee.Install(ctx, options)` puts `Options.Version` (default `simee.Version`) in `Options.InstallDir`, else
  `$SIMEE_INSTALL_DIR`, else `~/.simee/bin`. It does nothing when that version is there, and replaces another one only
  with `Options.Replace`. It doesn't change `PATH` or run `simee setup`.
- `Connect` with `Options.Install` installs only when no server answers. With `InstallDir` named, that directory must hold
  the version wanted; with none named, any simee it finds is used, and it installs when there is none.
- The archive and its `.sha256` are kept in `simee/` of `Options.DownloadDir` (else `$SIMEE_DOWNLOAD_DIR`) and used from
  there, so a filled directory needs no network; with neither, nothing is kept. The checksum is checked every time,
  before anything is unpacked. `Options.ReleaseURL` names a mirror's directory with the two files: https, or http to a loopback address.
- `StateDir`, `CacheDir`, `DownloadDir`, `RunDir`, `AVDDir`, `AndroidSDKDir`, `IOSDeviceSet` and `XcodeDir` are the
  directories of the simee it starts ([api.md](../../docs/api.md) "Directories" says what is in each, and the defaults of those left empty).
  With `StateDir` set, the default endpoint is the socket in it. They are compared with those of a server that runs already.

| Error | When |
| --- | --- |
| `*NotInstalledError` | no simee runs in any of the places, or the one you named doesn't run (`Path`) |
| `*UnsupportedHostError` | there is no build for this host (Windows, Linux without glibc, another CPU) |
| `*DownloadFailedError` | a file couldn't be downloaded; `Retryable` says whether trying again can help |
| `*ChecksumMismatchError` | the archive isn't what its `.sha256` says |
| `*OtherVersionInstalledError` | another version is there, or in `Install` one that doesn't run |
| `*InstallError` | anything else that stopped an install: an unsafe archive, a directory that can't be written |
| `*SimeeTooOldError` | the simee or the running server doesn't know a directory option you used |
| `*DirectoriesDifferError` | a server runs already with other directories; `Directories` lists them |

## Not yet

- Video: `stream_start` publishes to a WHIP server, and the program calls `stream_status` to keep it (every 30 s).
- Windows: the client opens the named pipe `SIMEE_SOCKET` names and does not check who owns it. Untested there.

## Generated code

`methods.go`, `results.go`, `enums.go`, `table.go` and `schema/schemas.json` are generated from the API's method table. Never edit them: run `cargo xtask docs`
after changing an API method and commit the result. A test (`generated_clients_are_current` in `crates/sim-mcp`)
fails when they are stale.

## Tests

```sh
scripts/go-client.sh
```

It checks `gofmt` and `go vet` and runs the tests against a fake server on a unix socket; they need no device.
Installs are tested against a local file server with a fake `simee`. `SIMEE_GO_E2E=/path/to/simee` adds a test that starts
that simee, one with the directory options, with every directory and `HOME` redirected, and stops it again.
