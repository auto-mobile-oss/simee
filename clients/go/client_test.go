//go:build unix

package simee

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"net"
	"os"
	"path/filepath"
	"reflect"
	"runtime"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"
)

type object = map[string]any

type request struct {
	ID     float64 `json:"id"`
	Method string  `json:"method"`
	Params object  `json:"params"`
	Binary bool    `json:"binary"`
}

// answer is one reply of the fake server: a result, an error, or a line of its own.
type answer struct {
	result any
	fail   string
	detail object
	data   []byte
	line   string
}

// fakeServer is a unix socket that speaks the JSON-lines protocol.
type fakeServer struct {
	path string
	lock sync.Mutex
	seen []request
	// Connections made, each still open or not.
	conns []net.Conn
}

func serve(t *testing.T, handler func(request) answer) *fakeServer {
	t.Helper()
	dir, err := os.MkdirTemp("", "simee-go") // t.TempDir's path is too long for a socket on macOS.
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.RemoveAll(dir) })
	s := &fakeServer{path: filepath.Join(dir, "s.sock")}
	listener, err := net.Listen("unix", s.path)
	if err != nil {
		t.Fatal(err)
	}
	listener.(*net.UnixListener).SetUnlinkOnClose(false)
	t.Cleanup(func() { listener.Close() })
	go func() {
		for {
			conn, err := listener.Accept()
			if err != nil {
				return
			}
			s.lock.Lock()
			s.conns = append(s.conns, conn)
			s.lock.Unlock()
			go s.talk(conn, handler)
		}
	}()
	return s
}

func (s *fakeServer) talk(conn net.Conn, handler func(request) answer) {
	defer conn.Close()
	lines := bufio.NewScanner(conn)
	for lines.Scan() {
		var r request
		if json.Unmarshal(lines.Bytes(), &r) != nil {
			return
		}
		s.lock.Lock()
		s.seen = append(s.seen, r)
		s.lock.Unlock()
		a := handler(r)
		reply := object{"id": r.ID, "ok": a.fail == "", "result": a.result}
		if a.fail != "" {
			reply["error"] = a.fail
			if a.detail != nil {
				reply["error_detail"] = a.detail
			}
		}
		if a.data != nil {
			reply["binary"] = len(a.data)
		}
		line, _ := json.Marshal(reply)
		if a.line != "" {
			line = []byte(a.line)
		}
		conn.Write(append(append(line, '\n'), a.data...))
	}
}

func (s *fakeServer) requests(method string) []request {
	s.lock.Lock()
	defer s.lock.Unlock()
	return slices.DeleteFunc(slices.Clone(s.seen), func(r request) bool { return method != "" && r.Method != method })
}

func connect(t *testing.T, s *fakeServer) *Client {
	t.Helper()
	c, err := Connect(t.Context(), Options{Endpoint: s.path, Heartbeat: 5 * time.Millisecond, SkipTableCheck: true})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { c.Close() })
	return c
}

func check(t *testing.T, what string, got, want any) {
	t.Helper()
	if !reflect.DeepEqual(got, want) {
		t.Errorf("%s: got %v, want %v", what, got, want)
	}
}

func must(t *testing.T, err error) {
	t.Helper()
	if err != nil {
		t.Fatal(err)
	}
}

var opened = object{"session": "s1", "device": "emulator-5554", "owner": "ci", "lease": object{"owner": "session:s1"}}

func ok(request) answer { return answer{} }

// sessions answers a session's own methods and leaves the rest to handler.
func sessions(handler func(request) answer) func(request) answer {
	return func(r request) answer {
		if r.Method == "session_open" {
			return answer{result: opened}
		}
		return handler(r)
	}
}

func TestATypedCallSendsTheMethodAndLeavesOutUnsetParameters(t *testing.T) {
	s := serve(t, ok)
	c := connect(t, s)
	_, err := c.Tap(t.Context(), TapParams{Device: "booted", X: Ptr(600.0), Y: Ptr(1300.0), Extra: object{"owner": "alice"}})
	must(t, err)
	r := s.requests("")[0]
	check(t, "method", r.Method, "tap")
	check(t, "params", r.Params, object{"device": "booted", "x": 600.0, "y": 1300.0, "owner": "alice"})
}

func TestOneConnectionCarriesManyCallsWithIncreasingIDs(t *testing.T) {
	s := serve(t, func(r request) answer { return answer{result: r.ID} })
	c := connect(t, s)
	for want := 1.0; want <= 3; want++ {
		var got float64
		must(t, c.Call(t.Context(), "brand_new_method", object{"a": 1}, &got))
		check(t, "id", got, want)
	}
	check(t, "connections", len(s.conns), 1)
}

func TestAnErrorCarriesWhatTheServerSaidAboutARetry(t *testing.T) {
	detail := object{"code": "device_cap", "class": "capacity", "retryable": true, "retry_after_ms": 30000, "same_device": false}
	for _, c := range []struct {
		answer answer
		want   APIError
	}{
		{answer{fail: "every device is held", detail: detail}, APIError{Code: "device_cap", Class: "capacity", Retryable: true, RetryAfter: 30 * time.Second}},
		// A server from before `error_detail`: the message's code, looked up in the table.
		{answer{fail: "device_lost: x exited"}, APIError{Code: "device_lost", Class: "device", Retryable: true, SameDevice: true}},
		{answer{fail: "something else: entirely"}, APIError{SameDevice: true}},
	} {
		s := serve(t, func(request) answer { return c.answer })
		err := connect(t, s).Call(t.Context(), "identity", nil, nil)
		var got *APIError
		if !errors.As(err, &got) {
			t.Fatalf("%v is no APIError", err)
		}
		c.want.Message = c.answer.fail
		check(t, "error", *got, c.want)
	}
	// A device that a canceled call's undo shuts down is nobody's lease: the same call works in a moment.
	undoing := object{"code": "device_undoing", "class": "device", "retryable": true, "retry_after_ms": 2000, "same_device": true}
	for _, a := range []answer{{fail: "device_undoing: x is being shut down", detail: undoing}, {fail: "device_undoing: x"}} {
		s := serve(t, func(request) answer { return a })
		var got *APIError
		if err := connect(t, s).Call(t.Context(), "boot", nil, nil); !errors.As(err, &got) {
			t.Fatalf("%v is no APIError", err)
		}
		check(t, "class", got.Class, "device")
		check(t, "leased, retryable, same device", []bool{got.Leased(), got.Retryable, got.SameDevice}, []bool{false, true, true})
		if a.detail != nil {
			check(t, "retry after", got.RetryAfter, 2*time.Second)
		}
	}
	if !(&APIError{Code: "device_owned_by_other"}).Leased() || (&APIError{Code: "device_lost"}).Leased() {
		t.Error("only a lease's codes are Leased")
	}
}

func TestAMissingServerIsAConnectErrorNamingTheEndpoint(t *testing.T) {
	_, err := Connect(t.Context(), Options{Endpoint: "/nonexistent/simee.sock"})
	var got *ConnectError
	if !errors.As(err, &got) || !strings.Contains(err.Error(), "/nonexistent/simee.sock") {
		t.Fatalf("got %v", err)
	}
}

func TestAReplyThatIsNotTheAnswerIsAProtocolError(t *testing.T) {
	for _, line := range []string{`{"id": 99, "ok": true}`, `{"id": 1}`, `nope`} {
		s := serve(t, func(request) answer { return answer{line: line} })
		var got *ProtocolError
		if err := connect(t, s).Call(t.Context(), "identity", nil, nil); !errors.As(err, &got) {
			t.Errorf("%s: got %v", line, err)
		}
	}
}

func TestABinaryReplyIsReadToItsLength(t *testing.T) {
	png := bytes.Repeat([]byte("\x89PNG\n"), 40_000) // Holds newlines and is longer than one read.
	s := serve(t, func(r request) answer {
		if r.Binary {
			return answer{result: object{"width": 2}, data: png}
		}
		return answer{result: "next"}
	})
	c := connect(t, s)
	var shot struct{ Width int }
	data, err := c.CallBinary(t.Context(), "screenshot", object{"device": "booted"}, &shot)
	must(t, err)
	check(t, "bytes", bytes.Equal(data, png), true)
	check(t, "width", shot.Width, 2)
	var next string
	must(t, c.Call(t.Context(), "identity", nil, &next))
	check(t, "the reply after the bytes", next, "next")
}

func TestABrokenConnectionFailsTheCallAndTheNextOneReconnects(t *testing.T) {
	s := serve(t, ok)
	c := connect(t, s)
	must(t, c.Call(t.Context(), "identity", nil, nil))
	s.lock.Lock()
	s.conns[0].Close()
	s.lock.Unlock()
	var got *ConnectError
	if err := c.Call(t.Context(), "identity", nil, nil); !errors.As(err, &got) {
		t.Fatalf("got %v", err)
	}
	must(t, c.Call(t.Context(), "identity", nil, nil))
}

func TestACanceledCallReturnsAndTheNextOneIsAnswered(t *testing.T) {
	release := make(chan struct{})
	s := serve(t, func(r request) answer {
		if r.Method == "boot" {
			<-release
		}
		return answer{result: r.Method}
	})
	defer close(release)
	c := connect(t, s)
	ctx, cancel := context.WithTimeout(t.Context(), 20*time.Millisecond)
	defer cancel()
	if err := c.Call(ctx, "boot", nil, nil); !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("got %v", err)
	}
	var got string
	must(t, c.Call(t.Context(), "identity", nil, &got))
	check(t, "answer", got, "identity")
}

func TestAScriptOpensASessionTapsObservesAndFollowsAFeed(t *testing.T) {
	cursors := object{"": "a", "a": "b", "b": "b"}
	polls := 0
	s := serve(t, sessions(func(r request) answer {
		switch r.Method {
		case "observe":
			return answer{result: object{"elements": []object{{"text": "OK"}}}}
		case "logs_watch":
			if polls++; polls == 4 {
				return answer{result: object{"cursor": "b", "lines": []string{}, "ended": true}}
			}
			at, _ := r.Params["cursor"].(string)
			return answer{result: object{"cursor": cursors[at], "lines": []string{"after " + at}}}
		}
		return answer{}
	}))
	c, err := Connect(t.Context(), Options{Endpoint: s.path})
	must(t, err)
	defer c.Close()
	session, err := c.OpenSession(t.Context(), object{"platform": "android"})
	must(t, err)
	_, err = session.Tap(t.Context(), TapParams{X: Ptr(10.0), Y: Ptr(20.0)})
	must(t, err)
	var seen struct{ Elements []struct{ Text string } }
	must(t, session.Call(t.Context(), "observe", nil, &seen))
	check(t, "text", seen.Elements[0].Text, "OK")
	var lines []string
	for news, err := range session.FollowLogsWatch(t.Context(), LogsWatchParams{}) {
		must(t, err)
		must(t, session.Call(t.Context(), "tap", object{"x": 1, "y": 2}, nil)) // The client is free while the feed waits.
		lines = append(lines, news.Lines...)
	}
	must(t, session.Close(t.Context()))

	// The third poll's cursor didn't move: nothing came.
	check(t, "lines", lines, []string{"after ", "after a"})
	mine := object{"device": "emulator-5554", "owner": "session:s1"}
	check(t, "open", s.requests("session_open")[0].Params, object{"requirements": object{"platform": "android"}})
	check(t, "tap", s.requests("tap")[0].Params, object{"device": "emulator-5554", "owner": "session:s1", "x": 10.0, "y": 20.0})
	check(t, "observe", s.requests("observe")[0].Params, mine)
	check(t, "watch", s.requests("logs_watch")[0].Params, object{"device": "emulator-5554", "owner": "session:s1", "wait_ms": 30000.0})
	check(t, "close", s.requests("session_close")[0].Params, object{"session": "s1"})
	check(t, "connections", len(s.conns), 2)
}

func TestLeavingAFeedsLoopEndsItAndAnErrorIsItsLastPair(t *testing.T) {
	s := serve(t, func(r request) answer {
		if r.Params["cursor"] == "b" {
			return answer{fail: "device_lost: x"}
		}
		return answer{result: object{"cursor": map[any]string{nil: "a", "a": "b"}[r.Params["cursor"]], "lines": []string{}}}
	})
	c := connect(t, s)
	for _, err := range c.FollowLogsWatch(t.Context(), LogsWatchParams{Device: "d"}) {
		must(t, err)
		break
	}
	check(t, "polls after a break", len(s.requests("logs_watch")), 1)
	var failed []bool
	for _, err := range c.FollowLogsWatch(t.Context(), LogsWatchParams{Device: "d"}) {
		failed = append(failed, err != nil)
	}
	check(t, "errors", failed, []bool{false, false, true})
}

func waitForBeats(t *testing.T, s *fakeServer, count int) {
	t.Helper()
	for deadline := time.Now().Add(10 * time.Second); len(s.requests("session_heartbeat")) < count; {
		if time.Now().After(deadline) {
			t.Fatal("no heartbeat came")
		}
		time.Sleep(2 * time.Millisecond)
	}
}

func quiet(t *testing.T, s *fakeServer) {
	t.Helper()
	time.Sleep(50 * time.Millisecond) // One on its way arrives.
	sent := len(s.requests("session_heartbeat"))
	time.Sleep(100 * time.Millisecond)
	check(t, "heartbeats after the end", len(s.requests("session_heartbeat")), sent)
}

func TestASessionIsHeartbeatedUntilItIsClosedEvenDuringACall(t *testing.T) {
	release := make(chan struct{})
	s := serve(t, sessions(func(r request) answer {
		if r.Method == "plan_run" {
			<-release
		}
		return answer{}
	}))
	session, err := connect(t, s).OpenSession(t.Context(), object{"platform": "android"})
	must(t, err)
	done := make(chan error)
	go func() { done <- session.Call(context.Background(), "plan_run", nil, nil) }()
	waitForBeats(t, s, 3)
	select {
	case <-done:
		t.Fatal("the call ended before it was released")
	default:
	}
	close(release)
	must(t, <-done)
	must(t, session.Close(t.Context()))
	quiet(t, s)
	check(t, "heartbeat", s.requests("session_heartbeat")[0].Params, object{"session": "s1"})
}

func TestClosingOrForgettingTheClientStopsItsHeartbeats(t *testing.T) {
	for _, forget := range []bool{false, true} {
		s := serve(t, sessions(ok))
		func() {
			c, err := Connect(t.Context(), Options{Endpoint: s.path, Heartbeat: 5 * time.Millisecond})
			must(t, err)
			_, err = c.SessionOpen(t.Context(), SessionOpenParams{Requirements: object{"platform": "android"}})
			must(t, err)
			waitForBeats(t, s, 2)
			if !forget {
				must(t, c.Close())
			}
		}()
		if forget {
			runtime.GC()
		}
		quiet(t, s)
	}
}

func TestHeartbeatsGoOnAfterAFailureAndStopWhenTheSessionEnded(t *testing.T) {
	beats := 0
	s := serve(t, sessions(func(r request) answer {
		if beats++; beats == 1 {
			return answer{fail: "no server yet"}
		}
		return answer{fail: "session_ended: session `s1` was released (idle_timeout)"}
	}))
	_, err := connect(t, s).OpenSession(t.Context(), object{"platform": "android"})
	must(t, err)
	waitForBeats(t, s, 2)
	quiet(t, s)
	check(t, "heartbeats", len(s.requests("session_heartbeat")), 2)
}

func TestOneShotIsRefused(t *testing.T) {
	s := serve(t, ok)
	err := connect(t, s).Call(t.Context(), "session_open", object{"requirements": object{}, "one_shot": true, "idle_s": 600}, nil)
	if err == nil || !strings.Contains(err.Error(), "one-shot CLI") {
		t.Fatalf("got %v", err)
	}
	check(t, "requests", len(s.requests("")), 0)
}

func TestStartHasTheCLIStartAServerOnlyWhenNoneAnswers(t *testing.T) {
	s := serve(t, ok)
	must(t, os.Rename(s.path, s.path+".later")) // Nothing at the path until `simee` ran.
	dir := filepath.Dir(s.path)
	stub := filepath.Join(dir, "simee")
	script := "#!/bin/sh\n[ \"$1\" = --version ] && echo simee 0.5.1 && exit\necho \"$*|$SIMEE_REQUIRE_SERVER|$SIMEE_SOCKET\" >> " + dir + "/ran\nmv \"$SIMEE_SOCKET.later\" \"$SIMEE_SOCKET\"\n"
	must(t, os.WriteFile(stub, []byte(script), 0o755))
	for range 2 { // The second client finds the server.
		c, err := Connect(t.Context(), Options{Endpoint: s.path, Start: stub})
		must(t, err)
		must(t, c.Call(t.Context(), "identity", nil, nil))
		must(t, c.Close())
	}
	ran, err := os.ReadFile(filepath.Join(dir, "ran"))
	must(t, err)
	check(t, "runs", string(ran), "--autostart form-factors|1|"+s.path+"\n")

	must(t, os.WriteFile(stub, []byte("#!/bin/sh\n[ \"$1\" = --version ] && echo simee 0.5.1 && exit\necho see serve.log >&2\nexit 1\n"), 0o755))
	_, err = Connect(t.Context(), Options{Endpoint: dir + "/none.sock", Start: stub})
	if err == nil || !strings.Contains(err.Error(), "starting one failed: exit status 1: see serve.log") {
		t.Fatalf("got %v", err)
	}
}

func TestTheDefaultEndpointFollowsTheServer(t *testing.T) {
	long := "/" + strings.Repeat("d", 120)
	for _, c := range []struct{ socket, state, want string }{
		{"/x/y.sock", "/state/a", "/x/y.sock"},
		{"", "", "/t/simee.sock"},
		{"", "/state/a", "/state/a/simee.sock"}, // #4204: a state directory has a socket of its own.
		{"", "relative", "/t/simee.sock"},
	} {
		t.Setenv("SIMEE_SOCKET", c.socket)
		t.Setenv("SIMEE_STATE_DIR", c.state)
		t.Setenv("TMPDIR", "/t")
		got, err := DefaultEndpoint()
		must(t, err)
		check(t, "endpoint", got, c.want)
	}
	t.Setenv("SIMEE_STATE_DIR", long)
	got, err := DefaultEndpoint()
	must(t, err)
	if !strings.HasPrefix(got, "/tmp/simee-") || len(got) > 32 {
		t.Errorf("got %s", got)
	}
}

func TestEveryMethodInTheCheckedInTableHasAMethodAndTheErrorCodesAreItsOwn(t *testing.T) {
	text, err := os.ReadFile("../methods.json")
	must(t, err)
	var table struct {
		Methods []struct{ Name string }
		Errors  []ErrorCode
	}
	must(t, json.Unmarshal(text, &table))
	check(t, "codes", ErrorCodes, table.Errors)
	// Which letters are capitals (`OpenURL`) is the generator's own test.
	client, has := reflect.TypeFor[*Client](), map[string]bool{}
	for i := range client.NumMethod() {
		has[strings.ToLower(client.Method(i).Name)] = true
	}
	for _, m := range table.Methods {
		if !has[strings.ReplaceAll(m.Name, "_", "")] {
			t.Errorf("no method of Client for %s", m.Name)
		}
	}
}
