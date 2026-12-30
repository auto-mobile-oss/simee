# Client libraries

Official clients for the [JSON-lines API](api.md), so a script doesn't write lines to a socket by
hand. Each is generated from the method table (`METHODS` and each method's input and output schema), so a new
API method needs no client work; only the connection, sessions, errors and feeds are written by hand.

| Client | Status | Where |
| --- | --- | --- |
| Python | starting a server, sessions, typed calls, results and errors, feeds; not on PyPI yet, use it from a checkout | [clients/python](../clients/python/README.md) |
| Go | the same; `go get simee.dev/go`, from v0.7.0 on | [clients/go](../clients/go/README.md) |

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
named pipe on Windows). With `simee.Client(start=True)` it starts one when none answers
([below](#find-install-and-start-simee)). A failed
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

It finds the server the same way and, with `Options.Start`, starts one when none answers
([below](#find-install-and-start-simee)). A failed call returns a
`*simee.APIError` with the same fields. The client's README has the rest.

## A device that is being undone

A call that is sent again after a lost connection or a cancel can come while the server still shuts down what the
first one started. It fails with `device_undoing` ([api.md](api.md), "A client that goes"). That is no lease: Python raises
`RetryableError`, not `LeaseError`, and in Go `Leased()` is false and `Retryable` true. Wait `retry_after_ms`
(`RetryAfter` in Go) and send the same call with the same `request_id`, until a deadline of your own.

A v0.7.1 server answers `device_owned_by_other` there, which the clients report as a lease, with no `retry_after_ms`
(its `session_open` answers `device_cap`, with one). A program that supports both handles `device_undoing` by its
code. For `device_owned_by_other` it looks for `being shut down after a canceled call` in the message, the only sign
that server gives, and treats a match the same way, with 2 seconds as the wait. The text after the code is the same in
both versions.

## Results

Both clients take a result's types from the method's `output_schema`, so they say what the server sends:

| In the schema | Go | Python |
| --- | --- | --- |
| `integer`: a count, bytes, a port, a pid, a whole `*_ms` | `int64` | `int` |
| `number`: a point, a percentage, a rate, a duration measured as a fraction (`boot_s`, `stop_ms`) | `float64` | `float` |
| one of a closed set of strings | a string type with constants and `IsKnown()` | a `Literal` |
| a key that may be missing or null | a pointer, slice or map that is nil for both | `Optional`, and maybe not there |
| an object whose keys vary | `map[string]any` | `Dict[str, Any]` |

- **A string the client doesn't know**, from a newer server, still decodes: in Go the value holds it and `IsKnown()` is
  false (`verdict == simee.VerdictAdmit`, `verdict.IsKnown()`).
- **Null and absent** both mean that there is no value, and the generated type says so on each field that can be both. The
  exception is `lease` in `devices` and `devices_partial`: null is a free device, and absent means the leases couldn't be read,
  so take the device as held. In Go it is a `simee.Nullable[simee.Lease]`, whose `Present` tells the two apart.
- **Another method table.** A client carries the hash of the table it was generated from (`simee.TABLE_HASH`,
  `simee.TableHash()`) and, when it first connects, compares it with `table_hash` in the server's `identity`. When they differ
  it says so once in a process for each other table: a `simee.TableMismatchWarning` in Python, a line on stderr or a call of
  `Options.Warn` in Go. It is never on stdout and never fails a call, waits at most 2 seconds for the answer, and a server from before `table_hash` gets no warning.
  `Client(table_check=False)` and `Options.SkipTableCheck` leave the question out.

### Example replies and a validator

For the tests of a program that uses simee, each client has every method's output schema, an example reply that fits it and a
check of a reply against it:

```python
from simee import schema

reply = schema.example("farm_status")
schema.check("farm_status", reply)  # raises schema.SchemaMismatch, which says where
```

```go
import "simee.dev/go/schema"

reply := schema.Example("farm_status") // JSON
err := schema.Check("farm_status", reply) // a *schema.Mismatch, which says where
```

The common methods' examples are as a server answers. The others are made from the schema and show every key a reply can
have, where a real one has those that apply. The check lets an unknown key pass, and refuses a string outside a closed set and
a fraction (`5.0` too) or more than 64 bits for an integer. It takes `{"unparked": true}` from a method that otherwise
answers null, which is how a call says that it unparked its device first: in Go, a method that returns only an error leaves it
out, and one with a result returns an otherwise empty one. The client itself never checks a reply. Go programs that don't import the package don't carry it.

## Find, install and start simee

On macOS and Linux both clients find the `simee` to start, install a release of it when the program asks for that,
and give it the directories the program names (#5622). Each client pins the release it was made for (`simee.VERSION`,
`simee.Version`); v0.6.0 is the first with the directory options.

```python
import simee

with simee.Client(start=True, install=True, install_dir="/work/simee/bin", state_dir="/work/simee/state", cache_dir="/work/simee/cache") as client:
    if client.found:  # None when a server was already running.
        print(client.found.path, client.found.version, client.found.by)
    print(client.devices())
```

```go
client, err := simee.Connect(ctx, simee.Options{
	Start: "simee", Install: true,
	InstallDir: "/work/simee/bin", StateDir: "/work/simee/state", CacheDir: "/work/simee/cache",
})
if err != nil {
	return err
}
defer client.Close()
devices, err := client.Devices(ctx, simee.DevicesParams{})
```

`find_simee` and `install_simee` (`simee.Find` and `simee.Install` in Go) do one step alone, without a server.
[install.py](../clients/python/examples/install.py) and [install/main.go](../clients/go/examples/install/main.go) are
whole programs; `client-install.yml` runs both on fresh Linux and macOS machines after each release.

| Python | Go | What it is | Without it |
| --- | --- | --- | --- |
| `start` | `Start` | `True` (`"simee"` in Go): start a server when none answers. A path is the same as `executable` | nothing is started |
| `executable` | `Executable` | the `simee` to use | the search below |
| `install` | `Install` | install simee when it is missing | never downloads |
| `version` | `Version` | the release to use or install (`0.6.0`) | the one the client was made for is installed; any version found is used |
| `replace` | `Replace` | another version in the install directory may be overwritten | that is an error |
| `release_url` | `ReleaseURL` | a mirror: the directory that holds the release's archive and its `.sha256` | the GitHub release |
| `install_dir` | `InstallDir` | where simee itself is: `simee`, `emu` and what comes with them. Give it a directory of its own | `SIMEE_INSTALL_DIR`, else `~/.simee/bin` |
| `download_dir` | `DownloadDir` | kept downloads: the release's archive (in `simee/`), and simee's own (`SIMEE_DOWNLOAD_DIR`) | `SIMEE_DOWNLOAD_DIR`, else none are kept |
| `state_dir` | `StateDir` | `SIMEE_STATE_DIR`; the server's socket is in it, unless `SIMEE_SOCKET` or an endpoint is given | simee's default |
| `cache_dir` | `CacheDir` | `SIMEE_CACHE_DIR` | simee's default |
| `run_dir` | `RunDir` | `SIMEE_RUN_DIR` | simee's default |
| `avd_dir` | `AVDDir` | `SIMEE_AVD_DIR` | simee's default |
| `android_sdk_dir` | `AndroidSDKDir` | `SIMEE_ANDROID_SDK_DIR` | simee's default |
| `ios_device_set` | `IOSDeviceSet` | `SIMEE_IOS_DEVICE_SET` (macOS) | simee's default |
| `xcode_dir` | `XcodeDir` | `SIMEE_XCODE_DIR` (macOS) | simee's default |

What each directory holds and its default is in [api.md](api.md#transport) under "Directories". A client sets the variable for the
server it starts, made absolute, and only for the options you gave (`install_dir` is the client's own: simee doesn't read it).

- **Find:** the named executable, the `install_dir` you gave, `SIMEE_INSTALL_DIR`, `PATH`, then `~/.simee/bin`. It has to run and say
  its version. One you named that doesn't run is an error; the others are passed over.
- **Install:** only while no server answers. An `install_dir` you gave decides alone, whatever is on `PATH`. The
  archive's SHA-256 is checked before anything is unpacked, also for one that was already in the download directory. With the
  archive and its `.sha256` there it needs no network. `simee` is moved into place last, so an interrupted install is
  repeated by the next one. Of two processes that install at once, one installs and the other waits and uses it.
- **Downloads** use https only, or http on this machine (a mirror there), and so do their redirects.
- **A server that already runs** has to use the directories you named, or connecting fails and says which differ.

In Go each type's name ends in `Error` (`*simee.NotInstalledError`).

| Error | When |
| --- | --- |
| `NotInstalled` | no simee was found, or the one you named doesn't run |
| `UnsupportedHost` | there is no build for this host; it lists the builds there are |
| `ChecksumMismatch` | the archive isn't what its `.sha256` says; nothing was unpacked |
| `DownloadFailed` | the download failed; `retryable` says whether trying again can help |
| `OtherVersionInstalled` | the simee there is another version than the one asked for |
| `SimeeTooOld` | this simee doesn't know a directory option you used |
| `DirectoriesDiffer` | the running server uses other directories than you named |

Not included: the Android SDK, system images, Xcode and runtimes (`simee setup` and `tooling_install` do those, and ask),
and Windows.

## `methods.json`

`clients/methods.json` is the method table for a client in any language. Each release has it as an
asset, so a client can pin a version and a diff between two versions shows what changed in the API.

- `methods`: each method's `name`, `description`, `parameters`, `platforms`, `toolsets` (the MCP server's),
  `deprecated`, `input_schema` and `output_schema` (null for a method whose result has no schema yet).
- `defs`: the types several results share; an output schema names one as `{"$ref": "#/defs/device"}`.
- `errors`: every error code with its `class`, `retryable`, `same_device` and meaning.
- `table_hash`, only in a release's file: the hash of what every method takes and answers (its name and both schemas, without
  the descriptions). (The one in the repository leaves it out: it changes with every method, so any two open changes would
  conflict.) A server's `identity` answers its own as `table_hash`, so a client can tell whether the server has the table it was
  made for. (In v0.7.0's file and before, it was the hash in `identity`'s `build`, after the `+`, which covers the help texts too.)

## Keeping the generated files current

`clients/methods.json`; `_methods.py`, `results.py` and `schemas.json` in `clients/python/src/simee/`; and `methods.go`,
`results.go`, `enums.go`, `table.go` and `schema/schemas.json` in `clients/go/` come from `crates/sim-mcp/src/client_gen.rs`,
`client_go.rs` and `client_examples.rs`. A new method needs its line in `OUTPUTS` (`crates/sim-api/src/outputs.rs`) and nothing
else: write `integer` there only for a value the server keeps in an integer, because Go can't decode 1.5 or 5.0 into an `int64`. After changing an API
method run `cargo xtask docs` (it regenerates these files with the docs blocks) and commit the result. `generated_clients_are_current`
(part of `cargo t`) fails when they are stale; after a merge conflict in one, regenerate it
and never merge by hand. The Python tests run with
`python3 -I -m unittest discover -s clients/python/tests`, against a fake server, its linters (ruff, mypy) with
`scripts/python-client.sh`, the Go client's checks with `scripts/go-client.sh`; all are steps of `scripts/check.sh` and of CI's `checks` job.
