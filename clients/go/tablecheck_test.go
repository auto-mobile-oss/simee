//go:build unix

package simee

import (
	"context"
	"encoding/json"
	"io"
	"os"
	"strings"
	"testing"
	"time"
)

// other is a server whose method table has hash, and which answers "up" to anything else.
func other(t *testing.T, hash any) *fakeServer {
	return serve(t, func(r request) answer {
		if r.Method == "identity" {
			identity := object{"version": "9.9.9", "build": "9.9.9+0", "directories": []object{{"name": "state", "path": "/s", "set_by": "default"}}}
			if hash != nil {
				identity["table_hash"] = hash
			}
			return answer{result: identity}
		}
		return answer{result: "up"}
	})
}

func warnings(t *testing.T, s *fakeServer, options Options) []string {
	t.Helper()
	var said []string
	options.Endpoint = s.path
	options.Warn = func(message string) { said = append(said, message) }
	c, err := Connect(t.Context(), options)
	must(t, err)
	defer c.Close()
	var got string
	must(t, c.Call(t.Context(), "tap", nil, &got))
	check(t, "answer", got, "up")
	return said
}

func TestAnotherMethodTableIsSaidOnce(t *testing.T) {
	if len(TableHash()) != 16 {
		t.Fatalf("got %q", TableHash())
	}
	s := other(t, "00000000000000a1")
	said := warnings(t, s, Options{})
	if len(said) != 1 || !strings.Contains(said[0], "simee 9.9.9, method table 00000000000000a1") || !strings.Contains(said[0], TableHash()) {
		t.Fatalf("got %q", said)
	}
	check(t, "a second client", len(warnings(t, s, Options{})), 0)
	check(t, "another table, with a directory named", len(warnings(t, other(t, "00000000000000a2"), Options{StateDir: "/s"})), 1)
	quiet := other(t, "00000000000000a3")
	check(t, "switched off", len(warnings(t, quiet, Options{SkipTableCheck: true})), 0)
	check(t, "questions", len(quiet.requests("identity")), 0)
}

func TestTheSameTableAndAServerThatSaysNoneGetNoWarning(t *testing.T) {
	for _, hash := range []any{TableHash(), nil, "", 7} {
		check(t, "warnings", len(warnings(t, other(t, hash), Options{})), 0)
	}
	for _, reply := range []answer{
		{fail: "unknown method `identity`; call `help`", detail: object{"code": "unknown_method"}},
		{line: "not JSON"},
		{line: `{"id": 99, "ok": true}`},
		{result: []int{1}},
	} {
		s := serve(t, func(r request) answer {
			if r.Method == "identity" {
				return reply
			}
			return answer{result: "up"}
		})
		check(t, "warnings", len(warnings(t, s, Options{})), 0)
	}
}

func TestAServerThatNeverAnswersTheQuestionHoldsNoCallUp(t *testing.T) {
	done := make(chan struct{})
	defer close(done)
	s := serve(t, func(r request) answer {
		if r.Method == "identity" {
			<-done
		}
		return answer{result: "up"}
	})
	before := tableCheckTimeout
	defer func() { tableCheckTimeout = before }()
	tableCheckTimeout = 50 * time.Millisecond
	check(t, "warnings", len(warnings(t, s, Options{})), 0)
	// A deadline nearer than the check's own.
	tableCheckTimeout = time.Hour
	ctx, cancel := context.WithTimeout(t.Context(), 2*time.Second)
	defer cancel()
	c, err := Connect(ctx, Options{Endpoint: s.path})
	must(t, err)
	defer c.Close()
	var got string
	must(t, c.Call(ctx, "tap", nil, &got))
	check(t, "answer", got, "up")
}

func TestTheWarningGoesToStderrByDefault(t *testing.T) {
	read, write, err := os.Pipe()
	must(t, err)
	stderr, stdout := os.Stderr, os.Stdout
	os.Stderr, os.Stdout = write, nil
	defer func() { os.Stderr, os.Stdout = stderr, stdout }()
	c, err := Connect(t.Context(), Options{Endpoint: other(t, "00000000000000b1").path})
	must(t, err)
	c.Close()
	write.Close()
	said, err := io.ReadAll(read)
	must(t, err)
	if !strings.HasPrefix(string(said), "simee: the simee server at ") {
		t.Fatalf("got %q", said)
	}
}

func TestAnUnknownStringStillDecodes(t *testing.T) {
	var got FarmStatusResult
	must(t, json.Unmarshal([]byte(`{"headroom": [{"verdict": "admit"}, {"verdict": "ponder"}]}`), &got))
	known, unknown := got.Headroom[0].Verdict, got.Headroom[1].Verdict
	check(t, "known", []bool{known == VerdictAdmit, known.IsKnown()}, []bool{true, true})
	check(t, "unknown", []any{string(unknown), unknown.IsKnown()}, []any{"ponder", false})
	var closed SessionCloseResult
	must(t, json.Unmarshal([]byte(`{"reset_reason": "device_gone"}`), &closed))
	check(t, "reason", *closed.ResetReason, ResetReasonDeviceGone)
}

func TestNullAndAbsentAreToldApartWhereTheyDiffer(t *testing.T) {
	var got []DevicesResultItem
	must(t, json.Unmarshal([]byte(`[{"lease": null}, {}, {"lease": {"owner": "alice"}}]`), &got))
	free, unread, held := got[0].Lease, got[1].Lease, got[2].Lease
	check(t, "free", []bool{free.Present, free.Value == nil}, []bool{true, true})
	check(t, "unread", []bool{unread.Present, unread.Value == nil}, []bool{false, true})
	check(t, "held", held.Value.Owner, "alice")
	for want, item := range map[string]Nullable[Lease]{`{"lease":null}`: free, `{}`: unread} {
		text, err := json.Marshal(struct {
			Lease Nullable[Lease] `json:"lease,omitzero"`
		}{item})
		must(t, err)
		check(t, "written", string(text), want)
	}
}
