package simee

import (
	"cmp"
	"context"
	"encoding/json"
	"errors"
	"iter"
	"time"
)

// Session is a broker session: a device and the lease on it. Its calls go to the client that opened
// it, with the session's device and owner filled in where a call names none:
//
//	session.Tap(ctx, simee.TapParams{X: simee.Ptr(600.0), Y: simee.Ptr(1300.0)})
//
// Calls that carry the owner also keep the session: it is released 2 minutes after the last of them
// ends, however long one runs.
type Session struct {
	*Client
	ID     string
	Device string
	Owner  string
	// Opened is the whole answer of `session_open`.
	Opened SessionOpenResult
}

// OpenSession opens a broker session (`session_open`). requirements is that method's
// (`{"platform": "android"}`). Close the session when done.
func (c *Client) OpenSession(ctx context.Context, requirements map[string]any) (*Session, error) {
	var opened SessionOpenResult
	if err := c.do(ctx, "session_open", map[string]any{"requirements": requirements}, nil, false, &opened); err != nil {
		return nil, err
	}
	// Owner may be a name the client gave the session; the lease's is what its calls carry.
	owner := cmp.Or(opened.Lease.Owner, opened.Owner)
	if owner == "" {
		owner = "session:" + opened.Session
	}
	on := &Client{link: c.link, device: opened.Device, owner: owner}
	return &Session{Client: on, ID: opened.Session, Device: opened.Device, Owner: owner, Opened: opened}, nil
}

// Close releases the session (`session_close`) and stops its heartbeat; the client stays open. A
// session the server already ended is no error.
func (s *Session) Close(ctx context.Context) error {
	defer s.stopHeartbeat(s.ID)
	err := s.do(ctx, "session_close", map[string]any{"session": s.ID}, nil, false, nil)
	if failed := (*APIError)(nil); errors.As(err, &failed) {
		return nil
	}
	return err
}

// noteSession starts and stops heartbeats as sessions open and close.
func (l *link) noteSession(method string, params map[string]any, result json.RawMessage) {
	switch method {
	case "session_open":
		var opened struct{ Session string }
		if json.Unmarshal(result, &opened) != nil || opened.Session == "" {
			return
		}
		ctx, stop := context.WithCancel(context.Background())
		l.beatsLock.Lock()
		l.beats[opened.Session] = stop
		l.beatsLock.Unlock()
		go heartbeat(ctx, Options{Endpoint: l.options.Endpoint, Heartbeat: l.options.Heartbeat}, opened.Session)
	case "session_close":
		if session, ok := params["session"].(string); ok {
			l.stopHeartbeat(session)
		}
	}
}

func (l *link) stopHeartbeat(session string) {
	l.beatsLock.Lock()
	defer l.beatsLock.Unlock()
	if stop := l.beats[session]; stop != nil {
		stop()
		delete(l.beats, session)
	}
}

func (l *link) stopHeartbeats() {
	l.beatsLock.Lock()
	defer l.beatsLock.Unlock()
	for session, stop := range l.beats {
		stop()
		delete(l.beats, session)
	}
}

// heartbeat sends the session's heartbeat until ctx is done or the session ends. It has a connection
// of its own: the client's is busy for as long as a call runs.
func heartbeat(ctx context.Context, options Options, session string) {
	own := &Client{link: &link{options: options, busy: make(chan struct{}, 1), tableChecked: true}}
	defer own.Close()
	every := time.NewTicker(options.Heartbeat)
	defer every.Stop()
	for {
		select {
		case <-ctx.Done():
			return
		case <-every.C:
		}
		beat, cancel := context.WithTimeout(ctx, max(options.Heartbeat, 5*time.Second))
		err := own.do(beat, "session_heartbeat", map[string]any{"session": session}, nil, false, nil)
		cancel()
		// Any other failure may be a server starting again: the next one reconnects.
		if failed := (*APIError)(nil); errors.As(err, &failed) && failed.Code == "session_ended" {
			return
		}
	}
}

// follow polls a feed: a method that takes a `cursor` and answers with the next one. The first answer
// says where the feed stands; each later one holds what came since. It ends when the server says the
// feed `ended`, on an error (the last pair), or when the loop is left. It has a connection of its own,
// so the client's other calls go on meanwhile.
func follow[R any](ctx context.Context, c *Client, method string, params any, extra map[string]any) iter.Seq2[R, error] {
	return func(yield func(R, error) bool) {
		var none R
		full, err := c.params(params, extra, true)
		if err != nil {
			yield(none, err)
			return
		}
		if full["wait_ms"] == nil {
			full["wait_ms"] = 30_000
		}
		own, err := Connect(ctx, Options{Endpoint: c.options.Endpoint, SkipTableCheck: true})
		if err != nil {
			yield(none, err)
			return
		}
		defer own.Close()
		last, _ := full["cursor"].(string)
		for first := true; ; first = false {
			var at struct {
				Cursor string
				Ended  bool
			}
			var answer R
			raw, _, err := own.exchange(ctx, method, full, false)
			if err == nil {
				err = errors.Join(decode(method, raw, &at), decode(method, raw, &answer))
			}
			if err != nil {
				yield(none, err)
				return
			}
			// An unmoved cursor: nothing came in wait_ms.
			if (first || at.Ended || at.Cursor != last) && !yield(answer, nil) {
				return
			}
			if at.Ended {
				return
			}
			if last = at.Cursor; last != "" {
				full["cursor"] = last
			}
		}
	}
}
