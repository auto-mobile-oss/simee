// Package simee is the official Go client for simee's JSON-lines API (docs/api.md): one JSON request
// a line, one JSON response a line, over a unix socket.
//
//	client, err := simee.Connect(ctx, simee.Options{Start: "simee"})
//	defer client.Close()
//	session, err := client.OpenSession(ctx, map[string]any{"platform": "android"})
//	defer session.Close(ctx)
//	_, err = session.Tap(ctx, simee.TapParams{X: simee.Ptr(600.0), Y: simee.Ptr(1300.0)})
//
// Every API method is a method of Client, generated from the server's method table (methods.go), with
// its results (results.go). Connections, sessions, errors and feeds are written by hand.
package simee

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"hash/fnv"
	"io"
	"io/fs"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"syscall"
	"time"
)

const (
	// How often an open session's heartbeat is sent: the server gives a silent client 8 s.
	heartbeatEvery = 2 * time.Second
	// How long `simee` may take to start a server: it gives up by itself after 10 s.
	startTimeout = 20 * time.Second
)

// Options says which server to use. The zero value is the one the CLI finds.
type Options struct {
	// Endpoint is the server's socket; DefaultEndpoint when empty.
	Endpoint string
	// Start starts a server when none answers: `"simee"` with the simee Find finds, a path with
	// that one. Empty starts none. The server keeps running when the client is gone.
	Start string
	// Heartbeat is how often an open session's heartbeat is sent (default 2 s).
	Heartbeat time.Duration

	// Executable is a path to simee that Find uses, over every other place.
	Executable string
	// Install lets Connect install simee, as the function Install does, when it has to start one
	// and finds none; with InstallDir set, when that directory has none. Off, nothing is ever
	// downloaded.
	Install bool
	// InstallDir is the directory with the `simee` binary: where Find looks first and Install puts it.
	InstallDir string
	// Version is the release to install (default: the constant Version). Set, a simee of another
	// version is never used to start a server.
	Version string
	// Replace lets an install replace another version in the install directory.
	Replace bool
	// ReleaseURL is the directory with the release's files, for a mirror (default: the GitHub
	// release). https, or http to a loopback address.
	ReleaseURL string

	// The directories of the simee that is started (docs/api.md "Directories"); an empty one is left
	// to simee. A server that runs already with others is a DirectoriesDifferError. Install keeps
	// the release's archive in DownloadDir too.
	StateDir, CacheDir, DownloadDir, RunDir string
	// Where devices and the platforms' tools are. IOSDeviceSet and XcodeDir matter on a Mac only.
	AVDDir, AndroidSDKDir, IOSDeviceSet, XcodeDir string

	// When it first connects, a client asks the server for its method table's hash (`identity`) and says so
	// when that isn't TableHash, the one this client was generated from: once in a process for each other
	// table. Warn gets the message; nil writes it to stderr. SkipTableCheck leaves the question out.
	Warn           func(message string)
	SkipTableCheck bool
}

// Client is a connection to a simee server. It is safe for concurrent use and runs one call at a
// time: make one client per goroutine to run calls in parallel. After a broken connection the next
// call connects again.
//
// A session opened through a client is heartbeated on a connection of its own until it is closed or
// the client is: the server releases a session about 10 s after its last heartbeat, and 2 minutes
// after the last call that carries its owner.
type Client struct {
	*link
	// Filled into the calls of a session's client.
	device, owner string
}

// link is what a client and its sessions' clients share.
type link struct {
	options Options
	// The directories the caller set.
	directories []directory

	busy    chan struct{} // Holds one token while a call runs.
	conn    io.ReadWriteCloser
	replies *bufio.Reader
	lastID  uint64
	// The server's method table was compared with this client's, or needn't be.
	tableChecked bool

	beatsLock sync.Mutex
	beats     map[string]context.CancelFunc // The open sessions' heartbeats, by session.
}

// DefaultEndpoint is `$SIMEE_SOCKET`, else `simee.sock` in an absolute `$SIMEE_STATE_DIR`, else
// `$TMPDIR/simee.sock`, as the server picks it. On Windows the default pipe is named for the
// account's SID, which this package does not look up: set SIMEE_SOCKET there.
func DefaultEndpoint() (string, error) { return endpointIn(os.Getenv("SIMEE_STATE_DIR")) }

func endpointIn(state string) (string, error) {
	if given := os.Getenv("SIMEE_SOCKET"); given != "" {
		return given, nil
	}
	if runtime.GOOS == "windows" {
		return "", errors.New("set SIMEE_SOCKET to the server's pipe name: the default one is named for your SID")
	}
	if filepath.IsAbs(state) {
		path := strings.TrimSuffix(state, "/") + "/simee.sock"
		longest := 103
		if runtime.GOOS == "linux" {
			longest = 107
		}
		if len(path) <= longest {
			return path, nil
		}
		// Too long for a unix socket: the server's `/tmp/simee-<FNV-1a of the directory>.sock`.
		h := fnv.New64a()
		h.Write([]byte(state))
		return fmt.Sprintf("/tmp/simee-%08x.sock", h.Sum64()), nil
	}
	dir := os.Getenv("TMPDIR")
	if dir == "" {
		dir = "/tmp"
	}
	return filepath.Join(dir, "simee.sock"), nil
}

// Connect opens a connection to the server, starting one first when none answers and
// options.Start says so. It downloads nothing unless options.Install is set.
func Connect(ctx context.Context, options Options) (*Client, error) {
	if options.Start == "" && (options.Install || options.Executable != "") {
		return nil, errors.New(`Options.Install and Options.Executable need Start: "simee": they are about what starts a server`)
	}
	if options.Install && (options.Executable != "" || options.Start != "simee") {
		return nil, errors.New("Options.Install can't be used with the path of a simee: use InstallDir")
	}
	directories, err := options.directories()
	if err != nil {
		return nil, err
	}
	if options.Endpoint == "" {
		state := os.Getenv("SIMEE_STATE_DIR")
		for _, d := range directories {
			if d.option == "StateDir" {
				state = d.path
			}
		}
		endpoint, err := endpointIn(state)
		if err != nil {
			return nil, err
		}
		options.Endpoint = endpoint
	}
	if options.Heartbeat <= 0 {
		options.Heartbeat = heartbeatEvery
	}
	l := &link{options: options, directories: directories, busy: make(chan struct{}, 1), beats: map[string]context.CancelFunc{},
		tableChecked: options.SkipTableCheck}
	if err := l.connect(ctx); err != nil {
		return nil, err
	}
	// A client nobody closed stops its heartbeats when it goes; they don't hold the link.
	runtime.SetFinalizer(l, (*link).stopHeartbeats)
	return &Client{link: l}, nil
}

// Close closes the connection and stops the heartbeats of the sessions still open; a later call
// opens a new connection.
func (c *Client) Close() error {
	c.stopHeartbeats()
	c.busy <- struct{}{}
	defer func() { <-c.busy }()
	c.disconnect()
	return nil
}

func (l *link) connect(ctx context.Context) error {
	if l.conn != nil {
		return nil
	}
	conn, err := dial(ctx, l.options.Endpoint)
	if l.options.Start != "" && (errors.Is(err, fs.ErrNotExist) || errors.Is(err, syscall.ECONNREFUSED)) {
		simee, missing := executable(ctx, l.options)
		if missing == nil {
			missing = takesDirectories(ctx, simee, l.directories)
		}
		if missing != nil {
			return missing
		}
		if err = l.startServer(ctx, simee.Path); err == nil {
			conn, err = dial(ctx, l.options.Endpoint)
		}
	}
	if err != nil {
		return &ConnectError{l.options.Endpoint, err}
	}
	l.conn, l.replies = conn, bufio.NewReaderSize(conn, 1<<16)
	if err := l.checkDirectories(ctx); err != nil {
		l.disconnect()
		return err
	}
	if !l.tableChecked {
		return l.checkTable(ctx)
	}
	return nil
}

func (l *link) disconnect() {
	if l.conn != nil {
		l.conn.Close()
		l.conn, l.replies = nil, nil
	}
}

func dial(ctx context.Context, endpoint string) (io.ReadWriteCloser, error) {
	if runtime.GOOS == "windows" {
		const pipes = `\\.\pipe\`
		return os.OpenFile(pipes+strings.TrimPrefix(endpoint, pipes), os.O_RDWR, 0)
	}
	return new(net.Dialer).DialContext(ctx, "unix", endpoint)
}

// startServer has the CLI start `simee serve` on the endpoint, as its own `--autostart` does:
// detached, one server for commands started together, its log and PID in `<state dir>/serve/`.
func (l *link) startServer(ctx context.Context, simee string) error {
	ctx, cancel := context.WithTimeout(ctx, startTimeout)
	defer cancel()
	// Any command a server answers will do; `form-factors` needs no device.
	cmd := exec.CommandContext(ctx, simee, "--autostart", "form-factors")
	cmd.Env = append(os.Environ(), "SIMEE_SOCKET="+l.options.Endpoint, "SIMEE_REQUIRE_SERVER=1", "SIMEE_IN_PROCESS=")
	for _, d := range l.directories {
		cmd.Env = append(cmd.Env, d.variable+"="+d.path)
	}
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	if err := cmd.Run(); err != nil {
		return fmt.Errorf("none answers, and starting one failed: %w: %s", err, strings.TrimSpace(stderr.String()))
	}
	return nil
}

// Ptr is a pointer to v, for an optional parameter: `simee.TapParams{X: simee.Ptr(600.0)}`.
func Ptr[T any](v T) *T { return &v }

// Call calls any method by name and reads its result into result (nil: dropped). params is a map, a
// struct with JSON tags or nil. The generated methods are this with types.
func (c *Client) Call(ctx context.Context, method string, params, result any) error {
	return c.do(ctx, method, params, nil, true, result)
}

// CallBinary is Call asking for a result's bytes raw (`screenshot`'s PNG). The bytes are nil when the
// server attached none; else the result's field holds `{"binary": <len>}`.
func (c *Client) CallBinary(ctx context.Context, method string, params, result any) ([]byte, error) {
	full, err := c.params(params, nil, true)
	if err != nil {
		return nil, err
	}
	raw, data, err := c.exchange(ctx, method, full, true)
	if err != nil {
		return nil, err
	}
	return data, decode(method, raw, result)
}

// do is one call. onDevice: the method takes a device, so a session's client fills its own in.
func (c *Client) do(ctx context.Context, method string, params any, extra map[string]any, onDevice bool, result any) error {
	full, err := c.params(params, extra, onDevice)
	if err != nil {
		return err
	}
	raw, _, err := c.exchange(ctx, method, full, false)
	if err != nil {
		return err
	}
	return decode(method, raw, result)
}

func decode(method string, raw json.RawMessage, result any) error {
	if result == nil || len(raw) == 0 {
		return nil
	}
	if err := json.Unmarshal(raw, result); err != nil {
		return &ProtocolError{fmt.Sprintf("`%s` answered another type: %v", method, err)}
	}
	return nil
}

// params is the request's object: the given ones, the extra ones, then the session's device and
// owner where the call names none.
func (c *Client) params(params any, extra map[string]any, onDevice bool) (map[string]any, error) {
	full := map[string]any{}
	if params != nil {
		text, err := json.Marshal(params)
		if err != nil {
			return nil, err
		}
		numbers := json.NewDecoder(bytes.NewReader(text))
		numbers.UseNumber()
		if err := numbers.Decode(&full); err != nil {
			return nil, fmt.Errorf("params are not an object: %w", err)
		}
	}
	if full == nil { // A nil map is `null`.
		full = map[string]any{}
	}
	for name, value := range extra {
		full[name] = value
	}
	if onDevice && c.device != "" {
		for name, value := range map[string]string{"device": c.device, "owner": c.owner} {
			if full[name] == nil || full[name] == "" {
				full[name] = value
			}
		}
	}
	return full, nil
}

type response struct {
	ID          *uint64         `json:"id"`
	OK          *bool           `json:"ok"`
	Result      json.RawMessage `json:"result"`
	Error       string          `json:"error"`
	ErrorDetail json.RawMessage `json:"error_detail"`
	Binary      *int64          `json:"binary"`
}

func (l *link) exchange(ctx context.Context, method string, params map[string]any, binary bool) (json.RawMessage, []byte, error) {
	if method == "session_open" && params["one_shot"] != nil {
		return nil, nil, errors.New("one_shot is only for the one-shot CLI (`simee session-open`): this client heartbeats its " +
			"sessions, which are released when their idle window (idle_s) has passed since their last call")
	}
	select {
	case l.busy <- struct{}{}:
		defer func() { <-l.busy }()
	case <-ctx.Done():
		return nil, nil, ctx.Err()
	}
	if err := l.connect(ctx); err != nil {
		return nil, nil, err
	}
	reply, data, err := l.send(ctx, method, params, binary)
	if err != nil {
		return nil, nil, err
	}
	if !*reply.OK {
		return nil, nil, apiError(reply.Error, reply.ErrorDetail)
	}
	l.noteSession(method, params, reply.Result)
	return reply.Result, data, nil
}

// send is one request and its reply on the open connection, which ends when that fails.
func (l *link) send(ctx context.Context, method string, params map[string]any, binary bool) (none response, _ []byte, _ error) {
	l.lastID++
	request := map[string]any{"id": l.lastID, "method": method, "params": params}
	if binary {
		request["binary"] = true
	}
	line, err := json.Marshal(request)
	if err != nil {
		return none, nil, err
	}
	// A canceled call's reply is never read, so its connection ends with it.
	conn := l.conn
	stop := context.AfterFunc(ctx, func() { conn.Close() })
	reply, data, err := l.roundTrip(append(line, '\n'))
	if !stop() {
		l.disconnect()
		return none, nil, ctx.Err()
	}
	if err != nil {
		l.disconnect()
		return none, nil, err
	}
	return reply, data, nil
}

func (l *link) roundTrip(request []byte) (reply response, data []byte, err error) {
	broken := func(err error) error {
		if errors.Is(err, io.EOF) || errors.Is(err, io.ErrUnexpectedEOF) {
			err = errors.New("the server closed the connection")
		}
		return &ConnectError{l.options.Endpoint, err}
	}
	if _, err = l.conn.Write(request); err != nil {
		return reply, nil, broken(err)
	}
	line, err := l.replies.ReadBytes('\n')
	if err != nil {
		return reply, nil, broken(err)
	}
	shown := string(line[:min(len(line), 80)])
	if json.Unmarshal(line, &reply) != nil || reply.OK == nil {
		return reply, nil, &ProtocolError{fmt.Sprintf("the server's reply is not a response: %q", shown)}
	}
	if reply.ID == nil || *reply.ID != l.lastID {
		return reply, nil, &ProtocolError{fmt.Sprintf("the reply answers another request than %d: %q", l.lastID, shown)}
	}
	if reply.Binary != nil {
		var got bytes.Buffer
		if _, err = io.CopyN(&got, l.replies, *reply.Binary); err != nil {
			return reply, nil, broken(err)
		}
		data = got.Bytes()
	}
	return reply, data, nil
}
