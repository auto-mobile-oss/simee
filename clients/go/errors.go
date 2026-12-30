package simee

import (
	"cmp"
	"encoding/json"
	"fmt"
	"maps"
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

// Leased says whether another client's lease on the device refused the call. Not `device_undoing`: nobody
// holds that device, and the same call works after RetryAfter.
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

// NotInstalledError is no simee that runs: none anywhere Find looks, or the one at Path, which the
// caller named, doesn't run (Err).
type NotInstalledError struct {
	Path string
	Err  error
}

func (e *NotInstalledError) Error() string {
	if e.Path != "" {
		return fmt.Sprintf("no simee runs at %s: %v", e.Path, e.Err)
	}
	return "simee is not installed: none runs in InstallDir, SIMEE_INSTALL_DIR, PATH or ~/.simee/bin (Options.Install or simee.Install installs it)"
}

func (e *NotInstalledError) Unwrap() error { return e.Err }

// UnsupportedHostError is a host Install has no build for.
type UnsupportedHostError struct{ Host string }

func (e *UnsupportedHostError) Error() string {
	return fmt.Sprintf("simee can't be installed on %s: there are builds for %s", e.Host, strings.Join(e.Supported(), ", "))
}

// Supported are the hosts Install works on (`linux/arm64`).
func (e *UnsupportedHostError) Supported() []string { return slices.Sorted(maps.Keys(targets)) }

// ChecksumMismatchError is an archive that isn't what its .sha256 says (Want is empty when that
// holds no SHA-256). Nothing was installed; a file that was in the download directory before is
// still there.
type ChecksumMismatchError struct{ File, Want, Got string }

func (e *ChecksumMismatchError) Error() string {
	if e.Want == "" {
		return e.File + ".sha256 holds no SHA-256, so nothing was installed"
	}
	return fmt.Sprintf("%s has the SHA-256 %s, but its .sha256 says %s, so nothing was installed: it is damaged or was altered", e.File, e.Got, e.Want)
}

// DownloadFailedError is a file of the release that couldn't be downloaded.
type DownloadFailedError struct {
	URL string
	// Retryable says whether the same download can succeed later: not for a release that isn't there
	// or a URL that is refused.
	Retryable bool
	Err       error
}

func (e *DownloadFailedError) Error() string {
	return fmt.Sprintf("couldn't download %s: %v", e.URL, e.Err)
}

func (e *DownloadFailedError) Unwrap() error { return e.Err }

// InstallError is an install that failed for a reason with no type of its own: an archive that
// isn't safe to unpack or holds no simee that runs, or a directory that can't be written.
type InstallError struct{ Err error }

func (e *InstallError) Error() string { return "simee was not installed: " + e.Err.Error() }

func (e *InstallError) Unwrap() error { return e.Err }

// OtherVersionInstalledError is a simee in Dir of another version than Wanted, or one Install found
// there that doesn't run (Version is empty and Err says why).
type OtherVersionInstalledError struct {
	Dir, Version, Wanted string
	Err                  error
}

func (e *OtherVersionInstalledError) Error() string {
	has := "simee " + e.Version
	if e.Version == "" {
		has = fmt.Sprintf("a simee that doesn't run (%v)", e.Err)
	}
	return fmt.Sprintf("%s has %s, not %s (with Options.Replace an install replaces the one in its directory)", e.Dir, has, e.Wanted)
}

func (e *OtherVersionInstalledError) Unwrap() error { return e.Err }

// SimeeTooOldError is a simee, or a server that was running already, that doesn't know the options
// used.
type SimeeTooOldError struct {
	// Simee is the executable's path or the server's address; Version is empty when it didn't say.
	Simee, Version string
	Options        []string
	Err            error
}

func (e *SimeeTooOldError) Error() string {
	return fmt.Sprintf("%s (version %s) is too old for %s: %v", e.Simee, cmp.Or(e.Version, "unknown"), strings.Join(e.Options, ", "), e.Err)
}

func (e *SimeeTooOldError) Unwrap() error { return e.Err }

// DirectoriesDifferError is a server that runs already with other directories than the options name:
// stop it, use another Endpoint, or name its directories.
type DirectoriesDifferError struct {
	Endpoint    string
	Directories []DirectoryDifference
}

// DirectoryDifference is an option, the directory it names, and the server's (empty: it has none)
// with what set that: a variable or `default`.
type DirectoryDifference struct{ Option, Asked, Server, SetBy string }

func (e *DirectoriesDifferError) Error() string {
	var each []string
	for _, d := range e.Directories {
		each = append(each, fmt.Sprintf("%s is %s, the server's is %s (%s)", d.Option, d.Asked, cmp.Or(d.Server, "none"), d.SetBy))
	}
	return fmt.Sprintf("the simee server at %s runs with other directories: %s", e.Endpoint, strings.Join(each, "; "))
}
