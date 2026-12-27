package simee

import (
	"encoding/json"
	"fmt"
	"slices"
	"strings"
	"time"
)

// APIError is a call the server answered with `ok: false`: its message and its `error_detail`
// (docs/api.md "Typed errors").
type APIError struct {
	Message string
	// Code is a stable code (`device_lost`); ErrorCodes lists them.
	Code string
	// Class is what kind of failure it is: `request`, `ownership`, `capacity`, `device`, ...
	Class string
	// Retryable says whether the same call can succeed later, after RetryAfter when the server said
	// how long (else 0).
	Retryable  bool
	RetryAfter time.Duration
	// SameDevice says whether a retry belongs on the same device (false: another one, or a replacement).
	SameDevice bool
}

func (e *APIError) Error() string { return e.Message }

// Leased says whether another client's lease on the device refused the call.
func (e *APIError) Leased() bool {
	return e.Code == "device_owned_by_other" || e.Code == "device_observer_read_only"
}

// ConnectError is no server at the endpoint, or a connection that broke.
type ConnectError struct {
	Endpoint string
	Err      error
}

func (e *ConnectError) Error() string {
	return fmt.Sprintf("simee server at %s: %v", e.Endpoint, e.Err)
}

func (e *ConnectError) Unwrap() error { return e.Err }

// ProtocolError is a reply that is not an answer to the request.
type ProtocolError struct{ Message string }

func (e *ProtocolError) Error() string { return e.Message }

// ErrorCode is one code's row in the server's table.
type ErrorCode struct {
	Code, Class string
	Retryable   bool
}

type errorDetail struct {
	Code         string `json:"code"`
	Class        string `json:"class"`
	Retryable    bool   `json:"retryable"`
	RetryAfterMs int64  `json:"retry_after_ms"`
	SameDevice   *bool  `json:"same_device"`
}

// apiError reads a failed response. A server from before `error_detail` names a code only at the
// start of its message.
func apiError(message string, raw json.RawMessage) *APIError {
	var d errorDetail
	if json.Unmarshal(raw, &d) != nil || d.Code == "" {
		code, _, _ := strings.Cut(message, ":")
		if i := slices.IndexFunc(ErrorCodes, func(row ErrorCode) bool { return row.Code == code }); i >= 0 {
			d = errorDetail{Code: code, Class: ErrorCodes[i].Class, Retryable: ErrorCodes[i].Retryable}
		}
	}
	return &APIError{
		Message:    message,
		Code:       d.Code,
		Class:      d.Class,
		Retryable:  d.Retryable,
		RetryAfter: time.Duration(d.RetryAfterMs) * time.Millisecond,
		SameDevice: d.SameDevice == nil || *d.SameDevice,
	}
}
