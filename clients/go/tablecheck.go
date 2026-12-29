package simee

import (
	"bufio"
	"context"
	"encoding/json"
	"fmt"
	"os"
	"sync"
	"time"
)

// TableHash is the hash of the method table this client was generated from, as the server's `identity` says its
// own (IdentityResult.TableHash).
func TableHash() string {
	var sum uint64
	for _, hash := range methodHashes {
		sum += hash
	}
	return fmt.Sprintf("%016x", sum)
}

// The other tables a warning was given for, by hash.
var otherTables sync.Map

// The longest checkTable waits for the answer.
var tableCheckTimeout = 2 * time.Second

// checkTable compares the server's method table with this client's. Whatever goes wrong is left to the call
// that connected, and so is most of its time: a server that never answers takes half of it at most.
func (l *link) checkTable(ctx context.Context) error {
	l.tableChecked = true
	wait := tableCheckTimeout
	if deadline, ok := ctx.Deadline(); ok {
		wait = min(wait, time.Until(deadline)/2)
	}
	asking, cancel := context.WithTimeout(ctx, wait)
	defer cancel()
	reply, _, err := l.send(asking, "identity", map[string]any{}, false)
	if ctx.Err() != nil {
		return ctx.Err()
	}
	if err != nil {
		// What that connection still holds is unknown: the call gets a new one.
		l.disconnect()
		conn, err := dial(ctx, l.options.Endpoint)
		if err != nil {
			return &ConnectError{l.options.Endpoint, err}
		}
		l.conn, l.replies = conn, bufio.NewReaderSize(conn, 1<<16)
		return nil
	}
	l.compareTable(reply.Result)
	return nil
}

// compareTable warns when identity names another method table. A server from before `table_hash` has nothing to
// compare, so there is no warning.
func (l *link) compareTable(identity json.RawMessage) {
	var server struct {
		Version   string
		TableHash string `json:"table_hash"`
	}
	ours := TableHash()
	if json.Unmarshal(identity, &server) != nil || server.TableHash == "" || server.TableHash == ours {
		return
	}
	if _, before := otherTables.LoadOrStore(server.TableHash, true); before {
		return
	}
	message := fmt.Sprintf("the simee server at %s (simee %s, method table %s) has other methods, parameters or results than this "+
		"client (made for simee %s, method table %s): use the client of the server's release. Options.SkipTableCheck turns this check off",
		l.options.Endpoint, server.Version, server.TableHash, Version, ours)
	if l.options.Warn != nil {
		l.options.Warn(message)
		return
	}
	fmt.Fprintln(os.Stderr, "simee: "+message)
}
