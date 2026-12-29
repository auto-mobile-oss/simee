//go:build !darwin && !linux

package simee

import (
	"context"
	"errors"
)

// lock is never reached: hostTarget refuses these hosts first.
func lock(context.Context, string) (func(), error) { return nil, errors.ErrUnsupported }
