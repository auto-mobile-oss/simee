//go:build darwin || linux

package simee

import (
	"context"
	"errors"
	"os"
	"syscall"
	"time"
)

// lock takes the exclusive flock(2) on file, which install.sh and the Python client take too, and
// returns what frees it. The file stays: deleting it would let two installs in.
func lock(ctx context.Context, file string) (func(), error) {
	held, err := os.OpenFile(file, os.O_RDWR|os.O_CREATE|syscall.O_NOFOLLOW, 0o644)
	if err != nil {
		return nil, err
	}
	for {
		err := syscall.Flock(int(held.Fd()), syscall.LOCK_EX|syscall.LOCK_NB)
		if err == nil {
			return func() { held.Close() }, nil
		}
		if !errors.Is(err, syscall.EWOULDBLOCK) && !errors.Is(err, syscall.EINTR) {
			held.Close()
			return nil, &os.PathError{Op: "flock", Path: file, Err: err}
		}
		select {
		case <-ctx.Done():
			held.Close()
			return nil, ctx.Err()
		case <-time.After(50 * time.Millisecond):
		}
	}
}
