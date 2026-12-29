package schema

import (
	"errors"
	"strings"
	"testing"
)

func TestEveryMethodHasAnExampleThatFitsItsSchema(t *testing.T) {
	names := Methods()
	if len(names) < 300 {
		t.Fatalf("only %d methods", len(names))
	}
	for _, name := range names {
		if err := Check(name, Example(name)); err != nil {
			t.Errorf("%v (the example is made by crates/sim-mcp/src/client_examples.rs)", err)
		}
	}
}

func TestAReplyThatDoesntFitSaysWhere(t *testing.T) {
	good := `{"position": 1, "pid": 2, "method": "boot", "subject": "s", "devices": [], "state": "waiting", "waited_s": 0.5}`
	farm := func(queue string) string {
		return `{"ceiling": null, "limits": [], "running": 0, "devices": [], "queue": [` + queue + `], "headroom": [], "dir": null, "recordings": null, "sleep_hold": null, "new": 1}`
	}
	if err := Check("farm_status", []byte(farm(good))); err != nil {
		t.Errorf("a key it doesn't know: %v", err)
	}
	for _, method := range []string{"touch", "kill", "write", "button", "clipboard_set"} {
		for _, reply := range []string{`null`, `{"unparked": true}`, `{"unparked": true, "warning": "the clock wasn't stepped"}`} {
			if err := Check(method, []byte(reply)); err != nil {
				t.Errorf("a call that may have unparked its device: %v", err)
			}
		}
	}
	for _, c := range []struct{ method, reply, says string }{
		{"farm_status", farm(good + "," + strings.Replace(good, `"pid": 2`, `"pid": 2.0`, 1)), "$.queue[1].pid is 2.0, not integer"},
		{"farm_status", farm(strings.Replace(good, "waiting", "asleep", 1)), `$.queue[0].state is "asleep", not one of ["waiting","booting"]`},
		{"farm_status", `{}`, "$ has no `ceiling`"},
		{"session_heartbeat", `{"session": 1}`, "$.session is 1, not string"},
		{"devices", `[{"udid": null}]`, "$[0] has no `name`"},
		{"touch", `true`, "$ is true, not null"},
		{"touch", `{"warning": "w"}`, "$ has no `unparked`"},
		{"farm_status", farm(strings.Replace(good, `"pid": 2`, `"pid": 9223372036854775808`, 1)), "$.queue[0].pid is 9223372036854775808, not integer"},
		{"logs", `{"lines": 1}`, "$ is none of 3 shapes ("},
	} {
		var got *Mismatch
		if err := Check(c.method, []byte(c.reply)); !errors.As(err, &got) || got.Method != c.method || !strings.Contains(err.Error(), c.says) {
			t.Errorf("%s: got %v, want %s", c.method, err, c.says)
		}
	}
	for _, reply := range []string{"", "nope", "null null"} {
		if Check("touch", []byte(reply)) == nil {
			t.Errorf("%q is one JSON value", reply)
		}
	}
	if Check("nope", []byte("null")) == nil || Example("nope") != nil || Output("nope") != nil {
		t.Error("`nope` is a method")
	}
}
